//! The network layer around TCP: one interface at 10.0.2.15, IP output that
//! `harness` records, and the IPv4 and ICMP types TCP names.

#[allow(dead_code)] // The other protocols count through it too.
#[path = "../../../kernel/src/net/counters.rs"]
pub mod counters;
// The kernel's ICMP calls handle_path_mtu; no ICMP runs here.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/tcp.rs"]
pub mod tcp;
#[path = "../../../kernel/src/net/flow.rs"]
pub mod flow;
#[allow(dead_code)] // The table behind the names; this layer has one address.
#[path = "../../../kernel/src/net/interface.rs"]
pub mod interface;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[path = "../../../kernel/src/net/tcp_ident.rs"]
mod tcp_ident;
#[path = "../../../kernel/src/net/socket_rows.rs"]
pub mod socket_rows;
#[path = "../../../kernel/src/net/ip.rs"]
pub mod ip;
#[allow(dead_code)] // No TCP test sends options.
#[path = "../../../kernel/src/net/ip_options.rs"]
pub mod ip_options;
#[allow(dead_code)] // The packets around TCP's segments.
/// No firewall knows a connection.
mod firewall {
    #[derive(Debug, PartialEq, Eq)]
    pub enum Seen {}
}
#[allow(dead_code)] // Nothing is forwarded.
#[path = "../../test-support/no_arp_pending.rs"]
pub mod arp_pending;
#[allow(dead_code)] // The packets around TCP's segments.
#[path = "../../../kernel/src/net/fragment6.rs"]
pub mod fragment6;
#[allow(dead_code)] // The packets around TCP's segments.
#[path = "../../../kernel/src/net/reassembly.rs"]
pub mod reassembly;
#[path = "../../../kernel/src/net/ipv6.rs"]
pub mod ipv6;

use interface::{Link, NetConfig, Wish};

pub const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];

pub fn config() -> NetConfig {
    let mut table = interface::Table::new();
    table.set_static(Link::Ethernet(0), LOCAL_IP, [255, 255, 255, 0], [10, 0, 2, 2]).unwrap();
    if UNREACHABLE.load(core::sync::atomic::Ordering::Relaxed) {
        table.set_up(&interface::name("eth0"), false).unwrap();
    }
    table.config(|| 0)
}

pub fn with_config<R>(ask: impl FnOnce(&NetConfig) -> R) -> R {
    ask(&config())
}

pub fn is_local_addr_in(config: &NetConfig, addr: [u8; 4]) -> bool {
    config.is_local(addr)
}

pub fn is_local_addr(addr: [u8; 4]) -> bool {
    is_local_addr_in(&config(), addr)
}

pub fn is_broadcast_addr_in(config: &NetConfig, addr: [u8; 4]) -> bool {
    config.is_broadcast(addr)
}

/// Why IP output failed.
pub enum TxError {
    NoBufs,
    MsgSize,
}

/// Set while the interface has no route to the peer.
pub static UNREACHABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// There is one port, and no tunnel device.
pub fn link_toward(_: ip::Ip, _: ip::Ip, _: Wish) -> Link {
    Link::Ethernet(0)
}

pub fn net_lock_guard() -> crate::masked::Masked {
    crate::masked::Masked::enter()
}

/// The kernel's `path_mtu` with no estimate learned: TCP keeps its own.
pub fn path_mtu(_src: [u8; 4], dst: [u8; 4], _: Wish, _mode: u8) -> u32 {
    if is_local_addr(dst) { interface::LOOPBACK_MTU } else { config().mtu_by(Link::Ethernet(0)).into() }
}

/// IPv6 output to the harness's peer, from one link-local address. The
/// kernel's own is checked in tools/udp-host-tests.
pub mod inet6 {
    use super::interface::{Link, Wish};
    use super::ipv6::{self, Addr, Marks};
    use super::{packet, BatchError, TxError};
    use core::sync::atomic::{AtomicU32, Ordering};

