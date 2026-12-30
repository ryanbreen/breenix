//! What packet(7) sockets share with the stack: `struct sockaddr_ll`, how a
//! frame is classed for `sll_pkttype`, and which frames a socket's protocol
//! takes. The numbers are the libc crate's (AF_PACKET, ETH_P_ALL, ETH_P_ARP,
//! the PACKET_* types, and the ARPHRD_* ones); the layout is its `sockaddr_ll`.
//!
//! Pure; `socket/packet.rs` is the socket, and `net/mod.rs` taps the frames.

use crate::syscall::errno::EINVAL;

pub const AF_PACKET: u16 = 17;
/// ETH_P_ALL (packet(7)): a socket bound to it takes frames of any type. In
/// host order; sockets give it in network order.
pub const ETH_P_ALL: u16 = 0x0003;
const ETH_P_IP: u16 = 0x0800;
const ETH_P_IPV6: u16 = 0x86dd;
/// The hardware types: a card, `lo`, and a TUN, which has no hardware address and no
/// header ahead of a packet.
pub const ARPHRD_ETHER: u16 = 1;
pub const ARPHRD_LOOPBACK: u16 = 772;
pub const ARPHRD_NONE: u16 = 65_534;

// sll_pkttype (packet(7)).
pub const PACKET_HOST: u8 = 0;
pub const PACKET_BROADCAST: u8 = 1;
pub const PACKET_MULTICAST: u8 = 2;
pub const PACKET_OTHERHOST: u8 = 3;
pub const PACKET_OUTGOING: u8 = 4;

/// sizeof(struct sockaddr_ll): family, protocol, ifindex, hatype, pkttype,
/// halen, and an 8-byte address.
pub const SOCKADDR_LL_SIZE: usize = 20;
/// Where `sll_addr` starts: the length getsockname reports before the address.
const ADDR_AT: usize = 12;

pub const ETHERNET_HEADER: usize = 14;

/// A `struct sockaddr_ll`, with `protocol` in host order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkAddr {
    pub protocol: u16,
    pub ifindex: i32,
    pub hatype: u16,
    pub pkttype: u8,
    pub halen: u8,
    pub addr: [u8; 8],
    /// The length to report: the whole structure, as recvfrom gave it on
    /// Linux, or up to the address's end, as getsockname did.
    pub whole: bool,
}

impl LinkAddr {
    /// Decode a caller's address. Linux answered EINVAL to one shorter than
    /// the structure and to another family.
    pub fn decode(bytes: &[u8]) -> Result<Self, i32> {
        if bytes.len() < SOCKADDR_LL_SIZE || u16::from_ne_bytes([bytes[0], bytes[1]]) != AF_PACKET {
            return Err(EINVAL);
        }
        let mut addr = [0; 8];
        addr.copy_from_slice(&bytes[12..20]);
        Ok(Self {
            protocol: u16::from_be_bytes([bytes[2], bytes[3]]),
            ifindex: i32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            hatype: u16::from_ne_bytes([bytes[8], bytes[9]]),
            pkttype: bytes[10],
            halen: bytes[11],
            addr,
            whole: true,
        })
    }

    /// The structure's bytes and the length to report.
    pub fn encode(&self) -> ([u8; SOCKADDR_LL_SIZE], usize) {
        let mut bytes = [0; SOCKADDR_LL_SIZE];
        bytes[..2].copy_from_slice(&AF_PACKET.to_ne_bytes());
        bytes[2..4].copy_from_slice(&self.protocol.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.ifindex.to_ne_bytes());
        bytes[8..10].copy_from_slice(&self.hatype.to_ne_bytes());
        bytes[10] = self.pkttype;
        bytes[11] = self.halen;
        bytes[12..20].copy_from_slice(&self.addr);
        let len = if self.whole {
            SOCKADDR_LL_SIZE
        } else {
            ADDR_AT + usize::from(self.halen.min(8))
        };
        (bytes, len)
    }

    /// The Ethernet address in `addr`, when `halen` says there is one.
    pub fn mac(&self) -> Option<[u8; 6]> {
        (self.halen == 6).then(|| {
            let mut mac = [0; 6];
            mac.copy_from_slice(&self.addr[..6]);
            mac
        })
    }
}

