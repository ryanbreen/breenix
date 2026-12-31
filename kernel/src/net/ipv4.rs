//! IPv4 packet parsing and construction
//!
//! Implements basic IPv4 packet handling (RFC 791).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, Ordering};

use super::counters::{self, Mib};
use super::ethernet::EthernetFrame;
use super::firewall::{self, Goes, Journey, Pass, Seen};
use super::interface::{Link, NetConfig, Wish};
use super::ip_options::Options;
use super::ipv6::Marks;
use super::{forward, icmp, igmp, parts};
use crate::socket::icmp::Watchers;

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

/// Whether `addr` is a group's (RFC 5771).
pub fn is_multicast(addr: [u8; 4]) -> bool {
    addr[0] & 0xf0 == 0xe0
}

/// Whether no host passes on a packet from or to `addr`, because it is of one host
/// or one link, of a group, or of nobody: groups, and what IANA's registry of
/// special-purpose addresses has as reserved by the protocol and not forwardable (RFC
/// 6890). It has other kinds that are not to be forwarded, such as those for
/// documentation, and those are left to rules, as on Linux.
pub fn never_passes(addr: [u8; 4]) -> bool {
    matches!(addr, [0 | 127 | 224.., ..] | [169, 254, ..] | [192, 0, 0, 170 | 171])
}

/// What the sender of a packet may choose of its header, and of its way.
#[derive(Clone, Copy, Debug)]
pub struct Fields<'a> {
    pub ttl: u8,
    pub tos: u8,
    /// As IP_OPTIONS has them: a source route's first address is not the
    /// destination yet, and this host is in no record.
    pub options: &'a Options,
    pub wish: Wish,
    /// Whether this host's members of the group have it too.
    pub loops: bool,
    /// The connection that the firewall sends it about.
    pub seen: Option<Seen>,
    /// Whether the firewall answers with it a packet that was to another host, in whose
    /// name it then is: its source need not be this host's.
    pub foreign: bool,
}

impl Fields<'_> {
    /// Whether it may go from `src`. A socket keeps an address that its interface has
    /// lost: a lease ran out, or it was deleted. Nothing is sent with that by any port.
    /// Without one yet the source is 0.0.0.0.
    pub fn may_be_from(&self, cfg: &NetConfig, src: [u8; 4]) -> bool {
        self.foreign || src == [0; 4] || cfg.is_local(src)
    }
}

impl From<Marks> for Fields<'_> {
    fn from(marks: Marks) -> Self {
        let (ttl, tos) = (marks.hop_limit, marks.traffic_class);
        Self { ttl, tos, options: &Options::NONE, wish: marks.wish, loops: true, seen: None, foreign: false }
    }
}

