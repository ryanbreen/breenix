//! Exercise the production wire parsers/builders without a guest or a NIC.
extern crate alloc;

#[path = "../kernel/src/log_notice.rs"]
pub mod log_notice;
pub mod serial {
    pub fn write_notices() {
        unreachable!("wire tests never drain notices")
    }
}

#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}

#[derive(Debug, PartialEq)]
pub enum TxError {
    NoBufs,
    MsgSize,
}
pub struct NetConfig {
    pub ip_addr: [u8; 4],
    pub gateway: [u8; 4],
}
impl NetConfig {
    pub fn is_local(&self, addr: [u8; 4]) -> bool {
        addr[0] == 127 || addr == self.ip_addr
    }
    pub fn is_broadcast(&self, addr: [u8; 4]) -> bool {
        is_broadcast_addr(addr)
    }
    pub fn speaks_as(&self, _: interface::Link) -> [u8; 4] {
        self.ip_addr
    }
}
pub fn config() -> NetConfig {
    NetConfig {
        ip_addr: [10, 0, 2, 15],
        gateway: [10, 0, 2, 2],
    }
}
pub fn with_config<R>(ask: impl FnOnce(&NetConfig) -> R) -> R {
    ask(&config())
}
pub fn is_local_addr_in(config: &NetConfig, addr: [u8; 4]) -> bool {
    config.is_local(addr)
}
pub fn is_broadcast_addr(addr: [u8; 4]) -> bool {
    addr == [255; 4] || addr == [10, 0, 2, 255]
}
pub fn ip_output<'f>(
    _: [u8; 4], _: [u8; 4], _: u8, _: impl Into<ipv4::Fields<'f>>, _: &[u8],
) -> Result<(), TxError> {
    unreachable!("wire tests never transmit")
}
pub fn ip_output_as<'f>(
    _: [u8; 4], _: [u8; 4], _: u8, _: impl Into<ipv4::Fields<'f>>, _: &[u8], _: u8,
) -> Result<(), TxError> {
    unreachable!("wire tests never transmit")
}
pub fn is_local_addr(addr: [u8; 4]) -> bool {
    is_local_addr_in(&config(), addr)
}
// The path MTU table is net-host-tests' (pmtu.rs); these wire tests keep the
// report's own next-hop MTU.
pub(crate) fn learn_path_mtu(_: impl Into<ip::Ip>, _: u16, _: u16) -> Option<u16> {
    None
}
pub(crate) fn lower_path_mtu(_: impl Into<ip::Ip>, _: u16) -> Option<u16> {
    None
}
fn learned_path_mtu(_: impl Into<ip::Ip>) -> Option<u16> {
    None
}
pub mod tcp {
    use crate::icmp::TcpMtuQuote;
    use std::cell::Cell;

    thread_local! {
        pub(crate) static MTU_QUOTE: Cell<Option<TcpMtuQuote>> = const { Cell::new(None) };
    }

    pub fn handle_tcp(_: &crate::ipv4::Ipv4Packet, _: &[u8]) {
        unreachable!("wire tests never deliver TCP")
    }

    pub struct ConnectionId {
        pub local_ip: crate::ip::Ip,
        pub local_port: u16,
        pub remote_ip: crate::ip::Ip,
        pub remote_port: u16,
    }

    pub fn handle_unreachable(id: &ConnectionId, _: u32, _: i32) {
        assert_ne!((id.local_ip, id.local_port), (id.remote_ip, id.remote_port));
    }

