//! DHCP exchanges against a deterministic wire peer, using production parsers.
extern crate alloc;
extern crate self as log;

// The deterministic peer observes packets and configuration, not logging.
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { let _ = format_args!($($arg)*); }; }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { let _ = format_args!($($arg)*); }; }

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
#[path = "../kernel/src/net/dhcp.rs"]
pub mod dhcp;
#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}
/// No packet here is for a group.
pub mod igmp {
    pub const PROTOCOL_IGMP: u8 = 2;
    pub fn joined(_: crate::interface::Link, _: [u8; 4]) -> bool {
        false
    }
    pub fn received(_: &crate::ipv4::Ipv4Packet) {
        unreachable!("no group message is sent")
    }
}
/// The other parts of a datagram never come.
pub mod parts {
    pub fn take4(_: &crate::ipv4::Ipv4Packet) -> Option<(Vec<u8>, usize)> {
        None
    }
    pub fn held(_: bool) -> (usize, usize) {
        (0, 0)
    }
}
/// What procfs counts of a processor's packets, which no test here asks for.
pub mod tracing {
    pub mod providers {
        pub mod net_rx {
            pub fn softnet(_: usize) -> [u64; 3] {
                [0; 3]
            }
        }
    }
}
pub mod task {
    pub mod scheduler {
        pub fn online_cpus() -> usize {
            1
        }
    }
}
fn render(text: std::fmt::Arguments<'_>) -> Result<String, i32> {
    Ok(text.to_string())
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
#[path = "../kernel/src/net/counters.rs"]
pub mod counters;
#[path = "../kernel/src/net/domain.rs"]
pub mod domain;
#[path = "../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[path = "../kernel/src/net/interface.rs"]
pub mod interface;
use interface::{Link, NetConfig};
/// The port that all tests but the last have alone.
const ETH0: Link = Link::FIRST;
#[allow(dead_code)] // Only packets sent in parts have their header alone.
#[path = "../kernel/src/net/ipv4.rs"]
pub mod ipv4;
#[path = "../kernel/src/net/udp.rs"]
pub mod udp;
#[path = "../kernel/src/net/ip.rs"]
pub mod ip;
#[path = "../kernel/src/net/ipv6.rs"]
pub mod ipv6;
#[path = "../kernel/src/net/icmpv6.rs"]
pub mod icmpv6;
#[path = "../kernel/src/net/fragment6.rs"]
pub mod fragment6;
#[derive(Debug)]
pub enum TxError {
    NoBufs,
    MsgSize,
}
static TCP_DELIVERIES: AtomicU64 = AtomicU64::new(0);
/// The DNS servers and the search domains IPv6's routers told of.
static ROUTER_SERVERS: Mutex<[Option<ipv6::Addr>; 3]> = Mutex::new([None; 3]);
static ROUTER_DOMAINS: Mutex<&[u8]> = Mutex::new(b"");
pub mod control {
    pub fn names() -> crate::interface::Names {
        crate::interface::Names::DEFAULT
    }
}
pub mod tcp {
    pub fn handle_tcp(_: &crate::ipv4::Ipv4Packet, _: &[u8]) {
        super::TCP_DELIVERIES.fetch_add(1, super::Ordering::Relaxed);
    }
    /// The MTUs that connections were told of.
    pub static LIMITS: super::Mutex<Vec<u16>> = super::Mutex::new(Vec::new());
    pub fn limit_mss(_: crate::interface::Link, mtu: u16) {
        LIMITS.lock().unwrap().push(mtu);
    }
    /// Of no connection.
    #[derive(Default)]
    pub struct Tallies {
        pub in_use: [usize; 2],
        pub orphans: usize,
        pub waiting: usize,
        pub queued: usize,
    }
    pub fn tallies() -> Result<Tallies, i32> {
        Ok(Tallies::default())
    }
}
pub mod icmp {
    #[derive(Clone, Copy, Debug)]
    pub struct Cause {
        pub kind: u8,
        pub code: u8,
        pub errno: i32,
        pub hard: bool,
        pub mtu: u32,
    }
    pub struct Quote {
        pub cause: Cause,
        pub src: [u8; 4],
        pub dst: [u8; 4],
    }
    impl Quote {
        pub fn udp(&self) -> Option<(u16, u16, &[u8])> {
            None
        }
    }
    pub struct IcmpPacket;
    impl IcmpPacket {
        pub fn parse(_: &[u8]) -> Option<Self> {
            None
        }
    }
    pub fn handle_icmp(_: &crate::ipv4::Ipv4Packet, _: &IcmpPacket, _: bool) -> crate::ipv4::Handled {
        crate::ipv4::Handled::Done
    }
    pub const ICMP_DEST_UNREACHABLE: u8 = 3;
    pub const PROTOCOL_UNREACHABLE: u8 = 2;
    pub fn send_error(_: &crate::ipv4::Ipv4Packet, _: &[u8], _: (u8, u8)) {}
    pub fn send_port_unreachable(_: &crate::ipv4::Ipv4Packet, _: &[u8]) {}
}
pub mod socket {
    /// No socket is open, for the counts in procfs.
    pub mod object {
        #[derive(Default)]
        pub struct Live {
            pub all: usize,
            pub tcp: usize,
            pub raw: usize,
            pub raw6: usize,
        }
        pub fn live() -> Live {
            Live::default()
        }
        pub struct Udp;
        impl Udp {
            pub fn endpoints(&self) -> Option<((), (), usize, usize)> {
                None
            }
        }
        #[allow(dead_code)] // The kernel's has others beside it.
        pub enum SocketProto {
            Udp(Udp),
            Other,
        }
        pub struct Socket {
            pub family: u16,
            pub proto: SocketProto,
        }
    }
    /// No raw socket is open.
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
        }
    }
    pub mod udp {
        pub enum Delivery {
            Taken,
            NoReceiver,
            RegistryBusy,
        }
        use crate::{icmp::Cause, ip::Ip, socket::datagram::Arrival};
        pub struct Returned<'a> {
            pub cause: Cause,
            pub src: (Ip, u16),
            pub dst: (Ip, u16),
            pub payload: &'a [u8],
        }
        pub fn bound_sockets() -> Result<Vec<std::sync::Weak<super::object::Socket>>, i32> {
            Ok(Vec::new())
        }
        pub fn deliver(_: &Arrival, _: u16, _: Ip, _: u16, _: &[u8]) -> Delivery {
            Delivery::NoReceiver
        }
        pub fn report(_: &Arrival, _: Ip, _: &Returned) -> Delivery {
            Delivery::Taken
        }
    }
    pub mod datagram {
        pub struct Arrival;
        impl Arrival {
            pub fn of(_: &crate::ipv4::Ipv4Packet) -> Self {
                Self
            }
            pub fn of_v6(_: &crate::ipv6::Ipv6Packet) -> Self {
                Self
            }
        }
    }
}
/// IPv6 follows the carrier; tools/udp-host-tests checks how.
pub mod inet6 {
    pub fn on() -> bool {
        true
    }
    use crate::interface::Link;
    pub fn is_on(_: Link) -> bool {
        true
    }
    pub fn refresh() {}
    pub fn servers() -> [Option<(crate::ipv6::Addr, Link)>; 3] {
        super::ROUTER_SERVERS.lock().unwrap().map(|server| Some((server?, Link::FIRST)))
    }
    pub const SEARCH_LINE: usize = 1024;
    pub fn search(text: &mut String) {
        let encoded = *super::ROUTER_DOMAINS.lock().unwrap();
        // The text has its room before this runs.
        assert!(!super::FAIL_ALLOC.with(|fail| fail.replace(true)));
        for (at, domain) in crate::domain::list(encoded).enumerate() {
            text.push_str(if at == 0 { "search " } else { " " });
            text.push_str(domain.as_str());
        }
        text.push_str(if encoded.is_empty() { "" } else { "\n" });
        super::FAIL_ALLOC.with(|fail| fail.set(false));
    }
    pub fn dhcp_received(_: &crate::ipv6::Ipv6Packet, _: u16, _: &[u8]) -> bool {
        false
    }
    pub fn complain(_: &crate::ipv6::Ipv6Packet, _: (u8, u8), _: u32) {}
}
pub mod arp {
    pub const ARP_OP_REQUEST: u16 = 1;
    pub struct ArpPacket;
    impl ArpPacket {
        pub fn build(_: u16, mac: &[u8; 6], src: &[u8; 4], _: &[u8; 6], ip: &[u8; 4]) -> [u8; 28] {
            let mut p = [0; 28];
            p[8..14].copy_from_slice(mac);
            p[14..18].copy_from_slice(src);
            p[24..28].copy_from_slice(ip);
            p
        }
    }
    pub fn clear(_: crate::interface::Link) {}
}
static ACK_DELAY: AtomicU64 = AtomicU64::new(0);
static REQUEST_TIME: AtomicU64 = AtomicU64::new(0);
static CLOCK_STEP: AtomicU64 = AtomicU64::new(100_000_000);
static CLOCK: AtomicU64 = AtomicU64::new(1_000_000_000);
pub mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        let t = super::CLOCK.load(super::Ordering::Relaxed);
        (t / 1_000_000_000, t % 1_000_000_000)
    }
    pub mod tsc {
        pub fn nanoseconds_since_base() -> Option<u64> {
            Some(super::super::CLOCK.load(super::super::Ordering::Relaxed))
        }
    }
}
pub fn net_lock_guard() {}
/// How often a request woke the client's thread.
static WAKES: AtomicU64 = AtomicU64::new(0);
pub(crate) fn wake_dhcp_worker(_: Link) {
    WAKES.fetch_add(1, Ordering::Relaxed);
}
/// The kernel's interface table, behind the same two calls as in net/mod.rs.
static INTERFACES: Mutex<interface::Table> = Mutex::new(interface::Table::new());
static ETHERNET_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn config() -> interface::NetConfig {
    INTERFACES.lock().unwrap().config(dhcp::now)
}
pub fn with_config<R>(ask: impl FnOnce(&interface::NetConfig) -> R) -> R {
    ask(&config())
}
pub fn configure_lease(link: Link, lease: Option<&dhcp::Lease>, link_returned: bool) -> bool {
    let mut table = INTERFACES.lock().unwrap();
    match lease {
        Some(_) if dhcp::held(link) => return false,
        Some(lease) => table.set_lease(link, lease.configuration(), link_returned).unwrap(),
        None => table.clear_lease(link),
    }
    true
}
/// Whether the boot left the interface to DHCP.
static USES_DHCP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn uses_dhcp(_: Link) -> bool {
    USES_DHCP.load(Ordering::Relaxed)
}
pub fn ethernet_up(_: Link) -> bool {
    ETHERNET_UP.load(Ordering::Relaxed)
}
pub fn resolved(_: [u8; 4], _: [u8; 4], _: Link) -> bool {
    true
}
pub fn is_local_addr(ip: [u8; 4]) -> bool {
    with_config(|config| config.is_local(ip))
}
pub fn is_broadcast_addr_in(config: &interface::NetConfig, ip: [u8; 4]) -> bool {
    config.is_broadcast(ip)
}
const MAC: [u8; 6] = [2, 3, 4, 5, 6, 7];
const ADDRESS: [u8; 4] = [192, 0, 2, 10];
/// The second port, and the address the server has for it.
const ETH1: Link = Link::Ethernet(1);
const SECOND_MAC: [u8; 6] = [2, 3, 4, 5, 6, 8];
const SECOND_ADDRESS: [u8; 4] = [192, 0, 2, 20];
const SERVER: [u8; 4] = [192, 0, 2, 1];
#[derive(Default)]
struct Peer {
    lease_seconds: Option<u32>,
    bad_ack: u8,
    corrupt: u8,
    overload: bool,
    conflict: bool,
    no_router: bool,
    /// The options of a network that gives each machine 32 bits of netmask.
    alone: bool,
    mtu: Option<u16>,
    /// The routes of option 121.
    routes: Option<Vec<u8>>,
    silent: bool,
    drop_first_discover: bool,
    no_buffers: bool,
    nak: bool,
    pending: Option<(Link, Vec<u8>)>,
    sent: Vec<([u8; 4], Vec<u8>)>,
    declines: usize,
    sources: Vec<[u8; 4]>,
    sent_at: Vec<u64>,
}
static PEER: Mutex<Peer> = Mutex::new(Peer {
    lease_seconds: None,
    bad_ack: 0,
    corrupt: 0,
    overload: false,
    conflict: false,
    no_router: false,
    alone: false,
    mtu: None,
    routes: None,
    silent: false,
    drop_first_discover: false,
    no_buffers: false,
    nak: false,
    pending: None,
    sent: Vec::new(),
    declines: 0,
    sources: Vec::new(),
    sent_at: Vec::new(),
});
fn options(p: &Peer, kind: u8) -> Vec<u8> {
    let server = if p.bad_ack == 1 && kind == 5 {
        [192, 0, 2, 99]
    } else {
        SERVER
    };
    let mut o = vec![53, 1, kind, 54, 4];
    o.extend(server);
    if p.alone {
        o.extend([1, 4, 255, 255, 255, 255, 51, 4]);
        o.extend(p.lease_seconds.unwrap_or(120).to_be_bytes());
        // The router option says nothing beside the classless routes, whose
        // option is in two parts here, the second from the middle of a route.
        o.extend([3, 4, 192, 0, 2, 77, 26, 2, 0x05, 0xb4]);
        o.extend([121, 12, 32, 192, 0, 2, 1, 0, 0, 0, 0, 0, 192, 0]);
        o.extend([121, 16, 2, 1, 16, 10, 9, 192, 0, 2, 3, 12, 198, 51, 192, 0, 2, 3]);
        o.push(255);
        return o;
    }
    o.extend([1, 4, 255, 255, 255, 0, 51, 4]);
    o.extend(p.lease_seconds.unwrap_or(120).to_be_bytes());
    if p.lease_seconds.is_none() {
        o.extend([58, 4, 0, 0, 0, 60, 59, 4, 0, 0, 0, 105]);
    }
    if !p.no_router {
        o.extend([3, 4, 192, 0, 2, 1]);
    }
    if let Some(mtu) = p.mtu {
        o.extend([26, 2]);
        o.extend(mtu.to_be_bytes());
    }
    if let Some(routes) = &p.routes {
        o.extend([121, routes.len() as u8]);
        o.extend(routes);
    }
    o.extend([6, 8, 192, 0, 2, 53, 192, 0, 2, 54, 42, 8, 192, 0, 2, 123, 192, 0, 2, 124, 255]);
    o
}
/// Run once by the next message sent, as a request made during the exchange.
static DURING_SEND: Mutex<Option<fn()>> = Mutex::new(None);
fn send(link: Link, src: [u8; 4], dst: [u8; 4], data: &[u8]) -> Result<(), &'static str> {
    let during = DURING_SEND.lock().unwrap().take();
    if let Some(during) = during {
        during();
    }
    let (_, msg) = udp::UdpHeader::parse(data).unwrap();
    let mut p = PEER.lock().unwrap();
    if p.no_buffers {
        return Err("No buffers");
    }
    let kind = msg[242];
    if kind == 3 {
        REQUEST_TIME.store(CLOCK.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    p.sent.push((dst, msg.to_vec()));
    p.sources.push(src);
    p.sent_at.push(CLOCK.load(Ordering::Relaxed));
    if kind == 4 {
        p.declines += 1;
        return Ok(());
    }
    // A server does not answer a DHCPRELEASE.
    if kind == 7 {
        return Ok(());
    }
    if p.drop_first_discover
        && kind == 1
        && p.sent.iter().filter(|(_, msg)| msg[242] == 1).count() == 1
    {
        return Ok(());
    }
    if p.silent {
        return Ok(());
    }
    let response_kind = if kind == 1 {
        2
    } else if p.nak {
        6
    } else {
        5
    };
    let mut reply = msg[..240].to_vec();
    reply[0] = 2;
    let address = match p.bad_ack {
        2 if response_kind == 5 => [192, 0, 2, 11],
        3 if response_kind == 5 => [0; 4],
        _ if msg[28..34] == SECOND_MAC => SECOND_ADDRESS,
        _ => ADDRESS,
    };
    reply[16..20].copy_from_slice(&address);
    let opts = options(&p, response_kind);
    if p.overload {
        reply[44..108].fill(0);
        reply[108..236].fill(0);
        reply[108..108 + opts.len()].copy_from_slice(&opts);
        reply.extend([52, 1, 3, 255]);
        reply[44] = 255;
    } else {
        reply.extend(opts);
    }
    let datagram = udp::try_build_udp_packet(SERVER, [255; 4], 67, 68, &reply).unwrap();
    let mut ip =
        ipv4::Ipv4Packet::try_build(SERVER, [255; 4], 17, ipv4::DEFAULT_TTL, &datagram).unwrap();
    match p.corrupt {
        1 => ip[10] ^= 1,
        2 => {
            *ip.last_mut().unwrap() ^= 1;
        }
        3 => {
            ip[6] = 0x20;
            ip[10..12].fill(0);
            let sum = ipv4::internet_checksum(&ip[..20]);
            ip[10..12].copy_from_slice(&sum.to_be_bytes());
        }
        _ => {}
    }
    p.pending = Some((link, ip));
    Ok(())
}
pub fn send_ethernet(link: Link, _: &[u8; 6], protocol: u16, data: &[u8]) -> Result<(), &'static str> {
    if protocol == ethernet::ETHERTYPE_ARP {
        if PEER.lock().unwrap().conflict {
            dhcp::observe_arp(link, [9; 6], [data[24], data[25], data[26], data[27]], [0; 4]);
        }
        return Ok(());
    }
    let ip = ipv4::Ipv4Packet::parse(data).unwrap();
    send(link, ip.src_ip, ip.dst_ip, ip.payload)
}
pub fn ip_output(src: [u8; 4], dst: [u8; 4], _: u8, fields: ipv4::Fields, data: &[u8]) -> Result<(), TxError> {
    let link = config().way(src, dst, fields.wish).ok_or(TxError::NoBufs)?.link;
    send(link, src, dst, data).map_err(|_| TxError::NoBufs)
}
pub fn process_rx_budgeted(_: usize) {
    CLOCK.fetch_add(CLOCK_STEP.load(Ordering::Relaxed), Ordering::Relaxed);
    let packet = PEER.lock().unwrap().pending.take();
    if let Some((link, packet)) = packet {
        if packet.get(20 + 8 + 242) == Some(&5) {
            CLOCK.fetch_add(ACK_DELAY.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        let mut ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
        ip.link = link;
        let eth = ethernet::EthernetFrame {
            src_mac: [0; 6],
            dst_mac: MAC,
            ethertype: 0x800,
            payload: &packet,
        };
        ipv4::handle_ipv4(&eth, &ip);
    }
}
pub fn between_rx_polls() {}
/// `client` and `state` after a boot with the cable out, an address set by hand,
/// and the cable back in: taken before any test's first exchange.
static NEVER_ASKED: OnceLock<(String, String)> = OnceLock::new();
fn setup() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    let guard = SERIAL.lock().unwrap();
    *PEER.lock().unwrap() = Peer::default();
    ETHERNET_UP.store(true, Ordering::Relaxed);
    USES_DHCP.store(true, Ordering::Relaxed);
    NEVER_ASKED.get_or_init(|| {
        dhcp::maintain(ETH0, MAC, false);
        set_by_hand(BY_HAND);
        dhcp::maintain(ETH0, MAC, true);
        assert!(PEER.lock().unwrap().sent.is_empty());
        (status("client"), status("state"))
    });
    CLOCK.store(u64::MAX, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, false);
    CLOCK.store(1_000_000_000, Ordering::Relaxed);
    CLOCK_STEP.store(100_000_000, Ordering::Relaxed);
    ACK_DELAY.store(0, Ordering::Relaxed);
    REQUEST_TIME.store(0, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, false);
    // Also restarts a client the last test stopped.
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    PEER.lock().unwrap().sent.clear();
    guard
}

fn status(field: &str) -> String {
    let text = dhcp::proc_dhcp().unwrap();
    let value = text.lines().find_map(|line| line.strip_prefix(field)?.strip_prefix(": "));
    value.unwrap_or_default().to_string()
}

#[test]
fn release_gives_the_address_back_and_renew_takes_one_again() {
    let _guard = setup();
    assert_eq!((status("state"), status("address")), ("BOUND".into(), "192.0.2.10".into()));
    assert!(next([203, 0, 113, 1]).is_some());

    dhcp::request(ETH0, dhcp::Request::Release);
    assert_eq!(status("pending_request"), "release");
    dhcp::maintain(ETH0, MAC, true);
    {
        // RFC 2131 4.4.6 and table 5.
        let peer = PEER.lock().unwrap();
        let (dst, message) = peer.sent.last().unwrap();
        assert_eq!((*dst, *peer.sources.last().unwrap()), (SERVER, ADDRESS));
        assert_eq!(message[240..243], [53, 1, 7]);
        assert_eq!(message[243..250], [54, 4, 192, 0, 2, 1, 255]);
        assert_eq!((&message[10..12], &message[12..16]), (&[0, 0][..], &ADDRESS[..]));
    }
    assert!(dhcp::lease(ETH0).is_none() && !config().is_local(ADDRESS));
    assert!(next(SERVER).is_none());
    assert_eq!((status("state"), status("last_result")), ("released".into(), "released".into()));

    // It stays released, however long that is and whatever the cable does.
    let sent = PEER.lock().unwrap().sent.len();
    CLOCK.fetch_add(3_600_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, false);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), sent);

    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert!(config().is_local(ADDRESS));
    assert_eq!((status("state"), status("last_result")), ("BOUND".into(), "acquired".into()));
}

