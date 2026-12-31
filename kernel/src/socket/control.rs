//! The control messages (cmsg(3)) the IP datagram sockets give and take:
//! SCM_TIMESTAMP and SCM_TIMESTAMPNS (socket(7)), IP_PKTINFO, IP_TTL, IP_TOS,
//! IP_RECVOPTS, IP_RETOPTS, and IP_RECVERR (ip(7)), and
//! IPV6_PKTINFO, IPV6_HOPLIMIT, IPV6_TCLASS, and IPV6_RECVERR (ipv6(7), RFC
//! 3542).
//! The syscall layer copies them; AF_UNIX's SCM_RIGHTS stay with it.

use crate::net::interface::Link;
use crate::net::ip::Ip;
use crate::syscall::errno::{EINVAL, ENODEV};

/// What a send's control messages choose for its packet, but for IP_PKTINFO.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Control6 {
    pub info: Option<PktInfo6>,
    /// What IPV6_HOPLIMIT and IPV6_TCLASS say (`byte`). Without the message,
    /// the socket's options decide.
    pub hop_limit: Option<Option<u8>>,
    pub traffic_class: Option<Option<u8>>,
    /// What IP_TTL and IP_TOS say, of a packet over IPv4.
    pub ttl: Option<u8>,
    pub tos: Option<u8>,
}

impl Control6 {
    /// The value of an IPV6_HOPLIMIT or IPV6_TCLASS message, an int of 0 to
    /// 255. None is -1, the kernel's default whatever the socket's options say
    /// (RFC 3542 sections 6.3 and 6.5), and any other is EINVAL.
    pub fn byte(data: &[u8]) -> Result<Option<u8>, i32> {
        let value = i32::from_ne_bytes(data.try_into().map_err(|_| EINVAL)?);
        if value == -1 {
            return Ok(None);
        }
        u8::try_from(value).map(Some).map_err(|_| EINVAL)
    }

    /// The value of an IP_TTL message, an int of 1 to 255.
    pub fn ttl(data: &[u8]) -> Result<u8, i32> {
        Self::byte(data)?.filter(|ttl| *ttl != 0).ok_or(EINVAL)
    }

    /// The value of an IP_TOS message, one byte or an int of 0 to 255.
    pub fn tos(data: &[u8]) -> Result<u8, i32> {
        match data {
            [tos] => Ok(*tos),
            _ => Self::byte(data)?.ok_or(EINVAL),
        }
    }
}

/// The longest message here: IPV6_RECVERR's struct sock_extended_err (16
/// bytes) and the struct sockaddr_in6 (28) after it.
const DATA_MAX: usize = 44;
/// The most a received packet has: its time, its address as each version's
/// message tells it, its hop limit, its traffic class, its options as they came
/// and as a reply has them, and an error.
const MESSAGES: usize = 8;

#[derive(Clone, Copy)]
pub struct Control {
    pub level: i32,
    pub kind: i32,
    len: usize,
    data: [u8; DATA_MAX],
}

impl Control {
    pub fn data(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

/// The control messages that go with one received packet, the first `len` of
/// `items`. Most packets have none, and an empty place costs one store.
pub struct ControlList {
    items: [Option<Control>; MESSAGES],
    len: usize,
}

impl ControlList {
    pub const fn new() -> Self {
        Self { items: [const { None }; MESSAGES], len: 0 }
    }

    /// Add a message of at most `DATA_MAX` bytes.
    pub fn push(&mut self, level: i32, kind: i32, data: &[u8]) {
        let mut item = Control { level, kind, len: data.len(), data: [0; DATA_MAX] };
        item.data[..data.len()].copy_from_slice(data);
        self.items[self.len] = Some(item);
        self.len += 1;
    }

    /// Add a message of three words, as a `struct ucred` is.
    pub fn tell_words(&mut self, level: i32, kind: i32, words: [u32; 3]) {
        let mut data = [0; 12];
        for (bytes, word) in data.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_ne_bytes());
        }
        self.push(level, kind, &data);
    }