    /// Records the report; no connection here accepts it.
    pub(crate) fn handle_path_mtu(quote: TcpMtuQuote) -> bool {
        MTU_QUOTE.set(Some(quote));
        false
    }
}
pub mod udp {
    pub fn udp_icmp_error(_: &crate::ipv4::Ipv4Packet, _: &crate::icmp::Quote) -> crate::ipv4::Handled {
        crate::ipv4::Handled::Done
    }
    pub fn handle_udp(_: &crate::ipv4::Ipv4Packet, _: &[u8]) -> crate::ipv4::Handled {
        unreachable!("wire tests never deliver UDP")
    }
}
/// No ICMP socket is open.
pub mod socket {
    pub mod icmp {
        pub struct Watchers;
        impl Watchers {
            pub const NONE: Self = Self;
            pub fn of_protocol(_: u8) -> Self {
                Self
            }
            pub fn deliver_packet(&self, _: &crate::ipv4::Ipv4Packet) -> bool {
                false
            }
            pub fn of(_: Option<u16>) -> Option<Self> {
                Some(Self)
            }
            pub fn deliver(&self, _: &crate::ipv4::Ipv4Packet, _: &crate::icmp::IcmpPacket, _: bool) {}
            pub fn report(&self, _: &crate::ipv4::Ipv4Packet, _: &crate::icmp::Quote) {}
        }
    }
}
pub mod dhcp {
    pub fn receive(_: &crate::ipv4::Ipv4Packet) -> bool {
        unreachable!("wire tests never deliver UDP")
    }
}
/// No packet here is for a group, or comes in fragments.
pub mod igmp {
    pub const PROTOCOL_IGMP: u8 = 2;
    pub fn joined(_: crate::interface::Link, _: [u8; 4]) -> bool {
        false
    }
    pub fn received(_: &crate::ipv4::Ipv4Packet) {
        unreachable!("no group message is sent")
    }
}
pub mod parts {
    pub fn take4(_: &crate::ipv4::Ipv4Packet) -> Option<(Vec<u8>, usize)> {
        unreachable!("no fragment is sent")
    }
}
pub fn since_midnight() -> u32 {
    0
}
#[allow(dead_code)] // IPv4 takes the least of it.
#[path = "../tools/test-support/no_firewall.rs"]
pub mod firewall;
#[path = "../tools/test-support/no_forward.rs"]
pub mod forward;
#[path = "../tools/test-support/no_arp_pending.rs"]
pub mod arp_pending;
pub fn enqueue_local_packet(_: Vec<u8>, _: interface::Link, _: firewall::Pass) -> Result<(), TxError> {
    unreachable!("no local delivery is tried again")
}
#[path = "../kernel/src/net/ip_options.rs"]
pub mod ip_options;
#[path = "../kernel/src/net/reassembly.rs"]
pub mod reassembly;
#[path = "../kernel/src/net/pmtu.rs"]
pub mod pmtu;
#[path = "../kernel/src/net/counters.rs"]
pub mod counters;
#[path = "../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[allow(dead_code)] // The wire format names only the links.
#[path = "../kernel/src/net/interface.rs"]
pub mod interface;
#[path = "../kernel/src/net/icmp.rs"]
pub mod icmp;
#[path = "../kernel/src/net/fragment6.rs"]
pub mod fragment6;
#[path = "../kernel/src/net/icmpv6.rs"]
pub mod icmpv6;
#[path = "../kernel/src/net/ip.rs"]
pub mod ip;
#[path = "../kernel/src/net/ipv6.rs"]
pub mod ipv6;
#[allow(dead_code)] // Only packets sent in parts have their header alone.
#[path = "../kernel/src/net/ipv4.rs"]
pub mod ipv4;

use ipv4::{internet_checksum, Ipv4Packet, PROTOCOL_UDP};

/// The flow a UDP error names and its errno, for an error that a connected
/// socket is told of without IP_RECVERR.
fn udp_error(icmp: &icmp::IcmpPacket) -> Option<([u8; 4], u16, [u8; 4], u16, i32)> {
    let quote = icmp::Quote::of(icmp).filter(|quote| quote.cause.hard)?;
    let (src_port, dst_port, _) = quote.udp()?;
    Some((quote.src, src_port, quote.dst, dst_port, quote.cause.errno))
}