/// The client's thread sleeps until `next_turn`, so every deadline of `maintain` is one of its answers.
#[test]
fn the_next_turn_is_the_next_deadline() {
    const S: u64 = 1_000_000_000;
    let _guard = setup();
    let lease = dhcp::lease(ETH0).unwrap();
    assert_eq!(dhcp::next_turn(ETH0), Some(lease.renew_at));
    let wakes = WAKES.load(Ordering::Relaxed);
    dhcp::request(ETH0, dhcp::Request::Renew);
    assert_eq!((dhcp::next_turn(ETH0), WAKES.load(Ordering::Relaxed)), (Some(0), wakes + 1));
    dhcp::maintain(ETH0, MAC, true);
    // From T1 on with nobody to answer, a thread that sleeps from turn to turn asks,
    // asks again, and gives the address up when it expires.
    PEER.lock().unwrap().silent = true;
    let lease = dhcp::lease(ETH0).unwrap();
    let mut turns = 0;
    while dhcp::lease(ETH0).is_some() {
        let next = dhcp::next_turn(ETH0).unwrap();
        CLOCK.fetch_max(next, Ordering::Relaxed);
        dhcp::maintain(ETH0, MAC, true);
        turns += 1;
        assert!(turns < 50, "no turn does anything");
    }
    let now = CLOCK.load(Ordering::Relaxed);
    assert!((lease.expires_at..lease.expires_at + 30 * S).contains(&now), "{now} {}", lease.expires_at);
    // With the cable out there is nothing to wait for, and with it in there is.
    dhcp::maintain(ETH0, MAC, false);
    assert_eq!(dhcp::next_turn(ETH0), None);
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::next_turn(ETH0).is_some());
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::next_turn(ETH0), None);
}

