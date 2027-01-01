//! Network stack for Breenix
//!
//! Implements a minimal network stack with:
//! - Ethernet frame parsing and construction
//! - ARP for IPv4 address resolution
//! - IPv4 packet handling
//! - ICMP echo (ping) request/reply
//! - IPv6 for `::1` and a link-local address, with ICMPv6 and UDP

extern crate alloc;

pub mod arp;
mod arp_pending;
pub(crate) mod bond;
pub(crate) mod bonding;
pub(crate) use arp_pending::flush_arp_pending_packets;
mod config_rows;
pub mod control;
pub mod counters;
pub mod dhcp;
mod dhcp6;
#[cfg(target_arch = "x86_64")]
pub(crate) mod dns_probe;
pub mod ethernet;
pub mod ethtool;
pub(crate) mod firewall;
pub(crate) mod flow;
mod domain;
pub(crate) mod forward;
mod fragment;
mod fragment6;
pub(crate) mod parts;
mod reassembly;
pub mod genetlink;
pub mod taskstats;
pub mod icmp;
pub(crate) mod icmpv6;
pub mod inet6;
pub mod interface;
mod lacp;
pub(crate) mod igmp;
pub(crate) mod ip;
pub(crate) mod ip_options;
pub mod ipv4;
pub(crate) mod ipv6;
pub mod mii;
mod mld;
pub mod link_layer;
pub(crate) mod loopback_pump;
/// The judgment of the boot test `loopback_pump_does_not_busy_spin`.
#[cfg(any(feature = "boot_tests", feature = "btrt"))]
pub mod loopback_pump_window;
mod nd_timer;
pub mod neighbors;
mod ndisc;
pub mod netdevice;
pub mod diag;
pub mod netlink;
pub mod notices;
mod own6;
pub(crate) mod packet;
pub mod pmtu;
pub(crate) mod ports;
mod proxies;
mod router6;
pub mod rtnetlink;
pub mod sock_diag;
mod rx_claim;
mod rx_poll;

// TCP and UDP protocol implementations - architecture-independent
// The socket syscall layer handles arch-specific details
pub(crate) mod socket_rows;
pub mod tcp;
pub(crate) mod tcp_ident;
pub(crate) mod tunnel;
pub mod udp;

pub use loopback_pump::{
    init_loopback_pump, loopback_pump_passes, loopback_pump_rearms, loopback_pump_tid,
    loopback_pump_wake_already_awake, loopback_pump_wake_rejected, loopback_pump_wakes,
};
pub use nd_timer::init as init_neighbor_discovery;
pub use rx_poll::init_rx_poll;
pub(crate) use rx_poll::wake_dhcp_worker;

use alloc::{sync::Arc, vec::Vec};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

use counters::Mib;
use firewall::{Goes, Journey, Pass, Stopped};
use crate::drivers::virtio::net_offload::{OffloadError, TxOffload};
pub use interface::NetConfig;
use interface::{Toward, Way, Wish};
use ipv4::Fields;

#[cfg(target_arch = "aarch64")]
use crate::drivers::e1000;
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::net_mmio;
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::net_pci;

use crate::task::deferred_work::{set_deferred_handler, DeferredKind};


/// Per-context exclusion for the network tables.
///
/// This guard protects `TCP_CONNECTIONS`, `TCP_LISTENERS`, `ARP_CACHE`,
/// `INTERFACES`, `LOOPBACK_QUEUE`, and
/// `CURRENT_PACKET_SRC_MAC` from same-CPU re-entry. On
/// x86_64 it disables bottom halves rather than clearing IF: the hardirq handlers
/// do not touch these tables, while e1000 hardirq handling only raises NetRx and
/// the NetRx softirq is the sole interrupt-context table user.
/// claim-lint:ok: the protected statics are enumerated from source by tests/net_lock_structure.rs
#[must_use = "bind the guard as `let _guard = net_lock_guard();` so it remains active"]
pub(crate) struct NetLockGuard {
    #[cfg(target_arch = "x86_64")]
    bh_disabled: bool,
    #[cfg(target_arch = "aarch64")]
    saved_daif: u64,
    _not_send_or_sync: PhantomData<*const ()>,
}

#[inline(always)]
pub(crate) fn net_lock_guard() -> NetLockGuard {
    #[cfg(target_arch = "x86_64")]
    {
        let bh_disabled = crate::per_cpu::is_initialized();
        if bh_disabled {
            crate::per_cpu::deferred_hold();
        }
        NetLockGuard {
            bh_disabled,
            _not_send_or_sync: PhantomData,
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        let saved_daif: u64;
        unsafe {
            core::arch::asm!("mrs {}, daif", out(reg) saved_daif, options(nomem, nostack));
            core::arch::asm!("msr daifset, #2", options(nomem, nostack));
        }
        crate::arch_impl::aarch64::irq_mask_account::opened();
        NetLockGuard {
            saved_daif,
            _not_send_or_sync: PhantomData,
        }
    }
}

impl Drop for NetLockGuard {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if self.bh_disabled {
            crate::per_cpu::deferred_release();
            // An interrupt that came during the hold left its work to this
            // release. While the CPU still holds something, which may be a lock
            // that work wants, the release of the last hold runs it instead.
            if crate::per_cpu::context_count() == 0 && crate::per_cpu::deferred_pending() != 0 {
                run_work_left_by_interrupts();
            }
        }

        #[cfg(target_arch = "aarch64")]
        {
            crate::arch_impl::aarch64::irq_mask_account::restoring(self.saved_daif);
            // SAFETY: writes back the interrupt masks that the guard found. The
            // compiler may not move the memory accesses of the guarded code
            // past it, so the block does not claim `nomem`.
            unsafe { core::arch::asm!("msr daif, {}", in(reg) self.saved_daif, options(nostack, preserves_flags)) };
        }
    }
}

/// Run the deferred work posted on this CPU, which holds nothing. As at the
/// other releases (`per_cpu`), interrupts stay masked meanwhile: a handler
/// takes the locks of that work, and they do not mask interrupts.
#[cfg(target_arch = "x86_64")]
#[cold]
fn run_work_left_by_interrupts() {
    crate::arch_without_interrupts(|| {
        crate::task::deferred_work::run_deferred();
    });
}

/// Re-entrancy guard for process_rx() on aarch64. Prevents nested RX drains
/// when interrupt-driven NetRx preempts another RX processing context.
#[cfg(target_arch = "aarch64")]
static RX_PROCESSING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// ARM64: a drain was asked for since the present one began. Who asks sets it
/// before it tries `RX_PROCESSING`, and who drains reads it after it has let go,
/// so one of the two always sees the other, and no frame waits for the next
/// interrupt.
#[cfg(target_arch = "aarch64")]
static RX_PENDING_WHILE_PROCESSING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Logging macros that work on both architectures
#[cfg(target_arch = "x86_64")]
macro_rules! net_log {
    ($($arg:tt)*) => { log::info!($($arg)*) };
}

#[cfg(target_arch = "aarch64")]
macro_rules! net_log {
    ($($arg:tt)*) => { crate::serial_println!($($arg)*) };
}

// Driver abstraction functions

/// Whether the port `link` is up (netdevice(7) IFF_UP).
pub(crate) fn ethernet_up(link: interface::Link) -> bool {
    ports::is_up(link)
}

/// Whether packets from `src` to `dst` have a hardware address to go to.
fn resolved(src: [u8; 4], dst: [u8; 4], wish: impl Into<Wish>) -> bool {
    match with_config(|cfg| cfg.way(src, dst, wish)) {
        Some(Way { link, toward: Toward::Next(hop), .. }) => neighbor_mac(link, &hop, false).is_some(),
        _ => false,
    }
}

/// TCP's packets from `src` to `dst`, another host, seem to get lost. The neighbor on their
/// way may have another hardware address by now, so it is asked (RFC 1122 section 2.3.2.1).
pub(super) fn doubt(src: ip::Ip, dst: ip::Ip, wish: Wish) {
    let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) else {
        return inet6::doubt(&src.as_v6(), &dst.as_v6(), wish);
    };
    if let Some(Way { link, toward: Toward::Next(hop), .. }) = with_config(|cfg| cfg.way(src, dst, wish)) {
        arp::doubt(link, &hop);
    }
}

/// The hardware address of `ip`, a neighbor on `link`, once it is known, for a packet of a
/// socket or not (`asked`). The other end of a TUN has none, and 0 stands for it.
fn neighbor_mac(link: interface::Link, ip: &[u8; 4], asked: bool) -> Option<[u8; 6]> {
    let points = matches!(link, interface::Link::Tunnel(_)) && with_config(|cfg| cfg.points(link));
    if points { Some([0; 6]) } else { arp::lookup(link, ip, asked) }
}


/// The hardware address that `link`'s frames are from. None for an interface that
/// has no frames, or is not up.
pub(crate) fn link_mac(link: interface::Link) -> Option<[u8; 6]> {
    match link {
        interface::Link::Loopback => None,
        // A port of the bond has the bond's.
        interface::Link::Ethernet(_) if ports::is_bonded(link) => bond::mac(),
        interface::Link::Ethernet(_) => ports::mac(link),
        interface::Link::Tunnel(index) => {
            config().tunnel(index).filter(|tunnel| tunnel.kind == interface::Kind::Tap).map(|tunnel| tunnel.mac)
        }
    }
}

/// The interface with this index, as sockets name one.
pub(crate) fn link_of(index: i32) -> Option<interface::Link> {
    control::names().link(index)
}

/// Transmit an Ethernet frame of the stack's by `link`.
fn transmit_frame(link: interface::Link, frame: &[u8]) -> Result<(), &'static str> {
    match link {
        interface::Link::Ethernet(_) => send_frame(link, frame, None),
        _ => tunnel::send(link, frame, None),
    }
}

/// Transmit `frame` by the port `link`; the packet socket `sender` built it, and
/// the others see it go (packet(7)).
pub(crate) fn packet_transmit(
    link: interface::Link,
    frame: &[u8],
    sender: &crate::socket::object::Socket,
) -> Result<(), &'static str> {
    send_frame(link, frame, Some(sender))
}

/// Transmit a raw Ethernet frame by the port `link`; packet sockets see it go.
fn send_frame(
    link: interface::Link,
    data: &[u8],
    sender: Option<&crate::socket::object::Socket>,
) -> Result<(), &'static str> {
    if !ethernet_up(link) {
        return Err("interface down");
    }
    let sent = ports::transmit(link, data);
    count_sent(link, data.len(), sent.is_ok());
    if sent.is_ok() {
        crate::socket::packet::tap(link, data, true, sender);
    }
    sent
}

/// Count a frame that a port's device took, or refused.
fn count_sent(link: interface::Link, bytes: usize, taken: bool) {
    if let Some(traffic) = ports::traffic(link) {
        traffic.sent(bytes, taken);
    }
}

/// Whether the device by which a TCP segment from `src` to `dst`, another host, leaves has
/// no room for it. `ports` is its first four bytes. A true answer turns false before the
/// next `tcp::drain_deferred_tx`.
pub(super) fn is_full(src: ip::Ip, dst: ip::Ip, ports: [u8; 4], wish: Wish) -> bool {
    if !ports::any_full() {
        return false;
    }
    let link = link_toward(src, dst, wish);
    if ports::card(link) != Some(ports::Card::Bond) {
        return ports::is_full(link);
    }
    let mut frame = [0; ethernet::ETHERNET_HEADER_SIZE + ipv6::HEADER_SIZE + 4];
    let (head, packet) = frame.split_at_mut(ethernet::ETHERNET_HEADER_SIZE);
    let (kind, size) = if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        packet[0] = 0x45;
        packet[9] = ipv4::PROTOCOL_TCP;
        packet[12..16].copy_from_slice(&src);
        packet[16..20].copy_from_slice(&dst);
        (ethernet::ETHERTYPE_IPV4, ipv4::IPV4_HEADER_MIN_SIZE)
    } else {
        packet[6] = ipv6::TCP;
        packet[8..24].copy_from_slice(&src.as_v6());
        packet[24..40].copy_from_slice(&dst.as_v6());
        (ethernet::ETHERTYPE_IPV6, ipv6::HEADER_SIZE)
    };
    head[12..].copy_from_slice(&kind.to_be_bytes());
    packet[size..size + 4].copy_from_slice(&ports);
    bond::is_full(&frame)
}

/// The addressing of an interface that does not use DHCP.
struct StaticConfig {
    ip_addr: [u8; 4],
    subnet_mask: [u8; 4],
    gateway: [u8; 4],
    /// The network's own name server.
    nameserver: [u8; 4],
}

/// The name server of the static addressing in use, 0 without one.
static STATIC_NAMESERVER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The name server that comes with an address set at boot.
pub fn static_nameserver() -> Option<[u8; 4]> {
    let server = STATIC_NAMESERVER.load(core::sync::atomic::Ordering::Relaxed);
    (server != 0).then_some(server.to_be_bytes())
}

/// Default network configuration for QEMU user-mode networking (SLIRP)
/// QEMU's default user-mode network uses 10.0.2.0/24 with gateway at 10.0.2.2
#[cfg(not(feature = "vmnet"))]
const DEFAULT_CONFIG: StaticConfig = StaticConfig {
    ip_addr: [10, 0, 2, 15], // Guest IP
    subnet_mask: [255, 255, 255, 0],
    gateway: [10, 0, 2, 2], // QEMU gateway
    nameserver: [10, 0, 2, 3],
};

