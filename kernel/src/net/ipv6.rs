//! IPv6 packets and addresses: the header and its extension headers (RFC 8200),
//! the addresses this host uses (RFC 4291), and their Ethernet groups
//! (RFC 2464).
//!
//! Pure: a packet is a borrowed slice, and each length in it is checked against
//! that slice before it is used. `net/inet6.rs` holds the state.

use alloc::vec::Vec;

use super::fragment6::Fragment;
use super::icmpv6;
use super::interface::Link;
use super::TxError;

pub type Addr = [u8; 16];

pub const HEADER_SIZE: usize = 40;
/// The MTU a link needs to carry IPv6 (RFC 8200 section 5).
pub const MIN_MTU: usize = 1280;
/// The most a packet carries after its header without a jumbogram.
pub const PAYLOAD_MAX: usize = u16::MAX as usize;

/// `::` and `::1` (RFC 4291 sections 2.5.2 and 2.5.3).
pub const UNSPECIFIED: Addr = [0; 16];
pub const LOOPBACK: Addr = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
/// `ff02::1`, the link's nodes, and `ff01::1`, this interface alone (RFC 4291
/// section 2.7.1).
pub const ALL_NODES: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const INTERFACE_ALL_NODES: Addr = [0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
/// `ff02::2`, the link's routers (the same section).
pub const ALL_ROUTERS: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];

// Next Header values (the libc crate's IPPROTO_* numbers).
pub const HOP_BY_HOP: u8 = 0;
const ROUTING: u8 = 43;
pub const FRAGMENT: u8 = 44;
pub const ICMPV6: u8 = 58;
pub const TCP: u8 = 6;
pub const UDP: u8 = 17;
const NO_NEXT_HEADER: u8 = 59;
const DESTINATION_OPTIONS: u8 = 60;
/// The option that has each router look at a packet (RFC 2711).
pub const ROUTER_ALERT: u8 = 5;
/// Where the fixed header names the first of them.
pub const NEXT_HEADER_AT: usize = 6;

// Parameter Problem codes (RFC 4443 section 3.4).
const ERRONEOUS_FIELD: u8 = 0;
pub const UNRECOGNIZED_NEXT_HEADER: u8 = 1;
const UNRECOGNIZED_OPTION: u8 = 2;

/// Whether `next` names an extension header, or that nothing follows.
pub fn is_extension(next: u8) -> bool {
    matches!(next, HOP_BY_HOP | ROUTING | FRAGMENT | NO_NEXT_HEADER | DESTINATION_OPTIONS)
}

pub fn is_multicast(addr: &Addr) -> bool {
    addr[0] == 0xff
}

/// `fe80::/10`.
pub fn is_link_local(addr: &Addr) -> bool {
    addr[0] == 0xfe && addr[1] & 0xc0 == 0x80
}

/// `::ffff:0:0/96`, an IPv4 address written as an IPv6 one.
pub fn is_v4_mapped(addr: &Addr) -> bool {
    addr[..10] == [0; 10] && addr[10..12] == [0xff; 2]
}

/// Whether no host passes on a packet from or to `addr`, by the same measure as
/// `ipv4::never_passes`.
pub fn never_passes(addr: &Addr) -> bool {
    [UNSPECIFIED, LOOPBACK].contains(addr) || is_v4_mapped(addr) || is_link_local(addr) || is_multicast(addr)
}

/// A group's scope (RFC 4291 section 2.7): 1 is the interface, 2 the link.
pub fn group_scope(addr: &Addr) -> u8 {
    addr[1] & 0xf
}

/// The link-local address of an interface with hardware address `mac`: its
/// modified EUI-64 identifier (RFC 4291 appendix A) under `fe80::/64`.
pub fn link_local(mac: [u8; 6]) -> Addr {
    let [a, b, c, d, e, f] = mac;
    [0xfe, 0x80, 0, 0, 0, 0, 0, 0, a ^ 2, b, c, 0xff, 0xfe, d, e, f]
}

/// The solicited-node group of `addr` (RFC 4291 section 2.7.1).
pub fn solicited_node(addr: &Addr) -> Addr {
    [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, addr[13], addr[14], addr[15]]
}

