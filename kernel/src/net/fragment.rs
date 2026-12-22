//! Send-side IPv4 fragmentation (RFC 791 section 2.3, "Fragmentation and
//! Reassembly", and section 3.2's fragmentation procedure). A datagram larger
//! than the MTU it leaves by is cut into fragments that each carry a copy of
//! the header, the datagram's identification, and their place in the
//! datagram in 8-octet units; each fragment before the last has More
//! Fragments set. The stack's headers carry no options, so no option needs copying.
//!
//! Pure: it describes the fragments, and the caller builds each one.

/// The base IPv4 header this stack sends.
const HEADER: usize = 20;

/// RFC 791's flags field: More Fragments, and Don't Fragment.
pub const MORE_FRAGMENTS: u16 = 0x2000;
pub const DONT_FRAGMENT: u16 = 0x4000;

/// One fragment: where its data starts in the datagram's payload, how many
/// bytes it carries, and the flags-and-offset word its header holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub start: usize,
    pub len: usize,
    pub flags_offset: u16,
}

/// The fragments of a datagram with `payload` bytes after its header, sent
/// over a link of `mtu` bytes. One piece, with no flags, when it fits; None
/// when the MTU leaves no room for 8 octets of data per fragment (below
/// RFC 791's 68) or the payload cannot be described in 13 bits of 8-octet
/// units. claim-lint:ok: tools/net-host-tests/src/link_needs_checks.rs checks both refusals.
pub fn pieces(payload: usize, mtu: usize) -> Option<impl Iterator<Item = Piece>> {
    let room = mtu.checked_sub(HEADER)?;
    if payload + HEADER <= mtu {
        return Some(Pieces { payload, step: payload.max(1), next: 0, whole: true });
    }
    // Each fragment before the last carries a multiple of 8 octets.
    let step = room & !7;
    if step == 0 || payload > 0x1fff * 8 + step {
        return None;
    }
    Some(Pieces { payload, step, next: 0, whole: false })
}

struct Pieces {
    payload: usize,
    step: usize,
    next: usize,
    whole: bool,
}

impl Iterator for Pieces {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        if self.whole {
            self.whole = false;
            self.next = self.payload.max(1);
            return Some(Piece { start: 0, len: self.payload, flags_offset: 0 });
        }
        if self.next >= self.payload {
            return None;
        }
        let start = self.next;
        let len = self.step.min(self.payload - start);
        self.next = start + len;
        let more = if self.next < self.payload { MORE_FRAGMENTS } else { 0 };
        Some(Piece { start, len, flags_offset: more | (start / 8) as u16 })
    }
}