/// Network configuration for macOS vmnet/bridge networking
/// socket_vmnet daemon uses 192.168.105.x (configured via --vmnet-gateway in plist)
/// The daemon runs DHCP but we use static IP to avoid waiting for DHCP
#[cfg(feature = "vmnet")]
const DEFAULT_CONFIG: StaticConfig = StaticConfig {
    ip_addr: [192, 168, 105, 100], // Static guest IP (avoiding DHCP conflicts)
    subnet_mask: [255, 255, 255, 0],
    gateway: [192, 168, 105, 1], // vmnet gateway (socket_vmnet default)
    nameserver: [192, 168, 105, 1],
};

/// Network configuration for Parallels Desktop shared networking (NAT)
/// Parallels shared network uses 10.211.55.x with gateway at 10.211.55.1
#[cfg(target_arch = "aarch64")]
const PARALLELS_CONFIG: StaticConfig = StaticConfig {
    ip_addr: [10, 211, 55, 100], // Static guest IP (avoiding DHCP conflicts)
    subnet_mask: [255, 255, 255, 0],
    gateway: [10, 211, 55, 1], // Parallels shared network gateway
    nameserver: [10, 211, 55, 1],
};

/// The interfaces, their addresses, and the routes. No other lock is taken
/// while this one is held, but a tunnel device's queue's (`tunnel.rs`).
static INTERFACES: Mutex<interface::Table> = Mutex::new(interface::Table::new());

/// Make each port's device receive multicast frames to any group while its
/// multicast list (SIOCADDMULTI, netdevice(7)) has a group, a socket is in an
/// IPv4 group there, IPv6 is on, or a packet socket asks for them, and to no
/// group otherwise; `takes_frame` then picks. It receives frames for other
/// hosts while a packet socket asks for those (packet(7) PACKET_MR_PROMISC). The
/// BCM5720, e1000, and RTL8139 filter in hardware; the virtio device filters only
/// with VIRTIO_NET_F_CTRL_RX, which this driver does not negotiate, and then on a
/// best-effort basis (virtio 1.2 section 5.1.6.5.1), so it passes what it
/// passes. Each caller applies the state
/// it read and reads again, so concurrent changes end at the list's state.
pub(crate) fn apply_multicast_filter() {
    ports::links().for_each(apply_multicast_filter_on);
}

fn apply_multicast_filter_on(link: interface::Link) {
    let wanted = || {
        // What a port of the bond receives is for the bond's address and groups.
        let bonded = ports::is_bonded(link);
        let _guard = net_lock_guard();
        let table = INTERFACES.lock();
        let (groups, promiscuous) = crate::socket::packet::asks(link);
        let groups = bonded || groups || !table.multicast(link).is_empty() || inet6::is_on(link) || igmp::on(link);
        (groups, promiscuous || bonded && ports::mac(link) != bond::mac())
    };
    let (mut all, mut promiscuous) = wanted();
    loop {
        ports::set_receive_filter(link, all, promiscuous);
        let now = wanted();
        if now == (all, promiscuous) {
            return;
        }
        (all, promiscuous) = now;
    }
}

/// Whether the port `link` takes a frame to `mac`: one to a multicast group only
/// while SIOCADDMULTI, IPv4, or IPv6 has it receive that group.
pub(crate) fn passes_multicast(link: interface::Link, mac: &[u8; 6]) -> bool {
    if link_layer::passes_multicast_list(mac, &[]) || inet6::listens(link, mac) || igmp::listens(link, mac) {
        return true;
    }
    let _guard = net_lock_guard();
    let table = INTERFACES.lock();
    link_layer::passes_multicast_list(mac, table.multicast(link))
}

/// Whether the stack takes a frame to `mac` that the port `link` received: not one
/// for another host, or for another port of this one, which would take it twice. The
/// device passes those while a packet socket has it do so, and a virtio one always.
fn takes_frame(link: interface::Link, mac: &[u8; 6]) -> bool {
    let other = mac[0] & 1 == 0 && ports::mac(link) != Some(*mac);
    !other && passes_multicast(link, mac)
}

/// Give the first port an address that no DHCP server has a say in.
fn configure_static(config: &StaticConfig) {
    let guard = net_lock_guard();
    let link = interface::Link::FIRST;
    let set = INTERFACES.lock().set_static(link, config.ip_addr, config.subnet_mask, config.gateway);
    drop(guard);
    if let Err(error) = set {
        log::warn!("[net] eth0 did not take its fixed address: errno {error}");
    }
    let server = u32::from_be_bytes(config.nameserver);
    STATIC_NAMESERVER.store(server, core::sync::atomic::Ordering::Relaxed);
}

/// Configure the port `link` from its DHCP client's lease, or take the lease's
/// address and routes away. False when `lease` is refused, because the client was
/// stopped meanwhile (the administrator released it or set an address) or the
/// table has no room.
/// `link_returned` brings back the lease's routes, those deleted by hand too.
pub(crate) fn configure_lease(link: interface::Link, lease: Option<&dhcp::Lease>, link_returned: bool) -> bool {
    let guard = net_lock_guard();
    let mut table = INTERFACES.lock();
    match lease {
        Some(_) if dhcp::held(link) => return false,
        Some(lease) => {
            if table.set_lease(link, lease.configuration(), link_returned).is_err() {
                return false;
            }
        }
        None => table.clear_lease(link),
    }
    drop(table);
    drop(guard);
    notices::changed();
    true
}

/// Bound both payload storage and metadata, including minimum-size IP packets.
const MAX_LOOPBACK_QUEUE_BYTES: usize = 1024 * 1024;
const MAX_DRAIN_ROUNDS: usize = 16;
/// The drains, on any processor, that `drain_loopback_queue` waits for.
const MAX_SYSCALL_DRAINS: u64 = 64;

/// Loopback packet queue for deferred delivery
/// Packets sent to our own IP are queued here and delivered after the sender releases locks
struct LoopbackPacket {
    /// Raw IP packet data
    data: Vec<u8>,
    /// The interface it is received on: `lo`, a tunnel device, or another for
    /// this host's copy of a broadcast it sent there.
    link: interface::Link,
    /// The tunnel device that it came in by, whose program wrote it: a TAP's is a whole
    /// frame.
    wire: Option<Arc<tunnel::Device>>,
    /// What packet sockets are to see of it, until they have.
    looped: Option<crate::socket::packet::Looped>,
    /// What the firewall has said of it.
    pass: Pass,
    /// Monotonic timer tick at which this packet entered the queue.
    ///
    /// Delivery latency is the quantity #636 is about, so the queue carries the
    /// only timestamp from which it can be computed without a test harness.
    ///
    /// Ticks, not milliseconds, and read from `crate::time::get_ticks()` for
    /// that reason: on x86_64 the PIT runs at 200 Hz, so one tick is five
    /// milliseconds there and one millisecond on aarch64. Residency is
    /// reported in ticks and converted by the reader.
    ///
    /// #767 scaled `get_monotonic_time()` to real milliseconds. This field and
    /// its threshold are named in ticks and are read against the raw counter
    /// so that the number this queue reports keeps the meaning it had.
    queued_at_tick: u64,
}

impl Drop for LoopbackPacket {
    fn drop(&mut self) {
        loopback_work_done();
    }
}

static LOOPBACK_QUEUE: Mutex<Vec<LoopbackPacket>> = Mutex::new(Vec::new());
/// Taken loopback packets whose delivery has to be offered again, oldest first.
///
/// A packet comes back here when a receive structure it needs was held on
/// another CPU (`ipv4::Handled::Retry`): the UDP port registry is only ever
/// try-locked on receive, and losing the packet for that would turn a held
/// lock into a lost datagram. Only the drain guard's holder takes from or
/// returns to this, and it takes from here before `LOOPBACK_QUEUE`, so a
/// returned packet keeps its place ahead of everything queued after it.
static LOOPBACK_RETRY: Mutex<Vec<LoopbackPacket>> = Mutex::new(Vec::new());
static LOOPBACK_RETRY_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Loopback work not yet finished: queued or in-delivery loopback packets and
/// deferred TCP segments taken but not yet sent.
///
/// A packet or segment is counted when it is queued and uncounted when it is
/// dropped, after its delivery or send. Whatever handling it produces is queued,
/// and so counted, before that drop, so the count reaches zero only once the
/// whole chain a packet starts has been delivered. A single read of zero is
/// therefore quiescence; reading the queue depth and the delivery owner one
/// after the other is not, since a context between the two can queue work and
/// let go.
static LOOPBACK_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
/// Loopback packets or segments ever queued. Counted with
/// `LOOPBACK_IN_FLIGHT`, under the queue lock and before the depth store
/// publishes the packet, so it moves before anything can see the packet. The
/// softirq raise (`LOOPBACK_SOFTIRQ_RAISES`) comes only after the lock drops.
static LOOPBACK_WORK_QUEUED_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Single-writer-under-lock atomic mirror of `LOOPBACK_QUEUE.len()`.
/// Writers publish the new length immediately after each queue mutation.
static LOOPBACK_QUEUE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LOOPBACK_QUEUE_DEPTH: AtomicUsize = AtomicUsize::new(0);
static LOOPBACK_DRAIN_TICKET: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_OWNER: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_CONTENDED: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_COMPLETED: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DROPPED_FULL: AtomicU64 = AtomicU64::new(0);
/// Drains that returned packets to `LOOPBACK_RETRY`.
static LOOPBACK_DELIVERY_RETRIES: AtomicU64 = AtomicU64::new(0);
static IDLE_LOOPBACK_DRAIN_CALLS: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_PUMP_REARM_FROM_SCHED: AtomicU64 = AtomicU64::new(0);
/// Longest observed queue-to-delivery latency of a loopback packet, in ticks.
static LOOPBACK_MAX_RESIDENCY_TICKS: AtomicU64 = AtomicU64::new(0);
/// Deliveries whose residency exceeded `LOOPBACK_SLOW_DELIVERY_TICKS`.
static LOOPBACK_SLOW_DELIVERIES: AtomicU64 = AtomicU64::new(0);
/// Slow deliveries that have already emitted their census line.
static LOOPBACK_SLOW_REPORTS: AtomicU64 = AtomicU64::new(0);
/// Softirq drains that found the queue non-empty on entry.
static LOOPBACK_SOFTIRQ_DRAINS: AtomicU64 = AtomicU64::new(0);
/// Enqueues that raised the NetRx softirq to own their own delivery.
static LOOPBACK_SOFTIRQ_RAISES: AtomicU64 = AtomicU64::new(0);
/// Residency above which a delivery is reported rather than merely counted.
///
/// This is a diagnostic threshold, not a test bound: nothing fails because of
/// it, it only decides when the census line is emitted.
const LOOPBACK_SLOW_DELIVERY_TICKS: u64 = 50;
/// Number of slow deliveries that emit a census line before reporting goes
/// quiet, so a sustained stall cannot flood the serial line.
const LOOPBACK_SLOW_REPORT_LIMIT: u64 = 8;

/// Which context performed a drain, for slow-delivery attribution.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopbackDrainSource {
    Pump,
    Syscall,
    Idle,
    Softirq,
}

impl LoopbackDrainSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pump => "pump",
            Self::Syscall => "syscall",
            Self::Idle => "idle",
            Self::Softirq => "softirq",
        }
    }
}

pub fn loopback_max_residency_ticks() -> u64 {
    LOOPBACK_MAX_RESIDENCY_TICKS.load(Ordering::Relaxed)
}

pub fn loopback_softirq_drains() -> u64 {
    LOOPBACK_SOFTIRQ_DRAINS.load(Ordering::Relaxed)
}

pub fn loopback_softirq_raises() -> u64 {
    LOOPBACK_SOFTIRQ_RAISES.load(Ordering::Relaxed)
}

/// Have the NetRx softirq deliver the loopback queue, should nobody do so first.
///
/// This is the enqueue's own kick, and the one that does not depend on any
/// scheduling decision: the work runs at the end of the next interrupt on this
/// CPU or of the system call that posted it, whichever comes first
/// (`deferred_work`). A sender that delivers its packets before that takes it
/// back (`drain_loopback_queue`).
#[inline]
pub(crate) fn kick_loopback_delivery() {
    LOOPBACK_SOFTIRQ_RAISES.fetch_add(1, Ordering::Relaxed);
    crate::task::deferred_work::withdrawable(|| {
        crate::task::deferred_work::post_deferred(DeferredKind::NetRx)
    });
}

/// Whether what the running context has queued is delivered without the pump
/// (DEV-780). Two kinds of sender see to that themselves:
///
/// * Deferred work: the kick posted its next run, which comes before it ends.
/// * A program's system call: it delivers the queue, as a rule at once. If it
///   stops early, its way back to the program runs the kick's work
///   (`preemption_release`), and if it sleeps or ends instead, `schedule` finds
///   that work posted and wakes the pump.
///
/// Nobody else has an end that runs the work: a kernel thread can go on for as
/// long as it likes, with interrupts masked or not, and an interrupt handler may
/// have come in on top of it.
#[inline]
fn sender_delivers() -> bool {
    use crate::arch_impl::context_count::{DEFERRED_RUNNING, INTERRUPT_MASK, NMI};

    // A preemptible call must not be moved while it reads its CPU's words.
    crate::arch_without_interrupts(|| {
        let count = crate::per_cpu::context_count();
        count & (INTERRUPT_MASK | NMI) == 0
            && (count & DEFERRED_RUNNING != 0 || crate::task::thread::current_in_syscall())
    })
}

