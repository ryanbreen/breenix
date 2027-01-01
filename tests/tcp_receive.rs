//! Host wire checks for the production TCP receiver with an injected clock and NIC.
#![feature(allocator_api)]
extern crate alloc;
extern crate self as log;
extern crate self as net;
extern crate self as spin;
extern crate spin as spin_crate;

pub use spin_crate::Once;
use std::cell::{Cell, RefCell};

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { panic!($($arg)*) };
}

pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|err| err.into_inner())
    }
    pub fn is_locked(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }
}
pub mod sync {
    pub use super::Mutex as SpinLock;
}

#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
#[path = "fixtures/first_use.rs"]
pub mod first_use;
pub mod syscall {
    pub use super::errno;
}
pub mod signal {
    pub mod constants {
        pub const SIGURG: u32 = 23;
    }
}
pub mod process {
    pub mod process {
        pub type ProcessId = u64;
    }
    pub mod user_ns {
        pub struct UserNs;
        impl UserNs {
            pub fn uid(&self, user: crate::fs::attrs::Kuid) -> u32 {
                user.number()
            }
        }
    }
    pub mod namespaces {
        pub fn user_ns() -> super::user_ns::UserNs {
            super::user_ns::UserNs
        }
    }
}
#[allow(dead_code)] // The tables read users alone.
#[path = "../kernel/src/fs/ids.rs"]
pub mod ids;
pub mod fs {
    pub use crate::ids as attrs;
}
pub mod per_cpu {
    pub fn preemption_hold() {}
    pub fn preemption_release() {}
}
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}
struct TimerStep;
static TIMER_ENTRY: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub fn arch_halt_while_blocked() {
    std::panic::resume_unwind(Box::new(TimerStep));
}

fn step_timer() {
    let stopped = std::panic::catch_unwind(*TIMER_ENTRY.get().unwrap()).unwrap_err();
    assert!(stopped.is::<TimerStep>());
}
pub mod task {
    pub mod scheduler {
        #[derive(PartialEq)]
        pub enum WakeOutcome {
            NoTarget,
            Woken,
        }
        pub fn wake_thread_any_context(_: u64) -> WakeOutcome {
            WakeOutcome::Woken
        }
        pub fn unblock_thread(_: u64) {}
        pub fn current_thread_id() -> Option<u64> {
            Some(1)
        }
        pub fn yield_current() {}
        pub struct Scheduler;
        impl Scheduler {
            pub fn block_current(&mut self) {}
            pub fn block_current_for_io(&mut self) {
                unreachable!()
            }
            pub fn block_current_for_timer(&mut self, _: u64) {}
        }
        pub fn with_current<R>(f: impl FnOnce(&mut Scheduler) -> R) -> Option<R> {
            Some(f(&mut Scheduler))
        }
    }
    pub use crate::first_use;
    pub mod kthread {
        pub struct KthreadHandle;
        impl KthreadHandle {
            pub fn tid(&self) -> u64 {
                1
            }
        }
        pub fn service(entry: fn(), _: &str) -> Result<KthreadHandle, ()> {
            assert!(crate::TIMER_ENTRY.set(entry).is_ok());
            Ok(KthreadHandle)
        }
    }
}
pub mod ipc {
    pub mod poll {
        pub mod events {
            pub const POLLIN: i16 = 1;
            pub const POLLPRI: i16 = 2;
            pub const POLLOUT: i16 = 4;
            pub const POLLERR: i16 = 8;
            pub const POLLHUP: i16 = 16;
            pub const POLLRDHUP: i16 = 0x2000;
        }
    }
}
pub mod socket {
    pub mod opts {
        #[derive(Clone, Copy)]
        pub struct Keepalive {
            pub idle: u32,
            pub interval: u32,
            pub count: u32,
        }
    }
    pub mod object {
        pub struct Socket {
            pub common: Common,
            pub family: u16,
        }
        pub struct Common {
            pub uid: crate::fs::attrs::Kuid,
        }
        impl Common {
            pub fn ino(&self) -> u64 {
                1
            }
            pub fn notify(&self) {}
            pub fn notify_readable(&self) {}
            pub fn notify_writable(&self) {}
            pub fn set_error(&self, _: i32) {}
            pub fn signal_owner(&self, _: u32) {}
        }
    }
}
pub mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        let ms = super::CLOCK.get();
        (ms / 1000, ms % 1000 * 1_000_000)
    }
}
#[allow(dead_code)] // UDP and Unix rows come from the same module.
#[path = "../kernel/src/net/socket_rows.rs"]
pub mod socket_rows;
pub mod ipv4 {
    pub const IPV4_HEADER_MIN_SIZE: usize = 20;
    pub const DEFAULT_TTL: u8 = 64;
    pub const PROTOCOL_TCP: u8 = 6;
    pub struct Ipv4Packet<'a> {
        pub src_ip: [u8; 4],
        pub dst_ip: [u8; 4],
        pub link: super::interface::Link,
        pub payload: &'a [u8],
    }
}
#[path = "../kernel/src/net/ip.rs"]
pub mod ip;
#[allow(dead_code)] // TCP names its header and its addresses.
#[path = "../kernel/src/net/ipv6.rs"]
pub mod ipv6;
#[allow(dead_code)] // No fragment reaches TCP.
#[path = "../kernel/src/net/reassembly.rs"]
pub mod reassembly;
#[allow(dead_code)] // No fragment reaches TCP.
#[path = "../kernel/src/net/fragment6.rs"]
pub mod fragment6;
#[path = "../tools/test-support/no_arp_pending.rs"]
pub mod arp_pending;
#[path = "../tools/test-support/no_firewall.rs"]
pub mod firewall;
pub mod icmpv6 {
    pub fn draws_errors(_: u8) -> bool {
        unreachable!("no ICMPv6 runs here")
    }
}
#[allow(dead_code)] // `ipv6::build` can fail; nothing here calls it.
pub enum TxError {
    NoBufs,
    MsgSize,
}
/// These checks run over IPv4. tools/tcp-host-tests has IPv6's.
pub mod inet6 {
    use super::interface::{Link, Wish};
    use super::ipv6::{Addr, Marks};
    use super::{packet, BatchError};

