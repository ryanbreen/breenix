//! Rewrites the addresses and the ports of a packet that is translated.
//!
//! The checksums change by what the bytes under them change by (RFC 1624), so
//! one that was wrong stays wrong, and who gets the packet sees that. An ICMP
//! error is of the connection of the packet that it quotes, and goes the other
//! way: with its own address, the other end of the quoted packet is rewritten.

use super::run::transport;
use super::track::question;

/// An address, IPv4's in the first 4 bytes, and a port, or what serves as one.
pub type End = ([u8; 16], u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    From,
    To,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::From => Self::To,
            Self::To => Self::From,
        }
    }
}

/// What a packet is translated to: the ends that it gets, where they are not
/// its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub from: Option<End>,
    pub to: Option<End>,
    /// It is an ICMP error about a packet that went the other way.
    pub about: bool,
}

impl Turn {
    pub fn end(&self, side: Side) -> Option<End> {
        match side {
            Side::From => self.from,
            Side::To => self.to,
        }
    }
}

const TCP: u8 = 6;
const UDP: u8 = 17;
const ICMP: u8 = 1;
const ICMP6: u8 = 58;

fn word(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// Put `new`, of an even length, at `at`: what that adds to a sum of the words.
fn replace(packet: &mut [u8], at: usize, new: &[u8]) -> Option<u32> {
    let old = packet.get_mut(at..at + new.len())?;
    let words = old.chunks_exact(2).zip(new.chunks_exact(2));
    let change = words.map(|(old, new)| u32::from(!word(old)) + u32::from(word(new))).sum();
    old.copy_from_slice(new);
    Some(change)
}

fn fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}

/// Have the checksum at `at` follow a `change` of what it is over (RFC 1624,
/// equation 3), and tell what that itself adds. `optional`: it is UDP's, of
/// which 0 says that there is none (RFC 768).
fn adjust(packet: &mut [u8], at: usize, change: u32, optional: bool) -> Option<u32> {
    let held = word(packet.get(at..at + 2)?);
    if optional && held == 0 {
        return Some(0);
    }
    let next = !fold(u32::from(!held) + change);
    let next = if optional && next == 0 { u16::MAX } else { next };
    replace(packet, at, &next.to_be_bytes())
}

/// Rewrite one end of the packet at `start`, of which the transport header is
/// at `at`: what that adds to a sum over all of it.
fn set(packet: &mut [u8], start: usize, v6: bool, (protocol, at): (u8, usize), side: Side, (addr, port): End) -> Option<u32> {
    let mut all = address(packet, start, v6, side, &addr)?;
    // An IPv4 header's checksum makes up for the address.
    let moved = all.0;
    all.0 += all.1;
    let at = start + at;
    let (port_at, sum_at) = match protocol {
        TCP | UDP => (Some(at + if side == Side::From { 0 } else { 2 }), at + if protocol == TCP { 16 } else { 6 }),
        // DCCP's and UDP-Lite's checksums (RFC 4340 and 3828) are over the
        // addresses too.
        33 | 136 => (None, at + 6),
        ICMP | ICMP6 => {
            // The identifier is of the end that asks.
            let asks = question(v6, *packet.get(at)?).map(|(_, answers)| if answers { Side::To } else { Side::From });
            (Some(at + 4).filter(|_| asks == Some(side)), at + 2)
        }
        _ => return Some(all.0),
    };
    let ported = match port_at {
        Some(at) => replace(packet, at, &port.to_be_bytes())?,
        None => 0,
    };
    // ICMP's checksum is over no address, and ICMPv6's is.
    let under = if protocol == ICMP { ported } else { moved + ported };
    // A quoted packet can end before its checksum.
    let sum = adjust(packet, sum_at, under, protocol == UDP).unwrap_or(0);
    Some(u32::from(fold(all.0)) + ported + sum)
}

/// Where a network header has an address, and its length.
fn place(v6: bool, side: Side) -> (usize, usize) {
    let (from, len) = if v6 { (8, 16) } else { (12, 4) };
    (from + if side == Side::From { 0 } else { len }, len)
}

/// Rewrite an address of the network header at `start`: what that and the
/// header's own checksum add.
fn address(packet: &mut [u8], start: usize, v6: bool, side: Side, addr: &[u8; 16]) -> Option<(u32, u32)> {
    let (at, len) = place(v6, side);
    let moved = replace(packet, start + at, &addr[..len])?;
    let header = if v6 { 0 } else { adjust(packet, start + 10, moved, false)? };
    Some((moved, header))
}

/// Do one side of `turn` to a whole packet. None when the packet is not what
/// `track.rs` takes for one that can be translated.
pub fn rewrite(packet: &mut [u8], v6: bool, side: Side, turn: &Turn) -> Option<()> {
    let Some(end) = turn.end(side) else { return Some(()) };
    let header = header(packet, 0, v6)?;
    if !turn.about {
        set(packet, 0, v6, header, side, end)?;
        return Some(());
    }
    let quoted = header.1 + 8;
    let inner = self::header(packet, quoted, v6)?;
    // A router on the way tells of it by its own address, and only the port is
    // another one.
    let (at, len) = place(v6, side.other());
    let same = packet.get(quoted + at..quoted + at + len)? == &end.0[..len];
    let moved = if same { 0 } else { address(packet, 0, v6, side, &end.0)?.0 };
    let change = set(packet, quoted, v6, inner, side.other(), end)?;
    adjust(packet, header.1 + 2, change + if v6 { moved } else { 0 }, false)?;
    Some(())
}

/// The transport protocol of the packet at `start`, and where in it its header
/// is.
fn header(packet: &[u8], start: usize, v6: bool) -> Option<(u8, usize)> {
    let load = |at: usize, out: &mut [u8]| {
        packet.get(start + at..start + at + out.len()).map(|from| out.copy_from_slice(from)).is_some()
    };
    transport(v6, &load)
}