/// A frame as packet sockets see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub bytes: &'a [u8],
    pub ethertype: u16,
    pub pkttype: u8,
    /// How long the header ahead of its packet is: a TUN's frames have none.
    pub header: usize,
}

impl<'a> Frame<'a> {
    /// An IP packet without a header ahead of it, as a TUN carries it. None for
    /// anything else.
    pub fn bare(bytes: &'a [u8], outgoing: bool) -> Option<Self> {
        let ethertype = match bytes.first()? >> 4 {
            4 => ETH_P_IP,
            6 => ETH_P_IPV6,
            _ => return None,
        };
        Some(Self { bytes, ethertype, pkttype: if outgoing { PACKET_OUTGOING } else { PACKET_HOST }, header: 0 })
    }

    /// Class `bytes`, an Ethernet frame this host received (packet(7)'s
    /// PACKET_HOST, BROADCAST, MULTICAST, or OTHERHOST by its destination) or
    /// sent (PACKET_OUTGOING). None for a frame too short for its header.
    /// claim-lint:ok: tools/net-host-tests/src/link_needs_checks.rs checks each class and the short frame.
    pub fn of(bytes: &'a [u8], own: [u8; 6], outgoing: bool) -> Option<Self> {
        if bytes.len() < ETHERNET_HEADER {
            return None;
        }
        let dst = &bytes[..6];
        let pkttype = if outgoing {
            PACKET_OUTGOING
        } else if dst == [0xff; 6] {
            PACKET_BROADCAST
        } else if dst[0] & 1 != 0 {
            PACKET_MULTICAST
        } else if dst == own {
            PACKET_HOST
        } else {
            PACKET_OTHERHOST
        };
        Some(Self { bytes, ethertype: u16::from_be_bytes([bytes[12], bytes[13]]), pkttype, header: ETHERNET_HEADER })
    }

    /// Whether a socket bound to `protocol` (host order; 0 takes no frame) takes
    /// it. As on Linux, one for a single type does not see what this host sends.
    pub fn wanted_by(&self, protocol: u16) -> bool {
        let received = self.pkttype != PACKET_OUTGOING;
        protocol == ETH_P_ALL || received && protocol != 0 && protocol == self.ethertype
    }

    /// The source address a receive reports: the frame's sender, on the
    /// interface `ifindex` of the type `hatype`. A bare packet's has no address.
    pub fn source(&self, ifindex: i32, hatype: u16) -> LinkAddr {
        let mut addr = [0; 8];
        if self.header != 0 {
            addr[..6].copy_from_slice(&self.bytes[6..12]);
        }
        LinkAddr {
            protocol: self.ethertype,
            ifindex,
            hatype,
            pkttype: self.pkttype,
            halen: if self.header != 0 { 6 } else { 0 },
            addr,
            whole: true,
        }
    }

    /// What a receive gets: the whole frame on SOCK_RAW, the payload after
    /// the header on SOCK_DGRAM.
    pub fn data(&self, raw: bool) -> &'a [u8] {
        if raw { self.bytes } else { &self.bytes[self.header..] }
    }
}

/// Whether a received frame to `dst` passes `eth0`'s multicast list: any
/// frame that is not to a multicast group does, and one to a group does when
/// the group is listed (SIOCADDMULTI) or it is the broadcast address.
pub fn passes_multicast_list(dst: &[u8], listed: &[[u8; 6]]) -> bool {
    dst.len() < 6
        || dst[0] & 1 == 0
        || dst[..6] == [0xff; 6]
        || listed.iter().any(|mac| mac[..] == dst[..6])
}

/// The Ethernet header a SOCK_DGRAM send puts before its payload: to `dst`,
/// from `src`, with `ethertype`.
pub fn header(dst: [u8; 6], src: [u8; 6], ethertype: u16) -> [u8; ETHERNET_HEADER] {
    let mut head = [0; ETHERNET_HEADER];
    head[..6].copy_from_slice(&dst);
    head[6..12].copy_from_slice(&src);
    head[12..].copy_from_slice(&ethertype.to_be_bytes());
    head
}
