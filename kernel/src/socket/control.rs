//! The control messages (cmsg(3)) the IPv4 datagram sockets give and take:
//! SCM_TIMESTAMP (socket(7)), and IP_PKTINFO, IP_TTL, and IP_RECVERR (ip(7)).
//! The syscall layer copies them; AF_UNIX's SCM_RIGHTS stay with it.

use crate::net::interface::Link;
use crate::syscall::errno::{EINVAL, ENODEV};

/// The longest message here: IP_RECVERR's struct sock_extended_err (16 bytes)
/// and the struct sockaddr_in after it.
const DATA_MAX: usize = 32;
/// A received packet has at most one of each of the four.
const MESSAGES: usize = 4;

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

/// The control messages that go with one received packet.
pub struct ControlList {
    items: [Control; MESSAGES],
    len: usize,
}

impl ControlList {
    pub const fn new() -> Self {
        let empty = Control { level: 0, kind: 0, len: 0, data: [0; DATA_MAX] };
        Self { items: [empty; MESSAGES], len: 0 }
    }

    /// Add a message of at most `DATA_MAX` bytes.
    pub fn push(&mut self, level: i32, kind: i32, data: &[u8]) {
        let item = &mut self.items[self.len];
        *item = Control { level, kind, len: data.len(), data: [0; DATA_MAX] };
        item.data[..data.len()].copy_from_slice(data);
        self.len += 1;
    }

    pub fn as_slice(&self) -> &[Control] {
        &self.items[..self.len]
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
            index => Some(Link::from_index(index).ok_or(ENODEV)?),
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
