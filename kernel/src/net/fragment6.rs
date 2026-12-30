//! IPv6 fragments (RFC 8200 section 4.5): a message cut for a path too narrow
//! for it, and fragments put together again.
//!
//! `reassembly.rs` holds the fragments until the message is whole.

use alloc::vec::Vec;

use super::arp_pending::Forwarded;
use super::interface::Link;
use super::ipv6::{self, Addr, Ipv6Packet, Marks, Payload, FRAGMENT, HEADER_SIZE, PAYLOAD_MAX};
use super::reassembly::{Key, Partial, Piece, Rules};
use super::TxError;

/// The Fragment header.
pub const FRAGMENT_HEADER: usize = 8;
const MORE: u16 = 1;

/// Section 4.5's time for a packet's fragments to come. 64 of them hold the
/// longest packet in pieces of the least MTU.
pub const RULES: Rules = Rules { timeout_ms: 60_000, pieces: 64 };

/// A datagram's packets: itself, or its fragments in order.
#[derive(Debug, PartialEq, Eq)]
pub struct Packets {
    pub first: Vec<u8>,
    rest: Vec<Vec<u8>>,
    /// Another host's that this one sends on.
    pub forwarded: Option<Forwarded>,
}

impl Packets {
    pub const fn one(packet: Vec<u8>) -> Self {
        Self { first: packet, rest: Vec::new(), forwarded: None }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Vec<u8>> {
        core::iter::once(&self.first).chain(&self.rest)
    }
}

impl IntoIterator for Packets {
    type Item = Vec<u8>;
    type IntoIter = core::iter::Chain<core::iter::Once<Vec<u8>>, alloc::vec::IntoIter<Vec<u8>>>;

    fn into_iter(self) -> Self::IntoIter {
        core::iter::once(self.first).chain(self.rest)
    }
}

/// `message`, of protocol `next`, as the fragments for a path of `mtu` bytes,
/// which is at least IPv6's. `id` tells them from others' (RFC 7739 has it be
/// hard to guess).
pub fn cut(
    src: &Addr,
    dst: &Addr,
    next: u8,
    marks: Marks,
    message: &[u8],
    mtu: usize,
    id: u32,
) -> Result<Packets, TxError> {
    // Each fragment before the last has a multiple of 8 bytes.
    let step = mtu.saturating_sub(HEADER_SIZE + FRAGMENT_HEADER) & !7;
    if step == 0 || message.len() > PAYLOAD_MAX {
        return Err(TxError::MsgSize);
    }
    let build = |start: usize| -> Result<Vec<u8>, TxError> {
        let data = &message[start..message.len().min(start + step)];
        let more = if start + data.len() < message.len() { MORE } else { 0 };
        let payload = FRAGMENT_HEADER + data.len();
        let mut header = [0; HEADER_SIZE];
        ipv6::write_header(&mut header, src, dst, FRAGMENT, marks, payload as u16);
        let mut packet = Vec::new();
        packet.try_reserve_exact(HEADER_SIZE + payload).map_err(|_| TxError::NoBufs)?;
        packet.extend_from_slice(&header);
        packet.extend_from_slice(&[next, 0]);
        packet.extend_from_slice(&(start as u16 | more).to_be_bytes());
        packet.extend_from_slice(&id.to_be_bytes());
        packet.extend_from_slice(data);
        Ok(packet)
    };
    let mut packets = Packets::one(build(0)?);
    packets.rest.try_reserve_exact(message.len() / step).map_err(|_| TxError::NoBufs)?;
    for start in (step..message.len()).step_by(step) {
        packets.rest.push(build(start)?);
    }
    Ok(packets)
}

/// `packet`, which is whole, in fragments of at most `mtu` bytes. The headers that
/// each router reads are in each of them (section 4.5).
pub fn split(packet: &[u8], mtu: usize, id: u32) -> Result<Packets, TxError> {
    if packet.len() < HEADER_SIZE {
        return Err(TxError::MsgSize);
    }
    // Where the header after those is named, and where it starts.
    let (mut named_at, mut at) = (ipv6::NEXT_HEADER_AT, HEADER_SIZE);
    let (mut name, mut here) = (named_at, at);
    while let Some(header) = ipv6::chained(packet[name], &packet[here..]) {
        let read = ipv6::is_for_routers(packet[name]);
        (name, here) = (here, here + header.len());
        if read {
            (named_at, at) = (name, here);
        }
    }
    let (head, data) = packet.split_at(at);
    let step = mtu.saturating_sub(at + FRAGMENT_HEADER) & !7;
    if step == 0 {
        return Err(TxError::MsgSize);
    }
    let build = |start: usize| -> Result<Vec<u8>, TxError> {
        let part = &data[start..data.len().min(start + step)];
        let more = if start + part.len() < data.len() { MORE } else { 0 };
        let mut packet = Vec::new();
        packet.try_reserve_exact(at + FRAGMENT_HEADER + part.len()).map_err(|_| TxError::NoBufs)?;
        packet.extend_from_slice(head);
        packet[named_at] = FRAGMENT;
        packet[4..6].copy_from_slice(&((at - HEADER_SIZE + FRAGMENT_HEADER + part.len()) as u16).to_be_bytes());
        packet.extend_from_slice(&[head[named_at], 0]);
        packet.extend_from_slice(&(start as u16 | more).to_be_bytes());
        packet.extend_from_slice(&id.to_be_bytes());
        packet.extend_from_slice(part);
        Ok(packet)
    };
    let mut packets = Packets::one(build(0)?);
    packets.rest.try_reserve_exact(data.len() / step).map_err(|_| TxError::NoBufs)?;
    for start in (step..data.len()).step_by(step) {
        packets.rest.push(build(start)?);
    }
    Ok(packets)
}

/// A fragment of a packet, as `Ipv6Packet::payload` finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fragment {
    /// Where in the packet its Fragment header is, and the byte that names it.
    pub at: usize,
    pub named_at: usize,
    /// The protocol of what the fragments make.
    pub next: u8,
    /// Where its data starts in that.
    pub offset: usize,
    pub more: bool,
    pub id: u32,
}