#[test]
fn total_length_cannot_underflow_header_or_exceed_input() {
    let mut packet = Ipv4Packet::try_build(
        [127, 0, 0, 1],
        [127, 0, 0, 2],
        PROTOCOL_UDP,
        ipv4::DEFAULT_TTL,
        &[0; 8],
    )
    .unwrap();
    for len in [0u16, 1, 19, 29, 65535] {
        packet[2..4].copy_from_slice(&len.to_be_bytes());
        assert!(
            Ipv4Packet::parse(&packet).is_none(),
            "accepted total_length={len}"
        );
    }
    packet[0] = 0x46;
    packet[2..4].copy_from_slice(&20u16.to_be_bytes());
    assert!(Ipv4Packet::parse(&packet).is_none());
}

/// The first and the last address of each kind that is not passed on, and those next
/// to them (IANA's registry of special-purpose addresses, and RFC 5771).
#[test]
fn addresses_of_one_link_a_group_or_nobody_are_never_passed_on() {
    let kinds = [
        ([0, 0, 0, 0], [0, 255, 255, 255]),
        ([127, 0, 0, 0], [127, 255, 255, 255]),
        ([169, 254, 0, 0], [169, 254, 255, 255]),
        ([192, 0, 0, 170], [192, 0, 0, 171]),
        ([224, 0, 0, 0], [255, 255, 255, 255]),
    ];
    for (first, last) in kinds {
        assert!(ipv4::never_passes(first) && ipv4::never_passes(last));
        let (first, last) = (u32::from_be_bytes(first), u32::from_be_bytes(last));
        for next in [first.wrapping_sub(1), last.wrapping_add(1)] {
            let next = next.to_be_bytes();
            assert_eq!(ipv4::never_passes(next), matches!(next, [0 | 255, ..]), "{next:?}");
        }
    }
    assert!(ipv4::never_passes([239, 1, 2, 3]));
}

#[test]
fn packets_carry_the_ttl_they_are_built_with() {
    let packet =
        Ipv4Packet::try_build([127, 0, 0, 1], [127, 0, 0, 2], PROTOCOL_UDP, 42, &[0; 8]).unwrap();
    let ip = Ipv4Packet::parse(&packet).unwrap();
    assert_eq!(ip.ttl, 42);
    assert_eq!(internet_checksum(ip.header), 0);
    let packet = Ipv4Packet::build([127, 0, 0, 1], [127, 0, 0, 2], PROTOCOL_UDP, &[0; 8]);
    assert_eq!(Ipv4Packet::parse(&packet).unwrap().ttl, ipv4::DEFAULT_TTL);
}

#[test]
fn maximum_ip_length_roundtrips_and_oversize_is_refused() {
    let payload = vec![0x5a; 65515];
    let packet = Ipv4Packet::try_build(
        [127, 0, 0, 1],
        [127, 0, 0, 2],
        PROTOCOL_UDP,
        ipv4::DEFAULT_TTL,
        &payload,
    )
    .unwrap();
    let ip = Ipv4Packet::parse(&packet).unwrap();
    assert_eq!(ip.total_length, 65535);
    assert_eq!(ip.payload, payload);
    assert_eq!(internet_checksum(ip.header), 0);
    assert_eq!(
        Ipv4Packet::try_build(
            ip.src_ip,
            ip.dst_ip,
            PROTOCOL_UDP,
            ipv4::DEFAULT_TTL,
            &vec![0; 65516]
        ),
        Err(TxError::MsgSize)
    );
    assert!(Ipv4Packet::build(ip.src_ip, ip.dst_ip, PROTOCOL_UDP, &vec![0; 65516]).is_empty());
}

