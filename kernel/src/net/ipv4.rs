//! IPv4 packet parsing and construction
//!
//! Implements basic IPv4 packet handling (RFC 791).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, Ordering};

use super::counters::{self, Mib};
use super::ethernet::EthernetFrame;
use super::interface::Link;
use super::{icmp, parts};

/// IPv4 header minimum size (no options)
pub const IPV4_HEADER_MIN_SIZE: usize = 20;

/// IPv4 protocol number for ICMP
pub const PROTOCOL_ICMP: u8 = 1;

/// IPv4 protocol number for TCP
pub const PROTOCOL_TCP: u8 = 6;

/// IPv4 protocol number for UDP
pub const PROTOCOL_UDP: u8 = 17;

/// Default TTL for outgoing packets: Linux's net.ipv4.ip_default_ttl
pub const DEFAULT_TTL: u8 = 64;

/// Parsed IPv4 packet
#[derive(Debug)]
#[allow(dead_code)] // Protocol fields - all are part of IPv4 header specification
pub struct Ipv4Packet<'a> {
    /// Version (should be 4)
    pub version: u8,
    /// Header length in 32-bit words
    pub ihl: u8,
    /// Type of service / DSCP
    pub tos: u8,
    /// Total length
    pub total_length: u16,
    /// Identification
    pub identification: u16,
    /// Flags and fragment offset
    pub flags_fragment: u16,
    /// Time to live
    pub ttl: u8,
    /// Protocol
    pub protocol: u8,
    /// Header checksum
    pub checksum: u16,
    /// Source IP address
    pub src_ip: [u8; 4],
    /// Destination IP address
    pub dst_ip: [u8; 4],
    /// The interface it arrived on. `parse` takes it for one from the network;
    /// the local-delivery queue, which knows better, says so.
    pub link: Link,
    /// The packet, header included, as far as it is here.
    pub bytes: &'a [u8],
    /// Original header, retained for ICMP error quotations.
    pub header: &'a [u8],
    /// Payload (after header)
    pub payload: &'a [u8],
}