impl Fragment {
    /// The fragment whose header is `header`.
    pub fn of(header: &[u8; FRAGMENT_HEADER], at: usize, named_at: usize) -> Self {
        let [next, _, high, low, id @ ..] = *header;
        let word = u16::from_be_bytes([high, low]);
        Self {
            at,
            named_at,
            next,
            offset: usize::from(word & !7),
            more: word & MORE != 0,
            id: u32::from_be_bytes(id),
        }
    }

    /// Where its data starts in the packet.
    fn data_at(&self) -> usize {
        self.at + FRAGMENT_HEADER
    }

    /// The fault that section 4.5 has the sender told of, as a Parameter
    /// Problem's code and pointer: a length that is not a multiple of 8 with
    /// more to come, data past the most a packet carries, or a first fragment
    /// that does not reach what the packet carries.
    pub fn fault(&self, ip: &Ipv6Packet) -> Option<(u8, u32)> {
        const ERRONEOUS_FIELD: u8 = 0;
        const INCOMPLETE_CHAIN: u8 = 3;
        const PAYLOAD_LENGTH_AT: u32 = 4;
        let data = &ip.bytes[self.data_at()..];
        if self.more && data.len() % 8 != 0 {
            Some((ERRONEOUS_FIELD, PAYLOAD_LENGTH_AT))
        } else if self.at - HEADER_SIZE + self.offset + data.len() > PAYLOAD_MAX {
            Some((ERRONEOUS_FIELD, self.at as u32 + 2))
        } else if self.offset == 0 && !ipv6::shows_upper(self.next, data) {
            Some((INCOMPLETE_CHAIN, 0))
        } else {
            None
        }
    }
}

/// `fragment`, which `ip` carries without a `fault`, for `Reassembly::take`.
/// None without memory for it, or when it has no data.
pub fn piece(ip: &Ipv6Packet, fragment: &Fragment) -> Option<(Key, Piece)> {
    let key = Key { src: ip.src.into(), dst: ip.dst.into(), protocol: 0, id: fragment.id };
    Some((key, Piece::of(ip.bytes, fragment.data_at(), fragment.offset, fragment.more)?))
}

/// The packet `partial` makes. The header and what is in front of the Fragment
/// header are the first one's. None without memory for it, or when it is longer
/// than a packet can be.
pub fn whole(partial: &Partial) -> Option<Vec<u8>> {
    let first = Ipv6Packet::parse(partial.packets().next()?, Link::Ethernet)?;
    let Payload::Part(Fragment { at, named_at, next, .. }) = first.payload() else {
        return None;
    };
    // Congestion that a router marked on one fragment is the packet's (RFC 3168
    // section 5.3).
    const CE: u8 = 0x30;
    let congested = partial.packets().any(|packet| packet[1] & CE == CE);
    let mut whole = partial.join(at)?;
    let payload = u16::try_from(whole.len() - HEADER_SIZE).ok()?;
    whole[named_at] = next;
    whole[4..6].copy_from_slice(&payload.to_be_bytes());
    if congested {
        whole[1] |= CE;
    }
    Some(whole)
}
