//! Fragments of either version's packets, held until the packet is whole (RFC
//! 791 section 3.2, RFC 815, and RFC 8200 section 4.5). `fragment.rs` and
//! `fragment6.rs` read a fragment and build the packet.
//!
//! Pure state, with the time passed in as monotonic milliseconds. `parts.rs`
//! holds it behind a lock.
//!
//! Whoever can send a packet can send fragments, so all of them together, and
//! those of one address, get a fixed number of packets and bytes. A new packet
//! always gets in. What is over takes the place of the oldest, of the same
//! address first: one that sends more than its share loses its own. One that was
//! given up is an entry like the others, so under a flood it can be forgotten
//! before its time, and a late fragment of it meet a new packet with its number.
//! IPv4 has that limit itself (RFC 4963), and the checksums of UDP and TCP are
//! there for it.

use alloc::vec::Vec;

use super::ip::Ip;

/// Packets put together at once, and the memory of all of them.
const PACKETS: usize = 128;
const MEMORY: usize = 4 * 1024 * 1024;
/// The share of each address that sends them.
const PACKETS_EACH: usize = 32;
const MEMORY_EACH: usize = 1024 * 1024;

/// What tells one packet's fragments from another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub src: Ip,
    pub dst: Ip,
    /// The protocol is a part of it in IPv4 alone. 0 in IPv6.
    pub protocol: u8,
    pub id: u32,
}

/// What a version allows a packet.
pub struct Rules {
    /// The time for its fragments to come, from the first of them.
    pub timeout_ms: u64,
    /// The most of them.
    pub pieces: usize,
}

/// One fragment: the packet it came in, and which part of the whole it has.
pub struct Piece {
    pub packet: Vec<u8>,
    data_at: usize,
    pub start: usize,
    end: usize,
    more: bool,
}

impl Piece {
    /// A copy of `packet`, whose bytes from `data_at` on start at `start` of
    /// the whole, with `more` to come after them. None without memory for it,
    /// or when it has no data and so says nothing.
    pub fn of(packet: &[u8], data_at: usize, start: usize, more: bool) -> Option<Self> {
        let len = packet.len().checked_sub(data_at).filter(|len| *len != 0)?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(packet.len()).ok()?;
        copy.extend_from_slice(packet);
        Some(Self { packet: copy, data_at, start, end: start + len, more })
    }

    fn data(&self) -> &[u8] {
        &self.packet[self.data_at..]
    }

    /// Whether the network repeated `other`: the same bytes in the same place.
    fn repeats(&self, other: &Self) -> bool {
        (self.start, self.more) == (other.start, other.more) && self.data() == other.data()
    }

    fn memory(&self) -> usize {
        self.packet.len() + size_of::<Self>()
    }
}

/// A packet of which fragments came.
pub struct Partial {
    key: Key,
    until: u64,
    /// In order, and apart from each other.
    pieces: Vec<Piece>,
    /// The length of the whole, once the last fragment came.
    end: Option<usize>,
    memory: usize,
    /// It cannot be put together. It stays without its pieces, so that those still
    /// to come go too (RFC 5722 section 4) and none is left for another packet
    /// with its number.
    given_up: bool,
}

impl Partial {
    /// Whether the pieces leave no gap.
    fn complete(&self) -> bool {
        let mut at = 0;
        let joined = self.pieces.iter().all(|piece| core::mem::replace(&mut at, piece.end) == piece.start);
        joined && self.end == Some(at)
    }

    /// The packets the fragments came in, in order.
    pub fn packets(&self) -> impl Iterator<Item = &[u8]> {
        self.pieces.iter().map(|piece| &piece.packet[..])
    }

    /// How long the longest of those is.
    pub fn longest(&self) -> usize {
        self.packets().map(<[u8]>::len).max().unwrap_or(0)
    }