impl<'a> Ipv4Packet<'a> {
    /// Parse an IPv4 packet from raw bytes
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        Self::parse_prefix(data, data.len())
    }

    /// A header and the contiguous payload prefix of a frame spread over DMA buffers.
    pub(super) fn parse_prefix(data: &'a [u8], available: usize) -> Option<Self> {
        if data.len() < IPV4_HEADER_MIN_SIZE {
            return None;
        }

        let version = (data[0] >> 4) & 0x0F;
        let ihl = data[0] & 0x0F;

        // Validate version
        if version != 4 {
            return None;
        }

        // Validate header length (minimum 5 = 20 bytes)
        if ihl < 5 {
            return None;
        }

        let header_len = (ihl as usize) * 4;
        if data.len() < header_len {
            return None;
        }

        let tos = data[1];
        let total_length = u16::from_be_bytes([data[2], data[3]]);
        let identification = u16::from_be_bytes([data[4], data[5]]);
        let flags_fragment = u16::from_be_bytes([data[6], data[7]]);
        let ttl = data[8];
        let protocol = data[9];
        let checksum = u16::from_be_bytes([data[10], data[11]]);
        let src_ip = [data[12], data[13], data[14], data[15]];
        let dst_ip = [data[16], data[17], data[18], data[19]];

        // Validate total length
        if (total_length as usize) < header_len || (total_length as usize) > available {
            return None;
        }

        let bytes = &data[..(total_length as usize).min(data.len())];
        let (header, payload) = bytes.split_at(header_len);

        Some(Ipv4Packet {
            version,
            ihl,
            tos,
            total_length,
            identification,
            flags_fragment,
            ttl,
            protocol,
            checksum,
            src_ip,
            dst_ip,
            link: Link::Ethernet,
            bytes,
            header,
            payload,
        })
    }

    /// Whether it is a fragment, first, last, or between.
    pub fn is_fragment(&self) -> bool {
        self.flags_fragment & 0x3fff != 0
    }

    /// Compatibility builder for test callers, at the default TTL. An empty
    /// result means construction was refused; send_ethernet rejects it.
    pub fn build(src_ip: [u8; 4], dst_ip: [u8; 4], protocol: u8, payload: &[u8]) -> Vec<u8> {
        Self::try_build(src_ip, dst_ip, protocol, DEFAULT_TTL, payload).unwrap_or_default()
    }

    /// Construct without truncating lengths or using infallible allocation,
    /// with `ttl` as the packet's time to live.
    pub fn try_build(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        ttl: u8,
        payload: &[u8],
    ) -> Result<Vec<u8>, super::TxError> {
        if payload.len() > u16::MAX as usize - IPV4_HEADER_MIN_SIZE {
            return Err(super::TxError::MsgSize);
        }
        let total_length = (IPV4_HEADER_MIN_SIZE + payload.len()) as u16;
        let mut packet = Vec::new();
        packet
            .try_reserve_exact(total_length as usize)
            .map_err(|_| super::TxError::NoBufs)?;

        packet.resize(IPV4_HEADER_MIN_SIZE, 0);
        Self::write_header(&mut packet, src_ip, dst_ip, protocol, ttl, total_length);
        // Payload
        packet.extend_from_slice(payload);

        Ok(packet)
    }

    /// One packet of a datagram sent with the identification `id`: the whole
    /// datagram or one fragment of it, as `flags_offset` says (RFC 791).
    pub(crate) fn try_build_as(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        ttl: u8,
        payload: &[u8],
        id: u16,
        flags_offset: u16,
    ) -> Result<Vec<u8>, super::TxError> {
        let total = u16::try_from(IPV4_HEADER_MIN_SIZE + payload.len())
            .map_err(|_| super::TxError::MsgSize)?;
        let mut packet = Vec::new();
        packet.try_reserve_exact(usize::from(total)).map_err(|_| super::TxError::NoBufs)?;
        packet.resize(IPV4_HEADER_MIN_SIZE, 0);
        Self::write_header_as(&mut packet, src_ip, dst_ip, protocol, ttl, total, id, flags_offset);
        packet.extend_from_slice(payload);
        Ok(packet)
    }

    /// A whole datagram's header: a new identification, and Don't Fragment.
    pub(super) fn write_header(
        header: &mut [u8],
        src: [u8; 4],
        dst: [u8; 4],
        protocol: u8,
        ttl: u8,
        total: u16,
    ) {
        let id = Self::next_id();
        Self::write_header_as(header, src, dst, protocol, ttl, total, id, 0x4000);
    }

    /// The identification of the next datagram this host sends (RFC 791
    /// section 3.2: unique for the source, destination, and protocol while
    /// the datagram may be in the internet; one counter serves each such triple).
    pub(super) fn next_id() -> u16 {
        static PACKET_ID: AtomicU16 = AtomicU16::new(0);
        PACKET_ID.fetch_add(1, Ordering::Relaxed)
    }

    /// A header with the identification `id` and RFC 791's flags and
    /// fragment offset word `flags_offset`: a fragment's, or a datagram's
    /// that may be fragmented.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_header_as(
        header: &mut [u8],
        src: [u8; 4],
        dst: [u8; 4],
        protocol: u8,
        ttl: u8,
        total: u16,
        id: u16,
        flags_offset: u16,
    ) {
        header.fill(0);
        header[0] = 0x45;
        header[2..4].copy_from_slice(&total.to_be_bytes());
        header[4..6].copy_from_slice(&id.to_be_bytes());
        header[6..8].copy_from_slice(&flags_offset.to_be_bytes());
        header[8] = ttl;
        header[9] = protocol;
        header[12..16].copy_from_slice(&src);
        header[16..20].copy_from_slice(&dst);
        let checksum = internet_checksum(header);
        header[10..12].copy_from_slice(&checksum.to_be_bytes());
    }
}

/// What became of one received IPv4 packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    /// Delivered, or discarded as its protocol allows.
    Done,
    /// A receive structure it needs was held on another CPU, so the packet
    /// was not delivered and can be offered again unchanged.
    Retry,
}

/// Handle an incoming IPv4 packet
pub fn handle_ipv4(_eth_frame: &EthernetFrame, ip: &Ipv4Packet) {
    // A frame from the NIC is not kept for another try: one that finds its
    // receive structure held is lost, as a congested network loses it.
    let _ = handle_ipv4_packet(ip, false, || super::tcp::handle_tcp(ip, ip.payload));
}

/// Only the kernel's local-delivery queue may supply loopback addresses.
/// Ethernet addresses cannot establish this provenance: peers can spoof them.
pub fn handle_loopback_ipv4(ip: &Ipv4Packet) -> Handled {
    handle_ipv4_packet(ip, true, || super::tcp::handle_tcp(ip, ip.payload))
}