/// True when this CPU is still to deliver what a thread queued on it. Packets
/// that wait while another CPU is to deliver them are no business of this one.
#[inline]
pub(crate) fn loopback_delivery_is_due_here() -> bool {
    crate::task::deferred_work::deferred_pending(DeferredKind::NetRx)
}

/// Wake the pump for packets that the caller leaves in the queue.
fn leave_rest_to_pump() {
    if loopback_queue_has_work() {
        crate::net::loopback_pump::wake_loopback_pump();
    }
}

pub fn loopback_slow_deliveries() -> u64 {
    LOOPBACK_SLOW_DELIVERIES.load(Ordering::Relaxed)
}

/// Record one packet's queue-to-delivery latency and report the outliers.
fn note_loopback_residency(queued_at_tick: u64, source: LoopbackDrainSource) {
    let now_tick = crate::time::get_ticks();
    let residency_ticks = now_tick.saturating_sub(queued_at_tick);

    LOOPBACK_MAX_RESIDENCY_TICKS.fetch_max(residency_ticks, Ordering::Relaxed);
    if residency_ticks <= LOOPBACK_SLOW_DELIVERY_TICKS {
        return;
    }

    LOOPBACK_SLOW_DELIVERIES.fetch_add(1, Ordering::Relaxed);
    if LOOPBACK_SLOW_REPORTS.fetch_add(1, Ordering::Relaxed) >= LOOPBACK_SLOW_REPORT_LIMIT {
        return;
    }

    crate::serial_println!(
        "LOOPBACK_SLOW_DELIVERY: residency_ticks={} source={} slow={}",
        residency_ticks,
        source.as_str(),
        LOOPBACK_SLOW_DELIVERIES.load(Ordering::Relaxed),
    );
    dump_loopback_state();
}

struct LoopbackDrainGuard {
    owner: u64,
}