    pub enum Sender {
        Tcp,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct Fit {
        pub most: u32,
    }
    impl Fit {
        pub const CUT: Self = Self { most: u32::MAX };
    }
    pub fn path_mtu(_: Option<&Addr>, _: &Addr, _: Wish, _: Fit) -> u32 {
        unreachable!()
    }
    pub fn way(_: Option<&Addr>, _: &Addr, _: Wish) -> Link {
        unreachable!()
    }
    pub fn here(_: Option<&Addr>, _: &Addr, _: Wish) -> Option<Link> {
        unreachable!()
    }
    pub fn hop_limit(_: Link) -> u8 {
        unreachable!()
    }
    pub fn output(_: &Addr, _: &Addr, _: u8, _: Marks, _: &[u8], _: Sender) -> Result<(), ()> {
        unreachable!()
    }
    pub fn send_tcp_fragments(
        _: &Addr,
        _: &Addr,
        _: Marks,
        _: packet::Head,
        _: &packet::Fragments,
    ) -> Result<(), BatchError> {
        unreachable!()
    }
}
#[allow(dead_code)] // TCP names only its links.
#[path = "../kernel/src/net/interface.rs"]
pub mod interface;
#[allow(dead_code)]
#[path = "../kernel/src/net/ethernet.rs"]
pub mod ethernet;
#[path = "../kernel/src/net/flow.rs"]
pub mod flow;

pub fn try_send_syn_ack(
    src: [u8; 4],
    dst: [u8; 4],
    _: Option<(interface::Link, [u8; 6])>,
    marks: ipv6::Marks,
    payload: &[u8],
) -> Result<(), ()> {
    send_ipv4_from(src, dst, ipv4::PROTOCOL_TCP, marks, payload)
}

/// Loopback flows take no segmentation-offload batch.
#[derive(Debug, PartialEq, Eq)]
pub enum BatchError {
    Unavailable,
    #[allow(dead_code)] // the device-refused case; loopback has no device
    Refused,
}
pub fn tcp_batch_limit(_: [u8; 4], _: [u8; 4], _: interface::Wish) -> Option<usize> {
    None
}
/// The device always has room.
pub fn is_full(_: ip::Ip, _: ip::Ip, _: [u8; 4], _: interface::Wish) -> bool {
    false
}
pub fn doubt(_: ip::Ip, _: ip::Ip, _: interface::Wish) {}
pub fn send_tcp_fragments(
    _: [u8; 4],
    _: [u8; 4],
    _: ipv6::Marks,
    _: packet::Head,
    _: &packet::Fragments,
    _: Option<u16>,
) -> Result<(), BatchError> {
    Err(BatchError::Unavailable)
}
pub fn net_lock_guard() {}
pub fn loopback_work_queued() {}
pub fn loopback_work_done() {}
pub fn drain_loopback_queue() {}
pub fn current_packet_src() -> Option<(interface::Link, [u8; 6])> {
    None
}
pub struct Config {
    pub ip_addr: [u8; 4],
    pub mtu: u16,
    pub loopback_mtu: u32,
}
pub fn config() -> Config {
    Config { ip_addr: LOCAL, mtu: 1500, loopback_mtu: 65536 }
}
pub fn with_config<R>(ask: impl FnOnce(&Config) -> R) -> R {
    ask(&config())
}
impl Config {
    pub fn is_local(&self, addr: [u8; 4]) -> bool {
        addr == self.ip_addr
    }
    pub fn mtu_by(&self, _: interface::Link) -> u16 {
        self.mtu
    }
    pub fn way(&self, _: [u8; 4], _: [u8; 4], _: interface::Wish) -> Option<interface::Way> {
        let link = interface::Link::Loopback;
        Some(interface::Way { link, source: self.ip_addr, toward: interface::Toward::Here, mtu: 0, table: 0 })
    }
}
pub fn link_toward(_: ip::Ip, _: ip::Ip, _: interface::Wish) -> interface::Link {
    interface::Link::Ethernet(0)
}
pub fn mtu_toward(_: ip::Ip, _: ip::Ip, _: interface::Wish) -> u16 {
    with_config(|config| config.mtu_by(interface::Link::Ethernet(0)))
}
pub fn local_ip_of_inbound(_: &Config, dst: [u8; 4]) -> [u8; 4] {
    dst
}

const LOCAL: [u8; 4] = std::net::Ipv4Addr::LOCALHOST.octets();
const PEER: [u8; 4] = LOCAL;
const MSS: [u8; 4] = [2, 4, 5, 116];

thread_local! {
    static CLOCK: Cell<u64> = const { Cell::new(1000) };
    static REFUSE_NEXT_OUTPUT: Cell<bool> = const { Cell::new(false) };
    static OUTPUT: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}
pub fn send_ipv4_from(_: [u8; 4], _: [u8; 4], _: u8, _: ipv6::Marks, data: &[u8]) -> Result<(), ()> {
    if REFUSE_NEXT_OUTPUT.replace(false) {
        return Err(());
    }
    OUTPUT.with_borrow_mut(|packets| packets.push(data.to_vec()));
    Ok(())
}

#[allow(dead_code)]
pub mod icmp {
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct TcpMtuQuote {
        pub src: super::ip::Ip,
        pub dst: super::ip::Ip,
        pub src_port: u16,
        pub dst_port: u16,
    }
    impl TcpMtuQuote {
        pub(crate) fn smaller_mss(&self, _: u16, _: u16, _: u32, _: usize) -> Option<u16> {
            None
        }
    }
}

/// The ISN key and ephemeral-port search tcp.rs uses since #3240's RFC 6528 /
/// RFC 6056 change, at the path tcp.rs names it by.
#[allow(dead_code)]
#[path = "../kernel/src/net/tcp_ident.rs"]
mod tcp_ident;

/// The kernel's keyed hash, which `tcp_ident` names as `crate::random::blake2s`
/// and which wipes its state through its sibling `erase`.
#[allow(dead_code)]
#[path = "../kernel/src/random/blake2s.rs"]
mod blake2s;
#[path = "../kernel/src/random/erase.rs"]
mod erase;
#[path = "../kernel/src/random/siphash.rs"]
mod siphash;

/// The hash, and a random pool whose `is_ready` returns true and whose `fill`
/// writes a fixed byte pattern, so these checks are deterministic.
mod random {
    pub(crate) use super::{blake2s, erase, siphash};

