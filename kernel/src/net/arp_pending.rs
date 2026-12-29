//! IPv4 datagrams held while ARP resolves their next hop, sent when the
//! reply arrives. The fragments of one wait together or not at all: some of them
//! are of no use to the receiver.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

// The queue itself, ARP_PENDING_QUEUE, is declared in net/mod.rs beside the
// other network tables its guard covers.
use super::{ethernet, TxError};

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

/// An IPv4 datagram waiting for ARP resolution of its next hop.
pub(super) struct PendingArpDatagram {
    next_hop: [u8; 4],
    queued_at_ms: u64,
    /// The datagram, or its fragments in order.
    packets: Vec<Vec<u8>>,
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
    if queue.len() >= MAX_ARP_PENDING_QUEUE_SIZE
        || bytes + datagram.bytes() > MAX_ARP_PENDING_BYTES
        || queue.try_reserve(1).is_err()
    {
        return Err(datagram.packets.len());
    }
    queue.push(datagram);
    Ok(())
}

static ARP_PENDING_DROPS: AtomicU64 = AtomicU64::new(0);

/// Hold the packets of one datagram until `next_hop` answers.
pub(super) fn enqueue_arp_pending(next_hop: [u8; 4], packets: Vec<Vec<u8>>) -> Result<(), TxError> {
    let now_ms = crate::time::get_monotonic_time();
    let _guard = super::net_lock_guard();
    let mut queue = super::ARP_PENDING_QUEUE.lock();

    let cutoff_ms = now_ms.saturating_sub(ARP_PENDING_TTL_MS);
    queue.retain(|datagram| datagram.queued_at_ms >= cutoff_ms);
    let pushed = push(&mut queue, PendingArpDatagram { next_hop, queued_at_ms: now_ms, packets });
    drop(queue);
    pushed.map_err(|_| TxError::NoBufs)
}

/// Send the datagrams queued while `next_hop` was unresolved.
///
/// Called from ARP RX processing after the cache has been updated. The pending
/// queue is also touched by thread-context TX, so x86_64 disables bottom halves
/// and aarch64 masks IRQs to avoid same-CPU softirq re-entry deadlocks.
pub(crate) fn flush_arp_pending_packets(next_hop: &[u8; 4], mac: &[u8; 6]) {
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
    let mtu = usize::from(super::config().mtu);
    // Partition in place: RX needs no extra allocation to retain other hops.
    let mut remaining = datagrams;
    remaining.retain(|datagram| {
        if datagram.queued_at_ms < cutoff_ms {
            return false;
        }
        if datagram.next_hop != *next_hop {
            return true;
        }
        // The cache now holds this hop's address, so later sends bypass the
        // queue and no later reply is due to replay a packet put back.
        for packet in &datagram.packets {
            if packet.len() > mtu || super::send_ethernet(mac, ethernet::ETHERTYPE_IPV4, packet).is_err() {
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