impl LoopbackDrainGuard {
    fn acquire() -> Option<Self> {
        let owner = LOOPBACK_DRAIN_TICKET.fetch_add(1, Ordering::Relaxed) + 1;

        match LOOPBACK_DRAIN_OWNER.compare_exchange(0, owner, Ordering::Acquire, Ordering::Relaxed)
        {
            Ok(_) => Some(Self { owner }),
            Err(_) => {
                LOOPBACK_DRAIN_CONTENDED.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
}

impl Drop for LoopbackDrainGuard {
    fn drop(&mut self) {
        LOOPBACK_DRAIN_COMPLETED.fetch_add(1, Ordering::Relaxed);
        let _ = LOOPBACK_DRAIN_OWNER.compare_exchange(
            self.owner,
            0,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
}

pub fn loopback_drain_contended() -> u64 {
    LOOPBACK_DRAIN_CONTENDED.load(Ordering::Relaxed)
}

pub fn loopback_drain_completed() -> u64 {
    LOOPBACK_DRAIN_COMPLETED.load(Ordering::Relaxed)
}

pub fn loopback_dropped_full() -> u64 {
    LOOPBACK_DROPPED_FULL.load(Ordering::Relaxed)
}

pub fn loopback_delivery_retries() -> u64 {
    LOOPBACK_DELIVERY_RETRIES.load(Ordering::Relaxed)
}

/// Packets queued or waiting to be offered again.
fn loopback_queue_depth() -> usize {
    LOOPBACK_QUEUE_DEPTH.load(Ordering::Acquire) + LOOPBACK_RETRY_DEPTH.load(Ordering::Acquire)
}

pub fn loopback_queue_depth_for_test() -> usize {
    loopback_queue_depth()
}

/// True when the lock-free depth mirrors report pending packets.
#[inline(always)]
pub(crate) fn loopback_queue_has_work() -> bool {
    loopback_queue_depth() != 0
}

/// True when the lock-free depth mirrors report no pending packets.
pub(crate) fn loopback_queue_is_empty() -> bool {
    loopback_queue_depth() == 0
}

/// Loopback packets queued or being delivered (`LOOPBACK_IN_FLIGHT`).
pub fn loopback_in_flight() -> usize {
    LOOPBACK_IN_FLIGHT.load(Ordering::Acquire)
}

/// Loopback packets or segments ever queued (`LOOPBACK_WORK_QUEUED_TOTAL`).
pub fn loopback_work_queued_total() -> u64 {
    LOOPBACK_WORK_QUEUED_TOTAL.load(Ordering::Acquire)
}

/// Count one loopback packet or deferred segment as queued.
///
/// The total moves after the in-flight count, so a reader that sees the
/// total move and then reads the in-flight count sees this packet counted
/// there, or already handled.
pub(crate) fn loopback_work_queued() {
    LOOPBACK_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    LOOPBACK_WORK_QUEUED_TOTAL.fetch_add(1, Ordering::Release);
}

/// Uncount one loopback packet or deferred segment once it has been handled.
pub(crate) fn loopback_work_done() {
    LOOPBACK_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
}

pub(crate) fn record_loopback_pump_rearm_from_sched() {
    LOOPBACK_PUMP_REARM_FROM_SCHED.fetch_add(1, Ordering::Relaxed);
}

pub fn loopback_pump_rearm_from_sched() -> u64 {
    LOOPBACK_PUMP_REARM_FROM_SCHED.load(Ordering::Relaxed)
}


/// Take the queued packets, or first the packets returned for another offer.
/// Only the context delivering them takes, so the batches leave the queue in
/// the order they are delivered.
fn take_queued_loopback_packets() -> Vec<LoopbackPacket> {
    let net_guard = net_lock_guard();
    let returned = core::mem::take(&mut *LOOPBACK_RETRY.lock());
    if !returned.is_empty() {
        LOOPBACK_RETRY_DEPTH.store(0, Ordering::Release);
        drop(net_guard);
        return returned;
    }
    let mut queue = LOOPBACK_QUEUE.lock();
    let packets = core::mem::take(&mut *queue);
    LOOPBACK_QUEUE_BYTES.store(0, Ordering::Relaxed);
    LOOPBACK_QUEUE_DEPTH.store(queue.len(), Ordering::Release);
    drop(queue);
    drop(net_guard);
    packets
}

/// Keep taken packets whose delivery has to be offered again, oldest first.
/// The caller holds the drain guard and has already taken the packets
/// returned before these, so the slot is empty when these go in.
fn return_undelivered_loopback_packets(packets: Vec<LoopbackPacket>) {
    LOOPBACK_DELIVERY_RETRIES.fetch_add(1, Ordering::Relaxed);
    let net_guard = net_lock_guard();
    let mut returned = LOOPBACK_RETRY.lock();
    LOOPBACK_RETRY_DEPTH.store(packets.len(), Ordering::Release);
    *returned = packets;
    drop(returned);
    drop(net_guard);
}

/// Deliver at most `max_rounds` rounds of queued loopback packets.
///
/// Returns true when work remains so callers can re-arm without doing
/// unbounded delivery work in a single pass.
pub(crate) fn drain_loopback_rounds(max_rounds: usize, source: LoopbackDrainSource) -> bool {
    // One context delivers at a time, so packets reach the stack in the order
    // they were queued. With only the take guarded, two contexts could deliver
    // consecutive batches at once and the later batch overtake the earlier;
    // TCP, which keeps no out-of-order queue, then dropped each segment that
    // arrived ahead of the bytes before it and waited out a retransmission
    // timeout to send it again. Preemption stays off while the guard is held,
    // as it is in the softirq, so its holder is never switched out with the
    // queue left to nobody. Paired with the fence after the release below: a
    // packet queued before a failed acquire is seen by the holder's re-check.
    crate::per_cpu::preemption_hold();
    core::sync::atomic::fence(Ordering::SeqCst);
    let Some(delivering) = LoopbackDrainGuard::acquire() else {
        crate::per_cpu::preemption_release();
        // The delivering context owns what is queued: it looks at the queue
        // again once it lets go. Re-raising the softirq here would spin when
        // that context is the one this interrupt came in on top of.
        tcp::drain_deferred_tx();
        return false;
    };
    // A socket whose last reference a delivered notice drops is released
    // later, not here with preemption off, where the release could block.
    let defer = crate::socket::object::DeferRelease::enter();

    for _ in 0..max_rounds {
        let mut packets = take_queued_loopback_packets();
        if packets.is_empty() {
            break;
        }

        let mut delivered = 0;
        for packet in &mut packets {
            // Before anyone can answer it, and once, also when it is offered again.
            if let Some(looped) = packet.looped.take() {
                looped.tap(&packet.data);
            }
            let handled = match (&packet.wire, ipv4::Ipv4Packet::parse(&packet.data)) {
                (Some(device), _) => tunnel::receive(device, &packet.data, &mut packet.pass),
                (None, Some(mut parsed_ip)) => {
                    parsed_ip.link = packet.link;
                    ipv4::handle_loopback_ipv4(&parsed_ip, &mut packet.pass)
                }
                (None, None) => inet6::handle_local(&packet.data, packet.link, &mut packet.pass),
            };
            if handled == ipv4::Handled::Retry {
                break;
            }
            note_loopback_residency(packet.queued_at_tick, source);
            delivered += 1;
        }
        crate::tracing::providers::net_rx::count_local(delivered);
        // Dropping a delivered packet uncounts it from `LOOPBACK_IN_FLIGHT`.
        packets.drain(..delivered);

        tcp::drain_deferred_tx();
        if !packets.is_empty() {
            // The structure is held on another CPU for as long as its holder
            // needs, so another round here would only spin on it. The exit
            // below re-arms delivery for what is returned.
            return_undelivered_loopback_packets(packets);
            break;
        }
    }

    drop(defer);
    drop(delivering);
    crate::per_cpu::preemption_release();
    core::sync::atomic::fence(Ordering::SeqCst);

    // An empty loopback queue does not mean there is no queued work: TCP parks
    // segments it could not send during RX processing on the deferred-TX
    // queue, and this drain is their only owner.
    tcp::drain_deferred_tx();
    // What was queued while this context delivered, or is left once the round
    // budget is spent, has no owner unless this call names one, so re-raise
    // the softirq that owns loopback delivery.
    rearm_if_work_remains()
}

/// Re-raise the delivery softirq when the queue still holds work.
///
/// Every path that stops draining with packets still queued goes through here,
/// so "work remains" and "someone is coming back for it" are the same fact.
fn rearm_if_work_remains() -> bool {
    if loopback_queue_is_empty() {
        return false;
    }
    kick_loopback_delivery();
    true
}

/// Drain the loopback queue, delivering any pending packets.
///
/// Called after syscalls release their locks to avoid deadlock. TCP loopback
/// can enqueue deferred replies (SYN+ACK, ACK) while delivering an earlier
/// packet, so drain bounded rounds until the local packet chain is quiescent.
///
/// A syscall's segments are delivered before it returns, as Linux delivers a
/// loopback segment before the send returns: a close whose FIN and final ACK
/// were still queued would leave its port held, and a bind right after it
/// would fail with EADDRINUSE. So this drains until no loopback work is in
/// flight (`LOOPBACK_IN_FLIGHT`), which covers the packets another context
/// is delivering and the replies their delivery queues. Work is only ever
/// held unqueued by a context running with preemption off (the delivery
/// guard holder, or `drain_deferred_tx`), so on another CPU it finishes, and
/// it is never below this call on the same CPU: the callers are thread
/// context.
///
/// Others can add packets for as long as they like, so this returns after
/// `MAX_SYSCALL_DRAINS`, and leaves the rest to the pump.
pub fn drain_loopback_queue() {
    let start = loopback_drain_completed();
    while loopback_drain_completed().wrapping_sub(start) < MAX_SYSCALL_DRAINS {
        let _ = drain_loopback_rounds(MAX_DRAIN_ROUNDS, LoopbackDrainSource::Syscall);
        if LOOPBACK_IN_FLIGHT.load(Ordering::Acquire) == 0 {
            withdraw_kick();
            return;
        }
        while LOOPBACK_DRAIN_OWNER.load(Ordering::Acquire) != 0
            && LOOPBACK_IN_FLIGHT.load(Ordering::Acquire) != 0
            && loopback_drain_completed().wrapping_sub(start) < MAX_SYSCALL_DRAINS
        {
            core::hint::spin_loop();
        }
        core::hint::spin_loop();
    }
    leave_rest_to_pump();
}

/// Take back the kick of packets that have been delivered.
fn withdraw_kick() {
    crate::per_cpu::preemption_hold();
    crate::task::deferred_work::withdraw(|| {
        LOOPBACK_IN_FLIGHT.load(Ordering::Acquire) != 0 || tcp::output_waits()
    });
    crate::per_cpu::preemption_release();
}

/// Drain loopback delivery from a general thread-context idle backstop.
pub fn drain_loopback_from_idle() {
    IDLE_LOOPBACK_DRAIN_CALLS.fetch_add(1, Ordering::Relaxed);
    let _ = drain_loopback_rounds(MAX_DRAIN_ROUNDS, LoopbackDrainSource::Idle);
    leave_rest_to_pump();
}

pub fn idle_loopback_drain_calls() -> u64 {
    IDLE_LOOPBACK_DRAIN_CALLS.load(Ordering::Relaxed)
}

/// Emit loopback queue, drain, pump, and ISR-buffer state for hang triage.
pub fn dump_loopback_state() {
    let pump_tid = loopback_pump_tid();
    crate::serial_println!(
        "loopback: depth={} drain_contended={} drain_completed={} dropped_full={} delivery_retries={} max_residency_ticks={} slow_deliveries={} softirq_raises={} softirq_drains={} pump_tid={} pump_passes={} pump_rearms={} pump_rearm_from_sched={} pump_wakes={} pump_wake_rejected={} pump_wake_already_awake={} isr_wakeup_depth_cpu0={} isr_wakeup_buffer_full={} stalled_reclaimed={}",
        loopback_queue_depth(),
        loopback_drain_contended(),
        loopback_drain_completed(),
        loopback_dropped_full(),
        loopback_delivery_retries(),
        loopback_max_residency_ticks(),
        loopback_slow_deliveries(),
        loopback_softirq_raises(),
        loopback_softirq_drains(),
        pump_tid,
        loopback_pump_passes(),
        loopback_pump_rearms(),
        loopback_pump_rearm_from_sched(),
        loopback_pump_wakes(),
        loopback_pump_wake_rejected(),
        loopback_pump_wake_already_awake(),
        crate::task::scheduler::isr_wakeup_depth(0),
        crate::task::scheduler::isr_wakeup_buffer_full(),
        crate::task::scheduler::enqueue_stalled_reclaimed(),
    );
    crate::serial_println!(
        "net: udp_rx_alloc_drops={} icmp_rx_reply_drops={} arp_pending_drops={}",
        crate::socket::udp::rx_alloc_drops(),
        icmp::rx_reply_drops(),
        arp_pending::counted_drops(),
    );
    #[cfg(target_arch = "aarch64")]
    crate::serial_println!(
        "net: rx_linearize_drops={}",
        ports::links()
            .filter_map(ports::traffic)
            .map(|traffic| traffic.rx_dropped.load(Ordering::Relaxed))
            .sum::<u64>(),
    );
    crate::task::scheduler::emit_wake_attribution_counters();
    if pump_tid != 0 {
        crate::task::scheduler::dump_thread_placement(pump_tid, "kloopbackd");
    }
}

/// The frames one run of `receive_deferred` takes from the device. The kinds of
/// deferred work share a CPU, so a run ends after this many and posts another.
/// `deferred_work::TURNS` runs of it empty a full receive queue.
const RX_FRAMES_PER_RUN: u32 = 64;

/// The deferred work of `DeferredKind::NetRx`: take what the device received,
/// then deliver what this host sent to itself, which the frames may have added
/// to.
///
/// It can run on two CPUs at once. Only one of them then drains the device, and
/// one delivers loopback packets, and each looks again after it has let go for
/// what the other was called for.
fn receive_deferred(_softirq: DeferredKind) {
    use crate::tracing::providers::{counters::NET_RX_BUDGET_EXHAUSTED, net_rx};

    net_rx::count_softirq_entry();
    #[cfg(target_arch = "aarch64")]
    let pci = net_pci::is_initialized();
    #[cfg(target_arch = "aarch64")]
    if pci {
        net_pci::record_rx_softirq_entry_snapshot();
    }

    match process_rx_budgeted(RX_FRAMES_PER_RUN) {
        PollOutcome::BudgetExhausted => {
            NET_RX_BUDGET_EXHAUSTED.increment();
            crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
        }
        // The PCI device's interrupt turned further ones off until the ring is
        // empty. A frame that came before they were on again raises none
        // (Virtio 1.2, 2.7.7.1 and 2.7.14), so it needs another run.
        #[cfg(target_arch = "aarch64")]
        PollOutcome::Drained if pci && rearm_pci() => {
            crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
        }
        // The context that drains now does so again for this request.
        PollOutcome::Drained | PollOutcome::InProgress => {}
    }

    if loopback_queue_has_work() {
        LOOPBACK_SOFTIRQ_DRAINS.fetch_add(1, Ordering::Relaxed);
    }
    // Also with an empty queue: the call sends the segments that TCP put off
    // while it handled the frames above. It posts another run if it leaves
    // packets.
    let _ = drain_loopback_rounds(MAX_DRAIN_ROUNDS, LoopbackDrainSource::Softirq);

    #[cfg(target_arch = "aarch64")]
    if pci {
        net_pci::record_rx_softirq_exit_snapshot();
    }
    net_rx::count_softirq_exit();
}

/// Re-register the network softirq handler.
/// This is needed after tests that override the handler for testing purposes.
pub fn register_net_softirq() {
    set_deferred_handler(DeferredKind::NetRx, receive_deferred);
}

/// Initialize the network stack
#[cfg(target_arch = "x86_64")]
pub fn init() {
    tcp::provision_packet_frames();
    ports::find();
    DHCP_POLICY.store(!crate::drivers::fw_cfg::present(), core::sync::atomic::Ordering::Release);

    // Register NET_RX softirq handler FIRST - before any network operations
    // This ensures the handler is ready before e1000 can raise the softirq
    register_net_softirq();
    // drivers::init may already have raised NetRx, from the e1000's interrupt
    // or its MSI hand-off, before this handler existed. The e1000 acknowledged
    // that cause, so the waiting frame raises no second interrupt; raise NetRx
    // again now that the handler can drain it.
    crate::task::deferred_work::post_deferred(DeferredKind::NetRx);

    log::info!("NET: Initializing network stack...");

    if let Some(mac) = ports::mac(interface::Link::FIRST) {
        log::info!(
            "NET: MAC address: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0],
            mac[1],
            mac[2],
            mac[3],
            mac[4],
            mac[5]
        );
    }

    init_common();
}

/// Initialize the network stack (ARM64 version)
#[cfg(target_arch = "aarch64")]
pub fn init() {
    tcp::provision_packet_frames();
    // Register NET_RX softirq handler FIRST - before any network operations
    // This ensures the handler is ready before virtio-net can raise the softirq
    register_net_softirq();
    ports::find();

    crate::serial_println!("[net] Initializing network stack...");

    // Auto-detect platform: PCI net = Parallels, e1000 = VMware, MMIO net = QEMU
    match ports::card(interface::Link::FIRST) {
        Some(ports::Card::VirtioPci(_)) => {
            crate::serial_println!("[net] Using VirtIO net PCI driver (Parallels)");
            configure_static(&PARALLELS_CONFIG);
        }
        // Bridged VMware stays unconfigured until DHCP assigns an address.
        Some(ports::Card::E1000(_)) => crate::serial_println!("[net] Using Intel e1000 driver (VMware)"),
        _ => configure_static(&DEFAULT_CONFIG),
    }

    if let Some(mac) = ports::mac(interface::Link::FIRST) {
        crate::serial_println!(
            "[net] MAC address: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0],
            mac[1],
            mac[2],
            mac[3],
            mac[4],
            mac[5]
        );
    }

    init_common();
}

/// Common initialization logic for both architectures
fn init_common() {
    let first = interface::Link::FIRST;
    #[cfg(target_arch = "x86_64")]
    if uses_dhcp(first) {
        arp::init();
        net_log!("Network stack initialized; awaiting DHCP after carrier");
        return;
    }
    #[cfg(target_arch = "x86_64")]
    configure_static(&DEFAULT_CONFIG);
    if ports::mac(first).is_none() {
        #[cfg(target_arch = "x86_64")]
        log::warn!("NET: No network device available");
        #[cfg(target_arch = "aarch64")]
        crate::serial_println!("[net] No network device available");
        return;
    }

    let NetConfig { ip_addr: ip, gateway: gw, .. } = config();
    net_log!("NET: IP address: {}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]);
    net_log!("NET: Gateway: {}.{}.{}.{}", gw[0], gw[1], gw[2], gw[3]);

    // Initialize ARP cache
    arp::init();

    net_log!("Network stack initialized");

    if ports::driver_link_up(first) {
        ports::set_linked(first, true);
        try_gateway(first);
    }

    net_log!("NET: Network initialization complete");

    // Enable network device interrupt unconditionally at the end of init.
    // All post-init RX must flow through IRQ -> NetRx softirq, not init polling.
    #[cfg(target_arch = "aarch64")]
    {
        if net_pci::is_initialized() {
            // Enable MSI-X SPI at GIC now that init has completed.
            (0..net_pci::count()).for_each(net_pci::enable_msi_spi);
            let bootstrap_outcome = process_rx_budgeted(64);
            if matches!(
                bootstrap_outcome,
                PollOutcome::BudgetExhausted | PollOutcome::InProgress
            ) {
                crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
            }
        }
        net_mmio::enable_net_irq();

        // Substep 4 bootstrap plus Substep 6 hardening: synchronously clear
        // virtio RX callback suppression so the next inbound MSI can fire even
        // if deferred_work has not run its first NetRx dispatch yet. The softirq
        // raise remains as a redundant path for any RX state already present.
        if net_pci::is_initialized() {
            for _ in 0..8 {
                if !rearm_pci() {
                    break;
                }
                match process_rx_budgeted(64) {
                    PollOutcome::Drained => {}
                    PollOutcome::BudgetExhausted | PollOutcome::InProgress => {
                        crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
                        break;
                    }
                }
            }
            net_log!("NET: synchronously cleared virtio callback suppression");
        }
        crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
        net_log!("NET: pre-primed NetRx softirq for bootstrap callback re-enable");
    }
}

/// Try the way to the gateway of a port with a fixed address, once, when the port
/// first has a link. An e1000 negotiates for seconds, and what it sends before is
/// lost (8254x SDM 13.4.2; 82574 datasheet 10.2.2.2 and 4.6.3.2), so without a link
/// at the start its thread does this (`rx_poll`) and nothing waits.
pub(super) fn try_gateway(link: interface::Link) {
    use core::sync::atomic::{AtomicBool, Ordering};
    static TRIED: AtomicBool = AtomicBool::new(false);
    let gateway = config().gateway;
    if link != interface::Link::FIRST || gateway == [0; 4] || TRIED.swap(true, Ordering::Relaxed) {
        return;
    }
    let [a, b, c, d] = gateway;
    net_log!("NET: Sending ARP request for gateway {}.{}.{}.{}", a, b, c, d);
    match arp::request(link, &gateway) {
        Ok(()) => net_log!("ARP request sent successfully"),
        Err(e) => net_log!("NET: Failed to send ARP request: {}", e),
    }
    // Its answer comes by an interrupt. Do not spin-poll here; that hides whether
    // MSI-X/softirq networking works.
    net_log!("NET: Sending ICMP echo request to gateway {}.{}.{}.{}", a, b, c, d);
    if let Err(e) = ping(gateway) {
        net_log!("NET: Failed to send ping: {}", e);
    }
}

#[cfg(target_arch = "x86_64")]
static DHCP_POLICY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether the port `link` obtains its addressing from DHCP. The first does on an
/// x86 machine that no launcher of Breenix's started, and on bridged VMware;
/// elsewhere it has a fixed address. Every other port does, but one of the bond's.
pub fn uses_dhcp(link: interface::Link) -> bool {
    if ports::is_bonded(link) {
        return false;
    }
    if link != interface::Link::FIRST {
        return link.is_port();
    }
    #[cfg(target_arch = "x86_64")]
    { DHCP_POLICY.load(core::sync::atomic::Ordering::Acquire) }
    #[cfg(target_arch = "aarch64")]
    { matches!(ports::card(link), Some(ports::Card::E1000(_))) }
}

/// What `ask` finds in the current configuration, whose lock is held meanwhile, so it
/// takes no other. DHCP interfaces lose their address at lease expiry.
pub fn with_config<R>(ask: impl FnOnce(&NetConfig) -> R) -> R {
    let _guard = net_lock_guard();
    let found = INTERFACES.lock().with_config(dhcp::now, ask);
    found
}

/// The whole configuration. It has a thousand bytes, so what asks for each packet
/// has `with_config` look.
pub fn config() -> NetConfig {
    with_config(|cfg| *cfg)
}

pub use rx_claim::PollOutcome;

/// Have the PCI cards tell of frames again. True when one has some that came before.
#[cfg(target_arch = "aarch64")]
fn rearm_pci() -> bool {
    (0..net_pci::count()).fold(false, |raced, unit| net_pci::reenable_and_check_race(unit) || raced)
}

#[cfg(target_arch = "aarch64")]
fn reclaim_driver_tx_completed() {
    for unit in 0..net_pci::count() {
        let _ = net_pci::reclaim_tx_completed(unit);
    }
    for unit in 0..net_mmio::count() {
        let _ = net_mmio::reclaim_tx_completed(unit);
    }
}

/// The frames taken from one port before the next port's turn: a run of
/// `receive_deferred` gets to each, however busy the first is.
const RX_TURN: u32 = RX_FRAMES_PER_RUN / interface::MAX_PORTS as u32;

/// Process incoming packets (called from interrupt handler or polling loop)
#[cfg(target_arch = "x86_64")]
pub fn process_rx() {
    let _ = process_rx_budgeted(u32::MAX);
}

/// x86_64: a context is draining the receive ring. One at a time does, so that
/// the stack gets the frames in the order in which they came.
#[cfg(target_arch = "x86_64")]
static X86_RX_DRAINING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// x86_64: a drain was asked for while another CPU held `X86_RX_DRAINING`.
/// The holder checks it after releasing and drains again, so the frame that
/// prompted the request is not left in the ring.
#[cfg(target_arch = "x86_64")]
static X86_RX_REQUESTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Whose turn it is in a drain of the ports.
#[cfg(target_arch = "x86_64")]
struct Turn {
    port: core::cell::Cell<u8>,
    left: core::cell::Cell<u32>,
}

#[cfg(target_arch = "x86_64")]
impl Turn {
    fn link(&self) -> interface::Link {
        interface::Link::Ethernet(self.port.get())
    }

    /// The next frame, copied into `buffer`. None once no port has one.
    fn receive(&self, buffer: &mut [u8]) -> Option<usize> {
        let count = ports::count() as u8;
        let mut empty = 0;
        while empty < count {
            if self.left.get() != 0 {
                if let Some(length) = ports::receive(self.link(), buffer) {
                    self.left.set(self.left.get() - 1);
                    return Some(length);
                }
                empty += 1;
            }
            self.port.set((self.port.get() + 1) % count);
            self.left.set(RX_TURN);
        }
        None
    }
}

/// Process incoming packets up to `budget` frames.
///
/// Returns `InProgress` when another CPU is draining; that CPU drains again
/// for this request before it stops. On budget exhaustion, schedules NetRx
/// to continue draining even when the caller ignores the outcome.
#[cfg(target_arch = "x86_64")]
pub fn process_rx_budgeted(budget: u32) -> PollOutcome {
    let turn = Turn { port: core::cell::Cell::new(0), left: core::cell::Cell::new(RX_TURN) };
    rx_claim::drain(
        &X86_RX_REQUESTED,
        &X86_RX_DRAINING,
        budget,
        |buffer| turn.receive(buffer),
        |frame| process_packet(turn.link(), frame),
    )
}

/// Wait between two receive polls of a client awaiting a reply (DHCP).
///
/// That client runs on the port's thread, and the card's receive interrupt also
/// delivers replies through the NetRx softirq, so it sleeps.
/// Spinning there held a CPU for the seconds an exchange and the address probe
/// last. The loop is mostly the receive drain, which runs with bottom halves
/// off, and a timer tick that lands there does not preempt it: that CPU went
/// up to 25 ticks without scheduling, and a thread pinned to it barely ran
/// (#1974).
pub(crate) fn between_rx_polls() {
    #[cfg(target_arch = "x86_64")]
    crate::drivers::bcm5720::sleep_ms(1);
    #[cfg(target_arch = "aarch64")]
    rx_poll::sleep_one_tick();
}

/// Process incoming packets (ARM64 - polling or interrupt driven)
///
/// Protected by RX_PROCESSING atomic to prevent re-entrancy. When MSI-X is
/// active, the softirq handler can preempt another RX drain and try to call
/// process_rx() re-entrantly; the guard skips the nested call.
#[cfg(target_arch = "aarch64")]
pub fn process_rx() {
    let _ = process_rx_budgeted(u32::MAX);
}

#[cfg(target_arch = "aarch64")]
pub fn rx_processing_held() -> bool {
    use core::sync::atomic::Ordering;
    RX_PROCESSING.load(Ordering::Acquire)
}

#[cfg(target_arch = "aarch64")]
pub fn rx_pending_while_processing() -> bool {
    use core::sync::atomic::Ordering;
    RX_PENDING_WHILE_PROCESSING.load(Ordering::Acquire)
}

/// Boot tests: the device receive drain, held by a fixture that injects TCP
/// segments itself and must not see a peer's reply to what it sends meanwhile.
/// Frames that arrive while it is held stay in the device's ring, as they do
/// while another context drains. Dropping the hold raises NetRx, so the
/// ordinary handler receives them and owns what follows a drain: the PCI
/// device's callback rearm and race check, and its budget's re-raise.
#[cfg(feature = "boot_tests")]
pub(crate) struct RxDrainHold(());

#[cfg(feature = "boot_tests")]
impl Drop for RxDrainHold {
    fn drop(&mut self) {
        use core::sync::atomic::Ordering;
        #[cfg(target_arch = "aarch64")]
        RX_PROCESSING.store(false, Ordering::Release);
        #[cfg(target_arch = "x86_64")]
        X86_RX_DRAINING.store(false, Ordering::SeqCst);
        crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
    }
}

/// Take the device receive drain, waiting while another context holds it.
#[cfg(feature = "boot_tests")]
pub(crate) fn hold_rx_drain_for_test() -> RxDrainHold {
    use core::sync::atomic::Ordering;
    #[cfg(target_arch = "aarch64")]
    let drain = &RX_PROCESSING;
    #[cfg(target_arch = "x86_64")]
    let drain = &X86_RX_DRAINING;
    while drain
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    RxDrainHold(())
}

/// Process incoming packets up to `budget` frames.
///
/// Returns `InProgress` when another context is draining, which schedules
/// NetRx for this request once it is done.
#[cfg(target_arch = "aarch64")]
pub fn process_rx_budgeted(budget: u32) -> PollOutcome {
    // Re-entrancy guard: if MSI-X -> softirq -> process_rx preempts another RX
    // drain, skip this nested call.
    use core::sync::atomic::Ordering;
    RX_PENDING_WHILE_PROCESSING.store(true, Ordering::SeqCst);
    if RX_PROCESSING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        crate::tracing::providers::net_rx::count_reentrant_skip();
        return PollOutcome::InProgress;
    }
    RX_PENDING_WHILE_PROCESSING.store(false, Ordering::SeqCst);

    reclaim_driver_tx_completed();

    // A port alone has the whole budget; several take turns until none has a frame.
    let count = ports::count();
    let turn = if count > 1 { RX_TURN } else { u32::MAX };
    let (remaining, asked) = rx_claim::rounds(&RX_PENDING_WHILE_PROCESSING, count, budget, turn, |port, most| {
        receive_from(interface::Link::Ethernet(port as u8), most)
    });
    let outcome = if remaining == 0 { PollOutcome::BudgetExhausted } else { PollOutcome::Drained };

    // Drain deferred TX queue — packets queued during RX processing (e.g., TCP
    // SYN-ACK responses) can now be sent safely since RX processing is complete.
    tcp::drain_deferred_tx();

    // Do NOT re-enable SPI here — the softirq handler does it after process_rx
    // returns, regardless of whether we processed packets or bailed on re-entrancy.
    // This avoids re-enabling from multiple code paths.

    crate::tracing::providers::net_rx::count_guard_release();
    RX_PROCESSING.store(false, Ordering::SeqCst);
    if asked || RX_PENDING_WHILE_PROCESSING.load(Ordering::SeqCst) {
        crate::task::deferred_work::post_deferred(DeferredKind::NetRx);
    }
    outcome
}

/// Take at most `most` frames from the port `link`. Returns how many there were.
#[cfg(target_arch = "aarch64")]
fn receive_from(link: interface::Link, most: u32) -> u32 {
    let mut taken = 0;
    match ports::card(link) {
        Some(ports::Card::VirtioPci(unit)) => loop {
            let unit = usize::from(unit);
            let mut processed = false;
            while taken < most {
                let Some(data) = net_pci::receive(unit) else {
                    break;
                };
                process_packet(link, data);
                processed = true;
                taken += 1;
            }
            if processed {
                net_pci::recycle_rx_buffers(unit);
            }
            if taken == most || !net_pci::rx_used_pending(unit) {
                break;
            }
        },
        Some(ports::Card::E1000(unit)) => {
            let unit = usize::from(unit);
            let mut buffer = [0u8; 2048];
            while taken < most && e1000::can_receive(unit) {
                let Ok(len) = e1000::receive(unit, &mut buffer) else {
                    break;
                };
                process_packet(link, &buffer[..len]);
                taken += 1;
            }
        }
        Some(ports::Card::VirtioMmio(unit)) => {
            let unit = usize::from(unit);
            // One receive batch: TCP joins its in-order segments and wakes each
            // reader once, at `finish`.
            let mut batch = tcp::RxBatch::new();
            while taken < most {
                let Some(data) = net_mmio::receive(unit) else {
                    break;
                };
                if process_packet_frames(link, &data, &mut batch).is_err() {
                    if let Some(traffic) = ports::traffic(link) {
                        traffic.rx_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                taken += 1;
            }
            batch.finish();
            if taken != 0 {
                net_mmio::recycle_rx_buffers(unit);
            }
        }
        Some(ports::Card::Bond) | None => {}
    }
    taken
}

/// The port and the source MAC of the packet currently being processed (for
/// response routing). Set during process_packet, used by TCP to route SYN-ACK to
/// the correct MAC.
static CURRENT_PACKET_SRC_MAC: Mutex<Option<(interface::Link, [u8; 6])>> = Mutex::new(None);

/// The port that the current incoming packet came by, and its source MAC. None
/// for one that came in no port's frame.
/// Thread-context TCP reads it while the NetRx softirq updates it, so exclude re-entry.
pub fn current_packet_src() -> Option<(interface::Link, [u8; 6])> {
    let _guard = net_lock_guard();
    let current_src_mac = CURRENT_PACKET_SRC_MAC.lock();
    let src_mac = *current_src_mac;
    drop(current_src_mac);
    src_mac
}

/// What is received now came in no port's frame.
fn no_packet_src_mac() {
    let _guard = net_lock_guard();
    *CURRENT_PACKET_SRC_MAC.lock() = None;
}

#[cfg(target_arch = "aarch64")]
fn process_packet_frames(
    link: interface::Link,
    packet: &net_mmio::RxFrame,
    batch: &mut tcp::RxBatch,
) -> Result<(), i32> {
    if !ethernet_up(link) {
        return Ok(());
    }
    let frames = &packet.frames;
    let Some(first) = frames.iter().next() else {
        return Ok(());
    };
    let bytes = first.bytes();
    let link = if ports::is_bonded(link) {
        tap_received_frames(link, frames);
        let Some(link) = bond::received(link, bytes, frames.len()) else { return Ok(()) };
        link
    } else {
        link
    };
    let Some(frame) = ethernet::EthernetFrame::parse(bytes) else {
        return Ok(());
    };
    if frame.ethertype == ethernet::ETHERTYPE_IPV4 {
        let available = frames.len() - ethernet::ETHERNET_HEADER_SIZE;
        if let Some(mut ip) = ipv4::Ipv4Packet::parse_prefix(frame.payload, available) {
            ip.link = link;
            // A fragment goes the way of the other protocols, which joins it. So
            // does a segment that a raw socket may take whole, or has options.
            // And one that the firewall reads more of than lies in one piece.
            let plain = ip.header.len() == ipv4::IPV4_HEADER_MIN_SIZE
                && !crate::socket::icmp::any_raw()
                && firewall::reads(ip.bytes.len(), ip.total_length.into(), || is_local_addr(ip.dst_ip));
            if ip.protocol == ipv4::PROTOCOL_TCP && plain && !ip.is_fragment() {
                tap_received_frames(link, frames);
                if !takes_frame(link, &frame.dst_mac) {
                    return Ok(());
                }
                begin_frame(link, &frame, frames.len());
                ipv4::handle_ipv4_frames(&frame, &ip, packet, batch);
                return Ok(());
            }
        }
    }
    let plain6 = frame.ethertype == ethernet::ETHERTYPE_IPV6 && !crate::socket::icmp6::any_open();
    if plain6 && takes_frame(link, &frame.dst_mac) {
        let available = frames.len() - ethernet::ETHERNET_HEADER_SIZE;
        let ip = ipv6::Ipv6Packet::parse_header(frame.payload, link);
        if let Some(ip) = ip.filter(|ip| inet6::takes_tcp(&frame.dst_mac, ip, available)) {
            tap_received_frames(link, frames);
            begin_frame(link, &frame, frames.len());
            counters::ip6_received(ipv6::HEADER_SIZE + ip.payload_len(), false);
            // Rules that translate see it on the other way (`firewall::reads`).
            if firewall::admits6(&ip, &mut Pass::default(), &mut Journey::default()) != Goes::On {
                counters::count6(Mib::IpInDiscards);
                return Ok(());
            }
            counters::count6(Mib::IpInDelivers);
            let at = ethernet::ETHERNET_HEADER_SIZE + ipv6::HEADER_SIZE;
            batch.add(&ip, frames, at, ip.payload_len(), packet.replenished);
            return Ok(());
        }
    }
    // Other protocols see TCP's segments before them in arrival order.
    batch.flush();
    if frames.count() == 1 {
        process_packet(link, bytes);
    } else {
        // Non-TCP protocols still take their packet as one borrowed slice.
        let mut data = packet::try_packet_buffer(frames.len())
            .map_err(|_| crate::syscall::errno::ENOBUFS)?;
        frames.copy_to(&mut data);
        process_packet(link, &data);
    }
    Ok(())
}

/// Give packet sockets a received TCP frame that lies in several buffers,
/// joined; without memory for the copy they miss it.
#[cfg(target_arch = "aarch64")]
fn tap_received_frames(link: interface::Link, frames: &packet::Fragments) {
    if !crate::socket::packet::any_open() {
        return;
    }
    if let Ok(mut data) = packet::try_packet_buffer(frames.len()) {
        frames.copy_to(&mut data);
        crate::socket::packet::tap(link, &data, false, None);
    }
}

fn begin_frame(link: interface::Link, frame: &ethernet::EthernetFrame, len: usize) {
    crate::random::add_event(crate::random::Event::NetRx, len as u64);
    crate::tracing::providers::net_rx::count_frame();
    if let Some(traffic) = ports::traffic(link) {
        traffic.received(len, &frame.dst_mac);
    }
    let _guard = net_lock_guard();
    *CURRENT_PACKET_SRC_MAC.lock() = Some((link, frame.src_mac));
}

/// Process an Ethernet frame that the port `link` received
/// Source-MAC state is also read from thread context, so its NetRx write is guarded.
fn process_packet(link: interface::Link, data: &[u8]) {
    // An interface that is down drops what arrives.
    if !ethernet_up(link) {
        return;
    }
    crate::socket::packet::tap(link, data, false, None);
    if ports::is_bonded(link) {
        // It is the bond's now, and goes through here once more.
        if let Some(bond) = bond::received(link, data, data.len()) {
            process_packet(bond, data);
        }
        return;
    }
    if let Some(frame) = ethernet::EthernetFrame::parse(data) {
        // The device does not filter by group: this does.
        if !takes_frame(link, &frame.dst_mac) {
            return;
        }
        begin_frame(link, &frame, data.len());
        match frame.ethertype {
            ethernet::ETHERTYPE_ARP => {
                if let Some(arp_packet) = arp::ArpPacket::parse(frame.payload) {
                    arp::handle_arp(link, &frame, &arp_packet);
                }
            }
            ethernet::ETHERTYPE_IPV4 => {
                if let Some(mut ip_packet) = ipv4::Ipv4Packet::parse(frame.payload) {
                    ip_packet.link = link;
                    #[cfg(target_arch = "x86_64")]
                    if ip_packet.protocol == ipv4::PROTOCOL_UDP && dns_probe::asks(link)
                        && with_config(|cfg| cfg.owns(ip_packet.dst_ip))
                        && ip_packet.flags_fragment & 0x3fff == 0
                        && ipv4::internet_checksum(ip_packet.header) == 0 {
                        if let Some((header, payload)) = udp::UdpHeader::parse(ip_packet.payload) {
                            if (header.checksum == 0 || udp::udp_checksum(ip_packet.src_ip, ip_packet.dst_ip,
                                &ip_packet.payload[..header.length as usize]) == 0)
                                && dns_probe::receive(&ip_packet, &header, payload) { return; }
                        }
                    }
                    ipv4::handle_ipv4(&frame, &ip_packet);
                } else {
                    counters::count(Mib::IpInReceives);
                    counters::count(Mib::IpInHdrErrors);
                }
            }
            ethernet::ETHERTYPE_IPV6 => inet6::receive(link, &frame.dst_mac, frame.payload),
            _ => {
                crate::tracing::providers::net_rx::count_ethertype_other();
                // Unknown ethertype, ignore
            }
        }
    }
}

/// Why a batch of TCP segments did not leave as one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchError {
    /// This route or device cannot take it; send the segments one by one.
    Unavailable,
    /// The device refused it for now; send it again later.
    Refused,
}

/// The largest TCP payload one segmentation-offload batch from `src` to `dst`
/// carries, when the way there leaves through a device that segments TCPv4: a
/// virtio-net device with HOST_TSO4. Loopback and broadcast destinations and
/// the other devices get no batch.
pub fn tcp_batch_limit(src: [u8; 4], dst: [u8; 4], wish: Wish) -> Option<usize> {
    // The devices first: TCP asks once per full segment, and without the
    // offload this answers without taking the configuration lock.
    if !ports::any_gathers() {
        return None;
    }
    let way = with_config(|cfg| if cfg.is_broadcast(dst) { None } else { cfg.way(src, dst, wish) });
    let link = way.map(|way| way.link).filter(|link| gathers(*link))?;
    let frame = ports::tso_max_frame(link)?;
    Some(frame - ethernet::ETHERNET_HEADER_SIZE - ipv4::IPV4_HEADER_MIN_SIZE - tcp::TCP_HEADER_MIN_SIZE)
}

/// Route a TCP head and fragments when the outgoing device can gather them.
pub(super) fn send_tcp_fragments(
    src: [u8; 4],
    dst: [u8; 4],
    marks: ipv6::Marks,
    mut head: packet::Head,
    fragments: &packet::Fragments,
    mss: Option<u16>,
) -> Result<(), BatchError> {
    let (way, own, mtu) = with_config(|cfg| {
        let way = cfg.way(src, dst, marks.wish);
        (way, cfg.is_local(src), way.map_or(0, |way| cfg.mtu_of(&way)))
    });
    let Some(Way { link, toward: Toward::Next(next), .. }) = way else {
        return Err(BatchError::Unavailable);
    };
    if !gathers(link) {
        return Err(BatchError::Unavailable);
    }
    let dst_mac = arp::lookup(link, &next, true).ok_or(BatchError::Unavailable)?;
    if !own && !marks.wish.foreign {
        return Err(BatchError::Refused);
    }
    let total = ipv4::IPV4_HEADER_MIN_SIZE + head.bytes().len() + fragments.len();
    if mss.is_none() && total > usize::from(mtu) {
        return Err(BatchError::Unavailable);
    }
    let total = u16::try_from(total).map_err(|_| BatchError::Unavailable)?;
    ipv4::Ipv4Packet::write_header(
        head.prepend(ipv4::IPV4_HEADER_MIN_SIZE),
        src,
        dst,
        ipv4::PROTOCOL_TCP,
        marks.into(),
        total,
    );
    match firewall::lets_out4(head.bytes(), total.into(), link, None) {
        Ok(_) => {}
        Err(Stopped::Scattered | Stopped::Changes) => return Err(BatchError::Unavailable),
        // To TCP it is lost on its way.
        Err(Stopped::Filtered) => {
            counters::count(Mib::IpOutRequests);
            counters::count(Mib::IpOutDiscards);
            return Ok(());
        }
    }
    let sent = send_gathered(link, &dst_mac, ethernet::ETHERTYPE_IPV4, head, fragments, mss);
    if sent != Err(BatchError::Unavailable) {
        counters::count(Mib::IpOutRequests);
        counters::count(if sent.is_ok() { Mib::IpOutTransmits } else { Mib::IpOutDiscards });
    }
    sent
}

/// Whether the device of `link` gathers a frame from a head and fragments.
/// None does while a packet socket is open, which takes sent frames whole.
fn gathers(link: interface::Link) -> bool {
    ports::gathers(link) && !crate::socket::packet::any_open()
}

/// Send a packet in parts by the port `link` to `mac`, with `tso_mss` as one
/// TCPv4 segmentation request. One that a full device refuses is not counted as
/// dropped: TCP keeps the data, and sends it when there is room.
fn send_gathered(
    link: interface::Link,
    mac: &[u8; 6],
    ethertype: u16,
    mut head: packet::Head,
    fragments: &packet::Fragments,
    tso_mss: Option<u16>,
) -> Result<(), BatchError> {
    let src_mac = ports::mac(link).ok_or(BatchError::Unavailable)?;
    ethernet::EthernetFrame::write_header(
        head.prepend(ethernet::ETHERNET_HEADER_SIZE),
        &src_mac,
        mac,
        ethertype,
    );
    let offload = tso_mss.map(|mss| TxOffload::Tcp4 { mss });
    let sent = ports::transmit_fragments(link, head.bytes(), fragments, offload);
    if sent.is_ok() {
        count_sent(link, head.bytes().len() + fragments.len(), true);
    }
    sent.map_err(|e| match e {
        OffloadError::Unsupported(_) => BatchError::Unavailable,
        OffloadError::Device(_) => BatchError::Refused,
    })
}

/// Send an Ethernet frame by the port `link`
pub fn send_ethernet(
    link: interface::Link,
    dst_mac: &[u8; 6],
    ethertype: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    send_ethernet_checked(link, dst_mac, ethertype, payload, false).map_err(|e| match e {
        SendError::Invalid(why) | SendError::Device(why) => why,
        SendError::NoBufs => TxError::NoBufs.description(),
    })
}

/// Send an IPv4 packet by `link` to its neighbor `mac`. A `foreign` one is
/// forwarded or translated, and can be from an address that is not this host's.
fn send_ipv4_to(link: interface::Link, mac: &[u8; 6], packet: &[u8], foreign: bool) -> Result<(), TxError> {
    let frame = prepare_frame(link, mac, ethernet::ETHERTYPE_IPV4, packet, foreign).map_err(|_| TxError::NoBufs)?;
    give(link, frame).map_err(|_| TxError::NoBufs)?;
    counters::count(Mib::IpOutTransmits);
    Ok(())
}

/// What `link`'s device takes for `payload`, a packet to its neighbor `mac`: the
/// packet itself for a TUN, else a frame.
fn prepare_frame(
    link: interface::Link,
    mac: &[u8; 6],
    ethertype: u16,
    payload: &[u8],
    foreign: bool,
) -> Result<Vec<u8>, SendError> {
    if link.is_port() {
        return prepare_ethernet_frame(link, mac, ethertype, payload, foreign);
    }
    if let Some(own) = link_mac(link) {
        return ethernet::EthernetFrame::build(&own, mac, ethertype, payload).map_err(|_| SendError::NoBufs);
    }
    let mut packet = Vec::new();
    packet.try_reserve_exact(payload.len()).map_err(|_| SendError::NoBufs)?;
    packet.extend_from_slice(payload);
    Ok(packet)
}

/// Give `link`'s device what `prepare_frame` made.
fn give(link: interface::Link, frame: Vec<u8>) -> Result<(), &'static str> {
    match link {
        interface::Link::Ethernet(_) => send_frame(link, &frame, None),
        _ => tunnel::give(link, frame, None),
    }
}

/// Send an IPv6 packet by `link` to its neighbor `mac`.
fn send_ipv6_to(link: interface::Link, mac: &[u8; 6], packet: &[u8]) -> Result<(), &'static str> {
    let frame = prepare_frame(link, mac, ethernet::ETHERTYPE_IPV6, packet, true).map_err(|error| match error {
        SendError::Invalid(why) | SendError::Device(why) => why,
        SendError::NoBufs => TxError::NoBufs.description(),
    })?;
    give(link, frame)
}

/// Why `send_ethernet_checked` did not send the frame.
enum SendError {
    /// The packet may not be sent as it is.
    Invalid(&'static str),
    /// The frame could not be allocated.
    NoBufs,
    /// The device did not take it.
    Device(&'static str),
}

/// Send an Ethernet frame by the port `link`, after the checks an IPv4 packet
/// passes.
fn send_ethernet_checked(
    link: interface::Link,
    dst_mac: &[u8; 6],
    ethertype: u16,
    payload: &[u8],
    foreign: bool,
) -> Result<(), SendError> {
    let frame = prepare_ethernet_frame(link, dst_mac, ethertype, payload, foreign)?;
    let sent = send_frame(link, &frame, None).map_err(SendError::Device);
    if ethertype == ethernet::ETHERTYPE_IPV4 && sent.is_ok() {
        counters::count(Mib::IpOutTransmits);
    }
    sent
}

fn prepare_ethernet_frame(
    link: interface::Link,
    dst_mac: &[u8; 6],
    ethertype: u16,
    payload: &[u8],
    foreign: bool,
) -> Result<Vec<u8>, SendError> {
    use SendError::Invalid;
    if ethertype == ethernet::ETHERTYPE_IPV4 && ipv4::Ipv4Packet::parse(payload).is_none() {
        return Err(Invalid("Invalid IPv4 packet"));
    }
    if ethertype == ethernet::ETHERTYPE_IPV4 && !foreign && ports::links().any(uses_dhcp) {
        let ip = ipv4::Ipv4Packet::parse(payload).ok_or(Invalid("Invalid IPv4 packet"))?;
        // Queued packets and established sockets cannot retain an expired or
        // replaced source address, by whichever port they leave. Discovery and DECLINE
        // use 0.0.0.0, and so does a report of membership (RFC 3376 section 4.2.13).
        let discovery = || ip.dst_ip == [255; 4]
            && ip.protocol == ipv4::PROTOCOL_UDP
            && udp::UdpHeader::parse(ip.payload).is_some_and(|(h, _)| h.src_port == 68 && h.dst_port == 67);
        let nameless = ip.src_ip == [0; 4] && (ip.protocol == igmp::PROTOCOL_IGMP || discovery());
        if !nameless && !with_config(|cfg| cfg.owns(ip.src_ip)) {
            return Err(Invalid("No DHCP address"));
        }
    }
    if payload.len() > ethernet::ETHERNET_MTU {
        return Err(Invalid("Message too large"));
    }
    let src_mac = ports::mac(link).ok_or(Invalid("Network device not initialized"))?;

    ethernet::EthernetFrame::build(&src_mac, dst_mac, ethertype, payload)
        .map_err(|_| SendError::NoBufs)
}


/// The local address of an inbound packet sent to `dst`: the address it was
/// sent to when that is this host's, else the interface's.
pub fn local_ip_of_inbound(config: &NetConfig, dst: [u8; 4]) -> [u8; 4] {
    if config.is_local(dst) {
        dst
    } else {
        config.ip_addr
    }
}

/// The interface that what this host sends from its address `local` to `remote`,
/// another host, leaves by: the one it wishes while there is no way there, or the first
/// port.
pub fn link_toward(local: ip::Ip, remote: ip::Ip, wish: Wish) -> interface::Link {
    match remote.as_v4() {
        Some(v4) => {
            let usual = wish.by.unwrap_or(interface::Link::FIRST);
            with_config(|cfg| cfg.way(local.v4_part(), v4, wish)).map_or(usual, |way| way.link)
        }
        None => inet6::way(Some(&local.as_v6()), &remote.as_v6(), wish),
    }
}

/// The longest packet that goes that way, by the MTUs of its interface and its route.
pub fn mtu_toward(local: ip::Ip, remote: ip::Ip, wish: Wish) -> u16 {
    match remote.as_v4() {
        Some(v4) => with_config(|cfg| {
            let way = cfg.way(local.v4_part(), v4, wish);
            way.map_or_else(|| cfg.mtu_by(wish.by.unwrap_or(interface::Link::FIRST)), |way| cfg.mtu_of(&way))
        }),
        None => inet6::mtu_toward(Some(&local.as_v6()), &remote.as_v6(), wish),
    }
}

/// Send an IPv4 packet from the address that `NetConfig::source` has for `dst_ip`.
pub fn send_ipv4(dst_ip: [u8; 4], protocol: u8, payload: &[u8]) -> Result<(), &'static str> {
    send_ipv4_from(
        config().source(dst_ip),
        dst_ip,
        protocol,
        ipv4::DEFAULT_TTL,
        payload,
    )
}

/// Send an IPv4 packet from `src_ip`, a local address: a connection's own, for
/// a reply on a loopback address other than 127.0.0.1. `fields` are what the
/// socket's options have in its header. One that the firewall stops is lost, as on
/// a wire, so that a connection goes on or gives up in its own time.
/// Loopback packets are queued from both thread context and the NetRx softirq.
pub fn send_ipv4_from<'f>(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    protocol: u8,
    fields: impl Into<Fields<'f>>,
    payload: &[u8],
) -> Result<(), &'static str> {
    match ip_output(src_ip, dst_ip, protocol, fields, payload) {
        Err(TxError::Filtered) => Ok(()),
        sent => sent.map_err(TxError::description),
    }
}

/// IP output failures, with Linux ABI errno values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxError {
    NoRoute,
    /// The next host does not answer, or cannot be asked for now.
    NoHost,
    NoBufs,
    MsgSize,
    /// The firewall does not let it out.
    Filtered,
    /// Its source is not an address of this host's, any more maybe (ip(7)).
    NoAddress,
}
impl TxError {
    pub fn errno(self) -> i32 {
        match self {
            Self::NoRoute => crate::syscall::errno::ENETUNREACH,
            Self::NoHost => crate::syscall::errno::EHOSTUNREACH,
            Self::NoBufs => 105, // ENOBUFS (Linux).
            Self::MsgSize => crate::syscall::errno::EMSGSIZE,
            Self::Filtered => crate::syscall::errno::EPERM,
            Self::NoAddress => crate::syscall::errno::EADDRNOTAVAIL,
        }
    }
    fn description(self) -> &'static str {
        match self {
            Self::NoRoute => "Network is unreachable",
            Self::NoHost => "No route to host",
            Self::NoBufs => "No buffer space available",
            Self::MsgSize => "Message too large",
            Self::Filtered => "Operation not permitted",
            Self::NoAddress => "Cannot assign requested address",
        }
    }
}

pub fn is_local_addr(addr: [u8; 4]) -> bool {
    with_config(|cfg| cfg.is_local(addr))
}

pub fn is_broadcast_addr(addr: [u8; 4]) -> bool {
    with_config(|cfg| cfg.is_broadcast(addr))
}

pub fn is_local_addr_in(cfg: &NetConfig, addr: [u8; 4]) -> bool {
    cfg.is_local(addr)
}
pub fn is_broadcast_addr_in(cfg: &NetConfig, addr: [u8; 4]) -> bool {
    cfg.is_broadcast(addr)
}

/// Send a packet through `lo`, which delivers it to this host.
fn send_loopback(ip_packet: Vec<u8>, pass: Pass) -> Result<(), TxError> {
    send_looped(ip_packet, interface::Link::Loopback, pass)?;
    counters::count(Mib::IpOutTransmits);
    Ok(())
}

/// Send a packet through `lo`, to be received on `link`, the interface whose
/// address it is to. Packet sockets see it as it is received: one that the queue
/// refuses went nowhere.
fn send_looped(ip_packet: Vec<u8>, link: interface::Link, pass: Pass) -> Result<(), TxError> {
    let bytes = ethernet::ETHERNET_HEADER_SIZE + ip_packet.len();
    let looped = crate::socket::packet::Looped::of(&ip_packet);
    count_looped(bytes, enqueue_looped(ip_packet, link, looped, pass.looped()))
}

fn count_looped(bytes: usize, queued: Result<(), TxError>) -> Result<(), TxError> {
    counters::LOOPBACK.sent(bytes, queued.is_ok());
    if queued.is_ok() {
        counters::LOOPBACK.received(bytes, &[0; 6]);
    }
    queued
}

/// Send the frame that the packet socket `sender` built through `lo`: this host
/// receives the packet in it when it is to one of its addresses.
pub(crate) fn loop_frame(
    frame: &[u8],
    sender: &alloc::sync::Arc<crate::socket::object::Socket>,
) -> Result<(), TxError> {
    let Some((header, packet)) = frame.split_first_chunk::<{ ethernet::ETHERNET_HEADER_SIZE }>() else {
        return Ok(());
    };
    let looped = crate::socket::packet::Looped::sent_by(*header, sender);
    let own = looped.is_for_this_host() && match u16::from_be_bytes([header[12], header[13]]) {
        ethernet::ETHERTYPE_IPV4 => ipv4::Ipv4Packet::parse(packet).is_some_and(|ip| is_local_addr(ip.dst_ip)),
        ethernet::ETHERTYPE_IPV6 => ipv6::Ipv6Packet::parse(packet, interface::Link::Loopback)
            .is_some_and(|ip| ip.dst == ipv6::LOOPBACK || inet6::is_own(&ip.dst)),
        _ => false,
    };
    if !own {
        looped.tap(packet);
        return count_looped(frame.len(), Ok(()));
    }
    let mut copy = Vec::new();
    copy.try_reserve_exact(packet.len()).map_err(|_| TxError::NoBufs)?;
    copy.extend_from_slice(packet);
    let link = interface::Link::Loopback;
    count_looped(frame.len(), enqueue_looped(copy, link, Some(looped), Pass::default()))
}

/// Queue a packet for this host, to be received on `link`.
fn enqueue_local_packet(ip_packet: Vec<u8>, link: interface::Link, pass: Pass) -> Result<(), TxError> {
    enqueue_looped(ip_packet, link, None, pass)
}

/// `enqueue_local_packet`, for one that packet sockets see as `looped` says.
fn enqueue_looped(
    ip_packet: Vec<u8>,
    link: interface::Link,
    looped: Option<crate::socket::packet::Looped>,
    pass: Pass,
) -> Result<(), TxError> {
    enqueue(ip_packet, link, None, looped, pass)
}

/// Queue what the program of the tunnel device `device` wrote, for the stack to receive
/// once the program's call holds nothing.
fn enqueue_received(packet: Vec<u8>, device: Arc<tunnel::Device>) -> Result<(), TxError> {
    enqueue(packet, device.link, Some(device), None, Pass::default())
}

fn enqueue(
    ip_packet: Vec<u8>,
    link: interface::Link,
    wire: Option<Arc<tunnel::Device>>,
    looped: Option<crate::socket::packet::Looped>,
    pass: Pass,
) -> Result<(), TxError> {
    {
        let _guard = net_lock_guard();
        let mut queue = LOOPBACK_QUEUE.lock();
        let charge = ip_packet.len() + core::mem::size_of::<LoopbackPacket>();
        let bytes = LOOPBACK_QUEUE_BYTES.load(Ordering::Relaxed);
        if charge > MAX_LOOPBACK_QUEUE_BYTES.saturating_sub(bytes) {
            LOOPBACK_DROPPED_FULL.fetch_add(1, Ordering::Relaxed);
            crate::tracing::providers::net_rx::count_local_dropped();
            return Err(TxError::NoBufs);
        }
        queue.try_reserve(1).map_err(|_| TxError::NoBufs)?;
        loopback_work_queued();
        queue.push(LoopbackPacket {
            data: ip_packet,
            link,
            wire,
            looped,
            pass,
            queued_at_tick: crate::time::get_ticks(),
        });
        LOOPBACK_QUEUE_BYTES.store(bytes + charge, Ordering::Relaxed);
        LOOPBACK_QUEUE_DEPTH.store(queue.len(), Ordering::Release);
    }
    kick_loopback_delivery();
    if !sender_delivers() {
        crate::net::loopback_pump::wake_loopback_pump();
    }
    Ok(())
}

/// Prepare the SYN+ACK on the receive path. A device refusal leaves the
/// connection's timer responsible for retransmission; a queue or frame
/// allocation failure denies admission of the child connection. `from` are the
/// port and the hardware address that the SYN came from and its answer goes to.
/// Without them it goes the way of any packet.
pub(super) fn try_send_syn_ack(
    src: [u8; 4],
    dst: [u8; 4],
    from: Option<(interface::Link, [u8; 6])>,
    marks: ipv6::Marks,
    payload: &[u8],
) -> Result<(), TxError> {
    if from.is_none() && !is_local_addr(dst) {
        return match ip_output(src, dst, ipv4::PROTOCOL_TCP, marks, payload) {
            Err(TxError::Filtered) => Ok(()),
            sent => sent,
        };
    }
    counters::count(Mib::IpOutRequests);
    let packet = ipv4::Ipv4Packet::try_build(src, dst, ipv4::PROTOCOL_TCP, marks, payload)?;
    let local = is_local_addr(dst);
    let (link, mac) = from.filter(|_| !local).unwrap_or((interface::Link::Loopback, [0; 6]));
    let pass = match firewall::lets_out4(&packet, packet.len(), link, None) {
        Ok(pass) => pass,
        Err(Stopped::Changes) => {
            let fields = Fields { foreign: true, ..marks.into() };
            let _ = depart(&packet, way_out(src, dst, &fields)?.0, u16::MAX, &fields);
            return Ok(());
        }
        Err(_) => {
            // As lost on its way: the timer sends it again.
            counters::count(Mib::IpOutDiscards);
            return Ok(());
        }
    };
    if local {
        return send_loopback(packet, pass);
    }
    // Reply directly to the sender of the SYN without waiting for ARP.
    match send_ethernet_checked(link, &mac, ethernet::ETHERTYPE_IPV4, &packet, false) {
        Err(SendError::NoBufs) => Err(TxError::NoBufs),
        _ => Ok(()),
    }
}

/// Loopback packets are not evicted. Accepted ARP misses are asynchronous success.
/// Callers drain loopback only after releasing their protocol locks. `fields`
/// are what the sending socket has its packets' headers say.
/// The kernel's own datagrams, and TCP's, which sizes its segments itself,
/// leave as IP_PMTUDISC_PROBE's do: with Don't Fragment, refused over the
/// interface's MTU.
pub fn ip_output<'f>(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: impl Into<Fields<'f>>,
    payload: &[u8],
) -> Result<(), TxError> {
    ip_output_as(src, dst, protocol, fields, payload, pmtu::PROBE)
}