    pub fn is_ready() -> bool {
        true
    }

    pub fn fill(out: &mut [u8]) {
        for (index, byte) in out.iter_mut().enumerate() {
            *byte = index as u8;
        }
    }
}

#[allow(dead_code)]
#[path = "../kernel/src/net/packet.rs"]
pub mod packet;

pub mod memory {
    pub mod dma {
        use std::alloc::{alloc_zeroed, Layout};

        pub enum Limit {
            Any,
        }
        pub struct DmaBuffer(*mut u8);

        impl DmaBuffer {
            pub fn leak(self) -> (*mut u8, u64) {
                (self.0, self.0 as u64)
            }
        }

        pub fn alloc(bytes: usize, _: Limit) -> Option<DmaBuffer> {
            let layout = Layout::from_size_align(bytes, 4096).ok()?;
            let ptr = unsafe { alloc_zeroed(layout) };
            (!ptr.is_null()).then_some(DmaBuffer(ptr))
        }
    }
}

#[allow(dead_code)] // The other protocols count through it too.
#[path = "../kernel/src/net/counters.rs"]
pub mod counters;
#[allow(dead_code)]
#[path = "../kernel/src/net/tcp.rs"]
pub mod tcp;
use tcp::{ConnectionId, TcpFlags, TcpHeader};

// The production TCP table and timer are global even though the wire and
// clock belong to the test driving them.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock();
    tcp::provision_packet_frames();
    guard
}

