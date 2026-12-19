//! Numeric Internet addresses for byte-oriented userland tools.
//!
//! The standard address types parse RFC 4291 text and use RFC 5952 spelling
//! for IPv6 on display. Only endpoint lookup consults a resolver.
#![forbid(unsafe_code)]
mod endpoint;
pub mod echo;
pub use endpoint::*;
// Numeric scope IDs belong to socket endpoints. Plain addresses and CIDR
// prefixes have no zone field, so their parsers reject a zone suffix.
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str;

/// Parse a complete dotted-decimal IPv4 or IPv6 literal.
pub fn parse_ip(input: &[u8]) -> Option<IpAddr> {
    str::from_utf8(input).ok()?.parse().ok()
}

/// Parse a numeric address and decimal port. IPv6 requires brackets.
pub fn parse_socket(input: &[u8]) -> Option<SocketAddr> {
    str::from_utf8(input).ok()?.parse().ok()
}

/// Decode the address and port fields of an Internet socket address.
/// Both fields are in network byte order. A bare IPv6 address has scope ID
/// and flow information set to zero.
pub fn socket_from_octets(address: &[u8], port: [u8; 2]) -> Option<SocketAddr> {
    let ip = match address.len() {
        4 => IpAddr::from(<[u8; 4]>::try_from(address).ok()?),
        16 => IpAddr::from(<[u8; 16]>::try_from(address).ok()?),
        _ => return None,
    };
    Some(SocketAddr::new(ip, u16::from_be_bytes(port)))
}

/// An address and a validated prefix length. Keep the host bits so callers
/// can print the original interface address or request its network.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Cidr {
    address: IpAddr,
    prefix_len: u8,
}

// For /0 the shift is exactly the integer width and the mask is zero.
fn v4_mask(prefix: u8) -> Ipv4Addr {
    Ipv4Addr::from_bits(u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0))
}

fn v6_mask(prefix: u8) -> Ipv6Addr {
    Ipv6Addr::from_bits(u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0))
}

impl Cidr {
    pub fn new(address: IpAddr, prefix_len: u8) -> Option<Self> {
        let width = if address.is_ipv4() { 32 } else { 128 };
        (prefix_len <= width).then_some(Self {
            address,
            prefix_len,
        })
    }

    /// Require a slash and an unsigned decimal prefix length.
    pub fn parse(input: &[u8]) -> Option<Self> {
        let (address, prefix) = str::from_utf8(input).ok()?.split_once('/')?;
        if !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Self::new(address.parse().ok()?, prefix.parse().ok()?)
    }

    /// Accept an IPv4 netmask only when all its one bits are contiguous
    /// starting at the most significant bit.
    pub fn from_netmask(address: Ipv4Addr, mask: Ipv4Addr) -> Option<Self> {
        let bits = mask.to_bits();
        let prefix = bits.leading_ones();
        if bits.count_ones() != prefix {
            return None;
        }
        Self::new(address.into(), prefix as u8)
    }

    pub fn address(self) -> IpAddr {
        self.address
    }

    pub fn prefix_len(self) -> u8 {
        self.prefix_len
    }

    pub fn netmask(self) -> IpAddr {
        match self.address {
            IpAddr::V4(_) => v4_mask(self.prefix_len).into(),
            IpAddr::V6(_) => v6_mask(self.prefix_len).into(),
        }
    }

    pub fn network(self) -> IpAddr {
        match self.address {
            IpAddr::V4(ip) => (ip & v4_mask(self.prefix_len)).into(),
            IpAddr::V6(ip) => (ip & v6_mask(self.prefix_len)).into(),
        }
    }

    /// IPv4 broadcast arithmetic sets every host bit. For /31 and /32 this
    /// returns the upper endpoint even though there is no dedicated broadcast
    /// address. IPv6 has no broadcast.
    pub fn broadcast(self) -> Option<Ipv4Addr> {
        match self.address {
            IpAddr::V4(ip) => Some(ip | !v4_mask(self.prefix_len)),
            IpAddr::V6(_) => None,
        }
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix_len)
    }
}

#[cfg(test)]
mod tests;