/// The Ethernet group of the IPv6 group `addr` (RFC 2464 section 7).
pub fn group_mac(addr: &Addr) -> [u8; 6] {
    [0x33, 0x33, addr[12], addr[13], addr[14], addr[15]]
}

/// The Internet checksum of `message`, of protocol `next`, with the
/// pseudo-header of RFC 8200 section 8.1. 0 for a message whose own checksum
/// is right.
pub fn checksum(src: &Addr, dst: &Addr, next: u8, message: &[u8]) -> u16 {
    !fold(pseudo_sum(src, dst, next, message.len()) + sum(message))
}

/// The pseudo-header's part of `checksum`, for a message of `len` bytes.
pub fn pseudo_sum(src: &Addr, dst: &Addr, next: u8, len: usize) -> u64 {
    let fields = [len as u32, u32::from(next)];
    sum(src) + sum(dst) + fields.iter().map(|field| u64::from(field.to_be())).sum::<u64>()
}

/// The one's complement sum of `bytes`, not folded and in the machine's byte
/// order, which `fold` turns around: the sum's bytes only change places with
/// the order they are read in (RFC 1071 section 2).
fn sum(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<4>();
    let mut last = [0; 4];
    last[..rest.len()].copy_from_slice(rest);
    let words = words.iter().map(|word| u64::from(u32::from_ne_bytes(*word))).sum::<u64>();
    words + u64::from(u32::from_ne_bytes(last))
}

/// `sum` as the 16 bits of a checksum field, before it is inverted.
fn fold(mut sum: u64) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    (sum as u16).to_be()
}

/// What the sender of a packet may choose: fields of its header, and its way out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marks {
    pub hop_limit: u8,
    /// The differentiated services codepoint and, in the low two bits, ECN's
    /// (RFC 8200 section 7).
    pub traffic_class: u8,
    /// The interface that it leaves by, if its sender names one.
    pub by: Option<Link>,
}

impl From<u8> for Marks {
    /// A packet of the default class with this hop limit.
    fn from(hop_limit: u8) -> Self {
        Self { hop_limit, traffic_class: 0, by: None }
    }
}

/// Write the header of a packet with `payload_len` bytes after it.
pub fn write_header(
    header: &mut [u8; HEADER_SIZE],
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    payload_len: u16,
) {
    header.fill(0);
    header[0] = 0x60 | marks.traffic_class >> 4;
    header[1] = marks.traffic_class << 4;
    header[4..6].copy_from_slice(&payload_len.to_be_bytes());
    header[NEXT_HEADER_AT] = next;
    header[7] = marks.hop_limit;
    header[8..24].copy_from_slice(src);
    header[24..].copy_from_slice(dst);
}

/// A packet of `payload`, of protocol `next`.
pub fn build(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: impl Into<Marks>,
    payload: &[u8],
) -> Result<Vec<u8>, TxError> {
    let len = u16::try_from(payload.len()).map_err(|_| TxError::MsgSize)?;
    let mut header = [0; HEADER_SIZE];
    write_header(&mut header, src, dst, next, marks.into(), len);
    let mut packet = Vec::new();
    packet.try_reserve_exact(HEADER_SIZE + payload.len()).map_err(|_| TxError::NoBufs)?;
    packet.extend_from_slice(&header);
    packet.extend_from_slice(payload);
    Ok(packet)
}

/// A received packet.
#[derive(Clone, Copy, Debug)]
pub struct Ipv6Packet<'a> {
    pub src: Addr,
    pub dst: Addr,
    pub marks: Marks,
    /// The interface it arrived on.
    pub link: Link,
    /// Whether it came in fragments.
    pub reassembled: bool,
    /// The header and the payload its length gives, without link padding.
    pub bytes: &'a [u8],
}

/// What a packet's extension headers lead to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Payload<'a> {
    /// A message of the protocol `next`: ICMPv6, TCP, or UDP.
    Upper {
        next: u8,
        message: &'a [u8],
        /// It came in fragments, or in one that is all of it (RFC 6946).
        fragment: bool,
    },
    /// A message of a protocol that only a raw socket takes. Without one the
    /// sender is told that byte `pointer` names it.
    Other { next: u8, message: &'a [u8], pointer: u32 },
    /// A part of a packet, whose data is the rest of this one.
    Part(Fragment),
    /// Drop the packet without an answer.
    Discard,
    /// The sender is told, by a Parameter Problem message with this code and
    /// pointer; of a multicast packet only where `multicast` says.
    Problem { code: u8, pointer: u32, multicast: bool },
}