/// `ip_output` for a socket whose IP_MTU_DISCOVER is `mode`
/// (IP_MTU_DISCOVER(2const)): DONT and WANT fragment a datagram too big for
/// the way out (RFC 791), DO and PROBE refuse it with EMSGSIZE.
pub fn ip_output_as<'f>(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: impl Into<Fields<'f>>,
    payload: &[u8],
    mode: u8,
) -> Result<(), TxError> {
    counted(route_output(src, dst, protocol, fields.into(), payload, mode))
}

/// Send `packet`, whose header its sender wrote (raw(7) IP_HDRINCL), towards
/// `dst`. No router or host cuts it for the sender: one that is too long for the
/// way out is EMSGSIZE. `fields` say only which way it goes.
pub fn send_packet(dst: [u8; 4], packet: Vec<u8>, fields: &Fields) -> Result<(), TxError> {
    counted((|| {
        let src = packet.get(12..16).and_then(|src| src.first_chunk()).copied().unwrap_or_default();
        // Its sender may write any source.
        let (out, mtu) = way_out(src, dst, &Fields { foreign: true, ..*fields })?;
        if packet.len() > usize::from(mtu) {
            return Err(TxError::MsgSize);
        }
        let mut packets = Vec::new();
        packets.try_reserve_exact(1).map_err(|_| TxError::NoBufs)?;
        let whole = |packet: &Vec<u8>| {
            let mut copy = Vec::new();
            copy.try_reserve_exact(packet.len()).map_err(|_| TxError::NoBufs)?;
            copy.extend_from_slice(packet);
            Ok(copy)
        };
        let pass = match firewall::lets_out4(&packet, packet.len(), out.link(), fields.seen) {
            Ok(pass) => pass,
            Err(Stopped::Changes) => return depart(&packet, out, mtu, fields),
            Err(_) => return Err(TxError::Filtered),
        };
        packets.push(packet);
        send_out(out, packets, pass, fields.foreign, |packets| whole(&packets[0]))
    })())
}