#[test]
fn a_renew_request_goes_out_ahead_of_t1_and_a_silent_server_keeps_the_schedule() {
    let _guard = setup();
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    let renewed = dhcp::lease(ETH0).unwrap();
    assert!(renewed.expires_at > lease.expires_at);
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, SERVER);
    assert_eq!(status("last_result"), "renewed");

    PEER.lock().unwrap().silent = true;
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!((status("state"), status("last_result")), ("BOUND".into(), "unanswered".into()));
    let sent = PEER.lock().unwrap().sent.len();
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), sent, "the next request waits for T1");
    CLOCK.store(renewed.renew_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), sent + 1);

    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, false);
    assert_eq!(status("last_result"), "no-carrier");
}

/// A bond has its link only seconds after init found that its fixed address does not work,
/// and asked for a lease in place of it.
#[test]
fn a_renew_request_without_a_link_is_done_when_the_link_comes() {
    let _guard = setup();
    for stop in [set_by_hand as fn([u8; 4]), |_| dhcp::request(ETH0, dhcp::Request::Release)] {
        stop([0; 4]);
        for carrier in [true, false, true, false] {
            dhcp::maintain(ETH0, MAC, carrier);
        }
        assert!(dhcp::lease(ETH0).is_none() && dhcp::held(ETH0));
        dhcp::request(ETH0, dhcp::Request::Renew);
        let sent = PEER.lock().unwrap().sent.len();
        dhcp::maintain(ETH0, MAC, false);
        assert_eq!((status("last_result"), dhcp::next_turn(ETH0)), ("no-carrier".into(), None));
        assert_eq!(PEER.lock().unwrap().sent.len(), sent);
        dhcp::maintain(ETH0, MAC, true);
        assert_eq!(dhcp::lease(ETH0).map(|lease| lease.ip_addr), Some(ADDRESS));
        // An address set after such a request takes it back.
        dhcp::request(ETH0, dhcp::Request::Renew);
        dhcp::maintain(ETH0, MAC, false);
        set_by_hand(BY_HAND);
        dhcp::maintain(ETH0, MAC, true);
        assert!(dhcp::lease(ETH0).is_none() && dhcp::held(ETH0));
    }
}

