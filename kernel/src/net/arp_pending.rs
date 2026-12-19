//! IPv4 packets held while ARP resolves their next hop, sent when the
//! reply arrives.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

// The queue itself, ARP_PENDING_QUEUE, is declared in net/mod.rs beside the
// other network tables its guard covers.
use super::{ethernet, TxError};

const MAX_ARP_PENDING_QUEUE_SIZE: usize = 16;
/// How long an IP packet may sit on the pending-ARP queue before
/// `enqueue_arp_pending_packet` retains it away.
///
/// #767 (ruling R176). This was written as a flat `5_000` and compared against
/// `get_monotonic_time()` while that function returned the raw tick counter, so
/// the retention window it has actually enforced since it was introduced
/// (efc2af57, 2026-05-31, long after PIT_HZ became 200 at c16faca1) is 5000
/// ticks: 25 s on x86_64 and 5 s on aarch64. #767 made the producer return real
/// milliseconds; keeping the bare literal would have cut the x86 window to a
/// fifth of the one the 2 green x86 networking runs in the #767 round were
/// measured with (docs/planning/green-program/timekeeping/767-FIX-2026-09-05.md).
/// Scaling by `MS_PER_TICK` holds each arch at its measured window. Shortening
/// it to the 5 s the name suggests is a defensible change, but it is a
/// behaviour change with its own evidence to produce, not a side effect of a
/// units repair.
const ARP_PENDING_TTL_MS: u64 = 5_000 * crate::time::timer::MS_PER_TICK;

/// IPv4 packets waiting for ARP resolution of their next hop.
pub(super) struct PendingArpPacket {
    next_hop: [u8; 4],
    queued_at_ms: u64,
    ip_packet: Vec<u8>,
}

static ARP_PENDING_DROPS: AtomicU64 = AtomicU64::new(0);

pub(super) fn enqueue_arp_pending_packet(
    next_hop: [u8; 4],
    ip_packet: Vec<u8>,
) -> Result<(), TxError> {
    let now_ms = crate::time::get_monotonic_time();
    let _guard = super::net_lock_guard();
    let mut queue = super::ARP_PENDING_QUEUE.lock();

    let cutoff_ms = now_ms.saturating_sub(ARP_PENDING_TTL_MS);
    queue.retain(|packet| packet.queued_at_ms >= cutoff_ms);
    if queue.len() >= MAX_ARP_PENDING_QUEUE_SIZE {
        return Err(TxError::NoBufs);
    }
    queue.try_reserve(1).map_err(|_| TxError::NoBufs)?;
    queue.push(PendingArpPacket {
        next_hop,
        queued_at_ms: now_ms,
        ip_packet,
    });

    drop(queue);
    Ok(())
}

/// Send packets queued while `next_hop` was unresolved.
///
/// Called from ARP RX processing after the cache has been updated. The pending
/// queue is also touched by thread-context TX, so x86_64 disables bottom halves
/// and aarch64 masks IRQs to avoid same-CPU softirq re-entry deadlocks.
pub(crate) fn flush_arp_pending_packets(next_hop: &[u8; 4], mac: &[u8; 6]) {
    let now_ms = crate::time::get_monotonic_time();
    let packets = {
        let _guard = super::net_lock_guard();
        let mut queue = super::ARP_PENDING_QUEUE.lock();
        let packets = core::mem::take(&mut *queue);
        drop(queue);
        packets
    };

    if packets.is_empty() {
        return;
    }

    let cutoff_ms = now_ms.saturating_sub(ARP_PENDING_TTL_MS);
    // The interface's MTU may have fallen since a packet was accepted.
    let mtu = usize::from(super::config().mtu);
    // Partition in place: RX needs no extra allocation to retain other hops.
    let mut remaining = packets;
    remaining.retain(|packet| {
        if packet.queued_at_ms < cutoff_ms {
            return false;
        }
        if packet.next_hop != *next_hop {
            return true;
        }
        // The cache now holds this hop's address, so later sends bypass the
        // queue and no later reply is due to replay a packet put back.
        if packet.ip_packet.len() > mtu
            || super::send_ethernet(mac, ethernet::ETHERTYPE_IPV4, &packet.ip_packet).is_err()
        {
            ARP_PENDING_DROPS.fetch_add(1, Ordering::Relaxed);
        }
        false
    });

    if remaining.is_empty() {
        return;
    }

    let _guard = super::net_lock_guard();
    let mut queue = super::ARP_PENDING_QUEUE.lock();
    let mut remaining = remaining.into_iter();
    while let Some(packet) = remaining.next() {
        // Other contexts may have refilled the queue since it was taken.
        if queue.len() >= MAX_ARP_PENDING_QUEUE_SIZE || queue.try_reserve(1).is_err() {
            ARP_PENDING_DROPS.fetch_add(1 + remaining.len() as u64, Ordering::Relaxed);
            break;
        }
        queue.push(packet);
    }
    drop(queue);
}

/// Accepted packets dropped before the device took them, other than by
/// expiry: a replay refused or too long for the MTU, or a requeue with no slot.
pub(super) fn counted_drops() -> u64 {
    ARP_PENDING_DROPS.load(Ordering::Relaxed)
}
