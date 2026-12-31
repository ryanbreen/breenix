//! IPv4 datagrams held while ARP resolves their next hop, sent when the
//! reply arrives. The fragments of one wait together or not at all: some of them
//! are of no use to the receiver.
//!
//! The sender of one that this host forwards is told when there is no reply (RFC
//! 1812 section 5.2.7.1), so the next hop is asked for a second and a third time.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

// The queue itself, ARP_PENDING_QUEUE, is declared in net/mod.rs beside the
// other network tables its guard covers.
use super::firewall::Seen;
use super::interface::Link;
use super::ipv4::Ipv4Packet;
use super::{arp, icmp, nd_timer, TxError};

/// The datagrams that wait at once, and the bytes of their packets: three of the
/// longest datagrams, in fragments.
const MAX_ARP_PENDING_QUEUE_SIZE: usize = 16;
const MAX_ARP_PENDING_BYTES: usize = 256 * 1024;
/// How long a datagram may sit on the pending-ARP queue before
/// `enqueue_arp_pending` retains it away.
///
/// #767 (ruling R176). This was written as a flat `5_000` and compared against
/// `get_monotonic_time()` while that function returned the raw tick counter, so
/// the retention window it has actually enforced since it was introduced
/// (efc2af57, 2026-05-31, long after PIT_HZ became 200 at c16faca1) is 5000
/// ticks: 25 s on x86_64 and 5 s on aarch64. #767 made the producer return real
/// milliseconds; keeping the bare literal would have cut the x86 window to a
/// fifth of the one the 2 green x86 networking runs in the #767 round were
/// measured with (planning/green-program/timekeeping/767-FIX-2026-09-05.md).
/// Scaling by `MS_PER_TICK` holds each arch at its measured window. Shortening
/// it to the 5 s the name suggests is a defensible change, but it is a
/// behaviour change with its own evidence to produce, not a side effect of a
/// units repair.
const ARP_PENDING_TTL_MS: u64 = 5_000 * crate::time::timer::MS_PER_TICK;

/// Forwarded datagrams leave this much of the queue to this host's own.
const OWN_PLACES: usize = MAX_ARP_PENDING_QUEUE_SIZE / 2;
/// How often a next hop is asked for a forwarded datagram, and how long apart.
const ASKS: u32 = 3;
const ASK_MS: u64 = 1_000;

/// What the sender of a forwarded datagram is told of when it goes nowhere.
#[derive(Debug, PartialEq, Eq)]
pub struct Forwarded {
    /// The beginning of the packet as it came.
    pub quote: Vec<u8>,
    /// The connection of the error, when the firewall knows it.
    pub seen: Option<Seen>,
}

/// An IPv4 datagram waiting for ARP resolution of its next hop.
pub(super) struct PendingArpDatagram {
    link: Link,
    next_hop: [u8; 4],
    queued_at_ms: u64,
    /// The datagram, or its fragments in order.
    packets: Vec<Vec<u8>>,
    /// It can be from an address that is not this host's.
    foreign: bool,
    forwarded: Option<Forwarded>,
    /// How often its next hop was asked for.
    asked: u32,
}

impl PendingArpDatagram {
    fn bytes(&self) -> usize {
        self.packets.iter().map(|packet| packet.len() + size_of::<Vec<u8>>()).sum()
    }
}

/// Put `datagram` last in `queue`, or give back the number of its packets when
/// there is no room.
fn push(queue: &mut Vec<PendingArpDatagram>, datagram: PendingArpDatagram) -> Result<(), usize> {
    let bytes: usize = queue.iter().map(PendingArpDatagram::bytes).sum();
    let forwarded = queue.iter().filter(|datagram| datagram.forwarded.is_some()).count();
    if queue.len() >= MAX_ARP_PENDING_QUEUE_SIZE
        || datagram.forwarded.is_some() && forwarded >= MAX_ARP_PENDING_QUEUE_SIZE - OWN_PLACES
        || bytes + datagram.bytes() > MAX_ARP_PENDING_BYTES
        || queue.try_reserve(1).is_err()
    {
        return Err(datagram.packets.len());
    }
    queue.push(datagram);
    Ok(())
}

static ARP_PENDING_DROPS: AtomicU64 = AtomicU64::new(0);