const BY_HAND: [u8; 4] = [198, 51, 100, 7];

/// The neighbor that a packet to `dst` goes to, and the address it is from.
fn next(dst: [u8; 4]) -> Option<([u8; 4], [u8; 4])> {
    let way = config().way([0; 4], dst, None)?;
    if let interface::Toward::Next(hop) = way.toward { Some((hop, way.source)) } else { None }
}

/// What net/control.rs does for SIOCSIFADDR on eth0.
fn set_by_hand(ip: [u8; 4]) {
    {
        let mut table = INTERFACES.lock().unwrap();
        assert_eq!(table.set_address(&interface::name("eth0"), ip), Ok(true));
        dhcp::hold_static(ETH0);
    }
    dhcp::forget_lease(ETH0);
}

/// The thread of a card whose driver asks for it does not wait ten seconds after the
/// first attempt that nobody answered.
#[test]
fn an_attempt_that_nobody_answered_is_made_again_at_once_when_asked_for() {
    let _guard = setup();
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    PEER.lock().unwrap().silent = true;
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    let sent = PEER.lock().unwrap().sent.len();
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), sent, "not by itself");
    PEER.lock().unwrap().silent = false;
    dhcp::ask_at_once(ETH0);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).map(|lease| lease.ip_addr), Some(ADDRESS));
}

/// An address that netlink adds (`rtnetlink::new_address`) never ends a port's client: a
/// lease comes beside it. Until then the port is configured by it, and nobody waits.
#[test]
fn a_lease_comes_beside_an_address_that_was_added() {
    let _guard = setup();
    let request = interface::AddressRequest::new(ETH0, BY_HAND, Some([255, 255, 255, 0]));
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    PEER.lock().unwrap().silent = true;
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::configuration_required(ETH0));
    assert_eq!(proc_net::generate_pnp().unwrap(), "#PROTO: DHCP\n");

    INTERFACES.lock().unwrap().add_address(&request).unwrap();
    assert!(!dhcp::configuration_required(ETH0));
    assert_eq!(proc_net::generate_pnp().unwrap(), "#MANUAL\n");
    assert!(dhcp::next_turn(ETH0).is_some(), "its client goes on");

    PEER.lock().unwrap().silent = false;
    CLOCK.store(dhcp::next_turn(ETH0).unwrap(), Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!((status("state"), dhcp::lease(ETH0).map(|lease| lease.ip_addr)), ("BOUND".into(), Some(ADDRESS)));
    assert!(config().is_local(BY_HAND) && config().is_local(ADDRESS));
    assert!(proc_net::generate_pnp().unwrap().starts_with("#PROTO: DHCP\n"));
    INTERFACES.lock().unwrap().delete_address(&request).unwrap();
}

/// A client that is stopped while an exchange runs neither asks for what it was offered
/// nor declines it.
#[test]
fn a_client_stopped_during_an_exchange_sends_nothing_more() {
    let _guard = setup();
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    dhcp::request(ETH0, dhcp::Request::Renew);
    let sent = PEER.lock().unwrap().sent.len();
    *DURING_SEND.lock().unwrap() = Some(|| set_by_hand(BY_HAND));
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), sent + 1, "the DISCOVER alone");
    assert_eq!((config().ip_addr, status("state")), (BY_HAND, "static".into()));

    // During the REQUEST, whose address another host turns out to have.
    PEER.lock().unwrap().conflict = true;
    let sent = PEER.lock().unwrap().sent.len();
    set_by_hand([0; 4]);
    dhcp::request(ETH0, dhcp::Request::Renew);
    *DURING_SEND.lock().unwrap() = Some(|| {
        *DURING_SEND.lock().unwrap() = Some(|| set_by_hand(BY_HAND));
    });
    dhcp::maintain(ETH0, MAC, true);
    let peer = PEER.lock().unwrap();
    assert_eq!((peer.sent.len(), peer.declines), (sent + 2, 0));
    drop(peer);
    assert_eq!((config().ip_addr, status("state")), (BY_HAND, "static".into()));
}

/// A setting of the port that has still to bring a link ends the client's waits, which
/// would keep the port's thread from it for 10 s and more, and its turns come afterwards.
#[test]
fn a_setting_on_trial_holds_the_client_back_and_not_the_other_way_round() {
    const S: u64 = 1_000_000_000;
    let _guard = setup();
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    let (now, sent) = (|| CLOCK.load(Ordering::Relaxed), || PEER.lock().unwrap().sent.len());
    // Without a server: the first wait ends, and nothing more goes out.
    PEER.lock().unwrap().silent = true;
    let (start, before) = (now(), sent());
    *ports::TRIAL.lock().unwrap() = (start + S, start + 5 * S);
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert!((start + S..start + 2 * S).contains(&now()), "{} ms", (now() - start) / 1_000_000);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(sent(), before + 1);
    // Then it asks at once. This time the trial begins while it looks whether another host
    // has the address, which is no reason to decline that.
    PEER.lock().unwrap().silent = false;
    CLOCK.store(start + 5 * S, Ordering::Relaxed);
    assert!(dhcp::next_turn(ETH0).is_some_and(|at| at <= now()));
    *ports::TRIAL.lock().unwrap() = (start + 7 * S, start + 9 * S);
    dhcp::maintain(ETH0, MAC, true);
    assert!((start + 7 * S..start + 8 * S).contains(&now()), "{} ms", (now() - start) / 1_000_000);
    assert_eq!((sent(), PEER.lock().unwrap().declines), (before + 3, 0));
    assert!(dhcp::lease(ETH0).is_none());
    CLOCK.store(start + 9 * S, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).map(|lease| lease.ip_addr), Some(ADDRESS));
    *ports::TRIAL.lock().unwrap() = (0, 0);
}