impl From<u8> for Fields<'_> {
    fn from(ttl: u8) -> Self {
        Marks::from(ttl).into()
    }
}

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
            link: Link::FIRST,
            bytes,
            header,
            payload,
        })
    }

    /// Its options. None for ones that no packet may have.
    pub fn options(&self) -> Option<Options> {
        Options::received(&self.header[IPV4_HEADER_MIN_SIZE..])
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

    /// Construct without truncating lengths or using infallible allocation: a
    /// whole datagram's packet, with an identification of its own, and Don't
    /// Fragment.
    pub fn try_build<'f>(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        fields: impl Into<Fields<'f>>,
        payload: &[u8],
    ) -> Result<Vec<u8>, super::TxError> {
        Self::try_build_as(src_ip, dst_ip, protocol, fields, payload, Self::next_id(), 0x4000)
    }

    /// One packet of a datagram sent with the identification `id`: the whole
    /// datagram or one fragment of it, as `flags_offset` says (RFC 791).
    pub(crate) fn try_build_as<'f>(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        fields: impl Into<Fields<'f>>,
        payload: &[u8],
        id: u16,
        flags_offset: u16,
    ) -> Result<Vec<u8>, super::TxError> {
        let fields = fields.into();
        let header_len = IPV4_HEADER_MIN_SIZE + fields.options.len();
        let total = u16::try_from(header_len + payload.len()).map_err(|_| super::TxError::MsgSize)?;
        let mut packet = Vec::new();
        packet.try_reserve_exact(usize::from(total)).map_err(|_| super::TxError::NoBufs)?;
        packet.resize(header_len, 0);
        Self::write_header_as(&mut packet, src_ip, dst_ip, protocol, fields, total, id, flags_offset);
        packet.extend_from_slice(payload);
        Ok(packet)
    }

    /// A whole datagram's header: a new identification, and Don't Fragment.
    pub(super) fn write_header(
        header: &mut [u8],
        src: [u8; 4],
        dst: [u8; 4],
        protocol: u8,
        fields: Fields,
        total: u16,
    ) {
        let id = Self::next_id();
        Self::write_header_as(header, src, dst, protocol, fields, total, id, 0x4000);
    }

    /// The identification of the next datagram this host sends (RFC 791
    /// section 3.2: unique for the source, destination, and protocol while
    /// the datagram may be in the internet; one counter serves each such triple).
    pub(crate) fn next_id() -> u16 {
        static PACKET_ID: AtomicU16 = AtomicU16::new(0);
        PACKET_ID.fetch_add(1, Ordering::Relaxed)
    }

    /// A header with the identification `id` and RFC 791's flags and
    /// fragment offset word `flags_offset`: a fragment's, or a datagram's
    /// that may be fragmented. `header` is as long as `fields` has it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_header_as(
        header: &mut [u8],
        src: [u8; 4],
        dst: [u8; 4],
        protocol: u8,
        fields: Fields,
        total: u16,
        id: u16,
        flags_offset: u16,
    ) {
        header.fill(0);
        header[0] = 0x40 | (header.len() / 4) as u8;
        header[1] = fields.tos;
        header[2..4].copy_from_slice(&total.to_be_bytes());
        header[4..6].copy_from_slice(&id.to_be_bytes());
        header[6..8].copy_from_slice(&flags_offset.to_be_bytes());
        header[8] = fields.ttl;
        header[9] = protocol;
        header[12..16].copy_from_slice(&src);
        header[16..20].copy_from_slice(&dst);
        header[20..].copy_from_slice(fields.options.bytes());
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

/// How a packet came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// From the local delivery queue.
    Loopback,
    /// In a frame to this host.
    Frame,
    /// In a frame to a group, or to all.
    Many,
}

impl By {
    fn frame(frame: &EthernetFrame) -> Self {
        if frame.dst_mac[0] & 1 == 0 { Self::Frame } else { Self::Many }
    }
}

/// Handle an incoming IPv4 packet
pub fn handle_ipv4(frame: &EthernetFrame, ip: &Ipv4Packet) {
    // A frame from the NIC is not kept for another try: one that finds its
    // receive structure held is lost, as a congested network loses it.
    let _ = handle_ipv4_packet(ip, By::frame(frame), &mut Pass::default(), || super::tcp::handle_tcp(ip, ip.payload));
}

/// Handle a packet that a tunnel device's program wrote, in a frame to many when it
/// says so. It is kept for another try, as the queue it came from holds it.
pub(super) fn handle_from_tunnel(ip: &Ipv4Packet, to_many: bool, pass: &mut Pass) -> Handled {
    let by = if to_many { By::Many } else { By::Frame };
    handle_ipv4_packet(ip, by, pass, || super::tcp::handle_tcp(ip, ip.payload))
}

/// Only the kernel's local-delivery queue may supply loopback addresses.
/// Ethernet addresses cannot establish this provenance: peers can spoof them.
pub fn handle_loopback_ipv4(ip: &Ipv4Packet, pass: &mut Pass) -> Handled {
    handle_ipv4_packet(ip, By::Loopback, pass, || super::tcp::handle_tcp(ip, ip.payload))
}

#[cfg(all(target_arch = "aarch64", target_os = "breenix"))]
pub(super) fn handle_ipv4_frames(
    ethernet: &EthernetFrame,
    ip: &Ipv4Packet,
    frame: &crate::drivers::virtio::net_mmio::RxFrame,
    batch: &mut super::tcp::RxBatch,
) {
    let _ = handle_ipv4_packet(ip, By::frame(ethernet), &mut Pass::default(), || {
        batch.add(
            ip,
            &frame.frames,
            super::ethernet::ETHERNET_HEADER_SIZE + ip.header.len(),
            ip.total_length as usize - ip.header.len(),
            frame.replenished,
        );
    });
}

fn handle_ipv4_packet(ip: &Ipv4Packet, by: By, pass: &mut Pass, on_tcp: impl FnOnce()) -> Handled {
    let event = match deliver(ip, by, pass, on_tcp) {
        // Offered again unchanged, and counted when it is taken.
        Ok(Handled::Retry) => return Handled::Retry,
        Ok(Handled::Done) => Mib::IpInDelivers,
        Err(discarded) => discarded,
    };
    counters::count(Mib::IpInReceives);
    counters::count(event);
    Handled::Done
}

