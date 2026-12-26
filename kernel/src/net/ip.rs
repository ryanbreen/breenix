//! An IP address of either version, for what UDP, TCP, and the socket queues do
//! alike for both. An IPv4 address is held as RFC 4291 section 2.5.5.2 maps it
//! into IPv6 (`::ffff:a.b.c.d`), which is also how an IPv6 socket names it
//! (ipv6(7)).

use super::ipv6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ip(ipv6::Addr);

impl Ip {
    /// `0.0.0.0`.
    pub const ANY_V4: Self = Self::v4([0; 4]);
    /// `::`.
    pub const ANY_V6: Self = Self(ipv6::UNSPECIFIED);

    pub const fn v4([a, b, c, d]: [u8; 4]) -> Self {
        Self([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, a, b, c, d])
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
        ipv6::is_v4_mapped(&self.0)
    }

    pub fn as_v4(&self) -> Option<[u8; 4]> {
        self.is_v4().then(|| self.v4_part())
    }

    /// The last four bytes: the address, when `is_v4`.
    pub fn v4_part(&self) -> [u8; 4] {
        [self.0[12], self.0[13], self.0[14], self.0[15]]
    }

    /// The address as an IPv6 socket names it.
    pub fn as_v6(&self) -> &ipv6::Addr {
        &self.0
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
        Self(addr)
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
