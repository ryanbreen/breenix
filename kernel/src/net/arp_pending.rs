//! IPv4 datagrams that wait for the hardware address of their next hop (`arp.rs`), sent
//! when that answers. The fragments of one wait together: some of them are of no use to the
//! receiver.
//!
//! Without an answer their sender is told that the host is unreachable, be it another one
//! (RFC 1812 section 5.2.7.1) or a socket here.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::firewall::Seen;
use super::interface::Link;
use super::ipv4::Ipv4Packet;
use super::neighbors::Sent;
use super::{arp, icmp, TxError};

/// What the sender of a forwarded datagram is told of when it goes nowhere.
#[derive(Debug, PartialEq, Eq)]
pub struct Forwarded {
    /// The beginning of the packet as it came.
    pub quote: Vec<u8>,
    /// The connection of the error, when the firewall knows it.
    pub seen: Option<Seen>,
}

/// An IPv4 datagram that waits.
pub(super) struct Waiting {
    /// The datagram, or its fragments in order.
    packets: Vec<Vec<u8>>,
    /// It can be from an address that is not this host's.
    foreign: bool,
    forwarded: Option<Forwarded>,
}

static ARP_PENDING_DROPS: AtomicU64 = AtomicU64::new(0);

fn count_dropped(waiting: Option<Waiting>) {
    let packets = waiting.map_or(0, |waiting| waiting.packets.len());
    ARP_PENDING_DROPS.fetch_add(packets as u64, Ordering::Relaxed);
}

/// Hold the packets of one datagram until `next_hop` on `link`, which is asked for, answers.
/// The newest take the place of the oldest. NoBufs when they are not held, because too many
/// hosts are asked for already.
pub(super) fn enqueue_arp_pending(
    link: Link,
    next_hop: [u8; 4],
    packets: Vec<Vec<u8>>,
    foreign: bool,
    forwarded: Option<Forwarded>,
) -> Result<(), TxError> {
    let own = forwarded.is_none();
    match arp::send(link, &next_hop, Waiting { packets, foreign, forwarded }, own) {
        // It has answered since the caller looked.
        Sent::Now(mac, waiting) => give(link, &mac, waiting),
        Sent::Held(older) => count_dropped(older),
        Sent::Refused(waiting) => {
            count_dropped(Some(waiting));
            return Err(TxError::NoBufs);
        }
    }
    Ok(())
}

/// Send what waited to `mac`, its next hop on `link`.
pub(super) fn give(link: Link, mac: &[u8; 6], waiting: Waiting) {
    // The interface's MTU may have fallen since a packet was accepted.
    let mtu = usize::from(super::config().mtu_by(link));
    for packet in &waiting.packets {
        if packet.len() > mtu || super::send_ipv4_to(link, mac, packet, waiting.foreign).is_err() {
            ARP_PENDING_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Send what waits for `next_hop` on `link`, whose hardware address is `mac`.
///
/// Called from ARP RX processing after the cache has been updated, so that later packets
/// need not wait.
pub(crate) fn flush_arp_pending_packets(link: Link, next_hop: &[u8; 4], mac: &[u8; 6]) {
    while let Some(waiting) = arp::take_waiting(link, next_hop) {
        give(link, mac, waiting);
    }
}

/// Tell the sender of what waited that its next hop did not answer.
pub(super) fn unreachable(waiting: Waiting) {
    let (quote, seen) = match &waiting.forwarded {
        Some(Forwarded { quote, seen }) => (Some(quote), *seen),
        None => (waiting.packets.first(), None),
    };
    let Some(ip) = quote.and_then(|quote| Ipv4Packet::parse_prefix(quote, usize::MAX)) else { return };
    let config = super::config();
    let from = if waiting.forwarded.is_some() {
        config.source(ip.src_ip)
    } else if config.is_local(ip.src_ip) {
        ip.src_ip
    } else {
        // A raw socket or the firewall sent it in another host's name.
        return;
    };
    icmp::tell(&ip, from, (icmp::ICMP_DEST_UNREACHABLE, icmp::HOST_UNREACHABLE), 0, seen, false);
}

/// Accepted packets dropped before the device took them: refused by it, too long for
/// the MTU, or in the way of newer ones.
pub(super) fn counted_drops() -> u64 {
    ARP_PENDING_DROPS.load(Ordering::Relaxed)
}