fn take_output() -> Vec<Vec<u8>> {
    OUTPUT.with_borrow_mut(std::mem::take)
}

fn receive(id: ConnectionId, seq: u32, ack: u32, flags: TcpFlags, options: &[u8], payload: &[u8]) {
    let mut packet = tcp::build_tcp_packet(
        id.remote_port,
        id.local_port,
        seq,
        ack,
        flags,
        60000,
        payload,
    );
    packet.splice(20..20, options.iter().copied());
    packet[12] = ((20 + options.len()) / 4) as u8 * 16;
    let checksum = tcp::tcp_checksum(PEER, LOCAL, &packet);
    packet[16..18].copy_from_slice(&checksum.to_be_bytes());
    tcp::handle_tcp(
        &ipv4::Ipv4Packet {
            src_ip: PEER,
            dst_ip: LOCAL,
            link: interface::Link::Loopback,
            payload: &packet,
        },
        packet.as_slice(),
    );
}

fn handshake(port: u16, seq: u32, options: &[u8]) -> (ConnectionId, u32, Vec<u8>) {
    let id = ConnectionId {
        local_ip: LOCAL.into(),
        local_port: port,
        remote_ip: PEER.into(),
        remote_port: 44000,
    };
    let listener =
        tcp::tcp_listen(LOCAL, port, 4, 1, false, ipv4::DEFAULT_TTL, 212_992, 0, None).unwrap();
    receive(id, seq.wrapping_sub(1), 0, TcpFlags::syn(), options, &[]);
    tcp::drain_deferred_tx();
    let syn_ack = take_output().pop().unwrap();
    let header = TcpHeader::parse(&syn_ack).unwrap().0;
    assert!(header.flags.syn && header.flags.ack);
    let ack = header.seq_num.wrapping_add(1);
    receive(id, seq, ack, TcpFlags::ack(), &[], &[]);
    assert_eq!(tcp::tcp_accept(listener), Some(id));
    tcp::tcp_unlisten(listener);
    (id, ack, syn_ack)
}

fn ack_fields(packet: &[u8]) -> (u32, u16, &[u8]) {
    let header_len = (packet[12] >> 4) as usize * 4;
    let header = TcpHeader::parse(packet).unwrap().0;
    assert!(header.flags.ack);
    (header.ack_num, header.window_size, &packet[20..header_len])
}

