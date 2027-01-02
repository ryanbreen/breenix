#[derive(Debug, PartialEq)]
pub enum TxError {
    NoRoute,
    NoHost,
    NoBufs,
    MsgSize,
    Filtered,
    NoAddress,
}
impl From<firewall::Stopped> for TxError {
    fn from(_: firewall::Stopped) -> Self {
        Self::Filtered
    }
}
#[path = "../../test-support/no_firewall.rs"]
pub mod firewall;
#[cfg(test)]
#[path = "answers.rs"]
pub mod answers;
#[path = "../../test-support/no_forward.rs"]
pub mod forward;
/// IPv4's neighbors are net-host-tests'.
pub mod arp {
    pub fn run_due() -> Option<u64> {
        None
    }
}
#[path = "../../test-support/no_arp_pending.rs"]
pub mod arp_pending;
impl TxError {
    pub fn errno(self) -> i32 {
        match self {
            Self::NoRoute => 101,
            Self::NoHost => 113,
            Self::NoBufs => 105,
            Self::MsgSize => 90,
            Self::Filtered => 1,
            Self::NoAddress => 99,
        }
    }
}
pub fn net_lock_guard() {}
/// Set while the interface has no default route.
pub static NO_DEFAULT_ROUTE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
/// The TUNSETIFF flags of a tunnel device that is up, or 0 for none.
pub static TUNNEL: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
/// What went out by it.
pub static GIVEN: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());
/// The first port's address.
pub static HOST: std::sync::Mutex<[u8; 4]> = std::sync::Mutex::new([10, 0, 2, 15]);
/// The kernel's interface table with one address, as QEMU configures it, and the
/// tunnel device: 10.9.0.1/24.
fn table() -> interface::Table {
    let mut table = interface::Table::new();
    let no_route = NO_DEFAULT_ROUTE.load(core::sync::atomic::Ordering::Relaxed);
    let gateway = if no_route { [0; 4] } else { [10, 0, 2, 2] };
    table.set_static(interface::Link::FIRST, *HOST.lock().unwrap(), [255, 255, 255, 0], gateway).unwrap();
    table.set_mtu(&interface::name("eth0"), MTU.load(core::sync::atomic::Ordering::Relaxed).into()).unwrap();
    if SECOND_PORT.load(core::sync::atomic::Ordering::Relaxed) {
        table.set_ports(2);
        table.set_linked(interface::Link::Ethernet(1), true);
    }
    let tunnel = TUNNEL.load(core::sync::atomic::Ordering::Relaxed);
    if tunnel != 0 {
        let name = *b"t0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let root = interface::Asker { file: 1, root: true, user: 0, in_group: &|_| false };
        table.attach(&name, tunnel, [2, 0, 0, 0, 0, 9], &root).unwrap();
        table.set_address(&name, [10, 9, 0, 1]).unwrap();
        table.set_netmask(&name, [255, 255, 255, 0]).unwrap();
        table.set_up(&name, true).unwrap();
    }
    table
}
pub fn config() -> interface::NetConfig {
    let mut config = table().config(|| 0);
    config.loopback_up = !LO_DOWN.load(core::sync::atomic::Ordering::Relaxed);
    config
}
pub fn with_config<R>(ask: impl FnOnce(&interface::NetConfig) -> R) -> R {
    ask(&config())
}
pub fn is_local_addr(addr: [u8; 4]) -> bool {
    is_local_addr_in(&config(), addr)
}
pub fn is_broadcast_addr(addr: [u8; 4]) -> bool {
    is_broadcast_addr_in(&config(), addr)
}
pub fn is_local_addr_in(cfg: &interface::NetConfig, addr: [u8; 4]) -> bool {
    cfg.is_local(addr)
}
pub fn is_broadcast_addr_in(cfg: &interface::NetConfig, addr: [u8; 4]) -> bool {
    cfg.is_broadcast(addr)
}
pub fn source_ip_in(config: &interface::NetConfig, dst: [u8; 4]) -> [u8; 4] {
    config.source(dst)
}
/// The device takes whole frames only.
pub fn gathers(_: interface::Link) -> bool {
    false
}
/// Set while there is a second port, and while that has a link.
pub static SECOND_PORT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static SECOND_LINKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The frames IPv6 sent by it, as `FRAMES` has the first port's.
pub static SECOND_FRAMES: std::sync::Mutex<Vec<([u8; 6], Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
pub mod ports {
    use super::interface::Link;
    use core::sync::atomic::Ordering;
    pub fn count() -> usize {
        1 + usize::from(super::SECOND_PORT.load(Ordering::Relaxed))
    }
    pub fn links() -> impl Iterator<Item = Link> {
        (0..count() as u8).map(Link::Ethernet)
    }
    pub fn linked(link: Link) -> bool {
        if link == Link::FIRST { !super::OFFLINE.load(Ordering::Relaxed) } else { super::SECOND_LINKED.load(Ordering::Relaxed) }
    }
    pub fn mac(link: Link) -> Option<[u8; 6]> {
        match link {
            Link::Ethernet(0) => linked(link).then_some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
            _ => Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x57]),
        }
    }
    pub fn is_bonded(_: Link) -> bool {
        false
    }
}
/// There is none here; net-host-tests checks one.
pub mod bond {
    pub fn run_due() -> Option<u64> {
        None
    }
}
#[allow(dead_code)] // Only what netlink tells of a bond is used.
#[path = "../../../kernel/src/net/bonding.rs"]
pub mod bonding;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/lacp.rs"]
mod lacp;
#[path = "../../../kernel/src/net/counters.rs"]
pub mod counters;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/tcp_ident.rs"]
pub mod tcp_ident;
#[path = "../../../kernel/src/net/interface.rs"]
pub mod interface;
#[path = "../../../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[path = "../../../kernel/src/net/flow.rs"]
pub mod flow;
#[path = "../../../kernel/src/net/icmp.rs"]
pub mod icmp;
#[path = "../../../kernel/src/net/igmp.rs"]
pub mod igmp;
#[path = "../../../kernel/src/net/ip_options.rs"]
pub mod ip_options;
#[path = "../../../kernel/src/net/ip.rs"]
pub mod ip;
#[path = "../../../kernel/src/net/ipv4.rs"]
pub mod ipv4;
#[path = "../../../kernel/src/net/pmtu.rs"]
pub mod pmtu;
/// The interface names the socket options read, and the tunnel device.
pub mod control {
    use super::interface::{List, Names, Tunnel, MAX_TUNNELS};
    pub fn names() -> Names {
        *super::table().names()
    }
    pub fn tunnels() -> List<Tunnel, MAX_TUNNELS> {
        super::table().tunnel_list()
    }
    /// No address here has an end.
    pub fn end_addresses() -> Option<u64> {
        None
    }
}
/// The interface with this index.
pub fn link_of(index: i32) -> Option<interface::Link> {
    control::names().link(index)
}
#[path = "../../../kernel/src/net/udp.rs"]
pub mod udp;
/// TCP's own checks are tools/tcp-host-tests. Here its input is recorded.
pub mod tcp {
    use super::ip::Ip;
    use super::ipv6::Ipv6Packet;
    use super::socket_rows::Inet;
    use crate::socket::object::Socket;
    use std::sync::Weak;