fn counted(sent: Result<(), TxError>) -> Result<(), TxError> {
    counters::count(Mib::IpOutRequests);
    match sent {
        Ok(()) => {}
        Err(TxError::NoRoute) => counters::count(Mib::IpOutNoRoutes),
        Err(_) => counters::count(Mib::IpOutDiscards),
    }
    sent
}

/// Path MTU estimates (RFC 1191) learned from Datagram Too Big reports that
/// quote this host's datagrams, and from those a TCP connection accepted. An
/// IPv6 connection starts from its path's; an IPv4 one finds its own.
static PATH_MTU: Mutex<pmtu::Table> = Mutex::new(pmtu::Table::new());

fn monotonic_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// The live estimate of the path MTU to `dst`, if one was learned.
fn learned_path_mtu(dst: impl Into<ip::Ip>) -> Option<u16> {
    let now = monotonic_ns();
    let _guard = net_lock_guard();
    PATH_MTU.lock().get(dst.into(), now)
}

/// Forget IPv4's estimates (/proc/sys/net/ipv4/route/flush).
pub(crate) fn forget_v4_path_mtus() {
    let _guard = net_lock_guard();
    PATH_MTU.lock().forget_v4();
}

/// Learn from a Datagram Too Big report that a datagram of `quoted_len`
/// bytes to `dst` met a next hop of `next_hop_mtu`. The new estimate when it
/// fell (`pmtu::Table::learn`).
pub(crate) fn learn_path_mtu(dst: impl Into<ip::Ip>, quoted_len: u16, next_hop_mtu: u16) -> Option<u16> {
    let now = monotonic_ns();
    let _guard = net_lock_guard();
    PATH_MTU.lock().learn(dst.into(), quoted_len, next_hop_mtu, now)
}