#[test]
fn receive_path_releases_queued_bytes_and_fin_across_sequence_wrap() {
    let _serial = serial();
    let start = u32::MAX - 1;
    let (id, ack, syn_ack) = handshake(40001, start, &MSS);
    assert_eq!(ack_fields(&syn_ack).2, &[2, 4, 64, 0]);
    receive(id, 1, ack, TcpFlags::fin_ack(), &[], b"def");
    let mut output = [0; 16];
    assert!(!tcp::tcp_has_data(&id));
    let gap_ack = take_output();
    assert_eq!(ack_fields(&gap_ack[0]).0, start);
    assert!(ack_fields(&gap_ack[0]).2.is_empty());
    receive(id, start, ack, TcpFlags::ack(), &[], b"abc");
    assert_eq!(tcp::tcp_recv(&id, &mut output), Ok(6));
    assert_eq!(&output[..6], b"abcdef");
    assert_eq!(tcp::tcp_recv(&id, &mut output), Ok(0));
    assert_eq!(ack_fields(&take_output()[0]).0, 5);
}

#[test]
fn receive_path_negotiates_sack_and_prioritizes_newest_merged_block() {
    let _serial = serial();
    let options = [2, 4, 5, 116, 4, 2, 0, 0];
    let (id, ack, syn_ack) = handshake(40002, 100, &options);
    assert_eq!(ack_fields(&syn_ack).2, &[2, 4, 64, 0, 4, 2, 0, 0]);
    for (seq, data) in [(106, b"ghi"), (112, b"mno"), (109, b"jkl")] {
        receive(id, seq, ack, TcpFlags::ack(), &[], data);
        let packets = take_output();
        assert_eq!(ack_fields(&packets[0]).0, 100);
        if seq == 106 {
            let options = ack_fields(&packets[0]).2;
            assert_eq!(
                options.get(..10),
                Some(&[5, 10, 0, 0, 0, 106, 0, 0, 0, 109][..])
            );
        }
        if seq == 109 {
            let options = ack_fields(&packets[0]).2;
            assert_eq!(&options[..10], &[5, 10, 0, 0, 0, 106, 0, 0, 0, 115]);
        }
    }
    receive(id, 100, ack, TcpFlags::ack(), &[], b"abcdef");
    assert_eq!(ack_fields(&take_output()[0]).0, 115);
    let mut output = [0; 15];
    assert_eq!(tcp::tcp_recv(&id, &mut output), Ok(15));
    assert_eq!(&output, b"abcdefghijklmno");
}

#[test]
fn receive_path_scales_only_after_syn_and_reopens_a_closed_window() {
    let _serial = serial();
    let options = [2, 4, 5, 116, 3, 3, 5, 0];
    let (id, ack, syn_ack) = handshake(40003, 1000, &options);
    let (_, field, options) = ack_fields(&syn_ack);
    assert_eq!(field, u16::MAX);
    let option = options.windows(3).find(|option| option[..2] == [3, 3]);
    let shift = option.expect("SYN+ACK must echo the offer")[2];
    assert!(shift > 0 && shift <= 14);
    tcp::tcp_set_options(&id, || tcp::ConnOptions {
        rcvbuf: 212_992,
        sndbuf: 212_992,
        keepalive: None,
        reuse: false,
        device: None,
        fields: 64.into(),
        nodelay: false,
        cork: false,
        push: false,
        oobinline: false,
        signals_urgent: false,
    });
    receive(id, 1000, ack, TcpFlags::ack(), &[], &vec![0; 1396]);
    receive(id, 2396, ack, TcpFlags::ack(), &[], &vec![0; 1396]);
    let packets = take_output();
    let (_, window, _) = ack_fields(packets.last().unwrap());
    let remaining = (window as usize) << shift;
    assert!(remaining > 65_535);
    let capacity = 106_496;
    assert!(remaining <= capacity - 2792 && capacity - 2792 - remaining < 1 << shift);

    let mut seq = 3792;
    for chunk in vec![0; remaining].chunks(1396) {
        receive(id, seq, ack, TcpFlags::ack(), &[], chunk);
        seq += chunk.len() as u32;
    }
    assert_eq!(ack_fields(take_output().last().unwrap()).1, 0);
    let mut buffer = [0; 1396];
    assert_eq!(tcp::tcp_recv(&id, &mut buffer), Ok(1396));
    let update = take_output();
    assert_eq!(update.len(), 1, "window must reopen when the app reads");
    assert!(ack_fields(&update[0]).1 > 0);
}