    /// The first `head` bytes of the first packet, and what all of them carry
    /// behind it. Only of one that `take` found complete. None without memory
    /// for it.
    pub fn join(&self, head: usize) -> Option<Vec<u8>> {
        let first = self.pieces.first()?.packet.get(..head)?;
        let mut whole = Vec::new();
        whole.try_reserve_exact(head + self.end?).ok()?;
        whole.extend_from_slice(first);
        for piece in &self.pieces {
            whole.extend_from_slice(piece.data());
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
        self.memory -= partial.memory;
        partial
    }

    /// How many packets of a version are being put together, and their memory.
    pub fn held(&self, v6: bool) -> (usize, usize) {
        let own = self.partial.iter().filter(|partial| partial.key.src.as_v4().is_none() == v6);
        own.fold((0, 0), |(n, sum), one| (n + 1, sum + one.memory))
    }

    /// Drop the oldest packets until `src` is within its share, and all of them
    /// within theirs, with room for `more` packets.
    fn make_room(&mut self, src: Ip, more: usize) {
        loop {
            let own = self.partial.iter().filter(|partial| partial.key.src == src);
            let (count, memory) = own.fold((more, 0), |(n, sum), one| (n + 1, sum + one.memory));
            let at = if count > PACKETS_EACH || memory > MEMORY_EACH {
                self.partial.iter().position(|partial| partial.key.src == src)
            } else if self.partial.len() + more > PACKETS || self.memory > MEMORY {
                Some(0)
            } else {
                None
            };
            let Some(at) = at else { return };
            self.remove(at);
        }
    }

    /// Take `piece` of the packet `key` names: the packet, when it was the last
    /// one missing. A packet whose time is over takes no more, though `expire` has
    /// not come to it: its sender may have given its number to another by now.
    pub fn take(&mut self, key: Key, piece: Piece, rules: &Rules, now: u64) -> Option<Partial> {
        let Piece { start, end, more, .. } = piece;
        let known = self.partial.iter().position(|partial| partial.key == key && now < partial.until);
        let at = match known {
            Some(at) => at,
            None => {
                self.make_room(key.src, 1);
                self.partial.try_reserve(1).ok()?;
                let until = now + rules.timeout_ms;
                self.partial.push(Partial { key, until, pieces: Vec::new(), end: None, memory: 0, given_up: false });
                self.partial.len() - 1
            }
        };
        let partial = &mut self.partial[at];
        if partial.given_up {
            return None;
        }
        let place = partial.pieces.partition_point(|piece| piece.start < start);
        if partial.pieces.get(place).is_some_and(|known| known.repeats(&piece)) {
            return None;
        }
        // Fragments that overlap are an attack on what looks at packets on the
        // way, or of two packets with one number: the packet goes, as RFC 5722 has
        // it. So does one whose end is not where it was, or that is in too many
        // pieces.
        let overlaps = place.checked_sub(1).is_some_and(|before| partial.pieces[before].end > start)
            || partial.pieces.get(place).is_some_and(|piece| piece.start < end);
        let last = partial.pieces.last().map_or(end, |piece| piece.end.max(end));
        let ends = if more { partial.end } else { Some(end) };
        let sound = !overlaps
            && ends.is_none_or(|ends| last <= ends)
            && partial.end.is_none_or(|known| ends == Some(known))
            && partial.pieces.len() < rules.pieces
            && partial.pieces.try_reserve(1).is_ok();
        if !sound {
            self.memory -= core::mem::take(&mut partial.memory);
            partial.pieces = Vec::new();
            partial.given_up = true;
            return None;
        }
        partial.end = ends;
        partial.memory += piece.memory();
        self.memory += piece.memory();
        partial.pieces.insert(place, piece);
        if partial.complete() {
            return Some(self.remove(at));
        }
        self.make_room(key.src, 0);
        None
    }

    /// A packet whose time is over at `now`, if there is one: the packet of its
    /// first fragment, whose sender is to be told, if that came. Those given up go
    /// without a word, and `next_due` has nobody wake for them.
    pub fn expire(&mut self, now: u64) -> Option<(Key, Option<Vec<u8>>)> {
        self.partial.retain(|partial| !partial.given_up || now < partial.until);
        let at = self.partial.iter().position(|partial| now >= partial.until)?;
        let Partial { key, pieces, .. } = self.remove(at);
        let first = pieces.into_iter().next().filter(|piece| piece.start == 0);
        Some((key, first.map(|piece| piece.packet)))
    }

    /// When `expire` next has something.
    pub fn next_due(&self) -> Option<u64> {
        self.partial.iter().filter(|partial| !partial.given_up).map(|partial| partial.until).min()
    }
}