    // No TCP socket is here to be listed or closed.
    pub mod info {
        pub type Info = [u8; 0];
    }
    pub type Listed = (Inet, Option<Weak<Socket>>, Option<info::Info>);
    type Place = (usize, usize);
    pub struct List;
    impl List {
        pub fn new(_v6: bool, _info: bool) -> Self {
            Self
        }
        pub fn part(&self, _: Place) -> Result<(Vec<(Place, Listed)>, Option<Place>), i32> {
            Ok((Vec::new(), None))
        }
    }
    pub fn find(_v6: bool, _local: (Ip, u16), _peer: (Ip, u16)) -> Option<(u64, Listed)> {
        None
    }
    pub fn tcp_abort(_: &ConnectionId, _number: u64) -> bool {
        false
    }

    #[cfg(test)]
    pub const TCP_HEADER_MIN_SIZE: usize = 20;

    #[cfg(test)]
    pub fn tcp_checksum(src: Ip, dst: Ip, segment: &[u8]) -> u16 {
        let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) else {
            return super::ipv6::checksum(&src.as_v6(), &dst.as_v6(), super::ipv6::TCP, segment);
        };
        let len = (segment.len() as u16).to_be_bytes();
        super::ipv4::internet_checksum(&[&src[..], &dst, &[0, super::ipv4::PROTOCOL_TCP], &len, segment].concat())
    }

    /// The segments handed up, and the errors for this host's.
    pub static SEGMENTS: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());
    pub static ERRORS: std::sync::Mutex<Vec<(ConnectionId, u32, i32)>> =
        std::sync::Mutex::new(Vec::new());

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ConnectionId {
        pub local_ip: Ip,
        pub local_port: u16,
        pub remote_ip: Ip,
        pub remote_port: u16,
    }

    /// Either version's packet.
    pub trait Packet {
        fn record(&self, segment: &[u8]);
    }
    impl Packet for &super::ipv4::Ipv4Packet<'_> {
        fn record(&self, segment: &[u8]) {
            SEGMENTS.lock().unwrap().push(segment.to_vec());
        }
    }
    impl Packet for &Ipv6Packet<'_> {
        fn record(&self, segment: &[u8]) {
            SEGMENTS.lock().unwrap().push(segment.to_vec());
        }
    }

    pub fn handle_tcp(ip: impl Packet, segment: &[u8]) {
        ip.record(segment);
    }

    pub fn limit_mss(_: super::interface::Link, _: u16) {}

    pub fn handle_unreachable(id: &ConnectionId, seq: u32, errno: i32) {
        ERRORS.lock().unwrap().push((*id, seq, errno));
    }

    /// The connection a TCP report quotes, as (MSS, first unacknowledged
    /// sequence, bytes in flight), if one matches. Whether it
    /// accepts the report is the kernel's own decision (`smaller_mss`).
    pub static CONNECTION: std::sync::Mutex<Option<(u16, u32, usize)>> = std::sync::Mutex::new(None);

    pub(crate) fn handle_path_mtu(quote: super::icmp::TcpMtuQuote) -> bool {
        CONNECTION
            .lock()
            .unwrap()
            .is_some_and(|(mss, unacked, outstanding)| quote.smaller_mss(0, mss, unacked, outstanding).is_some())
    }
}
#[path = "../../../kernel/src/net/dhcp6.rs"]
pub mod dhcp6;
#[path = "../../../kernel/src/net/domain.rs"]
pub mod domain;
/// No DHCP exchange of IPv4 runs here. The kernel's client claims a datagram
/// only while it awaits a reply, so with none awaited it claims nothing.
pub mod dhcp {
    pub enum Request {
        Release,
        Renew,
    }
    pub fn receive(_: &super::ipv4::Ipv4Packet) -> bool {
        false
    }
}
/// The device takes whole frames only.
pub enum BatchError {
    Unavailable,
}
pub fn send_gathered(
    _: interface::Link,
    _: &[u8; 6],
    _: u16,
    _: packet::Head,
    _: &packet::Fragments,
    _: Option<u16>,
) -> Result<(), BatchError> {
    unreachable!("the device does not gather")
}
/// The parts of a gathered segment. No device here gathers one.
pub mod packet {
    pub struct Head(core::convert::Infallible);
    impl Head {
        pub fn bytes(&self) -> &[u8] {
            match self.0 {}
        }
        pub fn prepend(&mut self, _: usize) -> &mut [u8] {
            match self.0 {}
        }
    }
    pub struct Fragments(core::convert::Infallible);
    impl Fragments {
        pub fn len(&self) -> usize {
            match self.0 {}
        }
    }
}
#[path = "../../../kernel/src/net/config_rows.rs"]
pub mod config_rows;
#[path = "../../../kernel/src/net/fragment.rs"]
pub mod fragment;
#[path = "../../../kernel/src/net/fragment6.rs"]
pub mod fragment6;
#[path = "../../../kernel/src/net/parts.rs"]
pub mod parts;
#[path = "../../../kernel/src/net/reassembly.rs"]
pub mod reassembly;
#[path = "../../../kernel/src/net/icmpv6.rs"]
pub mod icmpv6;
#[path = "../../../kernel/src/net/inet6.rs"]
pub mod inet6;
#[path = "../../../kernel/src/net/ipv6.rs"]
pub mod ipv6;
#[path = "../../../kernel/src/net/mld.rs"]
pub mod mld;
#[path = "../../../kernel/src/net/ndisc.rs"]
pub mod ndisc;
#[allow(dead_code)] // ARP uses the rest.
#[path = "../../../kernel/src/net/neighbors.rs"]
pub mod neighbors;
#[allow(dead_code)] // The hardware types; no packet socket is here.
#[path = "../../../kernel/src/net/link_layer.rs"]
pub mod link_layer;
#[path = "../../../kernel/src/net/netlink.rs"]
pub mod netlink;
#[allow(dead_code)] // The text of the tables, whose rows netlink has too.
#[path = "../../../kernel/src/net/socket_rows.rs"]
pub mod socket_rows;
#[path = "../../../kernel/src/net/diag.rs"]
pub mod diag;
#[path = "../../../kernel/src/net/own6.rs"]
pub mod own6;
#[path = "../../../kernel/src/net/router6.rs"]
pub mod router6;
#[allow(dead_code)] // The ioctls and netlink use the rest.
#[path = "../../../kernel/src/net/proxies.rs"]
pub mod proxies;
/// `kndiscd`'s part, played by the checks' clock: discovery runs again only at
/// a deadline it was told of.
pub mod nd_timer {
    use core::sync::atomic::{AtomicU64, Ordering};
    static DUE: AtomicU64 = AtomicU64::new(u64::MAX);
    pub fn running() -> bool {
        true
    }
    pub fn note(due: Option<u64>) {
        DUE.fetch_min(due.unwrap_or(u64::MAX), Ordering::Relaxed);
    }
    pub fn run() {
        if DUE.load(Ordering::Relaxed) <= super::NOW_MS.load(Ordering::Relaxed) {
            DUE.store(u64::MAX, Ordering::Relaxed);
            note(super::inet6::run_due());
        }
    }
}
/// Who listens on rtnetlink(7)'s groups is only counted here.
pub mod notices {
    use core::sync::atomic::{AtomicUsize, Ordering};
    pub static LISTENERS: AtomicUsize = AtomicUsize::new(0);
    pub fn changed() {}
    pub fn listen() -> Result<(), i32> {
        LISTENERS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    pub fn unlisten() {
        LISTENERS.fetch_sub(1, Ordering::Relaxed);
    }
}
/// No request is carried out.
pub mod rtnetlink {
    pub fn answer(_: &[u8], _: u32, _: super::netlink::Options, _: usize) -> Result<Vec<Vec<u8>>, i32> {
        Ok(Vec::new())
    }
}
#[path = "../../../kernel/src/net/sock_diag.rs"]
pub mod sock_diag;
pub mod genetlink {
    pub use super::rtnetlink::answer;
}
#[allow(dead_code)] // Only the messages are used.
#[path = "../../../kernel/src/net/ethtool.rs"]
pub mod ethtool;
#[path = "../../../kernel/src/net/taskstats.rs"]
pub mod taskstats;
#[path = "../../../kernel/src/net/mii.rs"]
pub mod mii;
/// The MTU SIOCSIFMTU set.
pub static MTU: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(1500);
/// Set while `lo` is down.
pub static LO_DOWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The frames IPv6 sent, as (destination, payload).
pub static FRAMES: std::sync::Mutex<Vec<([u8; 6], Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
/// The monotonic clock, which only the checks move.
pub static NOW_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Set while `eth0` has no device.
pub static OFFLINE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Set while the device takes no frame.
pub static REFUSE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub fn monotonic_ns() -> u64 {
    NOW_MS.load(core::sync::atomic::Ordering::Relaxed) * 1_000_000
}
pub fn apply_multicast_filter() {}
pub fn send_ipv6_to(link: interface::Link, to: &[u8; 6], payload: &[u8]) -> Result<(), &'static str> {
    if let interface::Link::Tunnel(_) = link {
        GIVEN.lock().unwrap().push(payload.to_vec());
        return Ok(());
    }
    if REFUSE.load(core::sync::atomic::Ordering::Relaxed) {
        return Err("refused");
    }
    let mut copy = Vec::new();
    copy.try_reserve_exact(payload.len()).map_err(|_| "no memory")?;
    copy.extend_from_slice(payload);
    let mut frames = if link == interface::Link::FIRST { &FRAMES } else { &SECOND_FRAMES }.lock().unwrap();
    frames.try_reserve(1).map_err(|_| "no memory")?;
    frames.push((*to, copy));
    Ok(())
}
/// Delivered at once, where the kernel queues it for the caller's drain.
pub fn enqueue_local_packet(
    packet: Vec<u8>,
    link: interface::Link,
    mut pass: firewall::Pass,
) -> Result<(), TxError> {
    assert_eq!(inet6::handle_local(&packet, link, &mut pass), ipv4::Handled::Done);
    Ok(())
}
pub fn send_looped(packet: Vec<u8>, link: interface::Link, pass: firewall::Pass) -> Result<(), TxError> {
    enqueue_local_packet(packet, link, pass)
}
std::thread_local! {
    /// Run once inside the next output, after UDP has released its socket
    /// state, as another sender on the same socket would run meanwhile.
    pub static DURING_OUTPUT: core::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        core::cell::RefCell::new(None);
}
/// The IPv4 packets sent to the wire, whole, while a check asks for them.
pub static SENT: std::sync::Mutex<Option<Vec<Vec<u8>>>> = std::sync::Mutex::new(None);
/// What a tunnel device's program wrote, as `tunnel.rs` hands it to IP: in a frame to
/// many when `to_many` says so.
#[cfg(test)]
pub fn from_tunnel(link: interface::Link, to_many: bool, data: &[u8]) {
    let mut pass = firewall::Pass::default();
    let mac = if to_many { [0xff; 6] } else { [0; 6] };
    match data.first().map(|byte| byte >> 4) {
        Some(4) => {
            if let Some(ip) = ipv4::Ipv4Packet::parse(data) {
                ipv4::handle_from_tunnel(&ipv4::Ipv4Packet { link, ..ip }, to_many, &mut pass);
            }
        }
        Some(6) => {
            inet6::receive_from(link, &mac, data, &mut pass);
        }
        _ => {}
    }
}
/// ICMP packets IP output accepted.
pub static ICMP_OUTPUT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// The kernel's IP output as PROBE: Don't Fragment, refused over the MTU.
pub fn ip_output<'f>(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: impl Into<ipv4::Fields<'f>>,
    data: &[u8],
) -> Result<(), TxError> {
    ip_output_as(src, dst, protocol, fields, data, pmtu::PROBE)
}
/// A packet whose sender wrote its header, as the kernel's.
pub fn send_packet(dst: [u8; 4], packet: Vec<u8>, _: &ipv4::Fields) -> Result<(), TxError> {
    if !is_local_addr(dst) {
        SENT.lock().unwrap().as_mut().expect("nobody looks at it").push(packet);
        return Ok(());
    }
    let mut ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
    ip.link = interface::Link::Loopback;
    ipv4::handle_loopback_ipv4(&ip, &mut firewall::Pass::default());
    Ok(())
}
/// The kernel's, at a time that the checks know.
pub fn since_midnight() -> u32 {
    43_200_000
}
/// Path MTU estimates, as the kernel's `net/mod.rs` keeps them.
static PATH_MTU: std::sync::Mutex<pmtu::Table> = std::sync::Mutex::new(pmtu::Table::new());
pub(crate) fn learn_path_mtu(dst: impl Into<ip::Ip>, quoted_len: u16, next_hop_mtu: u16) -> Option<u16> {
    PATH_MTU.lock().unwrap().learn(dst.into(), quoted_len, next_hop_mtu, monotonic_ns())
}
pub(crate) fn lower_path_mtu(dst: impl Into<ip::Ip>, mtu: u16) -> Option<u16> {
    PATH_MTU.lock().unwrap().lower(dst.into(), mtu, monotonic_ns())
}
pub(crate) fn learned_path_mtu(dst: impl Into<ip::Ip>) -> Option<u16> {
    PATH_MTU.lock().unwrap().get(dst.into(), monotonic_ns())
}
/// The kernel's `path_mtu`, for one interface table.
pub fn path_mtu(src: [u8; 4], dst: [u8; 4], wish: interface::Wish, mode: u8) -> u32 {
    if is_local_addr(dst) {
        return interface::LOOPBACK_MTU;
    }
    let config = config();
    let link = u32::from(config.mtu_by(config.way(src, dst, wish).map_or(interface::Link::FIRST, |way| way.link)));
    match mode {
        pmtu::WANT | pmtu::DO => learned_path_mtu(dst).map_or(link, |mtu| link.min(mtu.into())),
        _ => link,
    }
}
/// The kernel's output in `mode`: DONT and WANT fragment what is over the MTU
/// (`fragment` and `pmtu` are checked in net-host-tests), DO and PROBE refuse it.
pub fn ip_output_as<'f>(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: impl Into<ipv4::Fields<'f>>,
    data: &[u8],
    mode: u8,
) -> Result<(), TxError> {
    if let Some(during) = DURING_OUTPUT.with(|hook| hook.borrow_mut().take()) {
        during();
    }
    // Whole, as this host receives it: Don't Fragment but under DONT.
    let flags = if mode == pmtu::DONT { 0 } else { 0x4000 };
    let id = ipv4::Ipv4Packet::next_id();
    let fields = fields.into();
    if !fields.may_be_from(&config(), src) {
        return Err(TxError::NoAddress);
    }
    let leaving = fields.options.leaving(src, dst, is_local_addr, since_midnight());
    let (dst, wish) = (fields.options.first_hop(dst), fields.wish);
    let fields = ipv4::Fields { options: &leaving, ..fields };
    let packet = ipv4::Ipv4Packet::try_build_as(src, dst, protocol, fields, data, id, flags)?;
    let group = ipv4::is_multicast(dst);
    let link = config().way(src, dst, wish).map(|way| way.link);
    if !is_local_addr(dst) && !is_broadcast_addr(dst) && link.is_none() {
        return Err(TxError::NoRoute);
    }
    let total = data.len() + ipv4::IPV4_HEADER_MIN_SIZE + leaving.len();
    let refused = matches!(
        pmtu::plan(mode, total, config().mtu_by(interface::Link::FIRST), path_mtu(src, dst, wish, mode).min(u32::from(u16::MAX)) as u16),
        pmtu::Send::TooBig(_)
    );
    if !is_local_addr(dst) && refused {
        return Err(TxError::MsgSize);
    }
    if protocol == ipv4::PROTOCOL_ICMP {
        ICMP_OUTPUT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    if !is_local_addr(dst) {
        if let Some(sent) = SENT.lock().unwrap().as_mut() {
            sent.push(packet.clone());
        }
    }
    let loops = group && fields.loops && link.is_some_and(|link| igmp::joined(link, dst));
    if is_local_addr(dst) || is_broadcast_addr(dst) || loops {
        let mut ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
        if is_local_addr(dst) || link == Some(interface::Link::Loopback) {
            ip.link = interface::Link::Loopback;
        }
        ipv4::handle_loopback_ipv4(&ip, &mut firewall::Pass::default());
    }
    Ok(())
}
pub fn drain_loopback_queue() {}