/// Lower the estimate for `dst` to the size a TCP connection accepted from a
/// report ICMP already checked (`pmtu::Table::lower`).
pub(crate) fn lower_path_mtu(dst: impl Into<ip::Ip>, mtu: u16) -> Option<u16> {
    let now = monotonic_ns();
    let _guard = net_lock_guard();
    PATH_MTU.lock().lower(dst.into(), mtu, now)
}

/// The path MTU from `src` to `dst` that a socket is told of (IP_MTU, and the EMSGSIZE
/// report's ee_info): `lo`'s for a local destination, else the smallest of its
/// interface's, its route's, and the learned estimate. PROBE and DONT ignore the
/// estimate, and PROBE the route's.
pub fn path_mtu(src: [u8; 4], dst: [u8; 4], wish: Wish, mode: u8) -> u32 {
    let (here, link) = with_config(|cfg| {
        let way = cfg.way(src, dst, wish);
        let link = way.map_or(wish.by.unwrap_or(interface::Link::FIRST), |way| way.link);
        if cfg.is_local(dst) || link == interface::Link::Loopback {
            return (true, cfg.looped_mtu().into());
        }
        let by_route = way.filter(|_| mode != pmtu::PROBE).map(|way| cfg.mtu_of(&way));
        (false, u32::from(by_route.unwrap_or_else(|| cfg.mtu_by(link))))
    });
    if !here && matches!(mode, pmtu::WANT | pmtu::DO) {
        learned_path_mtu(dst).map_or(link, |mtu| link.min(mtu.into()))
    } else {
        link
    }
}