    /// How often the default hop limit was asked for, which takes the lock of
    /// neighbor discovery.
    pub static HOP_LIMITS: AtomicU32 = AtomicU32::new(0);
    pub fn hop_limit(_: Link) -> u8 {
        HOP_LIMITS.fetch_add(1, Ordering::Relaxed);
        64
    }
    pub fn link_mtu(_: super::interface::Link) -> u16 {
        super::config().mtu_by(Link::Ethernet(0))
    }
    pub const LOCAL6: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x15];
    /// The fields of the last segment that left.
    pub static MARKS: std::sync::Mutex<Option<Marks>> = std::sync::Mutex::new(None);

    /// What a socket asks of its output.
    #[derive(Clone, Copy, Debug)]
    pub struct Fit {
        pub mode: u8,
        pub most: u32,
    }
    impl Fit {
        pub const CUT: Self = Self { mode: 1, most: u32::MAX };
    }
    /// The MTU learned of the path to the peer.
    pub static LEARNED: AtomicU32 = AtomicU32::new(u32::MAX);
    pub enum Sender {
        Tcp,
    }

    pub fn is_on(link: Link) -> bool {
        link == Link::Ethernet(0)
    }
    pub fn on() -> bool {
        true
    }
    pub fn usual() -> Link {
        Link::Ethernet(0)
    }
    pub fn way(_: Option<&Addr>, _: &Addr, wish: impl Into<Wish>) -> Link {
        wish.into().by.unwrap_or_else(usual)
    }
    pub fn link_of(addr: &Addr) -> Option<Link> {
        (*addr == LOCAL6).then_some(Link::Ethernet(0))
    }
    pub fn is_own(addr: &Addr) -> bool {
        *addr == LOCAL6
    }
    pub fn here(_: Option<&Addr>, dst: &Addr, _: impl Into<Wish>) -> Option<Link> {
        if *dst == ipv6::LOOPBACK { Some(Link::Loopback) } else { link_of(dst) }
    }
    pub fn reaches(_: Option<&Addr>, dst: &Addr, _: impl Into<Wish>) -> bool {
        ipv6::is_link_local(dst)
    }
    pub fn source_to(_dst: &Addr, _: impl Into<Wish>) -> Option<Addr> {
        Some(LOCAL6)
    }
    pub fn path_mtu(_: Option<&Addr>, dst: &Addr, _: impl Into<Wish>, fit: Fit) -> u32 {
        let probes = fit.mode == 3;
        let path = match *dst {
            ipv6::LOOPBACK | LOCAL6 => super::interface::LOOPBACK_MTU,
            _ if probes => super::config().mtu_by(Link::Ethernet(0)).into(),
            _ => LEARNED.load(Ordering::Relaxed).min(super::config().mtu_by(Link::Ethernet(0)).into()),
        };
        path.min(fit.most)
    }
    pub fn output(
        src: &Addr,
        dst: &Addr,
        next: u8,
        marks: Marks,
        message: &[u8],
        sender: Sender,
    ) -> Result<(), TxError> {
        assert!(matches!(sender, Sender::Tcp));
        assert_eq!(next, ipv6::TCP);
        *MARKS.lock().unwrap() = Some(marks);
        crate::harness::ip_output(*src, *dst, message).map_err(|_| TxError::NoBufs)
    }
    pub fn send_tcp_fragments(
        _: &Addr,
        _: &Addr,
        _: Marks,
        _: packet::Head,
        _: &packet::Fragments,
    ) -> Result<(), BatchError> {
        Err(BatchError::Unavailable)
    }
}

pub mod icmpv6 {
    pub fn draws_errors(_: u8) -> bool {
        unreachable!("no ICMPv6 runs here")
    }
}

/// The interface with this index.
pub fn link_of(index: i32) -> Option<interface::Link> {
    control::names().link(index)
}

/// The interface names the socket options read.
pub mod control {
    pub fn names() -> super::interface::Names {
        super::interface::Names::DEFAULT
    }
}

pub fn local_ip_of_inbound(config: &NetConfig, dst: [u8; 4]) -> [u8; 4] {
    if config.is_local(dst) {
        dst
    } else {
        config.ip_addr
    }
}

pub fn current_packet_src() -> Option<(Link, [u8; 6])> {
    Some((Link::Ethernet(0), [0x52, 0x55, 10, 0, 2, 2]))
}

/// IP output: the segment is recorded, or refused while the harness says so.
pub fn send_ipv4_from(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    _protocol: u8,
    _: ipv6::Marks,
    payload: &[u8],
) -> Result<(), &'static str> {
    crate::harness::ip_output(src_ip, dst_ip, payload)
}

