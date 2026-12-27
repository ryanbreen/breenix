//! UDP (User Datagram Protocol) implementation
//!
//! Implements UDP packet parsing and construction (RFC 768), over IPv4 and
//! over IPv6 (RFC 8200 section 8.1).

use alloc::vec::Vec;

use super::counters::{self, Mib};
use super::icmp::Quote;
use super::ip::Ip;
use super::ipv4::{internet_checksum, Handled, Ipv4Packet};
use super::ipv6::{self, Ipv6Packet};
use super::{icmpv6, inet6};
use crate::socket::datagram::Arrival;
use crate::socket::udp::{Delivery, Returned};

/// UDP header size
pub const UDP_HEADER_SIZE: usize = 8;
/// The most one datagram carries, which a packet's length field bounds. An
/// IPv4 packet's counts its header too.
pub const PAYLOAD_MAX_V4: usize = 65507;
pub const PAYLOAD_MAX_V6: usize = ipv6::PAYLOAD_MAX - UDP_HEADER_SIZE;

/// The most a datagram to `dst` carries.
pub fn payload_max(dst: Ip) -> usize {
    if dst.is_v4() { PAYLOAD_MAX_V4 } else { PAYLOAD_MAX_V6 }
}

/// Parsed UDP header
#[derive(Debug)]
pub struct UdpHeader {
    /// Source port
    pub src_port: u16,
    /// Destination port
    pub dst_port: u16,
    /// Length (header + data), bounds the received datagram.
    pub length: u16,
    /// Checksum, validated on receive unless zero (IPv4 checksum disabled).
    pub checksum: u16,
}

impl UdpHeader {
    /// Parse a UDP header from raw bytes
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8])> {
        if data.len() < UDP_HEADER_SIZE {
            return None;
        }

        let src_port = u16::from_be_bytes([data[0], data[1]]);
        let dst_port = u16::from_be_bytes([data[2], data[3]]);
        let length = u16::from_be_bytes([data[4], data[5]]);
        let checksum = u16::from_be_bytes([data[6], data[7]]);

        // Validate length
        if (length as usize) < UDP_HEADER_SIZE || (length as usize) > data.len() {
            return None;
        }

        let payload = &data[UDP_HEADER_SIZE..(length as usize)];

        Some((
            UdpHeader {
                src_port,
                dst_port,
                length: length,
                checksum: checksum,
            },
            payload,
        ))
    }
}

/// Legacy builder for packet fixtures that supply IP addresses separately.
/// Zero checksum is valid for IPv4 UDP; refused construction is an empty Vec.
pub fn build_udp_packet(src_port: u16, dst_port: u16, payload: &[u8]) -> Vec<u8> {
    match try_build_udp_packet([0; 4], [0; 4], src_port, dst_port, payload) {
        Ok(mut packet) => {
            packet[6..8].fill(0);
            packet
        }
        Err(_) => Vec::new(),
    }
}

