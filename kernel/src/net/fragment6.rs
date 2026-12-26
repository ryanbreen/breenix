//! IPv6 fragments (RFC 8200 section 4.5): a message cut for a path too narrow
//! for it, and fragments put together again.
//!
//! Pure state, with the time passed in as monotonic milliseconds.
//! `net/inet6.rs` holds it behind a lock.

use alloc::vec::Vec;

use super::ipv6::{self, Addr, Ipv6Packet, Marks, FRAGMENT, HEADER_SIZE, PAYLOAD_MAX};
use super::TxError;

/// The Fragment header.
pub const FRAGMENT_HEADER: usize = 8;
const MORE: u16 = 1;

/// Section 4.5's time for a packet's fragments to come, from the first of them.
pub const TIMEOUT_MS: u64 = 60_000;
/// Packets put together at once, the fragments of one, and the memory of all
/// of them. A new packet takes the place of the oldest, so a flood of
/// fragments costs this much and no more. 64 fragments hold the longest packet
/// in pieces of the least MTU.
const PACKETS: usize = 32;
const PIECES: usize = 64;
const MEMORY: usize = 1024 * 1024;

/// A datagram's packets: itself, or its fragments in order.
#[derive(Debug, PartialEq, Eq)]
pub struct Packets {
    pub first: Vec<u8>,
    rest: Vec<Vec<u8>>,
}

impl Packets {
    pub const fn one(packet: Vec<u8>) -> Self {
        Self { first: packet, rest: Vec::new() }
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

/// One fragment held: its packet, and which part of the whole it has.
pub struct Piece {
    header: Fragment,
    end: usize,
    packet: Vec<u8>,
}

impl Piece {
    /// A copy of `ip`, which carries `fragment` without a `fault`. None
    /// without memory for it, or when it has no data and so says nothing.
    pub fn of(ip: &Ipv6Packet, fragment: &Fragment) -> Option<Self> {
        let len = ip.bytes.len() - fragment.data_at();
        let mut packet = Vec::new();
        packet.try_reserve_exact(ip.bytes.len()).ok()?;
        packet.extend_from_slice(ip.bytes);
        (len != 0).then_some(Self { header: *fragment, end: fragment.offset + len, packet })
    }

    fn start(&self) -> usize {
        self.header.offset
    }

    fn memory(&self) -> usize {
        self.packet.len() + size_of::<Self>()
    }
}

/// A packet of which fragments came.
pub struct Partial {
    src: Addr,
    dst: Addr,
    id: u32,
    until: u64,
    /// In order, and apart from each other.
    pieces: Vec<Piece>,
    /// The length of the whole, once the last fragment came.
    end: Option<usize>,
}

impl Partial {
    /// Whether the pieces leave no gap.
    fn complete(&self) -> bool {
        let mut at = 0;
        let joined = self.pieces.iter().all(|piece| core::mem::replace(&mut at, piece.end) == piece.start());
        joined && self.end == Some(at)
    }

    /// The packet the pieces make, once they leave no gap. The header and what
    /// is in front of the Fragment header are the first one's. None without
    /// memory for it, or when it is longer than a packet can be.
    pub fn whole(&self) -> Option<Vec<u8>> {
        let head = self.pieces.first()?;
        let end = self.end?;
        let at = head.header.at;
        let payload = u16::try_from(at - HEADER_SIZE + end).ok()?;
        let mut whole = Vec::new();
        whole.try_reserve_exact(at + end).ok()?;
        whole.extend_from_slice(&head.packet[..at]);
        for piece in &self.pieces {
            whole.extend_from_slice(&piece.packet[piece.header.data_at()..]);
        }
        whole[head.header.named_at] = head.header.next;
        whole[4..6].copy_from_slice(&payload.to_be_bytes());
        // Congestion that a router marked on one fragment is the packet's
        // (RFC 3168 section 5.3).
        const CE: u8 = 0x30;
        if self.pieces.iter().any(|piece| piece.packet[1] & CE == CE) {
            whole[1] |= CE;
        }
        Some(whole)
    }
}

/// The packets being put together, the oldest first.
pub struct Reassembly {
    partial: Vec<Partial>,
    memory: usize,
}

impl Reassembly {
    pub const fn new() -> Self {
        Self { partial: Vec::new(), memory: 0 }
    }

    fn remove(&mut self, at: usize) -> Partial {
        let partial = self.partial.remove(at);
        self.memory -= partial.pieces.iter().map(Piece::memory).sum::<usize>();
        partial
    }

    /// Take `piece` of a packet from `src` to `dst`: the packet, when it was
    /// the last one missing.
    pub fn take(&mut self, src: Addr, dst: Addr, piece: Piece, now: u64) -> Option<Partial> {
        let Piece { header: Fragment { offset: start, id, more, .. }, end, .. } = piece;
        let same = |partial: &Partial| (partial.src, partial.dst, partial.id) == (src, dst, id);
        let known = self.partial.iter().position(same);
        let at = match known {
            Some(at) => at,
            None => {
                if self.partial.len() == PACKETS {
                    self.remove(0);
                }
                self.partial.try_reserve(1).ok()?;
                let until = now + TIMEOUT_MS;
                self.partial.push(Partial { src, dst, id, until, pieces: Vec::new(), end: None });
                self.partial.len() - 1
            }
        };
        let partial = &mut self.partial[at];
        let place = partial.pieces.partition_point(|piece| piece.start() < start);
        // The network may repeat a fragment.
        if partial.pieces.get(place).is_some_and(|piece| (piece.start(), piece.end) == (start, end)) {
            return None;
        }
        // Fragments that overlap are an attack on what looks at packets on the
        // way: the packet goes, as RFC 5722 has it. So does one whose end is
        // not where it was, or that is in too many pieces.
        let overlaps = place.checked_sub(1).is_some_and(|before| partial.pieces[before].end > start)
            || partial.pieces.get(place).is_some_and(|piece| piece.start() < end);
        let last = partial.pieces.last().map_or(end, |piece| piece.end.max(end));
        let ends = if more { partial.end } else { Some(end) };
        let sound = !overlaps
            && ends.is_none_or(|ends| last <= ends)
            && partial.end.is_none_or(|known| ends == Some(known))
            && partial.pieces.len() < PIECES
            && partial.pieces.try_reserve(1).is_ok();
        if !sound {
            self.remove(at);
            return None;
        }
        partial.end = ends;
        self.memory += piece.memory();
        partial.pieces.insert(place, piece);
        if partial.complete() {
            return Some(self.remove(at));
        }
        while self.memory > MEMORY {
            self.remove(0);
        }
        None
    }

    /// A packet whose time is over at `now`, if there is one: its first
    /// fragment, whose sender is to be told, if that came.
    pub fn expire(&mut self, now: u64) -> Option<Option<Vec<u8>>> {
        let at = self.partial.iter().position(|partial| now >= partial.until)?;
        let first = self.remove(at).pieces.into_iter().next();
        Some(first.filter(|piece| piece.start() == 0).map(|piece| piece.packet))
    }

    /// When `expire` next has something.
    pub fn next_due(&self) -> Option<u64> {
        self.partial.iter().map(|partial| partial.until).min()
    }
}