#[test]
fn setting_the_leased_address_by_hand_keeps_it_and_its_routes() {
    let _guard = setup();
    set_by_hand(ADDRESS);
    assert_eq!((config().ip_addr, status("state")), (ADDRESS, "static".into()));
    assert!(config().way([0; 4], SERVER, None).is_some_and(|way| way.is_near(SERVER)));
    // Linux leaves the routes alone when the address does not change.
    assert!(next([203, 0, 113, 1]).is_some());
    CLOCK.fetch_add(3_600_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(config().ip_addr, ADDRESS, "the lease's expiry took it");
}

#[test]
fn an_address_set_by_hand_cancels_only_the_requests_made_before_it() {
    let _guard = setup();
    dhcp::request(ETH0, dhcp::Request::Renew);
    set_by_hand(BY_HAND);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!((config().ip_addr, status("state")), (BY_HAND, "static".into()));
    assert_eq!(status("pending_request"), "none");

    // Set again while a renew is under way, and a new renew asked for after.
    dhcp::request(ETH0, dhcp::Request::Renew);
    *DURING_SEND.lock().unwrap() = Some(|| {
        set_by_hand(BY_HAND);
        dhcp::request(ETH0, dhcp::Request::Renew);
    });
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!((config().ip_addr, status("pending_request")), (BY_HAND, "renew".into()));
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!((config().ip_addr, status("state")), (ADDRESS, "BOUND".into()));
}

#[test]
fn cycling_the_interface_between_polls_keeps_the_default_route() {
    let _guard = setup();
    for up in [false, true] {
        INTERFACES.lock().unwrap().set_up(&interface::name("eth0"), up).unwrap();
    }
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(status("last_result"), "renewed");
    assert!(next([203, 0, 113, 1]).is_some());
}

/// RFC 2011 ipOutRequests and RFC 2013 udpOutDatagrams count what this host
/// sends for itself, broadcast or unicast. `ip_output` counts its own.
#[test]
fn the_clients_messages_are_counted_as_sent() {
    use counters::{value, Mib};
    let _guard = setup();
    let counts = || (value(Mib::UdpOutDatagrams), value(Mib::IpOutRequests));
    let (udp, ip) = counts();
    dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(counts(), (udp + 2, ip + 2), "a broadcast DISCOVER and REQUEST");
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(counts(), (udp + 3, ip + 2), "a unicast renewal");
}

#[test]
fn an_address_set_by_hand_stops_the_client_and_is_not_overwritten() {
    let _guard = setup();
    let by_hand = BY_HAND;
    set_by_hand(by_hand);
    // An exchange that was under way completes without configuring eth0.
    assert!(dhcp::acquire(ETH0, MAC).is_none());
    assert_eq!(config().ip_addr, by_hand);
    assert_eq!((status("client"), status("state")), ("yes".into(), "static".into()));
    assert_eq!(proc_net::generate_pnp().unwrap(), "#MANUAL\n");
    *net::STATIC_NAMESERVER.lock().unwrap() = Some([10, 0, 2, 3]);
    let named = proc_net::generate_pnp();
    *net::STATIC_NAMESERVER.lock().unwrap() = None;
    assert_eq!(named.unwrap(), "#MANUAL\nnameserver 10.0.2.3\n");

    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(config().ip_addr, ADDRESS);
    assert!(!config().is_local(by_hand));
}

/// What the boot chose says whether there is a client, not whether one ever asked for a lease.
#[test]
fn an_interface_left_to_dhcp_has_a_client_before_its_first_exchange() {
    let _guard = setup();
    assert_eq!(NEVER_ASKED.get(), Some(&("yes".into(), "static".into())));
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    USES_DHCP.store(false, Ordering::Relaxed);
    assert_eq!((status("client"), status("state")), ("no".into(), "static".into()));
    assert_eq!(proc_net::generate_pnp().unwrap(), "#MANUAL\n");
}

#[test]
fn bringing_the_interface_up_restores_the_default_route_and_checks_the_lease() {
    let _guard = setup();
    let eth0 = interface::name("eth0");
    INTERFACES.lock().unwrap().set_up(&eth0, false).unwrap();
    ETHERNET_UP.store(false, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    INTERFACES.lock().unwrap().set_up(&eth0, true).unwrap();
    ETHERNET_UP.store(true, Ordering::Relaxed);
    assert!(next([203, 0, 113, 1]).is_some());
    PEER.lock().unwrap().silent = true;
    dhcp::maintain(ETH0, MAC, true);
    assert!(next([203, 0, 113, 1]).is_some());
    // INIT-REBOOT: a broadcast request for the address it holds.
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, [255; 4]);
}
#[test]
fn overload_dns_and_gatewayless_lan() {
    let _guard = setup();
    {
        let mut p = PEER.lock().unwrap();
        p.overload = true;
        p.no_router = true;
    }
    let l = dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(l.gateway, [0; 4]);
    assert_eq!(
        l.nameservers,
        [Some([192, 0, 2, 53]), Some([192, 0, 2, 54]), None]
    );
}
#[test]
fn mismatched_server_address_and_zero_ack_are_refused() {
    let _guard = setup();
    for bad in 1..=3 {
        PEER.lock().unwrap().bad_ack = bad;
        assert!(dhcp::acquire(ETH0, MAC).is_none());
    }
}
#[test]
fn corrupt_checksums_and_fragments_cannot_configure_interface() {
    let _guard = setup();
    for corrupt in 1..=3 {
        PEER.lock().unwrap().corrupt = corrupt;
        assert!(dhcp::acquire(ETH0, MAC).is_none());
    }
}
#[test]
fn conflict_declines_and_never_installs_address() {
    let _guard = setup();
    PEER.lock().unwrap().conflict = true;
    assert!(dhcp::acquire(ETH0, MAC).is_none());
    assert_eq!(PEER.lock().unwrap().declines, 3);
    assert!(dhcp::lease(ETH0).is_none());
}
#[test]
fn renew_rebind_expire_and_carrier_handoff() {
    let _guard = setup();
    let l = dhcp::acquire(ETH0, MAC).unwrap();
    CLOCK.store(l.renew_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    {
        let p = PEER.lock().unwrap();
        let (dst, msg) = p.sent.last().unwrap();
        assert_eq!(*dst, SERVER);
        assert_eq!(&msg[12..16], &ADDRESS);
        assert_eq!(&msg[10..12], &[0, 0]);
    }
    let l = dhcp::lease(ETH0).unwrap();
    CLOCK.store(l.rebind_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    {
        let peer = PEER.lock().unwrap();
        let (dst, msg) = peer.sent.last().unwrap();
        assert_eq!(*dst, [255; 4]);
        assert_eq!(&msg[10..12], &[0, 0]);
    }
    let l = dhcp::lease(ETH0).unwrap();
    CLOCK.store(l.expires_at, Ordering::Relaxed);
    assert!(dhcp::lease(ETH0).is_none());
    PEER.lock().unwrap().silent = true;
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::lease(ETH0).is_none());
    PEER.lock().unwrap().silent = false;
    let _ = dhcp::acquire(ETH0, MAC).unwrap();
    dhcp::maintain(ETH0, MAC, false);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
}
#[test]
fn unexpired_link_bounce_keeps_address_and_requests_without_discovery_or_probe() {
    let _guard = setup();
    let original = dhcp::acquire(ETH0, MAC).unwrap();
    PEER.lock().unwrap().sent.clear();
    dhcp::maintain(ETH0, MAC, false);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, original.ip_addr);
    let start = CLOCK.load(Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, original.ip_addr);
    let peer = PEER.lock().unwrap();
    assert_eq!(peer.sent.len(), 1);
    let (dst, msg) = &peer.sent[0];
    assert_eq!(*peer.sources.last().unwrap(), [0; 4]);
    assert_eq!(*dst, [255; 4]);
    assert_eq!(msg[242], 3);
    assert_eq!(&msg[12..16], &[0; 4]);
    assert_eq!(&msg[243..249], &[50, 4, 192, 0, 2, 10]);
    assert_eq!(msg[249], 55, "INIT-REBOOT omits server identifier");
    assert!(
        CLOCK.load(Ordering::Relaxed) - start < 1_000_000_000,
        "an existing lease does not run a fresh address probe"
    );
}

#[test]
fn a_machine_alone_on_its_network_reaches_all_through_the_gateway() {
    let _guard = setup();
    {
        let mut peer = PEER.lock().unwrap();
        peer.alone = true;
        // The gateway answers for every address, this machine's included.
        peer.conflict = true;
    }
    dhcp::request(ETH0, dhcp::Request::Release);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(config().mtu_by(ETH0), 1500);
    dhcp::request(ETH0, dhcp::Request::Renew);
    dhcp::maintain(ETH0, MAC, true);
    let config = config();
    assert_eq!((config.ip_addr, config.gateway, config.mtu_by(ETH0)), (ADDRESS, [192, 0, 2, 1], 1460));
    // The gateway is outside of the netmask, and on the wire all the same.
    let gateway = next([192, 0, 2, 1]);
    assert_eq!(gateway, Some(([192, 0, 2, 1], ADDRESS)));
    for far in [[203, 0, 113, 9], [192, 0, 2, 2], [198, 64, 1, 1]] {
        assert_eq!(next(far), Some(([192, 0, 2, 1], ADDRESS)), "{far:?}");
    }
    // The last of the routes, 198.51.0.0/12, has bits past its prefix. RFC 3442 has the
    // client clear them, so it is the one to 198.48.0.0/12.
    for near in [[10, 9, 8, 7], [198, 51, 1, 1], [198, 48, 0, 1], [198, 63, 255, 254]] {
        assert_eq!(next(near), Some(([192, 0, 2, 3], ADDRESS)), "{near:?}");
    }
    assert!(!config.is_broadcast([192, 0, 2, 255]) && !config.is_broadcast(ADDRESS));
    {
        // RFC 3442: the classless routes are asked for ahead of the router.
        let peer = PEER.lock().unwrap();
        let (_, message) = peer.sent.last().unwrap();
        let list = message.windows(2).position(|pair| pair == [55, 9]).unwrap();
        let asked = &message[list + 2..list + 11];
        assert!(asked.iter().position(|&code| code == 121) < asked.iter().position(|&code| code == 3));
        assert!(asked.contains(&26));
    }
    // A link that goes and comes back brings the same routes.
    let mut table = INTERFACES.lock().unwrap();
    let before = table.routes().to_vec();
    assert_eq!(before.len(), 4);
    let eth0 = interface::name("eth0");
    table.set_up(&eth0, false).unwrap();
    assert!(table.routes().is_empty());
    table.set_up(&eth0, true).unwrap();
    assert_eq!(table.routes(), before);
    table.clear_lease(ETH0);
    assert!(table.routes().is_empty());
    assert_eq!(table.mtu(ETH0), 1500);
}

#[test]
fn connections_follow_the_mtu_of_a_renewed_lease() {
    let _guard = setup();
    dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(config().mtu_by(ETH0), 1500);
    tcp::LIMITS.lock().unwrap().clear();
    let renew = |mtu| {
        PEER.lock().unwrap().mtu = Some(mtu);
        dhcp::request(ETH0, dhcp::Request::Renew);
        dhcp::maintain(ETH0, MAC, true);
        assert_eq!((status("last_result"), config().mtu_by(ETH0)), ("renewed".into(), mtu));
    };
    renew(1460);
    assert_eq!(*tcp::LIMITS.lock().unwrap(), [1460]);
    renew(1460);
    assert_eq!(*tcp::LIMITS.lock().unwrap(), [1460], "nothing changed");
}

#[test]
fn a_default_route_counts_wherever_it_is_among_the_classless_routes() {
    let _guard = setup();
    // Seven routes to one address each are 63 bytes, and the last is the default.
    let mut routes = Vec::new();
    for host in 1..=7 {
        routes.extend([32, 198, 51, 100, host, 192, 0, 2, 3]);
    }
    routes.extend([0, 192, 0, 2, 9]);
    PEER.lock().unwrap().routes = Some(routes.clone());
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(lease.gateway, [192, 0, 2, 9], "not that of the router option");
    assert_eq!(next([203, 0, 113, 1]), Some(([192, 0, 2, 9], ADDRESS)));
    assert_eq!(next([198, 51, 100, 1]), Some(([192, 0, 2, 3], ADDRESS)));
    // A prefix of 33 bits ends the list, and the router option still says nothing.
    routes[0] = 33;
    PEER.lock().unwrap().routes = Some(routes);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!((lease.gateway, lease.routes), ([0; 4], [None; 4]));
}

#[test]
fn renewal_nak_removes_address() {
    let _guard = setup();
    let l = dhcp::acquire(ETH0, MAC).unwrap();
    PEER.lock().unwrap().nak = true;
    CLOCK.store(l.renew_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::lease(ETH0).is_none());
}
#[test]
fn bounded_discovery_and_transmit_allocation_failure() {
    let _guard = setup();
    PEER.lock().unwrap().silent = true;
    let start = CLOCK.load(Ordering::Relaxed);
    assert!(dhcp::acquire(ETH0, MAC).is_none());
    assert!(CLOCK.load(Ordering::Relaxed) - start <= 11_000_000_000);
    {
        let mut p = PEER.lock().unwrap();
        p.silent = false;
        p.no_buffers = true;
    }
    assert!(dhcp::acquire(ETH0, MAC).is_none());
}

use net::ports;
// Compile the actual procfs snapshot code, including its allocation failures.
pub mod net {
    pub use crate::{config, control, dhcp, inet6, interface, ipv6, parts, tcp};
    pub mod ports {
        pub fn links() -> impl Iterator<Item = crate::interface::Link> {
            crate::config().ports().collect::<Vec<_>>().into_iter()
        }
        /// The port without a cable, if there is one.
        pub static UNPLUGGED: crate::Mutex<Option<crate::interface::Link>> = crate::Mutex::new(None);
        pub fn linked(link: crate::interface::Link) -> bool {
            *UNPLUGGED.lock().unwrap() != Some(link)
        }
        /// The port has a setting that has still to bring a link, from this time to that.
        pub static TRIAL: crate::Mutex<(u64, u64)> = crate::Mutex::new((0, 0));
        pub fn on_trial(_: crate::interface::Link) -> bool {
            let (from, to) = *TRIAL.lock().unwrap();
            (from..to).contains(&crate::dhcp::now())
        }
        pub struct Label(pub crate::interface::Link);
        impl std::fmt::Display for Label {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{:?}", self.0)
            }
        }
    }
    pub static STATIC_NAMESERVER: super::Mutex<Option<[u8; 4]>> = super::Mutex::new(None);
    pub fn static_nameserver() -> Option<[u8; 4]> {
        *STATIC_NAMESERVER.lock().unwrap()
    }
}
#[path = "../kernel/src/fs/procfs/net.rs"]
mod proc_net;
std::thread_local! { static FAIL_ALLOC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
struct FailingAllocator;
unsafe impl std::alloc::GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if FAIL_ALLOC.try_with(|f| f.get()).unwrap_or(false) {
            core::ptr::null_mut()
        } else {
            std::alloc::System.alloc(layout)
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        std::alloc::System.dealloc(ptr, layout);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        if FAIL_ALLOC.try_with(|f| f.get()).unwrap_or(false) {
            core::ptr::null_mut()
        } else {
            std::alloc::System.realloc(ptr, layout, size)
        }
    }
}
#[global_allocator]
static ALLOCATOR: FailingAllocator = FailingAllocator;
#[test]
fn procfs_secondary_dns_and_enomem() {
    let _guard = setup();
    dhcp::acquire(ETH0, MAC).unwrap();
    let text = proc_net::generate_pnp().unwrap();
    assert!(text.contains("nameserver 192.0.2.53\nnameserver 192.0.2.54\n"));
    assert!(text.contains("ntpserver 192.0.2.123\nntpserver 192.0.2.124\n"));
    assert_eq!(dhcp::lease(ETH0).unwrap().ntp_servers, [Some([192, 0, 2, 123]), Some([192, 0, 2, 124]), None]);
    // A router's servers follow the lease's, the link-local one with its link.
    let mut global = [0; 16];
    (global[..4].copy_from_slice(&[0x20, 1, 0x0d, 0xb8]), global[15] = 0x53);
    *ROUTER_SERVERS.lock().unwrap() = [Some(global), None, Some(ipv6::link_local(MAC))];
    *ROUTER_DOMAINS.lock().unwrap() = b"\x04home\x04test\0\x03lan\0";
    let both = proc_net::generate_pnp().unwrap();
    *ROUTER_SERVERS.lock().unwrap() = [None; 3];
    *ROUTER_DOMAINS.lock().unwrap() = b"";
    assert!(both.ends_with("nameserver 2001:db8::53\nnameserver fe80::3:4ff:fe05:607%eth0\nsearch home.test lan\n"), "{both}");
    assert!(both.starts_with(&text));
    assert_eq!(
        proc_net::list_entries().unwrap(),
        [
            "arp", "dev", "dev_mcast", "if_inet6", "igmp", "igmp6", "ipv6_route", "pnp", "route", "snmp", "snmp6",
            "sockstat", "sockstat6", "softnet_stat", "tcp", "tcp6", "tcp_stats",
        ]
    );
    FAIL_ALLOC.with(|f| f.set(true));
    let pnp = proc_net::generate_pnp();
    let entries = proc_net::list_entries();
    let lease = dhcp::acquire(ETH0, MAC);
    FAIL_ALLOC.with(|f| f.set(false));
    assert_eq!(pnp, Err(-12));
    assert_eq!(entries, Err(-12));
    assert!(
        lease.is_none(),
        "DHCP allocation failure must be a bounded failure"
    );
}