    pub fn iter(&self) -> impl Iterator<Item = &Control> {
        self.items.iter().map_while(Option::as_ref)
    }
}

impl Default for ControlList {
    fn default() -> Self {
        Self::new()
    }
}

/// ip(7)'s struct in_pktinfo as a send gives it: the interface to leave by and
/// the address to send from. `ipi_addr` has no meaning in a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PktInfo {
    /// An index of 0 leaves it to the route.
    pub link: Option<Link>,
    /// 0.0.0.0 leaves it to the socket.
    pub source: Option<[u8; 4]>,
}

impl PktInfo {
    /// Interface index, local address, and destination address.
    pub const SIZE: usize = 12;

    /// EINVAL for a message of another size, and ENODEV for an index no
    /// interface has.
    pub fn parse(data: &[u8]) -> Result<Self, i32> {
        let data: [u8; Self::SIZE] = data.try_into().map_err(|_| EINVAL)?;
        let index = i32::from_ne_bytes([data[0], data[1], data[2], data[3]]);
        let source = [data[4], data[5], data[6], data[7]];
        let link = match index {
            0 => None,
            index => Some(crate::net::link_of(index).ok_or(ENODEV)?),
        };
        Ok(Self { link, source: (source != [0; 4]).then_some(source) })
    }

    /// The message a receive gives.
    pub fn bytes(link: Link, local: [u8; 4], dst: [u8; 4]) -> [u8; Self::SIZE] {
        let mut data = [0; Self::SIZE];
        data[..4].copy_from_slice(&link.index().to_ne_bytes());
        data[4..8].copy_from_slice(&local);
        data[8..].copy_from_slice(&dst);
        data
    }
}

/// ipv6(7)'s struct in6_pktinfo as a send gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PktInfo6 {
    /// An index of 0 leaves it to the destination and the socket.
    pub link: Option<Link>,
    /// `::` leaves it to the socket.
    pub source: Option<[u8; 16]>,
}

impl PktInfo6 {
    /// An address and an interface index (RFC 3542 section 6).
    pub const SIZE: usize = 20;

    /// EINVAL for a message shorter than the structure, and ENODEV for an
    /// index no interface has, as Linux answered; it passed over what is after
    /// the structure.
    pub fn parse(data: &[u8]) -> Result<Self, i32> {
        let data = data.first_chunk::<{ Self::SIZE }>().ok_or(EINVAL)?;
        let index = i32::from_ne_bytes([data[16], data[17], data[18], data[19]]);
        let source: [u8; 16] = core::array::from_fn(|n| data[n]);
        let link = match index {
            0 => None,
            index => Some(crate::net::link_of(index).ok_or(ENODEV)?),
        };
        Ok(Self { link, source: (source != [0; 16]).then_some(source) })
    }

    /// The structure as IPV6_PKTINFO's option gives it back.
    pub fn option(&self) -> [u8; Self::SIZE] {
        let mut data = [0; Self::SIZE];
        data[..16].copy_from_slice(&self.source.unwrap_or([0; 16]));
        data[16..].copy_from_slice(&self.link.map_or(0, Link::index).to_ne_bytes());
        data
    }

    /// The IPv4 message of a send over IPv4 by an IPv6 socket, whose source is
    /// an IPv4-mapped address. EINVAL for an IPv6 source.
    pub fn over_v4(&self) -> Result<PktInfo, i32> {
        let source = match self.source {
            Some(source) => Some(Ip::from(source).as_v4().ok_or(EINVAL)?),
            None => None,
        };
        Ok(PktInfo { link: self.link, source: source.filter(|source| *source != [0; 4]) })
    }

    /// The message a receive gives.
    pub fn bytes(link: Link, dst: [u8; 16]) -> [u8; Self::SIZE] {
        let mut data = [0; Self::SIZE];
        data[..16].copy_from_slice(&dst);
        data[16..].copy_from_slice(&link.index().to_ne_bytes());
        data
    }
}