#[test]
fn receive_path_clips_hole_and_fin_at_the_advertised_right_edge() {
    let _serial = serial();
    let (id, ack, _) = handshake(40004, 100, &MSS);
    // The SYN window is 65535. The last two bytes straddle its right edge;
    // neither the byte beyond the edge nor the FIN may be accepted yet.
    receive(id, 65634, ack, TcpFlags::fin_ack(), &[], b"xy");
    assert_eq!(ack_fields(&take_output()[0]).0, 100);
    let mut seq = 100;
    for chunk in vec![0; 65534].chunks(1396) {
        receive(id, seq, ack, TcpFlags::ack(), &[], chunk);
        seq += chunk.len() as u32;
    }
    assert_eq!(ack_fields(take_output().last().unwrap()).0, 65635);
    let mut output = vec![0; 65536];
    assert_eq!(tcp::tcp_recv(&id, &mut output), Ok(65535));
    assert_eq!(output[65534], b'x');
    assert!(!tcp::tcp_has_data(&id));
}

#[test]
fn receive_path_acknowledges_a_pair_or_flushes_at_the_timer_deadline() {
    let _serial = serial();
    let (id, ack, _) = handshake(40005, 500, &MSS);
    receive(id, 500, ack, TcpFlags::ack(), &[], b"abc");
    assert!(take_output().is_empty());
    receive(id, 503, ack, TcpFlags::ack(), &[], b"def");
    let output = take_output();
    assert_eq!(output.len(), 1);
    assert_eq!(ack_fields(&output[0]).0, 506);
    receive(id, 506, ack, TcpFlags::ack(), &[], b"ghi");
    assert!(take_output().is_empty());
    CLOCK.set(1009);
    step_timer();
    assert!(take_output().is_empty());
    CLOCK.set(1010);
    step_timer();
    let output = take_output();
    assert_eq!(output.len(), 1);
    assert_eq!(ack_fields(&output[0]).0, 509);
}

#[test]
fn receive_path_read_preserves_pending_ack_unless_window_closed() {
    let _serial = serial();
    let options = [2, 4, 5, 116, 3, 3, 0, 0];
    let (id, ack, _) = handshake(40006, 300, &options);
    tcp::tcp_set_options(&id, || tcp::ConnOptions {
        rcvbuf: 212_992,
        sndbuf: 212_992,
        keepalive: None,
        reuse: false,
        device: None,
        fields: 64.into(),
        nodelay: false,
        cork: false,
        push: false,
        oobinline: false,
        signals_urgent: false,
    });
    take_output();
    let payload = [0x5a; 1396];
    receive(id, 300, ack, TcpFlags::ack(), &[], &payload);
    assert!(take_output().is_empty());
    let mut output = [0; 1396];
    assert_eq!(tcp::tcp_recv(&id, &mut output), Ok(1396));
    assert_eq!(output, payload);
    assert!(take_output().is_empty());

    receive(id, 1696, ack, TcpFlags::ack(), &[], &payload);
    let packets = take_output();
    assert_eq!(packets.len(), 1);
    assert_eq!(ack_fields(&packets[0]).0, 3092);
}

#[test]
fn receive_path_retries_refused_immediate_ack_with_current_sack() {
    let _serial = serial();
    let options = [2, 4, 5, 116, 4, 2, 0, 0];
    let (id, ack, _) = handshake(40007, 500, &options);
    REFUSE_NEXT_OUTPUT.set(true);
    receive(id, 503, ack, TcpFlags::ack(), &[], b"def");
    assert!(take_output().is_empty());
    CLOCK.set(1010);
    step_timer();
    let packets = take_output();
    assert_eq!(packets.len(), 1);
    let (ack, _, options) = ack_fields(&packets[0]);
    assert_eq!(ack, 500);
    assert_eq!(&options[..10], &[5, 10, 0, 0, 1, 247, 0, 0, 1, 250]);
}