/// The packets a datagram leaves as: itself with `flags` (Don't Fragment or
/// 0), or its fragments for a link of `mtu` bytes.
fn datagram_packets(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: Fields,
    payload: &[u8],
    send: pmtu::Send,
) -> Result<Vec<Vec<u8>>, TxError> {
    let mut packets = Vec::new();
    let id = ipv4::Ipv4Packet::next_id();
    let mtu = match send {
        // The caller refuses and counts these first.
        pmtu::Send::TooBig(_) => return Err(TxError::MsgSize),
        pmtu::Send::Whole { df } => {
            let flags = if df { fragment::DONT_FRAGMENT } else { 0 };
            packets.try_reserve_exact(1).map_err(|_| TxError::NoBufs)?;
            packets.push(ipv4::Ipv4Packet::try_build_as(src, dst, protocol, fields, payload, id, flags)?);
            return Ok(packets);
        }
        pmtu::Send::Fragments(mtu) => mtu,
    };
    // The room of options is the same in each fragment.
    let room = usize::from(mtu).saturating_sub(fields.options.len());
    let Some(pieces) = fragment::pieces(payload.len(), room) else {
        counters::count(Mib::IpFragFails);
        return Err(TxError::MsgSize);
    };
    let later = fields.options.later();
    for piece in pieces {
        let data = &payload[piece.start..piece.start + piece.len];
        packets.try_reserve(1).map_err(|_| TxError::NoBufs)?;
        packets.push(ipv4::Ipv4Packet::try_build_as(
            src,
            dst,
            protocol,
            if piece.start == 0 { fields } else { Fields { options: &later, ..fields } },
            data,
            id,
            piece.flags_offset,
        )?);
    }
    counters::count(Mib::IpFragOKs);
    counters::add(Mib::IpFragCreates, packets.len() as u64);
    Ok(packets)
}

/// Where a packet leaves this host.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Out {
    /// By `lo`, which brings it back.
    Loopback,
    /// To each host of the link that listens at `mac`, and with `own` to this
    /// one, which does not hear itself. Only to this one with `stays`.
    Many { link: interface::Link, mac: [u8; 6], own: bool, stays: bool },
    /// To this address on the link.
    Next { link: interface::Link, ip: [u8; 4] },
}

impl Out {
    fn link(self) -> interface::Link {
        match self {
            Self::Loopback => interface::Link::Loopback,
            Self::Many { link, .. } | Self::Next { link, .. } => link,
        }
    }
}

/// The way out from `src` to `dst`, which is a source route's first address when
/// the packet has one, and its MTU. NoAddress when `src` is not this host's, if that
/// matters to `fields`.
fn way_out(src: [u8; 4], dst: [u8; 4], fields: &Fields) -> Result<(Out, u16), TxError> {
    let (Way { link, toward, .. }, mtu) = with_config(|cfg| {
        if !fields.may_be_from(cfg, src) {
            return Err(TxError::NoAddress);
        }
        let way = cfg.way(src, dst, fields.wish).ok_or(TxError::NoRoute)?;
        Ok((way, cfg.mtu_of(&way)))
    })?;
    let out = match toward {
        _ if link == interface::Link::Loopback => Out::Loopback,
        Toward::Here => Out::Loopback,
        Toward::All => Out::Many { link, mac: ethernet::BROADCAST_MAC, own: true, stays: false },
        Toward::Group => {
            let own = fields.loops && igmp::joined(link, dst);
            Out::Many { link, mac: igmp::group_mac(dst), own, stays: fields.ttl == 0 }
        }
        Toward::Next(ip) => Out::Next { link, ip },
    };
    Ok((out, mtu))
}

/// Send a whole packet of this host, which was to leave by `out`, as the firewall
/// may translate it: to another host, maybe, and by another way then, still as `fields`
/// wish. It leaves in packets of at most `most` bytes.
fn depart(packet: &[u8], out: Out, most: u16, fields: &Fields) -> Result<(), TxError> {
    let (mut pass, mut journey) = (Pass::default(), Journey::default());
    let copy = |packet: &[u8]| {
        let mut copy = Vec::new();
        copy.try_reserve_exact(packet.len()).map_err(|_| TxError::NoBufs)?;
        copy.extend_from_slice(packet);
        Ok::<_, TxError>(copy)
    };
    let mut now = match firewall::departs(packet, false, out.link(), &mut pass, &mut journey) {
        Goes::On => copy(packet)?,
        Goes::As(new) => new,
        Goes::Nowhere => return Err(TxError::Filtered),
    };
    let (mut out, mut most) = (out, most);
    if now[16..20] != packet[16..20] {
        let [src, dst] = [12, 16].map(|at| [now[at], now[at + 1], now[at + 2], now[at + 3]]);
        // What a rule redirects to this host itself is here for each of its interfaces.
        let wish = if is_local_addr(dst) { Wish::default() } else { fields.wish };
        let by_route;
        (out, by_route) = way_out(src, dst, &Fields { ttl: now[8], wish, foreign: true, ..*fields })?;
        most = most.min(by_route);
    }
    match firewall::leaves(&now, packet, false, out.link(), &mut pass, &mut journey) {
        Goes::On => {}
        Goes::As(new) => now = new,
        Goes::Nowhere => return Err(TxError::Filtered),
    }
    if out == Out::Loopback {
        return send_loopback(now, pass);
    }
    // That net is on no wire (RFC 1122 section 3.2.1.3).
    if now[12] == 127 {
        return Err(TxError::NoRoute);
    }
    let mtu = with_config(|cfg| cfg.mtu_by(out.link()));
    let packets = forward::cut4(copy(&now)?, most.min(mtu))?;
    send_out(out, packets, pass, true, |_| Ok(now))
}

/// Give `packets`, which the firewall lets out with `pass`, to the way `out`.
/// `foreign` ones can be from an address that is not this host's. `whole` makes
/// the datagram they carry in one packet, for this host.
fn send_out(
    out: Out,
    packets: Vec<Vec<u8>>,
    pass: Pass,
    foreign: bool,
    whole: impl FnOnce(&[Vec<u8>]) -> Result<Vec<u8>, TxError>,
) -> Result<(), TxError> {
    let (link, next_hop) = match out {
        Out::Loopback => return packets.into_iter().try_for_each(|packet| send_loopback(packet, pass)),
        Out::Next { link, ip } => (link, ip),
        Out::Many { link, mac, own, stays } => {
            // This host receives the datagram whole; the wire takes its packets.
            let whole = if own { Some(whole(&packets)?) } else { None };
            let mut frames = Vec::new();
            frames.try_reserve_exact(packets.len()).map_err(|_| TxError::NoBufs)?;
            for packet in packets.iter().filter(|_| !stays) {
                frames.push(
                    prepare_frame(link, &mac, ethernet::ETHERTYPE_IPV4, packet, foreign)
                        .map_err(|_| TxError::NoBufs)?,
                );
            }
            if let Some(whole) = whole {
                enqueue_local_packet(whole, link, pass)?;
            }
            // Loopback already accepted this datagram. A device refusal here
            // cannot be reported as send failure without inviting a duplicate.
            for frame in frames {
                if give(link, frame).is_ok() {
                    counters::count(Mib::IpOutTransmits);
                }
            }
            return Ok(());
        }
    };
    let mac = if let Some(mac) = neighbor_mac(link, &next_hop, arp_pending::is_asked(&packets)) {
        mac
    } else {
        if link_mac(link).is_none() {
            return Err(TxError::NoRoute);
        }
        return arp_pending::enqueue_arp_pending(link, next_hop, packets, foreign, None);
    };
    packets.iter().try_for_each(|packet| send_ipv4_to(link, &mac, packet, foreign))
}

/// The milliseconds since midnight UT, for RFC 791's time stamps.
pub(super) fn since_midnight() -> u32 {
    let (seconds, nanos) = crate::time::get_real_time_ns();
    (seconds.rem_euclid(86_400) * 1_000 + nanos / 1_000_000) as u32
}

fn route_output(
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
    fields: Fields,
    payload: &[u8],
    mode: u8,
) -> Result<(), TxError> {
    let total = ipv4::IPV4_HEADER_MIN_SIZE + fields.options.len() + payload.len();
    if total > usize::from(u16::MAX) {
        return Err(TxError::MsgSize);
    }
    let (mut dst, mut fields, options) = (dst, fields, fields.options);
    let leaving;
    if !options.is_empty() {
        leaving = options.leaving(src, dst, is_local_addr, since_midnight());
        (dst, fields.options) = (options.first_hop(dst), &leaving);
    }
    let (out, mut mtu) = way_out(src, dst, &fields)?;
    if mode == pmtu::PROBE {
        mtu = with_config(|cfg| cfg.mtu_by(out.link()));
    }
    let whole = |flags| {
        let id = ipv4::Ipv4Packet::next_id();
        ipv4::Ipv4Packet::try_build_as(src, dst, protocol, fields, payload, id, flags)
    };
    if out == Out::Loopback && total <= usize::from(mtu) {
        let packet = whole(fragment::DONT_FRAGMENT)?;
        return match firewall::lets_out4(&packet, packet.len(), out.link(), fields.seen) {
            Ok(pass) => send_loopback(packet, pass),
            Err(Stopped::Changes) => depart(&packet, out, mtu, &fields),
            Err(_) => Err(TxError::Filtered),
        };
    }
    // A broadcast, or a packet to a group, goes to the link whole: no path lies
    // past it that this host knows of.
    let path = match (mode, out) {
        (pmtu::WANT | pmtu::DO, Out::Next { .. }) => learned_path_mtu(dst).unwrap_or(u16::MAX),
        _ => u16::MAX,
    };
    let send = pmtu::plan(mode, total, mtu, path);
    if let pmtu::Send::TooBig(_) = send {
        counters::count(Mib::IpFragFails);
        return Err(TxError::MsgSize);
    }
    let packets = datagram_packets(src, dst, protocol, fields, payload, send)?;
    // The firewall sees the datagram, not its fragments.
    let mut pass = Pass::default();
    if firewall::sees_output() {
        let built;
        let (packet, most) = match &packets[..] {
            [packet] => (packet, mtu),
            _ => {
                built = whole(0)?;
                (&built, if let pmtu::Send::Fragments(most) = send { most } else { mtu })
            }
        };
        pass = match firewall::lets_out4(packet, total, out.link(), fields.seen) {
            Ok(pass) => pass,
            Err(Stopped::Changes) => return depart(packet, out, most, &fields),
            Err(_) => return Err(TxError::Filtered),
        };
    }
    send_out(out, packets, pass, fields.foreign, |_| whole(fragment::DONT_FRAGMENT))
}

/// Send an ICMP echo request (ping)
#[allow(dead_code)] // Public API
pub fn ping(dst_ip: [u8; 4]) -> Result<(), &'static str> {
    ping_from(config().source(dst_ip), dst_ip)
}

/// `ping` from `src`, an address of this host's.
pub fn ping_from(src: [u8; 4], dst_ip: [u8; 4]) -> Result<(), &'static str> {
    let icmp_packet =
        icmp::IcmpPacket::try_echo_request(1, 1, b"breenix ping").map_err(TxError::description)?;
    icmp::send(src, dst_ip, ipv4::DEFAULT_TTL, &icmp_packet).map_err(TxError::description)
}