#[cfg(all(target_arch = "aarch64", target_os = "breenix"))]
pub(super) fn handle_ipv4_frames(
    ip: &Ipv4Packet,
    frame: &crate::drivers::virtio::net_mmio::RxFrame,
    batch: &mut super::tcp::RxBatch,
) {
    let _ = handle_ipv4_packet(ip, false, || {
        batch.add(
            ip,
            &frame.frames,
            super::ethernet::ETHERNET_HEADER_SIZE + ip.header.len(),
            ip.total_length as usize - ip.header.len(),
            frame.replenished,
        );
    });
}

fn handle_ipv4_packet(ip: &Ipv4Packet, local_delivery: bool, on_tcp: impl FnOnce()) -> Handled {
    let event = match deliver(ip, local_delivery, on_tcp) {
        // Offered again unchanged, and counted when it is taken.
        Ok(Handled::Retry) => return Handled::Retry,
        Ok(Handled::Done) => Mib::IpInDelivers,
        Err(discarded) => discarded,
    };
    counters::count(Mib::IpInReceives);
    counters::count(event);
    Handled::Done
}

/// Give a packet to its protocol, or name the reason it is discarded.
fn deliver(
    ip: &Ipv4Packet,
    local_delivery: bool,
    on_tcp: impl FnOnce(),
) -> Result<Handled, Mib> {
    // RFC 1122 3.2.1.3: 127/8 must never arrive from a physical network.
    if !local_delivery && (ip.src_ip[0] == 127 || ip.dst_ip[0] == 127) {
        return Err(Mib::IpInAddrErrors);
    }
    // Reject corrupt headers before DHCP can configure an address.
    if internet_checksum(ip.header) != 0 {
        return Err(Mib::IpInHdrErrors);
    }
    if ip.protocol == PROTOCOL_UDP && !ip.is_fragment() && super::dhcp::receive(ip) {
        counters::count(Mib::UdpInDatagrams);
        return Ok(Handled::Done);
    }

    let config = super::config();
    let broadcast = super::is_broadcast_addr_in(&config, ip.dst_ip);

    // Check if this packet is for us (accept our IP or loopback addresses)
    if !super::is_local_addr_in(&config, ip.dst_ip) && !broadcast {
        // Not for us, ignore (we don't do routing)
        return Err(Mib::IpInAddrErrors);
    }

    if broadcast && ip.protocol != PROTOCOL_UDP {
        return Err(Mib::IpInDiscards);
    }
    if ip.is_fragment() {
        if let Some(whole) = parts::take4(ip) {
            deliver_whole(whole, ip.link, local_delivery);
        }
        return Err(Mib::IpReasmReqds);
    }
    match ip.protocol {
        PROTOCOL_ICMP => match icmp::IcmpPacket::parse(ip.payload) {
            Some(icmp_packet) => Ok(icmp::handle_icmp(ip, &icmp_packet)),
            None => {
                counters::count(Mib::IcmpInMsgs);
                counters::count(Mib::IcmpInErrors);
                Ok(Handled::Done)
            }
        },
        PROTOCOL_TCP => {
            on_tcp();
            Ok(Handled::Done)
        }
        PROTOCOL_UDP => Ok(super::udp::handle_udp(ip, ip.payload)),
        _ => Err(Mib::IpInUnknownProtos),
    }
}

/// Deliver a packet put together from its fragments, whose last one came by
/// `link`: at once, or from the loopback queue when a registry it needs is held.
fn deliver_whole(whole: Vec<u8>, link: Link, local_delivery: bool) {
    let Some(ip) = Ipv4Packet::parse(&whole).map(|ip| Ipv4Packet { link, ..ip }) else {
        return;
    };
    match deliver(&ip, local_delivery, || super::tcp::handle_tcp(&ip, ip.payload)) {
        // Full, the queue loses it, as a wire can.
        Ok(Handled::Retry) => drop(super::enqueue_local_packet(whole, link)),
        Ok(Handled::Done) => counters::count(Mib::IpInDelivers),
        Err(discarded) => counters::count(discarded),
    }
}

/// Calculate the Internet checksum (RFC 1071)
pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;

    // Sum 16-bit words
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }

    // Add odd byte if present
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }

    // Fold 32-bit sum to 16 bits
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }

    // One's complement
    !(sum as u16)
}
