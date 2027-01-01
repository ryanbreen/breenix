// TCP and device consumers use the rest of the packet API in the kernel.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/packet.rs"]
mod packet;

#[path = "tcp_receive_checks.rs"]
mod tcp;

// The kernel's ARP and Ethernet code, with the network module's device,
// configuration and pending-packet hooks below standing in for `net/mod.rs`.
// Cache management and the frame parser are used by the kernel's receive path.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/arp.rs"]
pub mod arp;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/ethernet.rs"]
pub mod ethernet;
/// Nobody listens on rtnetlink(7)'s groups here.
mod notices {
    pub fn changed() {}
}

// The kernel uses the rest of these from its packet paths and ioctls.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/interface.rs"]
pub mod interface;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/netdevice.rs"]
mod netdevice;

/// A machine whose only port is `eth0`, with this device behind it.
const fn only(device: netdevice::Device) -> netdevice::Devices {
    let mut devices = [netdevice::Device { mac: None, carrier: false }; interface::MAX_PORTS];
    devices[0] = device;
    netdevice::Devices(devices)
}
#[allow(dead_code)] // The kernel starts the ARP table with its heading.
#[path = "../../../kernel/src/net/config_rows.rs"]
mod config_rows;
#[allow(dead_code)] // The protocols count through the rest.
#[path = "../../../kernel/src/net/counters.rs"]
mod counters;
#[path = "interface_checks.rs"]
mod interface_checks;
#[path = "route_checks.rs"]
mod route_checks;
#[path = "tunnel_checks.rs"]
mod tunnel_checks;
#[path = "../../../kernel/src/net/lacp.rs"]
mod lacp;
#[allow(dead_code)] // netlink and /proc read the rest.
#[path = "../../../kernel/src/net/bonding.rs"]
mod bonding;
#[path = "bond_checks.rs"]
mod bond_checks;
#[allow(dead_code)] // IP output sets Don't Fragment itself.
#[path = "../../../kernel/src/net/fragment.rs"]
mod fragment;
#[path = "../../../kernel/src/net/pmtu.rs"]
mod pmtu;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/ip.rs"]
pub mod ip;
/// What the path MTUs and their addresses read of IPv6's.
mod ipv6 {
    pub const MIN_MTU: usize = 1280;
    pub type Addr = [u8; 16];
}
#[allow(dead_code)] // The packet sockets use the rest.
#[path = "../../../kernel/src/net/link_layer.rs"]
mod link_layer;
#[path = "link_needs_checks.rs"]
mod link_needs_checks;
#[path = "../../../kernel/src/socket/filter.rs"]
mod filter;
#[path = "filter_checks.rs"]
mod filter_checks;

#[path = "arp_checks.rs"]
mod arp_checks;

pub const HOST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
pub const HOST_IP: [u8; 4] = [10, 0, 2, 15];

/// A second address, on a network of its own.
pub const ALIAS_IP: [u8; 4] = [198, 51, 100, 7];

/// `eth0`'s MTU, for a check to lower.
pub static MTU: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1500);

pub fn config() -> interface::NetConfig {
    let mut table = interface::Table::new();
    table.set_static(interface::Link::Ethernet(0), HOST_IP, [255, 255, 255, 0], [10, 0, 2, 2]).unwrap();
    table.set_address(&interface::name("eth0:1"), ALIAS_IP).unwrap();
    table.set_mtu(&interface::name("eth0"), MTU.load(core::sync::atomic::Ordering::Relaxed)).unwrap();
    table.config(|| 0)
}

pub fn link_mac(_: interface::Link) -> Option<[u8; 6]> {
    Some(HOST_MAC)
}

/// The frames handed to the device, kept without allocating so a check can
/// refuse the heap around the code that transmits them.
pub static TRANSMITTED: spin::Mutex<(usize, [u8; 64])> = spin::Mutex::new((0, [0; 64]));

pub fn transmit_frame(_: interface::Link, data: &[u8]) -> Result<(), &'static str> {
    let mut sent = TRANSMITTED.lock();
    sent.0 += 1;
    let len = data.len().min(sent.1.len());
    sent.1 = [0; 64];
    sent.1[..len].copy_from_slice(&data[..len]);
    Ok(())
}

pub fn net_lock_guard() {}

// The kernel's pending-ARP queue, sending through `send_ethernet` below.
#[path = "../../../kernel/src/net/arp_pending.rs"]
mod arp_pending;
pub(crate) use arp_pending::flush_arp_pending_packets;
#[allow(dead_code)] // `ndisc.rs` uses the rest.
#[path = "../../../kernel/src/net/neighbors.rs"]
mod neighbors;

#[path = "neighbors_checks.rs"]
mod neighbors_checks;
#[path = "arp_pending_checks.rs"]
mod arp_pending_checks;

mod firewall {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Seen {}
}
/// As much of a packet as an error about it is told by.
mod ipv4 {
    pub const PROTOCOL_TCP: u8 = 6;
    pub struct Ipv4Packet {
        pub src_ip: [u8; 4],
    }
    impl Ipv4Packet {
        pub fn parse_prefix(quote: &[u8], _: usize) -> Option<Self> {
            Some(Self { src_ip: quote.get(12..16)?.try_into().ok()? })
        }
    }
}
/// The errors that senders of waiting packets are told of.
mod icmp {
    pub const ICMP_DEST_UNREACHABLE: u8 = 3;
    pub const HOST_UNREACHABLE: u8 = 1;
    pub static TOLD: spin::Mutex<Vec<([u8; 4], (u8, u8))>> = spin::Mutex::new(Vec::new());
    pub fn tell(ip: &super::ipv4::Ipv4Packet, _: [u8; 4], kind: (u8, u8), _: u32, _: Option<super::firewall::Seen>, _: bool) {
        TOLD.lock().push((ip.src_ip, kind));
    }
}
mod nd_timer {
    pub fn note(_: Option<u64>) {}
}
pub fn monotonic_ns() -> u64 {
    crate::time::get_monotonic_time() * 1_000_000
}
pub fn send_ipv4_to(_: interface::Link, mac: &[u8; 6], packet: &[u8], _foreign: bool) -> Result<(), &'static str> {
    send_ethernet(mac, ethernet::ETHERTYPE_IPV4, packet)
}

#[derive(Debug, PartialEq)]
pub enum TxError {
    NoHost,
    NoBufs,
}

/// The loopback queue's byte charge, which only loopback delivery may change.
pub static LOOPBACK_QUEUE_BYTES: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Build the frame on the heap and hand it to the device, as the kernel does.
pub fn send_ethernet(dst_mac: &[u8; 6], ethertype: u16, payload: &[u8]) -> Result<(), &'static str> {
    let frame = ethernet::EthernetFrame::build(&HOST_MAC, dst_mac, ethertype, payload)
        .map_err(|_| "No buffer space available")?;
    transmit_frame(interface::Link::Ethernet(0), &frame)
}

/// The one address that this host answers for; udp-host-tests checks which it does.
pub mod proxies {
    pub static FOR: spin::Mutex<[u8; 4]> = spin::Mutex::new([0; 4]);
    pub fn answers4(_: &super::interface::NetConfig, _: super::interface::Link, _: [u8; 4], ip: [u8; 4]) -> bool {
        ip == *FOR.lock()
    }
}

pub mod dhcp {
    pub fn observe_arp(_: super::interface::Link, _: [u8; 6], _: [u8; 4], _: [u8; 4]) {}
}