fn retransmit_timeouts() -> u64 {
    let text = tcp::proc_net_tcp_stats().unwrap();
    text.lines()
        .find_map(|line| line.strip_prefix("retransmit_timeouts: "))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn retransmission_timeouts_count_each_resend_and_nothing_else() {
    let _serial = serial();
    let before = retransmit_timeouts();
    let id = tcp::tcp_connect(LOCAL, 40012, PEER, 44012, 1, 64, 212_992).unwrap();
    let syn = take_output().remove(0);
    let syn_seq = TcpHeader::parse(&syn).unwrap().0.seq_num;

    // The SYN's timer runs out: it is sent again and counted.
    CLOCK.set(CLOCK.get() + 1000);
    step_timer();
    assert!(take_output().contains(&syn));
    assert_eq!(retransmit_timeouts(), before + 1);

    let ack = syn_seq.wrapping_add(1);
    receive(id, 7000 - 1, ack, TcpFlags::syn_ack(), &MSS, &[]);
    take_output();
    assert_eq!(tcp::tcp_sendmsg(&id, &[7; 100], false), Ok(100));
    assert_eq!(take_output().len(), 1);

    // Unacknowledged data: the timeout sends it again and counts once.
    CLOCK.set(CLOCK.get() + 10_000);
    step_timer();
    let resent = take_output();
    assert!(resent.iter().any(|packet| TcpHeader::parse(packet).unwrap().1 == [7; 100]));
    assert_eq!(retransmit_timeouts(), before + 2);

    // With the data acknowledged, a later timer pass leaves the count at two.
    receive(id, 7000, ack.wrapping_add(100), TcpFlags::ack(), &[], &[]);
    take_output();
    CLOCK.set(CLOCK.get() + 200_000);
    step_timer();
    assert_eq!(retransmit_timeouts(), before + 2);
}

#[test]
fn receive_path_uses_scaled_peer_window_only_after_active_handshake() {
    let _serial = serial();
    let id = tcp::tcp_connect(LOCAL, 40008, PEER, 44000, 1, 64, 212_992).unwrap();
    let packets = take_output();
    let syn = TcpHeader::parse(&packets[0]).unwrap().0;
    assert!(syn.flags.syn && !syn.flags.ack);
    assert_eq!(syn.window_size, u16::MAX);
    assert_eq!(
        &packets[0][20..],
        &[2, 4, 64, 0, 3, 3, 3, 4, 2, 0, 0, 0]
    );

    CLOCK.set(2000);
    step_timer();
    let retry = take_output();
    assert!(retry.iter().any(|packet| packet == &packets[0]));

    let start = 1200;
    let ack = syn.seq_num.wrapping_add(1);
    let options = [2, 4, 5, 116, 3, 3, 1, 0];
    receive(id, start - 1, ack, TcpFlags::syn_ack(), &options, &[]);
    let handshake_ack = take_output();
    let (_, window, options) = ack_fields(&handshake_ack[0]);
    assert_eq!(usize::from(window) << 3, 106_496);
    assert!(options.is_empty());

    tcp::tcp_set_options(&id, || tcp::ConnOptions {
        rcvbuf: 212_992,
        sndbuf: 212_992,
        keepalive: None,
        reuse: false,
        device: None,
        fields: 64.into(),
        nodelay: false,
        cork: false,
        push: false,
        oobinline: false,
        signals_urgent: false,
    });
    let data = vec![0; 85_000];
    assert_eq!(tcp::tcp_sendmsg(&id, &data, false), Ok(data.len()));
    let payload_len = |packets: Vec<Vec<u8>>| -> usize {
        packets
            .iter()
            .map(|p| TcpHeader::parse(p).unwrap().1.len())
            .sum()
    };
    let peer_window = || tcp::tcp_sender_info(&id).unwrap().send_window;
    assert_eq!(peer_window(), 60_000, "SYN+ACK window is unscaled");
    // Below that window, the congestion window admits the initial window.
    // The SYN above was sent again by its timer, so that is one of the
    // 1396-byte segments the SYN+ACK's MSS allows (RFC 5681 3.1).
    assert_eq!(payload_len(take_output()), 1396);
    receive(id, start, ack, TcpFlags::ack(), &[], &[]);
    tcp::drain_deferred_tx();
    assert_eq!(peer_window(), 120_000, "ordinary peer ACK scales the window");
    // The peer resets: the connection's unacknowledged data and its timer
    // leave the shared table, so no later check's clock fires them.
    receive(id, start, ack, TcpFlags::rst(), &[], &[]);
    assert_eq!(tcp::tcp_get_state(&id), Some(tcp::TcpState::Closed));
}

/// A SYN+ACK leaves with the processing of the SYN that asked for it, as the
/// ACKs and resets TCP sends from the receive path do. A device that cannot
/// take a transmission while its RX ring is being consumed holds it in its own
/// driver (`drivers/virtio/tx_hold.rs`); TCP does not queue for one device.
#[test]
fn syn_ack_leaves_while_the_syn_is_processed() {
    let _serial = serial();
    let id = ConnectionId {
        local_ip: LOCAL.into(),
        local_port: 40100,
        remote_ip: PEER.into(),
        remote_port: 44100,
    };
    tcp::tcp_listen(LOCAL, 40100, 4, 1, false, ipv4::DEFAULT_TTL, 212_992, 0, None).unwrap();
    take_output();
    receive(id, 9, 0, TcpFlags::syn(), &MSS, &[]);
    let output = take_output();
    assert_eq!(output.len(), 1, "the SYN must be answered before anything drains a queue");
    let header = TcpHeader::parse(&output[0]).unwrap().0;
    assert!(header.flags.syn && header.flags.ack);
    assert_eq!(header.ack_num, 10);
    // The peer resets the half-open child, so its SYN+ACK timer leaves the
    // shared table before a later check moves the clock past it.
    receive(id, 10, 0, TcpFlags::rst(), &[], &[]);
    assert_ne!(tcp::tcp_get_state(&id), Some(tcp::TcpState::SynReceived));
}

/// The kernel's allocator maps a block above 512 KiB page by page, which it
/// refuses to do in an interrupt.
struct InInterrupt;
thread_local!(static IN_INTERRUPT: Cell<bool> = const { Cell::new(false) });
impl InInterrupt {
    fn refuses(size: usize) -> bool {
        size > 512 << 10 && IN_INTERRUPT.try_with(Cell::get).unwrap_or(false)
    }
}
// SAFETY: a request is refused with null, or passed to `System` as it is.
unsafe impl std::alloc::GlobalAlloc for InInterrupt {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if Self::refuses(layout.size()) {
            return std::ptr::null_mut();
        }
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn realloc(&self, at: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        if Self::refuses(size) {
            return std::ptr::null_mut();
        }
        unsafe { std::alloc::System.realloc(at, layout, size) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(at, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: InInterrupt = InInterrupt;

#[test]
fn a_table_grows_in_a_thread_before_an_interrupt_finds_it_full() {
    let _serial = serial();
    // A listener has at most `MAX_HALF_OPEN` of them.
    let port = |n: u16| 40111 + n / tcp::MAX_HALF_OPEN as u16;
    for at in port(0)..=port(2999) {
        tcp::tcp_listen(LOCAL, at, 4096, 1, false, ipv4::DEFAULT_TTL, 212_992, 0, None).unwrap();
    }
    let ids: Vec<_> = (0..3000)
        .map(|n| ConnectionId { local_ip: LOCAL.into(), local_port: port(n), remote_ip: PEER.into(), remote_port: 20000 + n })
        .collect();
    for (n, &id) in ids.iter().enumerate() {
        take_output();
        IN_INTERRUPT.set(true);
        receive(id, 700, 0, TcpFlags::syn(), &MSS, &[]);
        IN_INTERRUPT.set(false);
        assert_eq!(take_output().len(), 1, "SYN {n} got no answer");
        tcp::make_room();
    }
    for id in ids {
        assert_eq!(tcp::tcp_get_state(&id), Some(tcp::TcpState::SynReceived));
        receive(id, 701, 0, TcpFlags::rst(), &[], &[]);
    }
}