/// A SYN+ACK reaches the harness device, which can refuse output.
pub fn try_send_syn_ack(
    src: [u8; 4],
    dst: [u8; 4],
    _: Option<(Link, [u8; 6])>,
    _: ipv6::Marks,
    payload: &[u8],
) -> Result<(), ()> {
    let _ = crate::harness::ip_output(src, dst, payload);
    Ok(())
}

pub fn drain_loopback_queue() {}

/// Why a batch of TCP segments did not leave as one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchError {
    Unavailable,
    Refused,
}

/// The batch the route's device segments, as the harness sets it.
pub fn tcp_batch_limit(_src: [u8; 4], _dst: [u8; 4], _: Wish) -> Option<usize> {
    crate::harness::batch_limit()
}

/// The neighbor on the way is asked whether it is there.
pub fn doubt(_: ip::Ip, _: ip::Ip, _: Wish) {
    crate::harness::DOUBTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the route's device has no room, as the harness sets it.
pub fn is_full(_: ip::Ip, _: ip::Ip, _: [u8; 4], _: Wish) -> bool {
    crate::harness::device_full()
}

/// Route the production transport head and fragments to the selected test wire.
pub fn send_tcp_fragments(
    src: [u8; 4],
    dst: [u8; 4],
    _: ipv6::Marks,
    head: packet::Head,
    fragments: &packet::Fragments,
    mss: Option<u16>,
) -> Result<(), BatchError> {
    if let Some(result) = crate::packet_checks::wire_fragments(head.bytes(), fragments, mss) {
        return result;
    }
    let mss = mss.ok_or(BatchError::Unavailable)?;
    let mut segment = head.bytes().to_vec();
    let prefix = segment.len();
    segment.resize(prefix + fragments.len(), 0);
    fragments.copy_to(&mut segment[prefix..]);
    crate::harness::batch_output(src, dst, &segment, mss)
}

pub mod ipv4 {
    pub const PROTOCOL_TCP: u8 = 6;
    pub const DEFAULT_TTL: u8 = 64;
    pub const IPV4_HEADER_MIN_SIZE: usize = 20;
    /// The addresses of a received packet, the fields TCP reads of one.
    pub struct Ipv4Packet<'a> {
        pub src_ip: [u8; 4],
        pub dst_ip: [u8; 4],
        pub link: super::interface::Link,
        pub payload: &'a [u8],
        pub ttl: u8,
        pub tos: u8,
    }
    impl Ipv4Packet<'_> {
        pub fn options(&self) -> Option<super::ip_options::Options> {
            None
        }
    }
    pub fn is_multicast(addr: [u8; 4]) -> bool {
        addr[0] & 0xf0 == 0xe0
    }
    /// What a datagram socket's packets leave with. None is sent here.
    #[allow(dead_code)]
    pub struct Fields<'a> {
        pub ttl: u8,
        pub options: &'a super::ip_options::Options,
        pub link: Option<super::interface::Link>,
        pub loops: bool,
    }
    impl From<super::ipv6::Marks> for Fields<'_> {
        fn from(marks: super::ipv6::Marks) -> Self {
            Self { ttl: marks.hop_limit, options: &super::ip_options::Options::NONE, link: None, loops: true }
        }
    }
}

pub mod icmp {
    /// What the datagram sockets' error queue keeps. No ICMP runs here.
    #[derive(Clone, Copy)]
    pub struct Cause {
        pub kind: u8,
        pub code: u8,
        pub errno: i32,
        pub hard: bool,
        pub mtu: u32,
    }

    /// TCP's view of an ICMP fragmentation-needed report. These checks send no such report.
    pub struct TcpMtuQuote {
        pub src: super::ip::Ip,
        pub dst: super::ip::Ip,
        pub src_port: u16,
        pub dst_port: u16,
    }

    impl TcpMtuQuote {
        #[allow(dead_code)] // called only by tcp::handle_path_mtu
        pub(crate) fn smaller_mss(&self, _mss: u16, _first_unacked: u32, _outstanding: usize) -> Option<u16> {
            None
        }
    }
}

pub use virtio_net_host_tests::net::packet;