/// Give a packet to its protocol, or to the way to another host, or name the
/// reason it is discarded.
fn deliver(ip: &Ipv4Packet, by: By, pass: &mut Pass, on_tcp: impl FnOnce()) -> Result<Handled, Mib> {
    let local_delivery = by == By::Loopback;
    let config = super::config();
    // What no other host can have sent: to or from 127/8, or from a group or
    // everybody (RFC 1122 section 3.2.1.3), or from this host, which hears itself
    // by loopback alone. One without an address yet asks all others.
    let forged = match ip.src_ip {
        [0, 0, 0, 0] => ip.dst_ip != [255; 4] && !is_multicast(ip.dst_ip),
        from => {
            is_multicast(from)
                || super::is_local_addr_in(&config, from)
                || super::is_broadcast_addr_in(&config, from)
        }
    };
    if !local_delivery && (forged || ip.dst_ip[0] == 127) {
        return Err(Mib::IpInAddrErrors);
    }
    // Reject corrupt headers before DHCP can configure an address.
    if internet_checksum(ip.header) != 0 {
        return Err(Mib::IpInHdrErrors);
    }
    let leases = ip.protocol == PROTOCOL_UDP && !ip.is_fragment() && !matches!(ip.link, Link::Tunnel(_));
    if leases && super::dhcp::receive(ip) {
        counters::count(Mib::UdpInDatagrams);
        return Ok(Handled::Done);
    }

    let mut journey = Journey::default();
    if firewall::sees_arrivals(pass) {
        if ip.is_fragment() && firewall::joins() {
            return join(ip, by, pass);
        }
        match firewall::arrives(ip.bytes, false, ip.link, pass, &mut journey) {
            Goes::On => {}
            Goes::Nowhere => return Err(Mib::IpInDiscards),
            Goes::As(changed) => {
                let link = ip.link;
                let ip = Ipv4Packet::parse(&changed).ok_or(Mib::IpInDiscards)?;
                if ip.dst_ip[0] == 127 {
                    return Err(Mib::IpInAddrErrors);
                }
                let ip = Ipv4Packet { link, ..ip };
                return lost(on_its_way(&config, &ip, by, pass, &mut journey, || super::tcp::handle_tcp(&ip, ip.payload)));
            }
        }
    }
    on_its_way(&config, ip, by, pass, &mut journey, on_tcp)
}

/// A packet that is not as it came cannot be offered again as it came: one whose
/// receive structure is held is lost.
fn lost(handled: Result<Handled, Mib>) -> Result<Handled, Mib> {
    if handled == Ok(Handled::Retry) { Err(Mib::IpInDiscards) } else { handled }
}

/// Take a fragment, and what it completes.
fn join(ip: &Ipv4Packet, by: By, pass: &mut Pass) -> Result<Handled, Mib> {
    if let Some((whole, longest)) = parts::take4(ip) {
        deliver_whole(whole, ip.link, by, pass.joined(longest));
    }
    Err(Mib::IpReasmReqds)
}

/// `deliver`, for a packet whose destination is settled.
fn on_its_way(
    config: &super::NetConfig,
    ip: &Ipv4Packet,
    by: By,
    pass: &mut Pass,
    journey: &mut Journey,
    on_tcp: impl FnOnce(),
) -> Result<Handled, Mib> {
    let to_many = super::is_broadcast_addr_in(config, ip.dst_ip)
        || is_multicast(ip.dst_ip) && igmp::joined(ip.link, ip.dst_ip);

    // Check if this packet is for us (accept our IP or loopback addresses)
    if !super::is_local_addr_in(config, ip.dst_ip) && !to_many {
        if by != By::Frame || !firewall::forwards(false) {
            return Err(Mib::IpInAddrErrors);
        }
        if ip.is_fragment() && firewall::joins() {
            return join(ip, by, pass);
        }
        return Err(forward::forward4(config, ip, pass, journey));
    }

    if ip.is_fragment() {
        return join(ip, by, pass);
    }
    if ip.header.len() == IPV4_HEADER_MIN_SIZE {
        return hand_over(ip, to_many, pass, journey, on_tcp);
    }
    // A stranger's source route would have this host help it hide where it is
    // (RFC 6274 section 3.13.2.3): Linux drops those as a host too.
    let options = ip.options().ok_or(Mib::IpInHdrErrors)?;
    if options.is_routed() && by != By::Loopback {
        return Err(Mib::IpInDiscards);
    }
    let at = if to_many { config.speaks_as(ip.link) } else { ip.dst_ip };
    let options = options.arrived(at, |addr| config.is_local(addr), super::since_midnight());
    // Its records are this host's to fill in, in a copy.
    let mut whole = Vec::new();
    whole.try_reserve_exact(ip.bytes.len()).map_err(|_| Mib::IpInDiscards)?;
    whole.extend_from_slice(ip.bytes);
    let header = &mut whole[..ip.header.len()];
    header[IPV4_HEADER_MIN_SIZE..].copy_from_slice(options.bytes());
    header[10..12].fill(0);
    let checksum = internet_checksum(header);
    header[10..12].copy_from_slice(&checksum.to_be_bytes());
    let ip = Ipv4Packet::parse(&whole).map(|noted| Ipv4Packet { link: ip.link, ..noted });
    let ip = ip.ok_or(Mib::IpInHdrErrors)?;
    hand_over(&ip, to_many, pass, journey, || super::tcp::handle_tcp(&ip, ip.payload))
}