#[test]
fn truncated_icmp_quote_identifies_original_flow_and_rejects_malformed_headers() {
    let mut udp = vec![0; 100];
    udp[..2].copy_from_slice(&49152u16.to_be_bytes());
    udp[2..4].copy_from_slice(&53u16.to_be_bytes());
    udp[4..6].copy_from_slice(&100u16.to_be_bytes());
    let ip = Ipv4Packet::try_build(
        [127, 0, 0, 2],
        [127, 0, 0, 1],
        PROTOCOL_UDP,
        ipv4::DEFAULT_TTL,
        &udp,
    )
    .unwrap();
    let mut error = vec![3, 3, 0, 0, 0, 0, 0, 0];
    error.extend_from_slice(&ip[..28]);
    let parsed = icmp::IcmpPacket::parse(&error).unwrap();
    assert_eq!(
        udp_error(&parsed),
        Some(([127, 0, 0, 2], 49152, [127, 0, 0, 1], 53, 111))
    );
    for len in 0..36 {
        if let Some(parsed) = icmp::IcmpPacket::parse(&error[..len]) {
            assert!(udp_error(&parsed).is_none());
        }
    }
    error[8] = 0x4f;
    assert!(udp_error(&icmp::IcmpPacket::parse(&error).unwrap()).is_none());
}

fn deliver_tcp_mtu_quote(
    mtu: u16,
    icmp_code: u8,
    flags: u16,
    quoted_len: usize,
) -> Option<icmp::TcpMtuQuote> {
    let cfg = config();
    let peer = cfg.gateway.map(|byte| byte ^ 0x80);
    let mut segment = [0; 1480];
    segment[..2].copy_from_slice(&49152u16.to_be_bytes());
    segment[2..4].copy_from_slice(&443u16.to_be_bytes());
    segment[4..8].copy_from_slice(&2u32.to_be_bytes());
    let mut original = Ipv4Packet::build(cfg.ip_addr, peer, ipv4::PROTOCOL_TCP, &segment);
    original[6..8].copy_from_slice(&flags.to_be_bytes());
    let mut error = vec![3, icmp_code, 0, 0, 0, 0, 0, 0];
    error[6..8].copy_from_slice(&mtu.to_be_bytes());
    error.extend_from_slice(&original[..quoted_len]);
    let checksum = internet_checksum(&error);
    error[2..4].copy_from_slice(&checksum.to_be_bytes());
    let packet = Ipv4Packet::build(cfg.gateway, cfg.ip_addr, ipv4::PROTOCOL_ICMP, &error);
    let ip = Ipv4Packet::parse(&packet).unwrap();
    icmp::handle_icmp(&ip, &icmp::IcmpPacket::parse(ip.payload).unwrap(), false);
    tcp::MTU_QUOTE.take()
}

#[test]
fn tcp_fragmentation_needed_quote_reduces_the_matching_segment_size() {
    let quote = deliver_tcp_mtu_quote(1436, 4, 0x4000, 28).expect("valid short TCP quote");
    assert_eq!(quote.src, config().ip_addr.into());
    assert_eq!(quote.dst, config().gateway.map(|byte| byte ^ 0x80).into());
    assert_eq!((quote.src_port, quote.dst_port), (49152, 443));
    // The sequence range wraps through zero. This quote is for outstanding data.
    assert_eq!(quote.smaller_mss(0, 1460, u32::MAX - 3, 1466), Some(1396));
    assert_eq!(quote.smaller_mss(0, 1460, 3, 2000), None);
    assert_eq!(quote.smaller_mss(0, 1460, 2, 0), None);
    assert_eq!(quote.smaller_mss(0, 1460, 0, 2), None);
    assert_eq!(quote.smaller_mss(0, 1396, 2, 1460), None);
}

#[test]
fn tcp_fragmentation_needed_clamps_to_the_path_mtu_floor() {
    for (mtu, expected_mss) in [(68, 512), (551, 512), (552, 512), (553, 513)] {
        let quote = deliver_tcp_mtu_quote(mtu, 4, 0x4000, 28).expect("valid short TCP quote");
        assert_eq!(
            quote.smaller_mss(0, 1460, 2, 1460),
            Some(expected_mss),
            "reported MTU {mtu}"
        );
    }
}