impl<'a> Ipv6Packet<'a> {
    /// The packet at the start of `data`, which may have padding after it.
    /// It refuses another version and a payload `data` does not hold. A payload
    /// length of 0 is an empty payload: jumbograms (RFC 2675) are not taken.
    pub fn parse(data: &'a [u8], link: Link) -> Option<Self> {
        let packet = Self::parse_header(data, link)?;
        let bytes = data.get(..HEADER_SIZE + packet.payload_len())?;
        Some(Self { bytes, ..packet })
    }

    /// The header at the start of `data`, whose payload the caller finds:
    /// `bytes` is all of `data`.
    pub fn parse_header(data: &'a [u8], link: Link) -> Option<Self> {
        let header = data.first_chunk::<HEADER_SIZE>()?;
        if header[0] >> 4 != 6 {
            return None;
        }
        let addr = |at: usize| -> Addr { core::array::from_fn(|n| header[at + n]) };
        let marks = Marks { hop_limit: header[7], traffic_class: header[0] << 4 | header[1] >> 4, by: None };
        Some(Self { src: addr(8), dst: addr(24), marks, link, reassembled: false, bytes: data })
    }

    /// The length of the payload, by the header.
    pub fn payload_len(&self) -> usize {
        usize::from(u16::from_be_bytes([self.bytes[4], self.bytes[5]]))
    }

    /// The protocol of what follows the header.
    pub fn first(&self) -> u8 {
        self.bytes[NEXT_HEADER_AT]
    }

    /// Walk the extension headers, in order, as RFC 8200 section 4 has a
    /// destination do. Each header is at least 8 bytes of the packet, so the
    /// walk ends.
    pub fn payload(&self) -> Payload<'a> {
        let mut next = self.bytes[NEXT_HEADER_AT];
        // Where `next` was named, and where the header it names starts.
        let (mut named_at, mut at) = (NEXT_HEADER_AT, HEADER_SIZE);
        let mut fragment = self.reassembled;
        loop {
            let rest = &self.bytes[at..];
            match next {
                ICMPV6 | TCP | UDP => return Payload::Upper { next, message: rest, fragment },
                NO_NEXT_HEADER => return Payload::Discard,
                HOP_BY_HOP if at != HEADER_SIZE => {
                    return Payload::Problem {
                        code: UNRECOGNIZED_NEXT_HEADER,
                        pointer: named_at as u32,
                        multicast: false,
                    };
                }
                HOP_BY_HOP | DESTINATION_OPTIONS | ROUTING | FRAGMENT => {}
                _ => return Payload::Other { next, message: rest, pointer: named_at as u32 },
            }
            let Some(header) = extension(next, rest) else {
                return Payload::Discard;
            };
            match next {
                ROUTING if header[3] != 0 => {
                    // No type with segments left is known here (section 4.4);
                    // type 0 is deprecated (RFC 5095).
                    return Payload::Problem {
                        code: ERRONEOUS_FIELD,
                        pointer: at as u32 + 2,
                        multicast: false,
                    };
                }
                ROUTING => {}
                FRAGMENT => {
                    let Some(header) = header.first_chunk() else {
                        return Payload::Discard;
                    };
                    let part = Fragment::of(header, at, named_at);
                    if part.offset != 0 || part.more {
                        // No sender cuts a packet that it already cut.
                        return if fragment { Payload::Discard } else { Payload::Part(part) };
                    }
                    fragment = true;
                }
                _ => {
                    if let Some(end) = refused_option(&header[2..], at + 2) {
                        return end;
                    }
                }
            }
            (next, named_at, at) = (header[0], at, at + header.len());
        }
    }

    /// Whether it has the option that has routers look at it, for Multicast
    /// Listener Discovery (RFC 2711 section 2.1).
    pub fn alerts_routers(&self) -> bool {
        let Some(header) = extension(HOP_BY_HOP, &self.bytes[HEADER_SIZE..]) else {
            return false;
        };
        self.first() == HOP_BY_HOP && options(&header[2..]).any(|(_, option)| option == Some(&[ROUTER_ALERT, 2, 0, 0]))
    }

    /// Whether this packet may be answered with an error (RFC 4443 section
    /// 2.4(e)). One that does not show what it carries may not: its headers
    /// are cut short, or it is a later fragment.
    pub fn draws_errors(&self) -> bool {
        let (mut next, mut at) = (self.bytes[NEXT_HEADER_AT], HEADER_SIZE);
        while matches!(next, HOP_BY_HOP | DESTINATION_OPTIONS | ROUTING | FRAGMENT) {
            let Some(header) = extension(next, &self.bytes[at..]) else {
                return false;
            };
            if next == FRAGMENT && u16::from_be_bytes([header[2], header[3]]) & 0xfff8 != 0 {
                return false;
            }
            (next, at) = (header[0], at + header.len());
        }
        next != ICMPV6 || self.bytes.get(at).is_some_and(|&kind| icmpv6::draws_errors(kind))
    }
}