/// Give a whole packet for this host, which the firewall lets in, to its protocol,
/// and to the raw sockets that take the protocol. One sent `to_many` draws no
/// answer.
fn hand_over(
    ip: &Ipv4Packet,
    to_many: bool,
    pass: &mut Pass,
    journey: &mut Journey,
    on_tcp: impl FnOnce(),
) -> Result<Handled, Mib> {
    match firewall::admits4(ip, pass, journey) {
        Goes::On => give(ip, to_many, on_tcp),
        Goes::Nowhere => Err(Mib::IpInDiscards),
        Goes::As(changed) => {
            let now = Ipv4Packet::parse(&changed).ok_or(Mib::IpInDiscards)?;
            let now = Ipv4Packet { link: ip.link, ..now };
            lost(give(&now, to_many, || super::tcp::handle_tcp(&now, now.payload)))
        }
    }
}

fn give(ip: &Ipv4Packet, to_many: bool, on_tcp: impl FnOnce()) -> Result<Handled, Mib> {
    // ICMP's own sockets are looked up with its message.
    let raw = if ip.protocol == PROTOCOL_ICMP { Watchers::NONE } else { Watchers::of_protocol(ip.protocol) };
    // UDP can ask for another try, so it comes first.
    let handled = match ip.protocol {
        PROTOCOL_ICMP => match icmp::IcmpPacket::parse(ip.payload) {
            Some(icmp_packet) => Ok(icmp::handle_icmp(ip, &icmp_packet, to_many)),
            None => {
                counters::count(Mib::IcmpInMsgs);
                counters::count(Mib::IcmpInErrors);
                Ok(Handled::Done)
            }
        },
        PROTOCOL_TCP if to_many => Err(Mib::IpInDiscards),
        PROTOCOL_TCP => {
            raw.deliver_packet(ip);
            on_tcp();
            return Ok(Handled::Done);
        }
        PROTOCOL_UDP => Ok(super::udp::handle_udp(ip, ip.payload)),
        igmp::PROTOCOL_IGMP => {
            igmp::received(ip);
            Ok(Handled::Done)
        }
        // A raw socket that the packet is not for does not take its protocol here.
        _ if raw.deliver_packet(ip) => return Ok(Handled::Done),
        _ => {
            icmp::send_error(ip, ip.payload, (icmp::ICMP_DEST_UNREACHABLE, icmp::PROTOCOL_UNREACHABLE));
            return Err(Mib::IpInUnknownProtos);
        }
    };
    if handled != Ok(Handled::Retry) {
        raw.deliver_packet(ip);
    }
    handled
}

/// Deliver a packet put together from its fragments, whose last one came by
/// `link`: at once, or from the loopback queue when a registry it needs is held.
fn deliver_whole(whole: Vec<u8>, link: Link, by: By, mut pass: Pass) {
    let Some(ip) = Ipv4Packet::parse(&whole).map(|ip| Ipv4Packet { link, ..ip }) else {
        return;
    };
    match deliver(&ip, by, &mut pass, || super::tcp::handle_tcp(&ip, ip.payload)) {
        // Full, the queue loses it, as a wire can.
        Ok(Handled::Retry) => drop(super::enqueue_local_packet(whole, link, pass)),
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