#[test]
fn tcp_fragmentation_needed_rejects_unusable_reports() {
    for (mtu, code, flags, len) in [
        (1436, 3, 0x4000, 28),
        (1436, 4, 0, 28),
        (1436, 4, 0x4001, 28),
        (1436, 4, 0x4000, 27),
        (67, 4, 0x4000, 28),
        (1500, 4, 0x4000, 28),
    ] {
        assert!(deliver_tcp_mtu_quote(mtu, code, flags, len).is_none());
    }
}

pub mod time {
    pub fn get_ticks() -> u64 {
        0
    }
}
pub fn is_broadcast_addr_in(_: &NetConfig, addr: [u8; 4]) -> bool {
    is_broadcast_addr(addr)
}

#[test]
fn icmp_quote_uses_linux_fatal_codes_without_quoted_checksum_validation() {
    let mut udp = [0; 8];
    udp[..2].copy_from_slice(&49152u16.to_be_bytes());
    udp[2..4].copy_from_slice(&53u16.to_be_bytes());
    udp[4..6].copy_from_slice(&8u16.to_be_bytes());
    let ip = Ipv4Packet::try_build(
        [127, 0, 0, 1],
        [127, 0, 0, 2],
        PROTOCOL_UDP,
        ipv4::DEFAULT_TTL,
        &udp,
    )
    .unwrap();
    let mut error = vec![3, 3, 0, 0, 0, 0, 0, 0];
    error.extend_from_slice(&ip);
    error[18] ^= 1; // A quoted IP checksum is not validated by Linux.
    for (code, expected) in [
        (0, None),
        (1, None),
        (2, Some(92)),
        (3, Some(111)),
        (4, Some(90)),
        (5, None),
        (6, Some(101)),
        (7, Some(112)),
        (8, Some(64)),
        (9, Some(101)),
        (10, Some(113)),
        (11, None),
        (12, None),
        (13, Some(113)),
        (14, Some(113)),
        (15, Some(113)),
    ] {
        error[1] = code;
        assert_eq!(
            udp_error(&icmp::IcmpPacket::parse(&error).unwrap()).map(|quote| quote.4),
            expected
        );
    }
}

#[test]
fn ethernet_build_preserves_header_and_minimum_padding() {
    let bytes = ethernet::EthernetFrame::build(&[1; 6], &[2; 6], ethernet::ETHERTYPE_IPV4, &[3; 8])
        .unwrap();
    assert_eq!(bytes.len(), ethernet::ETHERNET_MIN_SIZE);
    let frame = ethernet::EthernetFrame::parse(&bytes).unwrap();
    assert_eq!(frame.src_mac, [1; 6]);
    assert_eq!(frame.dst_mac, [2; 6]);
    assert_eq!(frame.ethertype, ethernet::ETHERTYPE_IPV4);
    assert_eq!(&frame.payload[..8], &[3; 8]);
    assert!(frame.payload[8..].iter().all(|b| *b == 0));
}
#[test]
fn broadcast_ipv4_is_not_dispatched_to_tcp_or_icmp() {
    for protocol in [ipv4::PROTOCOL_ICMP, ipv4::PROTOCOL_TCP] {
        let payload = icmp::IcmpPacket::echo_request(1, 1, b"broadcast");
        let packet = Ipv4Packet::try_build(
            [10, 0, 2, 2],
            [255; 4],
            protocol,
            ipv4::DEFAULT_TTL,
            &payload,
        )
        .unwrap();
        let frame = ethernet::EthernetFrame {
            src_mac: [1; 6],
            dst_mac: [255; 6],
            ethertype: ethernet::ETHERTYPE_IPV4,
            payload: &packet,
        };
        // Harness protocol output/dispatch panics if either forbidden path runs.
        ipv4::handle_ipv4(&frame, &Ipv4Packet::parse(&packet).unwrap());
    }
}
