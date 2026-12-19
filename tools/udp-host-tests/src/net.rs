#[derive(Debug)]
pub enum TxError {
    NoRoute,
    NoBufs,
    MsgSize,
}
impl TxError {
    pub fn errno(self) -> i32 {
        match self {
            Self::NoRoute => 101,
            Self::NoBufs => 105,
            Self::MsgSize => 90,
        }
    }
}
pub fn net_lock_guard() {}
/// Set while the interface has no default route.
pub static NO_DEFAULT_ROUTE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
/// The kernel's interface table with one address, as QEMU configures it.
pub fn config() -> interface::NetConfig {
    let mut table = interface::Table::new();
    let no_route = NO_DEFAULT_ROUTE.load(core::sync::atomic::Ordering::Relaxed);
    let gateway = if no_route { [0; 4] } else { [10, 0, 2, 2] };
    table.set_static([10, 0, 2, 15], [255, 255, 255, 0], gateway);
    table.config(|| 0)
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
pub fn on_link_in(config: &interface::NetConfig, dst: [u8; 4]) -> bool {
    config.route(dst).is_some_and(interface::Hop::on_link)
}
pub fn reaches_in(config: &interface::NetConfig, dst: [u8; 4]) -> bool {
    config.reaches(dst)
}
pub fn leaves_by_in(
    config: &interface::NetConfig,
    dst: [u8; 4],
    device: Option<interface::Link>,
) -> bool {
    device.is_none() || config.link_to(dst) == device
}
#[path = "../../../kernel/src/net/counters.rs"]
pub mod counters;
#[path = "../../../kernel/src/net/interface.rs"]
pub mod interface;
#[path = "../../../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[path = "../../../kernel/src/net/flow.rs"]
pub mod flow;
#[path = "../../../kernel/src/net/icmp.rs"]
pub mod icmp;
#[path = "../../../kernel/src/net/ipv4.rs"]
pub mod ipv4;
#[path = "../../../kernel/src/net/udp.rs"]
pub mod udp;
pub mod tcp {
    pub fn handle_tcp(_: &super::ipv4::Ipv4Packet, _: &[u8]) {
        unreachable!()
    }

    pub(crate) fn handle_path_mtu(_: super::icmp::TcpMtuQuote) {
        unreachable!("UDP tests never receive TCP path MTU reports")
    }
}
/// No DHCP exchange runs here. The kernel's client claims a datagram only while
/// it awaits a reply, so with none awaited it claims nothing.
pub mod dhcp {
    pub fn receive(_: &super::ipv4::Ipv4Packet) -> bool {
        false
    }
}
std::thread_local! {
    /// Run once inside the next output, after UDP has released its socket
    /// state, as another sender on the same socket would run meanwhile.
    pub static DURING_OUTPUT: core::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        core::cell::RefCell::new(None);
}
/// ICMP packets IP output accepted.
pub static ICMP_OUTPUT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub fn ip_output(src: [u8; 4], dst: [u8; 4], protocol: u8, ttl: u8, data: &[u8]) -> Result<(), TxError> {
    if let Some(during) = DURING_OUTPUT.with(|hook| hook.borrow_mut().take()) {
        during();
    }
    let packet = ipv4::Ipv4Packet::try_build(src, dst, protocol, ttl, data)?;
    if !is_local_addr(dst) && !is_broadcast_addr(dst) && config().route(dst).is_none() {
        return Err(TxError::NoRoute);
    }
    let mtu = usize::from(config().mtu);
    if !is_local_addr(dst) && data.len() > mtu - ipv4::IPV4_HEADER_MIN_SIZE {
        return Err(TxError::MsgSize);
    }
    if protocol == ipv4::PROTOCOL_ICMP {
        ICMP_OUTPUT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    if is_local_addr(dst) || is_broadcast_addr(dst) {
        let mut ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
        if is_local_addr(dst) {
            ip.link = interface::Link::Loopback;
        }
        ipv4::handle_loopback_ipv4(&ip);
    }
    Ok(())
}
pub fn drain_loopback_queue() {}