#[test]
fn a_late_renewal_ack_cannot_resurrect_an_expired_address() {
    let _guard = setup();
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    CLOCK.store(lease.expires_at - 500_000_000, Ordering::Relaxed);
    CLOCK_STEP.store(2_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::lease(ETH0).is_none());
}

#[test]
fn long_and_infinite_leases_keep_valid_default_deadlines() {
    let _guard = setup();
    PEER.lock().unwrap().lease_seconds = Some(u32::MAX);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(lease.expires_at, u64::MAX);
    assert_eq!(lease.renew_at, u64::MAX);
    assert_eq!(lease.rebind_at, u64::MAX);
    PEER.lock().unwrap().lease_seconds = Some(u32::MAX - 1);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    assert!(lease.renew_at < lease.rebind_at && lease.rebind_at < lease.expires_at);
    assert!(dhcp::lease(ETH0).is_some());
}

#[test]
fn physical_ingress_cannot_reach_or_spoof_loopback_services() {
    let _guard = setup();
    dhcp::acquire(ETH0, MAC).unwrap();
    TCP_DELIVERIES.store(0, Ordering::Relaxed);
    for (src, dst) in [(SERVER, [127, 0, 0, 1]), ([127, 0, 0, 1], ADDRESS)] {
        let mut syn = [0u8; 20];
        syn[..2].copy_from_slice(&40000u16.to_be_bytes());
        syn[2..4].copy_from_slice(&2323u16.to_be_bytes());
        syn[12] = 0x50;
        syn[13] = 2;
        let mut pseudo = [0u8; 12];
        pseudo[..4].copy_from_slice(&src);
        pseudo[4..8].copy_from_slice(&dst);
        pseudo[9] = 6;
        pseudo[11] = 20;
        let mut sum = u32::from(!ipv4::internet_checksum(&pseudo))
            + u32::from(!ipv4::internet_checksum(&syn));
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        syn[16..18].copy_from_slice(&(!(sum as u16)).to_be_bytes());
        let packet = ipv4::Ipv4Packet::try_build(src, dst, 6, ipv4::DEFAULT_TTL, &syn).unwrap();
        let ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
        let frame = ethernet::EthernetFrame {
            src_mac: [9; 6],
            dst_mac: MAC,
            ethertype: 0x800,
            payload: &packet,
        };
        ipv4::handle_ipv4(&frame, &ip);
    }
    assert_eq!(TCP_DELIVERIES.load(Ordering::Relaxed), 0);
    let packet = ipv4::Ipv4Packet::try_build(
        [127, 0, 0, 1],
        [127, 0, 0, 2],
        6,
        ipv4::DEFAULT_TTL,
        &[0; 20],
    )
    .unwrap();
    let ip = ipv4::Ipv4Packet::parse(&packet).unwrap();
    ipv4::handle_loopback_ipv4(&ip, &mut firewall::Pass::default());
    assert_eq!(
        TCP_DELIVERIES.load(Ordering::Relaxed),
        1,
        "trusted loopback remains deliverable"
    );
}

