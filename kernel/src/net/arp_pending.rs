//! IPv4 datagrams that wait for the hardware address of their next hop (`arp.rs`), sent
//! when that answers. The fragments of one wait together: some of them are of no use to the
//! receiver.
//!
//! Without an answer their sender is told that the host is unreachable, be it another one
//! (RFC 1812 section 5.2.7.1) or a socket here. It is told so at once where there is no room
//! to ask for the hop or to keep the datagram.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::firewall::Seen;
use super::interface::Link;
use super::ipv4::{Ipv4Packet, PROTOCOL_TCP};
use super::neighbors::{Lack, Sent, Waits};
use super::{arp, icmp, ip, TxError};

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

impl Waits for Waiting {
    fn bytes(&self) -> usize {
        let quote = self.forwarded.as_ref().map_or(0, |forwarded| forwarded.quote.capacity());
        let packets: usize = self.packets.iter().map(Vec::capacity).sum();
        self.packets.capacity() * size_of::<Vec<u8>>() + packets + quote
    }
}

/// The protocol of what `packets`, a datagram or its fragments, carry, and that as far as
/// the first one has it.
fn message(packets: &[Vec<u8>]) -> Option<(u8, &[u8])> {
    let packet = packets.first()?;
    let header = usize::from(packet.first()? & 0xf) * 4;
    Some((*packet.get(9)?, packet.get(header..)?))
}

/// Whether a socket sent `packets`, which are of this host.
pub(super) fn is_asked(packets: &[Vec<u8>]) -> bool {
    !message(packets).is_some_and(|(protocol, message)| ip::is_answer(protocol, message))
}

impl Waiting {
    /// Whether a socket of this host sent it.
    fn is_asked(&self) -> bool {
        self.forwarded.is_none() && is_asked(&self.packets)
    }
}

static ARP_PENDING_DROPS: AtomicU64 = AtomicU64::new(0);

fn count_dropped(waiting: &Waiting) {
    ARP_PENDING_DROPS.fetch_add(waiting.packets.len() as u64, Ordering::Relaxed);
}

/// Hold the packets of one datagram until `next_hop` on `link`, which is asked for, answers.
/// The newest take the place of the oldest. Without room for them, the host that they came
/// from hears that this one is unreachable, as TCP does, whose connection goes on or gives up
/// by that: a segment that is refused would come again at once. Each other sender gets the
/// error.
pub(super) fn enqueue_arp_pending(
    link: Link,
    next_hop: [u8; 4],
    packets: Vec<Vec<u8>>,
    foreign: bool,
    forwarded: Option<Forwarded>,
) -> Result<(), TxError> {
    let waiting = Waiting { packets, foreign, forwarded };
    let asked = waiting.is_asked();
    match arp::send(link, &next_hop, waiting, asked) {
        // It has answered since the caller looked.
        Sent::Now(mac, waiting) => give(link, &mac, waiting),
        Sent::Held(older, gone) => {
            older.iter().for_each(count_dropped);
            gone.into_iter().flatten().for_each(unreachable);
        }
        Sent::Refused(waiting, lack) => {
            count_dropped(&waiting);
            let forwarded = waiting.forwarded.is_some();
            let tcp = !forwarded && message(&waiting.packets).is_some_and(|(protocol, _)| protocol == PROTOCOL_TCP);
            // A connection gets over a want of memory by its timer.
            if forwarded || tcp && lack == Lack::Room {
                unreachable(waiting);
            }
            if tcp {
                super::counters::count(super::counters::Mib::IpOutDiscards);
                return Ok(());
            }
            return Err(lack.into());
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

/// Tell the sender of `waiting` that its next hop did not answer, or cannot be asked for.
/// What answered another host has no sender to tell.
pub(super) fn unreachable(waiting: Waiting) {
    if waiting.forwarded.is_none() && !waiting.is_asked() {
        return;
    }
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