/// The extension header `next` at the start of `rest`, if it is one that others
/// follow and is whole.
pub fn chained(next: u8, rest: &[u8]) -> Option<&[u8]> {
    matches!(next, HOP_BY_HOP | DESTINATION_OPTIONS | ROUTING).then(|| extension(next, rest)).flatten()
}

/// Whether hosts on the way read the extension header `next`.
pub fn is_for_routers(next: u8) -> bool {
    matches!(next, HOP_BY_HOP | ROUTING)
}

/// Whether `rest`, whose first header is `next`, reaches past the extension
/// headers.
pub fn shows_upper(mut next: u8, mut rest: &[u8]) -> bool {
    while matches!(next, HOP_BY_HOP | DESTINATION_OPTIONS | ROUTING | FRAGMENT) {
        let Some(header) = extension(next, rest) else {
            return false;
        };
        (next, rest) = (header[0], &rest[header.len()..]);
    }
    next == NO_NEXT_HEADER || !rest.is_empty()
}

/// The extension header `kind` at the start of `rest`, unless it is cut short.
/// It is 8 bytes or more.
fn extension(kind: u8, rest: &[u8]) -> Option<&[u8]> {
    // A Fragment header's second byte is reserved: it is 8 bytes long.
    let len = if kind == FRAGMENT { 8 } else { (usize::from(*rest.get(1)?) + 1) * 8 };
    rest.get(..len)
}

/// The options in `area` but the one-byte padding, each with where it starts
/// (RFC 8200 section 4.2). One that is cut short is None, and the last.
fn options(area: &[u8]) -> impl Iterator<Item = (usize, Option<&[u8]>)> {
    const PAD1: u8 = 0;
    let mut here = 0;
    core::iter::from_fn(move || {
        here += area.get(here..)?.iter().position(|&kind| kind != PAD1)?;
        let len = area.get(here + 1).map(|&len| 2 + usize::from(len));
        let (at, option) = (here, len.and_then(|len| area.get(here..here + len)));
        here = option.map_or(area.len(), |option| at + option.len());
        Some((at, option))
    })
}

/// How the options in `area`, at `at` in the packet, end the packet's
/// processing, if they do (RFC 8200 section 4.2). No option here has a
/// meaning beyond being passed over; the top two bits of an unknown one say
/// what to do. A Router Alert is a router's.
fn refused_option(area: &[u8], at: usize) -> Option<Payload<'static>> {
    const PADN: u8 = 1;
    for (here, option) in options(area) {
        let Some(option) = option else {
            return Some(Payload::Discard);
        };
        let kind = option[0];
        let problem = |multicast| Payload::Problem {
            code: UNRECOGNIZED_OPTION,
            pointer: (at + here) as u32,
            multicast,
        };
        match kind >> 6 {
            _ if kind == PADN => {}
            0 => {}
            1 => return Some(Payload::Discard),
            2 => return Some(problem(true)),
            _ => return Some(problem(false)),
        }
    }
    None
}