/// Hold the packets of one datagram until `next_hop` on `link`, which the caller asks for,
/// answers.
pub(super) fn enqueue_arp_pending(
    link: Link,
    next_hop: [u8; 4],
    packets: Vec<Vec<u8>>,
    foreign: bool,
    forwarded: Option<Forwarded>,
) -> Result<(), TxError> {
    let now_ms = crate::time::get_monotonic_time();
    let _guard = super::net_lock_guard();
    let mut queue = super::ARP_PENDING_QUEUE.lock();

    let cutoff_ms = now_ms.saturating_sub(ARP_PENDING_TTL_MS);
    queue.retain(|datagram| datagram.queued_at_ms >= cutoff_ms);
    let due = forwarded.is_some().then_some(now_ms + ASK_MS);
    let datagram = PendingArpDatagram { link, next_hop, queued_at_ms: now_ms, packets, foreign, forwarded, asked: 1 };
    let pushed = push(&mut queue, datagram);
    drop(queue);
    drop(_guard);
    nd_timer::note(due.filter(|_| pushed.is_ok()));
    pushed.map_err(|_| TxError::NoBufs)
}

/// Ask again for the next hops of forwarded datagrams, and give up on those that
/// did not answer. Returns when there is something to do next.
pub(super) fn run_due() -> Option<u64> {
    loop {
        let now_ms = crate::time::get_monotonic_time();
        let mut ask = None;
        let mut gone = None;
        let next = {
            let _guard = super::net_lock_guard();
            let mut queue = super::ARP_PENDING_QUEUE.lock();
            let due = |datagram: &PendingArpDatagram| {
                datagram.forwarded.as_ref().map(|_| datagram.queued_at_ms + u64::from(datagram.asked) * ASK_MS)
            };
            if let Some(at) = queue.iter().position(|datagram| due(datagram).is_some_and(|due| due <= now_ms)) {
                if queue[at].asked == ASKS {
                    gone = queue.remove(at).forwarded;
                } else {
                    queue[at].asked += 1;
                    ask = Some((queue[at].link, queue[at].next_hop));
                }
            }
            queue.iter().filter_map(due).min()
        };
        if let Some((link, next_hop)) = ask {
            let _ = arp::request(link, &next_hop);
        } else if let Some(Forwarded { quote, seen }) = gone {
            if let Some(ip) = Ipv4Packet::parse_prefix(&quote, usize::MAX) {
                let from = super::config().source(ip.src_ip);
                let kind = (icmp::ICMP_DEST_UNREACHABLE, icmp::HOST_UNREACHABLE);
                icmp::tell(&ip, from, kind, 0, seen, false);
            }
        } else {
            return next;
        }
    }
}

/// Send the datagrams queued while `next_hop` on `link` was unresolved.
///
/// Called from ARP RX processing after the cache has been updated. The pending
/// queue is also touched by thread-context TX, so x86_64 disables bottom halves
/// and aarch64 masks IRQs to avoid same-CPU softirq re-entry deadlocks.
pub(crate) fn flush_arp_pending_packets(link: Link, next_hop: &[u8; 4], mac: &[u8; 6]) {
    let now_ms = crate::time::get_monotonic_time();
    let datagrams = {
        let _guard = super::net_lock_guard();
        let mut queue = super::ARP_PENDING_QUEUE.lock();
        let datagrams = core::mem::take(&mut *queue);
        drop(queue);
        datagrams
    };

    if datagrams.is_empty() {
        return;
    }

    let cutoff_ms = now_ms.saturating_sub(ARP_PENDING_TTL_MS);
    // The interface's MTU may have fallen since a packet was accepted.
    let mtu = usize::from(super::config().mtu_by(link));
    // Partition in place: RX needs no extra allocation to retain other hops.
    let mut remaining = datagrams;
    remaining.retain(|datagram| {
        if datagram.queued_at_ms < cutoff_ms {
            return false;
        }
        if (datagram.link, datagram.next_hop) != (link, *next_hop) {
            return true;
        }
        // The cache now holds this hop's address, so later sends bypass the
        // queue and no later reply is due to replay a packet put back.
        for packet in &datagram.packets {
            if packet.len() > mtu || super::send_ipv4_to(link, mac, packet, datagram.foreign).is_err() {
                ARP_PENDING_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        false
    });

    if remaining.is_empty() {
        return;
    }

    let _guard = super::net_lock_guard();
    let mut queue = super::ARP_PENDING_QUEUE.lock();
    for datagram in remaining {
        // Other contexts may have refilled the queue since it was taken.
        if let Err(packets) = push(&mut queue, datagram) {
            ARP_PENDING_DROPS.fetch_add(packets as u64, Ordering::Relaxed);
        }
    }
    drop(queue);
}

/// Accepted packets dropped before the device took them, other than by
/// expiry: a replay refused or too long for the MTU, or a requeue with no slot.
pub(super) fn counted_drops() -> u64 {
    ARP_PENDING_DROPS.load(Ordering::Relaxed)
}