/// Build a whole datagram fallibly, before any user length can narrow to u16.
pub fn try_build_udp_packet(
    src: [u8; 4],
    dst: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<Vec<u8>, super::TxError> {
    if payload.len() > PAYLOAD_MAX_V4 {
        return Err(super::TxError::MsgSize);
    }
    let mut packet = without_checksum(src_port, dst_port, payload)?;
    let checksum = udp_checksum(src, dst, &packet);
    // RFC 768 transmits a computed zero as all ones; zero disables checksums.
    packet[6..8].copy_from_slice(&(if checksum == 0 { 0xffff } else { checksum }).to_be_bytes());
    Ok(packet)
}

/// `try_build_udp_packet` over IPv6, where a datagram without a checksum is
/// not taken (RFC 8200 section 8.1).
pub fn try_build_udp6_packet(
    src: &ipv6::Addr,
    dst: &ipv6::Addr,
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<Vec<u8>, super::TxError> {
    if payload.len() > PAYLOAD_MAX_V6 {
        return Err(super::TxError::MsgSize);
    }
    let mut packet = without_checksum(src_port, dst_port, payload)?;
    let checksum = ipv6::checksum(src, dst, ipv6::UDP, &packet);
    packet[6..8].copy_from_slice(&(if checksum == 0 { 0xffff } else { checksum }).to_be_bytes());
    Ok(packet)
}

/// A datagram whose checksum is still to be filled in. `payload` is no longer
/// than `payload_max`.
fn without_checksum(src_port: u16, dst_port: u16, payload: &[u8]) -> Result<Vec<u8>, super::TxError> {
    let len = UDP_HEADER_SIZE + payload.len();
    let mut packet = Vec::new();
    packet
        .try_reserve_exact(len)
        .map_err(|_| super::TxError::NoBufs)?;
    packet.extend_from_slice(&src_port.to_be_bytes());
    packet.extend_from_slice(&dst_port.to_be_bytes());
    packet.extend_from_slice(&(len as u16).to_be_bytes());
    packet.extend_from_slice(&[0; 2]);
    packet.extend_from_slice(payload);
    Ok(packet)
}

/// RFC 768 pseudo-header checksum. No receive-path allocation is required.
pub fn udp_checksum(src: [u8; 4], dst: [u8; 4], packet: &[u8]) -> u16 {
    let mut pseudo = [0u8; 12];
    pseudo[..4].copy_from_slice(&src);
    pseudo[4..8].copy_from_slice(&dst);
    pseudo[9] = super::ipv4::PROTOCOL_UDP;
    pseudo[10..12].copy_from_slice(&(packet.len() as u16).to_be_bytes());
    let mut sum = u32::from(!internet_checksum(&pseudo)) + u32::from(!internet_checksum(packet));
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Deliver through Weak socket bindings; no descriptor lookup or PM hold.
/// `Retry` means the port registry was held on another CPU and the datagram
/// was not delivered.
pub fn handle_udp(ip: &Ipv4Packet, data: &[u8]) -> Handled {
    let Some((header, payload)) = UdpHeader::parse(data) else {
        counters::count(Mib::UdpInErrors);
        return Handled::Done;
    };
    let l4 = &data[..header.length as usize];
    if header.checksum != 0 && udp_checksum(ip.src_ip, ip.dst_ip, l4) != 0 {
        counters::count(Mib::UdpInErrors);
        counters::count(Mib::UdpInCsumErrors);
        return Handled::Done;
    }
    match crate::socket::udp::deliver(
        &Arrival::of(ip),
        header.dst_port,
        ip.src_ip.into(),
        header.src_port,
        payload,
    ) {
        Delivery::Taken => Handled::Done,
        Delivery::NoReceiver => {
            counters::count(Mib::UdpNoPorts);
            super::icmp::send_port_unreachable(ip, l4);
            Handled::Done
        }
        Delivery::RegistryBusy => Handled::Retry,
    }
}

/// `handle_udp` for a datagram in `ip`. Its checksum may not be zero.
pub fn handle_udp6(ip: &Ipv6Packet, data: &[u8]) -> Handled {
    let Some((header, payload)) = UdpHeader::parse(data) else {
        counters::count6(Mib::UdpInErrors);
        return Handled::Done;
    };
    let datagram = &data[..header.length as usize];
    if header.checksum == 0 || ipv6::checksum(&ip.src, &ip.dst, ipv6::UDP, datagram) != 0 {
        counters::count6(Mib::UdpInErrors);
        counters::count6(Mib::UdpInCsumErrors);
        return Handled::Done;
    }
    if inet6::dhcp_received(ip, header.dst_port, payload) {
        counters::count6(Mib::UdpInDatagrams);
        return Handled::Done;
    }
    let arrival = Arrival::of_v6(ip);
    match crate::socket::udp::deliver(&arrival, header.dst_port, ip.src.into(), header.src_port, payload) {
        Delivery::Taken => Handled::Done,
        Delivery::NoReceiver => {
            counters::count6(Mib::UdpNoPorts);
            inet6::complain(ip, (icmpv6::DESTINATION_UNREACHABLE, icmpv6::PORT_UNREACHABLE), 0);
            Handled::Done
        }
        Delivery::RegistryBusy => Handled::Retry,
    }
}

/// Tell the socket that sent the datagram `quote` returns, if it is UDP, of the
/// error `ip` brought.
pub fn udp_icmp_error(ip: &Ipv4Packet, quote: &Quote) -> Handled {
    let Some((src_port, dst_port, payload)) = quote.udp() else {
        return Handled::Done;
    };
    told(crate::socket::udp::report(&Arrival::of(ip), ip.src_ip.into(), &Returned {
        cause: quote.cause,
        src: (quote.src.into(), src_port),
        dst: (quote.dst.into(), dst_port),
        payload,
    }))
}

/// `udp_icmp_error` for an ICMPv6 error.
pub fn udp_icmp6_error(ip: &Ipv6Packet, quote: &icmpv6::Quote) -> Handled {
    let Some((src_port, dst_port, payload)) = quote.udp() else {
        return Handled::Done;
    };
    told(crate::socket::udp::report(&Arrival::of_v6(ip), ip.src.into(), &Returned {
        cause: quote.cause,
        src: (quote.src.into(), src_port),
        dst: (quote.dst.into(), dst_port),
        payload,
    }))
}

fn told(outcome: Delivery) -> Handled {
    match outcome {
        Delivery::RegistryBusy => Handled::Retry,
        Delivery::Taken | Delivery::NoReceiver => Handled::Done,
    }
}