#[test]
fn delayed_ack_does_not_add_time_to_initial_or_renewed_lease() {
    let _guard = setup();
    PEER.lock().unwrap().lease_seconds = Some(60);
    ACK_DELAY.store(1_500_000_000, Ordering::Relaxed);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    assert_eq!(
        lease.expires_at,
        REQUEST_TIME.load(Ordering::Relaxed) + 60_000_000_000
    );
    CLOCK.store(lease.renew_at, Ordering::Relaxed);
    ACK_DELAY.store(200_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    let renewed = dhcp::lease(ETH0).unwrap();
    assert_eq!(
        renewed.expires_at,
        REQUEST_TIME.load(Ordering::Relaxed) + 60_000_000_000
    );
}

#[test]
fn a_bring_up_discover_is_answered_only_by_its_own_offer() {
    let mac = [0x02, 0, 0, 0, 0, 0x5a];
    let xid = 0x1234_5678;
    let discover = dhcp::discover_message(xid, mac);
    assert_eq!(discover[0], 1, "BOOTREQUEST");
    assert_eq!(&discover[4..8], &xid.to_be_bytes());
    assert_eq!(&discover[28..34], &mac);
    assert_eq!(
        &discover[236..243],
        &[99, 130, 83, 99, 53, 1, 1],
        "cookie, then DHCPDISCOVER"
    );
    assert!(
        !dhcp::is_offer(&discover, xid, mac),
        "a request is not a reply"
    );

    let mut offer = discover;
    offer[0] = 2;
    offer[242] = 2;
    assert!(dhcp::is_offer(&offer, xid, mac));
    assert!(!dhcp::is_offer(&offer, xid ^ 1, mac), "another transaction");
    assert!(
        !dhcp::is_offer(&offer, xid, [0x02, 0, 0, 0, 0, 0x5b]),
        "another client"
    );
    let mut ack = offer;
    ack[242] = 5;
    assert!(!dhcp::is_offer(&ack, xid, mac), "an ACK is not an offer");
}

#[test]
fn lost_first_discover_retransmits_after_four_seconds_and_acquires_lease() {
    let _guard = setup();
    PEER.lock().unwrap().drop_first_discover = true;
    let start = CLOCK.load(Ordering::Relaxed);
    let lease = dhcp::acquire(ETH0, MAC).expect("the second DISCOVER must complete DORA");
    let peer = PEER.lock().unwrap();
    let discovers: Vec<_> = peer
        .sent
        .iter()
        .filter(|(_, message)| message[242] == 1)
        .collect();
    assert_eq!(discovers.len(), 2);
    assert_eq!(&discovers[0].1[4..8], &discovers[1].1[4..8]);
    assert!(REQUEST_TIME.load(Ordering::Relaxed) - start >= 4_000_000_000);
    assert_eq!(lease.ip_addr, ADDRESS);
    assert_eq!(lease.nameservers[0], Some([192, 0, 2, 53]));
}

#[test]
fn procfs_marks_dhcp_policy_while_no_lease_is_usable() {
    let _guard = setup();
    CLOCK.store(u64::MAX, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, false);
    assert_eq!(proc_net::generate_pnp().unwrap(), "#PROTO: DHCP\n");
}

#[test]
fn unanswered_renewal_reaches_t2_and_expiry_without_losing_address_early() {
    let _guard = setup();
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    PEER.lock().unwrap().silent = true;
    CLOCK.store(lease.renew_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).unwrap().expires_at, lease.expires_at);
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, SERVER);
    CLOCK.store(lease.rebind_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, [255; 4]);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
    CLOCK.store(lease.expires_at - 1, Ordering::Relaxed);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
    CLOCK.store(lease.expires_at, Ordering::Relaxed);
    assert!(dhcp::lease(ETH0).is_none());
    dhcp::maintain(ETH0, MAC, false);
    assert!(dhcp::lease(ETH0).is_none());
}

#[test]
fn unanswered_reboot_retains_original_expiry_and_nak_invalidates_it() {
    let _guard = setup();
    let original = dhcp::acquire(ETH0, MAC).unwrap();
    dhcp::maintain(ETH0, MAC, false);
    PEER.lock().unwrap().silent = true;
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).unwrap().expires_at, original.expires_at);
    {
        let mut peer = PEER.lock().unwrap();
        peer.silent = false;
        peer.nak = true;
    }
    CLOCK.fetch_add(5_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert!(dhcp::lease(ETH0).is_none());
}

#[test]
fn request_wait_crossing_t2_does_not_postpone_broadcast_rebind() {
    let _guard = setup();
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    PEER.lock().unwrap().silent = true;
    CLOCK.store(lease.rebind_at - 500_000_000, Ordering::Relaxed);
    CLOCK_STEP.store(2_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, SERVER);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.last().unwrap().0, [255; 4]);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
}

