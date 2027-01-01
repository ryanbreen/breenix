//! The packets of which this host holds fragments, of both versions
//! (`reassembly.rs`), and what IPv4 does with its own (RFC 791 section 3.2 and
//! RFC 1122 section 3.3.2). IPv6's part is `fragment6.rs` and `inet6.rs`.
//!
//! The lock is held only to put a fragment in or take a packet out.
//! `kndiscd` wakes when the time of one is over (`inet6::run_due`).

use alloc::vec::Vec;

use super::counters::{self, Mib};
use super::fragment::MORE_FRAGMENTS;
use super::interface::Link;
use super::ipv4::{self, Ipv4Packet};
use super::reassembly::{Key, Partial, Piece, Reassembly, Rules};
use super::{icmp, nd_timer};
use crate::sync::IrqSpinLock;

static PARTS: IrqSpinLock<Reassembly> = IrqSpinLock::new(Reassembly::new());

/// Linux's time for IPv4 (ip(7) ipfrag_time). 128 fragments hold the longest
/// packet in pieces of 576 bytes, which every host takes (RFC 791).
const IPV4: Rules = Rules { timeout_ms: 30_000, pieces: 128 };

/// Take a fragment that came at `now`: the packet, when it was the last one
/// missing.
pub fn take(key: Key, piece: Piece, rules: &Rules, now: u64) -> Option<Partial> {
    let (packet, due) = {
        let mut parts = PARTS.lock();
        (parts.take(key, piece, rules, now), parts.next_due())
    };
    nd_timer::note(due);
    packet
}

/// `Reassembly::expire`, and when it next has something.
pub fn expire(now: u64) -> (Option<(Key, Option<Vec<u8>>)>, Option<u64>) {
    let mut parts = PARTS.lock();
    (parts.expire(now), parts.next_due())
}

/// `Reassembly::held`.
pub fn held(v6: bool) -> (usize, usize) {
    PARTS.lock().held(v6)
}

/// Give up on all of them: the network they came from is gone.
pub fn forget() {
    let gone = core::mem::replace(&mut *PARTS.lock(), Reassembly::new());
    drop(gone);
}

/// Take `ip`, a fragment for this host whose header is intact: the packet it
/// completes, and how long its longest fragment was. Each fragment before the last has a multiple of 8 bytes, and none
/// reaches past the longest packet.
pub fn take4(ip: &Ipv4Packet) -> Option<(Vec<u8>, usize)> {
    let start = usize::from(ip.flags_fragment & 0x1fff) * 8;
    let more = ip.flags_fragment & MORE_FRAGMENTS != 0;
    let end = ip.header.len() + start + ip.payload.len();
    if more && ip.payload.len() % 8 != 0 || end > usize::from(u16::MAX) {
        counters::count(Mib::IpReasmFails);
        return None;
    }
    let key = Key {
        src: ip.src_ip.into(),
        dst: ip.dst_ip.into(),
        protocol: ip.protocol,
        id: ip.identification.into(),
    };
    let piece = Piece::of(ip.bytes, ip.header.len(), start, more)?;
    let packet = take(key, piece, &IPV4, super::monotonic_ns() / 1_000_000)?;
    let whole = whole(&packet);
    counters::count(if whole.is_some() { Mib::IpReasmOKs } else { Mib::IpReasmFails });
    Some((whole?, packet.longest()))
}

/// The packet `partial` makes, with the header of its first fragment. None
/// without memory for it, or when it is longer than a packet can be.
fn whole(partial: &Partial) -> Option<Vec<u8>> {
    let first = partial.packets().next()?;
    let header_len = usize::from(first[0] & 15) * 4;
    // Congestion that a router marked on one fragment is the packet's (RFC 3168
    // section 5.3).
    const CE: u8 = 3;
    let congested = partial.packets().any(|packet| packet[1] & CE == CE);
    let mut whole = partial.join(header_len)?;
    let total = u16::try_from(whole.len()).ok()?;
    let header = &mut whole[..header_len];
    if congested {
        header[1] |= CE;
    }
    header[2..4].copy_from_slice(&total.to_be_bytes());
    header[6..8].fill(0);
    header[10..12].fill(0);
    let checksum = ipv4::internet_checksum(header);
    header[10..12].copy_from_slice(&checksum.to_be_bytes());
    Some(whole)
}

/// The time of an IPv4 packet is over: tell the sender of `first`, its first
/// fragment, if that came (RFC 792).
pub fn report_late4(first: Option<Vec<u8>>) {
    counters::count(Mib::IpReasmTimeout);
    counters::count(Mib::IpReasmFails);
    let first = first.as_deref().and_then(Ipv4Packet::parse);
    if let Some(ip) = first.map(|ip| Ipv4Packet { link: Link::FIRST, ..ip }) {
        icmp::send_error(&ip, ip.payload, (icmp::ICMP_TIME_EXCEEDED, icmp::REASSEMBLY_TIME));
    }
}
