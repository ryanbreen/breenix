//! An IP address of either version, for what UDP, TCP, and the socket queues do
//! alike for both. An IPv4 address is held as RFC 4291 section 2.5.5.2 maps it
//! into IPv6 (`::ffff:a.b.c.d`), which is also how an IPv6 socket names it
//! (ipv6(7)).

use super::ipv6;

/// The two halves of the IPv6 address as numbers, so that a copy or a comparison
/// takes two registers. This kernel's targets load an array of bytes one by one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ip([u64; 2]);

/// The upper half of the lower number, for an IPv4-mapped address.
const MAPPED: u64 = 0xffff;

impl Ip {
    /// `0.0.0.0`.
    pub const ANY_V4: Self = Self::v4([0; 4]);
    /// `::`.
    pub const ANY_V6: Self = Self([0; 2]);

    pub const fn v4(addr: [u8; 4]) -> Self {
        Self([0, MAPPED << 32 | u32::from_be_bytes(addr) as u64])
    }

    /// The wildcard of a socket of this version.
    pub const fn any(v6: bool) -> Self {
        if v6 {
            Self::ANY_V6
        } else {
            Self::ANY_V4
        }
    }

    pub fn is_v4(&self) -> bool {
        self.0[0] == 0 && self.0[1] >> 32 == MAPPED
    }

    pub fn as_v4(&self) -> Option<[u8; 4]> {
        self.is_v4().then(|| self.v4_part())
    }

    /// The last four bytes: the address, when `is_v4`.
    pub fn v4_part(&self) -> [u8; 4] {
        (self.0[1] as u32).to_be_bytes()
    }

    /// The address as an IPv6 socket names it.
    pub fn as_v6(&self) -> ipv6::Addr {
        (u128::from(self.0[0]) << 64 | u128::from(self.0[1])).to_be_bytes()
    }

    /// Whether this is either version's wildcard.
    pub fn is_any(&self) -> bool {
        *self == Self::ANY_V4 || *self == Self::ANY_V6
    }
}

impl From<[u8; 4]> for Ip {
    fn from(addr: [u8; 4]) -> Self {
        Self::v4(addr)
    }
}

impl From<ipv6::Addr> for Ip {
    fn from(addr: ipv6::Addr) -> Self {
        let number = u128::from_be_bytes(addr);
        Self([(number >> 64) as u64, number as u64])
    }
}

/// Whether `message`, of `protocol`, answers what another host sent, so that others decide
/// how many there are and to whom: ICMP's errors and replies, and TCP's resets and answers
/// to a SYN. Nothing is told of one that is lost.
pub fn is_answer(protocol: u8, message: &[u8]) -> bool {
    const ICMP: u8 = 1;
    const TCP: u8 = 6;
    const ICMPV6: u8 = 58;
    const SYN_ACK: u8 = 0x12;
    const RST: u8 = 0x04;
    match protocol {
        ICMP => message.first().is_some_and(|kind| matches!(kind, 0 | 3..=5 | 11 | 12 | 14)),
        // The errors are the lower half (RFC 4443 section 2.1), and 129 is an echo reply.
        ICMPV6 => message.first().is_some_and(|kind| matches!(kind, 0..=127 | 129)),
        TCP => message.get(13).is_some_and(|flags| flags & RST != 0 || flags & SYN_ACK == SYN_ACK),
        _ => false,
    }
}

impl core::fmt::Debug for Ip {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::net::Ipv6Addr::from(self.as_v6()).fmt(f)
    }
}

/// The local address a socket is bound to. `::` takes packets of both versions
/// unless the socket is IPV6_V6ONLY (RFC 3493 section 5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound {
    pub addr: Ip,
    pub v6only: bool,
}

impl Bound {
    /// Whether a packet to `dst` is for a socket bound here.
    #[inline]
    pub fn covers(&self, dst: Ip) -> bool {
        if self.addr == dst {
            return true;
        }
        if self.addr == Ip::ANY_V6 {
            return !(self.v6only && dst.is_v4());
        }
        self.addr == Ip::ANY_V4 && dst.is_v4()
    }

    /// Whether some packet could be for a socket bound at either.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.covers(other.addr) || other.covers(self.addr)
    }
}

impl From<Ip> for Bound {
    /// An address that is not `::`, where IPV6_V6ONLY says nothing.
    fn from(addr: Ip) -> Self {
        Self { addr, v6only: false }
    }
}

impl From<[u8; 4]> for Bound {
    fn from(addr: [u8; 4]) -> Self {
        Ip::v4(addr).into()
    }
}