#[test]
fn lease_expired_while_down_discovers_instead_of_rebooting_the_old_address() {
    let _guard = setup();
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    dhcp::maintain(ETH0, MAC, false);
    CLOCK.store(lease.expires_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, false);
    assert!(dhcp::lease(ETH0).is_none());
    PEER.lock().unwrap().sent.clear();
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);
    let peer = PEER.lock().unwrap();
    assert_eq!(peer.sent.len(), 2);
    assert_eq!(peer.sent[0].1[242], 1);
    assert_eq!(peer.sent[1].1[242], 3);
}

#[test]
fn reboot_retries_back_off_to_cap_then_wait_for_normal_renewal() {
    let _guard = setup();
    PEER.lock().unwrap().lease_seconds = Some(86_400);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    dhcp::maintain(ETH0, MAC, false);
    PEER.lock().unwrap().silent = true;
    let first = PEER.lock().unwrap().sent.len();
    dhcp::maintain(ETH0, MAC, true);
    let mut jitters = Vec::new();
    for base_seconds in [4, 8, 16, 32, 64, 64] {
        let count = PEER.lock().unwrap().sent.len();
        let previous = *PEER.lock().unwrap().sent_at.last().unwrap();
        let earliest = previous + (base_seconds - 1) * 1_000_000_000;
        CLOCK.store(earliest - 1, Ordering::Relaxed);
        dhcp::maintain(ETH0, MAC, true);
        assert_eq!(PEER.lock().unwrap().sent.len(), count);
        // Poll a deterministic clock through the allowed jitter window.
        for _ in 0..=21 {
            let latest = previous + (base_seconds + 1).min(64) * 1_000_000_000;
            CLOCK.store(
                (CLOCK.load(Ordering::Relaxed) + 100_000_000).min(latest),
                Ordering::Relaxed,
            );
            dhcp::maintain(ETH0, MAC, true);
            if PEER.lock().unwrap().sent.len() != count {
                break;
            }
        }
        let peer = PEER.lock().unwrap();
        assert_eq!(peer.sent.len(), count + 1);
        let spacing = peer.sent_at.last().unwrap() - previous;
        assert!(spacing >= (base_seconds - 1) * 1_000_000_000);
        assert!(spacing <= (base_seconds + 1).min(64) * 1_000_000_000);
        if base_seconds < 64 {
            jitters.push(spacing as i64 - base_seconds as i64 * 1_000_000_000);
        }
        assert_eq!(*peer.sources.last().unwrap(), [0; 4]);
    }
    assert!(
        jitters.windows(2).any(|pair| pair[0] != pair[1]),
        "retry jitter varies"
    );
    assert_eq!(PEER.lock().unwrap().sent.len(), first + 7);
    let retained = dhcp::lease(ETH0).unwrap();
    assert_eq!(retained.expires_at, lease.expires_at);
    CLOCK.store(lease.renew_at - 1, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    assert_eq!(PEER.lock().unwrap().sent.len(), first + 7);
    CLOCK.store(lease.renew_at, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    let peer = PEER.lock().unwrap();
    assert_eq!(peer.sent.last().unwrap().0, SERVER);
    assert_eq!(*peer.sources.last().unwrap(), ADDRESS);
}

#[test]
fn renew_and_rebind_retry_wait_at_least_sixty_seconds() {
    let _guard = setup();
    // With less than 120 seconds to T2/expiry, half the remaining
    // time must be rounded up to the 60-second retry minimum.
    PEER.lock().unwrap().lease_seconds = Some(800);
    let lease = dhcp::acquire(ETH0, MAC).unwrap();
    PEER.lock().unwrap().silent = true;
    CLOCK.store(lease.rebind_at - 100_000_000_000, Ordering::Relaxed);
    dhcp::maintain(ETH0, MAC, true);
    for state_start in [
        CLOCK.load(Ordering::Relaxed),
        lease.rebind_at + 1_000_000_000,
    ] {
        CLOCK.store(state_start + 59_000_000_000, Ordering::Relaxed);
        let count = PEER.lock().unwrap().sent.len();
        dhcp::maintain(ETH0, MAC, true);
        assert_eq!(PEER.lock().unwrap().sent.len(), count);
        CLOCK.store(state_start + 60_000_000_000, Ordering::Relaxed);
        dhcp::maintain(ETH0, MAC, true);
        assert_eq!(PEER.lock().unwrap().sent.len(), count + 1);
        if state_start < lease.rebind_at {
            CLOCK.store(lease.rebind_at, Ordering::Relaxed);
            dhcp::maintain(ETH0, MAC, true);
        }
    }
}

/// Two ports in one network, both left to DHCP: each asks with its own hardware
/// address and has a lease of its own, and the first keeps the default route.
#[test]
fn each_port_has_a_client_and_a_lease_of_its_own() {
    let _guard = setup();
    INTERFACES.lock().unwrap().set_ports(2);
    // The second port has no cable: that is nothing to the first.
    dhcp::maintain(ETH1, SECOND_MAC, false);
    assert_eq!((dhcp::next_turn(ETH1), dhcp::lease(ETH1).is_none()), (None, true));
    assert_eq!(dhcp::lease(ETH0).unwrap().ip_addr, ADDRESS);

    dhcp::maintain(ETH1, SECOND_MAC, true);
    assert_eq!(dhcp::lease(ETH1).unwrap().ip_addr, SECOND_ADDRESS);
    let far = [203, 0, 113, 1];
    assert_eq!(config().way([0; 4], far, None).map(|way| (way.link, way.source)), Some((ETH0, ADDRESS)));
    assert_eq!(config().way(SECOND_ADDRESS, far, None).map(|way| way.link), Some(ETH1));
    let pnp = proc_net::generate_pnp().unwrap();
    assert_eq!(pnp.matches("bootserver").count(), 1, "{pnp}");
    let text = dhcp::proc_dhcp().unwrap();
    let parts: Vec<_> = text.split("\n\n").collect();
    assert_eq!(parts.len(), 2);
    assert!(parts[0].starts_with("interface: eth0\n") && parts[0].contains("address: 192.0.2.10\n"), "{text}");
    assert!(parts[1].starts_with("interface: eth1\n") && parts[1].contains("address: 192.0.2.20\n"), "{text}");

    // What is asked of one port, the other does not do.
    dhcp::request(ETH1, dhcp::Request::Release);
    dhcp::maintain(ETH1, SECOND_MAC, true);
    assert_eq!((config().own().collect::<Vec<_>>(), dhcp::lease(ETH1).is_none()), (vec![ADDRESS], true));

    // A port that is left to nobody, without an address, configures no machine.
    dhcp::hold_static(ETH1);
    let nameless = proc_net::generate_pnp().unwrap();
    assert!(nameless.starts_with("#PROTO: DHCP\n"), "{nameless}");
    for request in [dhcp::Request::Renew, dhcp::Request::Release] {
        dhcp::request(ETH1, request);
        dhcp::maintain(ETH1, SECOND_MAC, true);
    }
    // With an address set by hand on the first, the network is up once either has what it
    // needs and a cable, and what a port without one told of comes last.
    set_by_hand(BY_HAND);
    dhcp::request(ETH1, dhcp::Request::Renew);
    *net::STATIC_NAMESERVER.lock().unwrap() = Some([10, 0, 2, 3]);
    let plugged = proc_net::generate_pnp().unwrap();
    *net::ports::UNPLUGGED.lock().unwrap() = Some(ETH0);
    let unplugged = proc_net::generate_pnp().unwrap();
    dhcp::maintain(ETH1, SECOND_MAC, true);
    let leased = proc_net::generate_pnp().unwrap();
    *net::ports::UNPLUGGED.lock().unwrap() = None;
    *net::STATIC_NAMESERVER.lock().unwrap() = None;
    dhcp::request(ETH1, dhcp::Request::Release);
    dhcp::maintain(ETH1, SECOND_MAC, true);
    INTERFACES.lock().unwrap().set_ports(1);
    assert_eq!(plugged, "#MANUAL\nnameserver 10.0.2.3\n");
    assert_eq!(unplugged, "#PROTO: DHCP\nnameserver 10.0.2.3\n");
    assert!(leased.starts_with("#PROTO: DHCP\nnameserver 192.0.2.53\n"), "{leased}");
    assert!(leased.contains("bootserver ") && leased.ends_with("nameserver 10.0.2.3\n"), "{leased}");
}
