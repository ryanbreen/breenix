//! UDP endpoints and a bounded address/port registry, independent of fd tables.
//!
//! One socket, of either family, and one registry serve both IP versions:
//! an address is an `Ip`, and an IPv6 socket that is not IPV6_V6ONLY holds its
//! port for IPv4 too (ipv6(7)).
use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

use super::addr::SockAddr;
use super::addr6::{check_bind, link_by, marks, way, Asked, Name, Way};
use super::datagram::{
    forgets_errors, forgets_paths, hears, named, poll_bits, takes_from, too_big, wish, Arrival,
    ErrorQueue, PacketQueue, Refused, Report, Sending, Wants, MSG_ERRQUEUE,
};
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::wait_until;
use crate::fs::attrs::Kuid;
use crate::net::counters::{self, Mib};
use crate::net::flow::{self, Flow};
use crate::net::icmp::Cause;
use crate::net::inet6::{self, Sender};
use crate::net::interface::Link;
use crate::net::ip::{Bound, Ip};
use crate::net::ipv4::{is_multicast, PROTOCOL_UDP};
use crate::net::ipv6::{self, Marks};
use crate::net::tcp_ident::{ephemeral_candidates, PortSet};
use crate::net::udp::payload_max;
use crate::syscall::errno::{
    EACCES, EADDRINUSE, EADDRNOTAVAIL, EAFNOSUPPORT, EAGAIN, ECONNABORTED, EDESTADDRREQ, EINVAL, EMSGSIZE,
    ENETUNREACH, ENOBUFS, ENOMEM, ENOTCONN, EOPNOTSUPP, EPIPE,
};

const AF_INET6: u16 = 10;
const MSG_OOB: u32 = 1;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_MORE: u32 = 0x8000;

/// Count `event` of a datagram whose other end is `peer`, with its version's.
fn count(peer: Ip, event: Mib) {
    if peer.is_v4() {
        counters::count(event);
    } else {
        counters::count6(event);
    }
}

/// Where a datagram goes, and what its packet's header says beyond that.
#[derive(Clone, Copy)]
struct Header {
    way: Way,
    src_port: u16,
    dst_port: u16,
    marks: Marks,
}
struct UdpCork {
    header: Header,
    data: Vec<u8>,
}
enum SendPlan {
    Immediate(Header),
    Buffered,
    Flush {
        cork: UdpCork,
        prefix_len: usize,
    },
}

/// A datagram that an ICMP error returned.
pub struct Returned<'a> {
    pub cause: Cause,
    pub src: (Ip, u16),
    pub dst: (Ip, u16),
    pub payload: &'a [u8],
}

pub struct UdpState {
    local: Option<(Bound, u16)>,
    /// The address that its program bound, if not the wildcard. It outlives the port
    /// (`disconnect`), and each later port is bound with it.
    address: Option<Ip>,
    peer: Option<(Ip, u16)>,
    /// The peer's `Way::zone`.
    zone: Option<Link>,
    /// The source connect(2) chose, while there is a peer and the binding names none.
    source: Option<Ip>,
    /// Its port is one that was free, and no program named it.
    chosen: bool,
    /// Its binding's number (`Binding`), while it has one.
    number: u64,
    /// The SO_REUSEPORT group it is bound in.
    group: Option<Kuid>,
    rx: PacketQueue,
    errors: ErrorQueue,
    cork: Option<UdpCork>,
    flushing_cork: bool,
}
impl UdpState {
    const fn new() -> Self {
        Self {
            local: None,
            address: None,
            peer: None,
            zone: None,
            source: None,
            chosen: false,
            number: 0,
            group: None,
            rx: PacketQueue::new(),
            errors: ErrorQueue::new(),
            cork: None,
            flushing_cork: false,
        }
    }
    /// The socket's end: the address that its program bound, also without a port, or the
    /// source connect(2) chose for a wildcard. `wildcard` is what an unbound socket has.
    fn local_ip(&self, wildcard: Ip) -> Ip {
        let addr = self.local.map(|(bound, _)| bound.addr).or(self.address).unwrap_or(wildcard);
        self.source.filter(|_| addr.is_any()).unwrap_or(addr)
    }
    /// Whether a packet to `dst` from `src`, whose port `receivers` found this
    /// socket at under the binding with `number`, is for it. A socket that has
    /// left that binding meanwhile can have another port.
    fn matches(&self, number: u64, dst: Ip, src: Ip, src_port: u16) -> bool {
        let Some((bound, _)) = self.local.filter(|_| self.number == number) else {
            return false;
        };
        let covered = match self.source.filter(|_| bound.addr.is_any()) {
            Some(source) => source == dst,
            None => bound.covers(dst),
        };
        covered && self.peer.is_none_or(|peer| peer == (src, src_port))
    }
    /// How specifically the binding names the flow, if the flow is its own. A
    /// wildcard of the packet's version comes before one of both.
    fn score(&self, number: u64, dst: Ip, src: Ip, src_port: u16) -> Option<u8> {
        self.matches(number, dst, src, src_port).then(|| {
            let local = self.local_ip(Ip::ANY_V4);
            let named = if !local.is_any() { 2 } else { u8::from(local.is_v4() == dst.is_v4()) };
            u8::from(self.peer.is_some()) * 3 + named
        })
    }
}

pub struct UdpSock {
    state: Mutex<UdpState>,
}

/// Protect every per-endpoint hold against ARM64 IRQ-return softirq and the
/// x86 preemptible loopback pump. Registry precedes this lock; opts is a leaf.
pub fn with_locked_masked<R>(udp: &UdpSock, f: impl FnOnce(&mut UdpState) -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    type Cpu = crate::arch_impl::x86_64::X86Cpu;
    #[cfg(target_arch = "aarch64")]
    type Cpu = crate::arch_impl::aarch64::Aarch64Cpu;
    use crate::arch_impl::traits::CpuOps;
    Cpu::without_interrupts(|| f(&mut udp.state.lock()))
}

#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn queued_matching(udp: &UdpSock, payload: &[u8]) -> u64 {
    crate::socket::udp::with_locked_masked(udp, |state| {
        state.rx.count(payload) as u64
    })
}
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn clear_queue(udp: &UdpSock) {
    crate::socket::udp::with_locked_masked(udp, |state| {
        state.rx.clear();
    });
}
#[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
pub(crate) fn with_ports_masked<R>(f: impl FnOnce() -> R) -> R {
    with_registry(|_registry| f())
}

impl UdpSock {
    pub fn new() -> Result<Self, i32> {
        Ok(Self {
            state: Mutex::new(UdpState::new()),
        })
    }
    pub(crate) fn detach(&mut self) -> Self {
        Self {
            state: Mutex::new(core::mem::replace(self.state.get_mut(), UdpState::new())),
        }
    }
    fn ensure_bound(&self, sk: &Arc<Socket>) -> Result<u16, i32> {
        if let Some(port) =
            crate::socket::udp::with_locked_masked(self, |s| s.local.map(|(_, p)| p))
        {
            return Ok(port);
        }
        Self::reserve(self, sk, Ip::any(sk.family == AF_INET6), 0, true)
    }
    /// Bind to `addr` and `port`, or to a free port when it is 0, and return
    /// the port. `automatic` is the bind a send or connect makes for a socket
    /// that has none: it keeps an address that the program bound before, and takes
    /// the port another thread has bound meanwhile, where bind() itself fails with
    /// EINVAL (POSIX bind).
    fn reserve(
        &self,
        sk: &Arc<Socket>,
        addr: Ip,
        port: u16,
        automatic: bool,
    ) -> Result<u16, i32> {
        let reuse = sk.common.reuseaddr();
        let bound = Bound { addr, v6only: sk.common.with_opts(|o| o.v6only) };
        let group = sk.common.port_group();
        if group.is_some() {
            flow::prepare();
        }
        let start = crate::random::next_u64();
        let owner = Arc::downgrade(sk);
        let chosen_here = port == 0;
        let bind = |port: u16| with_registry(|registry| {
            with_locked_masked(self, |state| {
                if let Some((_, port)) = state.local {
                    return if automatic { Ok(port) } else { Err(EINVAL) };
                }
                let addr = state.address.filter(|_| automatic).unwrap_or(bound.addr);
                let bound = Bound { addr, ..bound };
                let port = if port == 0 {
                    // A random start keeps it hard to guess (RFC 6056 section 3.3.1).
                    let first = ephemeral_candidates(start).next();
                    first.and_then(|first| registry.used.first_free(first)).ok_or(EADDRINUSE)?
                } else if registry.conflicts(&bound, port, reuse, group) {
                    return Err(EADDRINUSE);
                } else {
                    port
                };
                let number = registry.last + 1;
                registry.add(Binding { bound, port, number, reuse, group, owner: owner.clone() })?;
                state.local = Some((bound, port));
                if !automatic {
                    state.address = Some(addr).filter(|addr| !addr.is_any());
                }
                state.number = number;
                state.group = group;
                state.chosen = chosen_here;
                Ok(port)
            })
        });
        let mut chosen = bind(port);
        if port == 0 && chosen == Err(EADDRINUSE) {
            // Every number has a socket, but each may be of another address or
            // family, or share its port. One hold for each keeps them brief.
            let mut tried = ephemeral_candidates(start).map(bind);
            chosen = tried.find(|bound| *bound != Err(EADDRINUSE)).unwrap_or(chosen);
            if automatic && chosen == Err(EADDRINUSE) {
                return Err(EAGAIN);
            }
        }
        chosen
    }
    /// Forget the peer, and the port unless a program named it: as on Linux, one that
    /// bind(2) found for port 0 goes like one that came with the peer, and the address that
    /// the program bound stays. One hold for all of it: another thread can bind the socket
    /// right after.
    fn disconnect(&self) {
        with_registry(|registry| {
            with_locked_masked(self, |s| {
                (s.peer, s.source) = (None, None);
                let Some((_, port)) = s.local.filter(|_| s.chosen) else { return };
                registry.remove(port, s.number);
                s.local = None;
                s.cork = None;
            });
        });
    }
    /// Close the socket for its program, which still has it (SOCK_DESTROY of
    /// sock_diag(7)). As on Linux it has no peer, the next call fails, and a port that
    /// the kernel chose is gone, but not the address. One that its program named stays,
    /// and datagrams still come to it.
    pub(crate) fn abort(&self, sk: &Socket) {
        self.disconnect();
        sk.common.set_error(ECONNABORTED);
        sk.common.notify();
    }
    /// Whether the kernel chose its port, and how many datagrams found no room.
    pub(crate) fn traits(&self) -> (bool, u32) {
        with_locked_masked(self, |s| (s.chosen, s.rx.drops()))
    }
    /// The path to `to` takes packets of `mtu` bytes at most. Returns whether
    /// that is for this socket, which is `sk`.
    pub(super) fn path_changed(&self, sk: &Socket, to: (Ip, u16), mtu: u32) -> bool {
        with_locked_masked(self, |s| s.peer.is_none_or(|(addr, _)| addr == to.0) && s.rx.push_path(sk, to, Link::FIRST, mtu))
    }
    fn enqueue(
        &self,
        sk: &Socket,
        number: u64,
        arrival: &Arrival,
        src: Ip,
        src_port: u16,
        data: &[u8],
    ) -> bool {
        let accepted = crate::socket::udp::with_locked_masked(self, |state| {
            if !state.matches(number, arrival.dst, src, src_port) {
                return false;
            }
            match state.rx.push_back(sk.common.rcvbuf(), arrival, (src, src_port), &[data]) {
                Ok(()) => count(src, Mib::UdpInDatagrams),
                Err(Refused::Full) => {
                    count(src, Mib::UdpInErrors);
                    count(src, Mib::UdpRcvbufErrors);
                    return false;
                }
                Err(Refused::NoMemory) => {
                    UDP_RX_ALLOC_DROPS.fetch_add(1, Ordering::Relaxed);
                    count(src, Mib::UdpInErrors);
                    count(src, Mib::UdpMemErrors);
                    return false;
                }
            }
            true
        });
        if accepted {
            static DELIVERY_NOTICE: crate::log_notice::Node = crate::log_notice::Node::new();
            static NOTICED: core::sync::atomic::AtomicBool =
                core::sync::atomic::AtomicBool::new(false);
            let stage_port = with_locked_masked(self, |s| s.local.is_some_and(|(_, p)| p == 54321));
            if stage_port && !NOTICED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                DELIVERY_NOTICE.post_again("UDP: Delivered packet to socket on port 54321");
            }
            sk.common.notify();
        }
        accepted
    }
}
impl Default for UdpSock {
    fn default() -> Self {
        Self {
            state: Mutex::new(UdpState::new()),
        }
    }
}

struct Binding {
    bound: Bound,
    port: u16,
    /// No other binding has it, and a later one's is higher.
    number: u64,
    /// SO_REUSEADDR as it stood at the bind.
    reuse: bool,
    group: Option<Kuid>,
    owner: Weak<Socket>,
}
/// How many bindings one hold of the registry copies: nothing caps the sockets
/// that share a port, and interrupts are masked meanwhile.
const COPIED_AT_ONCE: usize = 64;

/// How many ports share one block of memory, which is there while one of them has
/// a binding.
const PAGE: usize = 64;

/// The bindings of each port, in the order of their numbers: whoever looks for one, or
/// binds or closes a socket, has to do only with those of its port.
pub struct SocketRegistry {
    pages: [Option<Box<[Vec<Binding>; PAGE]>>; (u16::MAX as usize + 1) / PAGE],
    /// The ports that have any.
    used: PortSet,
    /// The last number that a binding was given.
    last: u64,
}
impl SocketRegistry {
    fn of(&self, port: u16) -> &[Binding] {
        self.pages[usize::from(port) / PAGE].as_ref().map_or(&[], |page| &page[usize::from(port) % PAGE])
    }

    /// Add one whose number is higher than any other's.
    fn add(&mut self, binding: Binding) -> Result<(), i32> {
        let port = usize::from(binding.port);
        let page = match &mut self.pages[port / PAGE] {
            Some(page) => page,
            none => none.insert(Box::try_new([const { Vec::new() }; PAGE]).map_err(|_| ENOBUFS)?),
        };
        let bindings = &mut page[port % PAGE];
        // Most ports have one.
        let room = if bindings.is_empty() { bindings.try_reserve_exact(1) } else { bindings.try_reserve(1) };
        room.map_err(|_| ENOBUFS)?;
        self.last = binding.number;
        self.used.insert(binding.port);
        bindings.push(binding);
        Ok(())
    }

    fn remove(&mut self, port: u16, number: u64) {
        let Some(page) = &mut self.pages[usize::from(port) / PAGE] else { return };
        let bindings = &mut page[usize::from(port) % PAGE];
        let Ok(at) = bindings.binary_search_by_key(&number, |b| b.number) else { return };
        bindings.remove(at);
        if bindings.is_empty() {
            *bindings = Vec::new();
            self.used.remove(port);
            if !self.used.has_beside(port) {
                self.pages[usize::from(port) / PAGE] = None;
            }
        }
    }

    /// The bindings of `port` after the one with the number `last`.
    fn after(&self, port: u16, last: u64) -> &[Binding] {
        let bindings = self.of(port);
        &bindings[bindings.partition_point(|b| b.number <= last)..]
    }

    /// Whether a binding of `port` keeps a new one at `bound` out: their
    /// addresses overlap, and neither do both have SO_REUSEADDR nor are both
    /// in one SO_REUSEPORT group (socket(7)).
    fn conflicts(&self, bound: &Bound, port: u16, reuse: bool, group: Option<Kuid>) -> bool {
        self.of(port).iter().any(|b| {
            let shared = b.reuse && reuse || group.is_some() && b.group == group;
            b.bound.overlaps(bound) && !shared && b.owner.strong_count() != 0
        })
    }
}
pub static SOCKET_REGISTRY: Mutex<SocketRegistry> = Mutex::new(SocketRegistry {
    pages: [const { None }; (u16::MAX as usize + 1) / PAGE],
    used: PortSet::new(),
    last: 0,
});
/// Registry insertions and remove operations may allocate/deallocate; memory/heap.rs
/// masks its allocator lock. The outer IRQ mask covers the entire map hold.
fn with_registry<R>(f: impl FnOnce(&mut SocketRegistry) -> R) -> R {
    crate::arch_without_interrupts(|| f(&mut SOCKET_REGISTRY.lock()))
}

// A contended receive never blocks an interrupt or softirq.
static UDP_PORTS_LOOKUP_REFUSED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
pub fn udp_ports_lookup_refused() -> u64 {
    UDP_PORTS_LOOKUP_REFUSED.load(core::sync::atomic::Ordering::Relaxed)
}

static UDP_RX_ALLOC_DROPS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn rx_alloc_drops() -> u64 {
    UDP_RX_ALLOC_DROPS.load(Ordering::Relaxed)
}

/// What `deliver` did with one datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Queued on the matching socket, or dropped by a full receive queue or
    /// memory pressure, which draws no ICMP error.
    Taken,
    /// No socket is bound to the destination: the sender is owed ICMP port
    /// unreachable.
    NoReceiver,
    /// The registry was held on another CPU, so no socket was looked at. The
    /// datagram is untouched: a caller that keeps it can offer it again.
    RegistryBusy,
}

/// A socket and the number of the binding it was found by.
type Receiver = (u64, Weak<Socket>);

fn receivers(dst: Ip, port: u16) -> Result<Vec<Receiver>, Delivery> {
    let mut out = Vec::new();
    // A later hold waits a little for the lock, whose holders mask interrupts
    // and are brief: else a port of many sockets might never have all of them
    // copied, and its datagram be offered again for ever.
    // A binding made since the first hold is left out: its socket can have had
    // another one here, which was copied, and it would have the datagram twice.
    let (mut last, mut newest, mut tries) = (0, u64::MAX, 1);
    loop {
        let copied = crate::arch_without_interrupts(|| {
            let registry = match (0..tries).find_map(|_| SOCKET_REGISTRY.try_lock()) {
                Some(registry) => registry,
                None => {
                    UDP_PORTS_LOOKUP_REFUSED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    return Err(Delivery::RegistryBusy);
                }
            };
            newest = newest.min(registry.last);
            let next = registry.after(port, last);
            let next = &next[..next.len().min(COPIED_AT_ONCE)];
            let next = &next[..next.partition_point(|b| b.number <= newest)];
            out.try_reserve(next.len()).map_err(|_| {
                UDP_RX_ALLOC_DROPS.fetch_add(1, Ordering::Relaxed);
                Delivery::Taken
            })?;
            for binding in next {
                last = binding.number;
                if binding.bound.covers(dst) {
                    out.push((binding.number, binding.owner.clone()));
                }
            }
            Ok(next.len())
        })?;
        if copied < COPIED_AT_ONCE {
            return Ok(out);
        }
        // Grown with interrupts on, so that the next hold need not.
        let _ = out.try_reserve(COPIED_AT_ONCE);
        tries = 1000;
    }
}

/// The one socket of `sockets` that `flow`'s packets are for. `score` is how
/// specifically a socket's binding names the flow, if it is that socket's at
/// all. Among equals the most recently bound takes it, as on Linux,
/// and within an SO_REUSEPORT group the member that ranks the flow highest.
fn select(
    sockets: Vec<Receiver>,
    flow: &Flow,
    score: impl Fn(&UdpState, u64) -> Option<u8>,
    arrival: &Arrival,
) -> Option<(Arc<Socket>, u64)> {
    let mut selected: Option<(Arc<Socket>, u64, u8, Option<Kuid>)> = None;
    for (number, weak) in sockets.into_iter().rev() {
        let Some(sk) = weak.upgrade() else {
            continue;
        };
        let SocketProto::Udp(udp) = &sk.proto else {
            continue;
        };
        let found = with_locked_masked(udp, |s| score(s, number).map(|score| (score, s.group)));
        let Some((score, group)) = found.filter(|_| takes_from(&sk, arrival.link)) else {
            continue;
        };
        let rank = |sk: &Arc<Socket>| flow::rank(flow, Arc::as_ptr(sk) as usize as u64);
        let better = match &selected {
            None => true,
            Some((best, _, high, held)) => {
                score > *high
                    || score == *high && group.is_some() && group == *held && rank(&sk) > rank(best)
            }
        };
        if better {
            selected = Some((sk, number, score, group));
        }
    }
    selected.map(|(sk, number, ..)| (sk, number))
}

/// Give a datagram to the one socket it is for (`select`), or one sent to many
/// hosts to each socket bound to receive it. A full receive queue drops this
/// input, not a previously queued one.
pub fn deliver(
    arrival: &Arrival,
    port: u16,
    src: Ip,
    src_port: u16,
    data: &[u8],
) -> Delivery {
    let dst = arrival.dst;
    let sockets = match receivers(dst, port) {
        Ok(sockets) => sockets,
        Err(outcome) => return outcome,
    };
    let score = |s: &UdpState, number| s.score(number, dst, src, src_port);
    let mut found = false;
    let mut give = |sk: Arc<Socket>, number| {
        if let SocketProto::Udp(udp) = &sk.proto {
            found = true;
            udp.enqueue(&sk, number, arrival, src, src_port, data);
        }
    };
    if arrival.to_many {
        for (number, weak) in sockets.iter().rev() {
            let Some(sk) = weak.upgrade() else {
                continue;
            };
            let SocketProto::Udp(udp) = &sk.proto else {
                continue;
            };
            if hears(&sk, arrival) && with_locked_masked(udp, |s| score(s, *number).is_some()) {
                give(sk, *number);
            }
        }
    } else {
        let flow = flow::flow((dst, port), (src, src_port));
        if let Some((sk, number)) = select(sockets, &flow, score, arrival) {
            give(sk, number);
        }
    }
    if found {
        Delivery::Taken
    } else {
        Delivery::NoReceiver
    }
}

/// Tell the socket that sent `returned` of the error about it, which `offender`
/// reported in the packet `arrival` describes.
pub fn report(arrival: &Arrival, offender: Ip, returned: &Returned) -> Delivery {
    let &Returned { cause, src: (src, src_port), dst: to, payload } = returned;
    let sockets = match receivers(src, src_port) {
        Ok(sockets) => sockets,
        Err(outcome) => return outcome,
    };
    let flow = flow::flow((src, src_port), to);
    let score = |s: &UdpState, number| s.score(number, src, to.0, to.1);
    let Some((sk, number)) = select(sockets, &flow, score, arrival) else {
        return Delivery::NoReceiver;
    };
    let SocketProto::Udp(udp) = &sk.proto else {
        return Delivery::NoReceiver;
    };
    let report = Report { cause, offender: Some(offender), arrival, to, payload };
    let told = with_locked_masked(udp, |s| {
        score(s, number).is_some() && report.tell(&sk, &mut s.errors, &mut s.rx, s.peer.is_some())
    });
    if told {
        sk.common.notify();
    }
    Delivery::Taken
}

impl ProtoOps for UdpSock {
    fn notifies(&self) -> bool {
        true
    }
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        if matches!(addr, SockAddr::UnspecInet { addr, .. } if *addr != [0; 4]) {
            return Err(EAFNOSUPPORT);
        }
        let name = Name::of(sk, addr)?;
        check_bind(sk, &name)?;
        if name.port != 0 && name.port < 1024 {
            crate::process::privilege::require(crate::process::privilege::Operation::LowPort)
                .map_err(|errno| errno as i32)?;
        }
        if crate::socket::udp::with_locked_masked(self, |s| s.local.is_some()) {
            return Err(EINVAL);
        }
        Self::reserve(self, sk, name.addr, name.port, false)?;
        sk.common.notify();
        Ok(())
    }
    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        match addr {
            SockAddr::Unspec | SockAddr::UnspecInet { .. } => self.disconnect(),
            _ => {
                let name = Name::of(sk, addr)?;
                let wildcard = Ip::any(sk.family == AF_INET6);
                let (local, named) = with_locked_masked(self, |s| {
                    (s.local_ip(wildcard), s.address.is_some())
                });
                // As on Linux, the source that an earlier connect found stays. Unlike Linux,
                // this one finds another where that leads nowhere or this host lost it.
                let stays = named || is_this_hosts(local) || sk.common.with_opts(|o| o.transparent);
                let way = match connect_way(sk, &name, if stays { local } else { wildcard }) {
                    Err(_) if !named => connect_way(sk, &name, wildcard)?,
                    way => way?,
                };
                self.ensure_bound(sk)?;
                crate::socket::udp::with_locked_masked(self, |s| {
                    s.peer = Some((way.dst, name.port));
                    s.zone = way.zone();
                    s.source = Some(way.src);
                });
            }
        }
        sk.common.notify();
        Ok(())
    }
    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        // Resolve the peer, route and any existing cork in one state hold so
        // concurrent send/connect calls cannot append using a stale destination.
        let plan = |s: &mut UdpState| {
            let to = if let Some(cork) = &s.cork {
                Name::kept(cork.header.way.dst, cork.header.dst_port, cork.header.way.zone())
            } else if let Some(dest) = &msg.dest {
                let name = Name::of(sk, dest)?;
                if name.port == 0 {
                    return Err(EINVAL);
                }
                name
            } else {
                let (addr, port) = s.peer.ok_or(EDESTADDRREQ)?;
                Name::kept(addr, port, s.zone)
            };
            let asked =
                Asked { flags: msg.flags, info: msg.info.as_ref(), info6: msg.control6.info.as_ref() };
            let wildcard = Ip::any(sk.family == AF_INET6);
            let way = way_from(sk, &to, s.local, s.source, wildcard, &asked)?;
            let header = Header {
                way,
                src_port: s.local.ok_or(EADDRNOTAVAIL)?.1,
                dst_port: to.port,
                marks: marks(sk, &way, &msg.control6),
            };
            let most = payload_max(way.dst);
            if s.cork.is_none() && msg.flags & MSG_MORE == 0 {
                // Over IPv6 the error queue is told too, as Linux does, once
                // `transmit` has refused it.
                if msg.data.len() > most && way.dst.is_v4() {
                    return Err(EMSGSIZE);
                }
                return Ok(SendPlan::Immediate(header));
            }
            let mut fresh = UdpCork { header, data: Vec::new() };
            let cork = s.cork.as_mut().unwrap_or(&mut fresh);
            // Linux discards an unfinished cork if the combined datagram overflows.
            if msg.data.len() > most - cork.data.len() {
                s.cork = None;
                return Err(EMSGSIZE);
            }
            let prefix_len = cork.data.len();
            cork.data.try_reserve(msg.data.len()).map_err(|_| ENOBUFS)?;
            cork.data.extend_from_slice(msg.data);
            if msg.flags & MSG_MORE != 0 {
                if s.cork.is_none() {
                    s.cork = Some(fresh);
                }
                Ok(SendPlan::Buffered)
            } else {
                // Keep the cork slot reserved while output owns its data.
                // Disconnect can still clear the slot and discard the cork.
                let cork = UdpCork {
                    data: core::mem::take(&mut cork.data),
                    ..*cork
                };
                s.flushing_cork = true;
                Ok(SendPlan::Flush { cork, prefix_len })
            }
        };
        let check = || {
            if sk.common.shut_wr() {
                return Some(Err(EPIPE));
            }
            let pending = sk.common.take_error();
            if pending != 0 {
                return Some(Err(pending));
            }
            if let Err(error) = self.ensure_bound(sk) {
                return Some(Err(error));
            }
            crate::socket::udp::with_locked_masked(self, |s| (!s.flushing_cork).then(|| plan(s)))
        };
        // The wait returns ENOMEM when registering this sender is refused, which
        // a send reports as ENOBUFS like its other refused allocations.
        let plan = check().unwrap_or_else(|| {
            wait_until(sk, msg.nonblock, sk.common.snd_deadline(), check)
                .map_err(|error| if error == ENOMEM { ENOBUFS } else { error })
        })?;
        let (header, data) = match &plan {
            SendPlan::Buffered => return Ok(msg.data.len()),
            SendPlan::Immediate(header) => (*header, msg.data),
            SendPlan::Flush { cork, .. } => (cork.header, cork.data.as_slice()),
        };
        let result = transmit(sk, &header, data).map_err(crate::net::TxError::errno);
        let dst = header.way.dst;
        match result {
            Ok(()) => count(dst, Mib::UdpOutDatagrams),
            Err(ENOBUFS) => count(dst, Mib::UdpSndbufErrors),
            Err(EMSGSIZE) => too_big(sk, &header.way, header.dst_port, |report| {
                with_locked_masked(self, |s| report.tell(sk, &mut s.errors, &mut s.rx, s.peer.is_some()))
            }),
            Err(_) => {}
        }
        if let SendPlan::Flush {
            mut cork,
            prefix_len,
        } = plan
        {
            crate::socket::udp::with_locked_masked(self, |s| {
                if result == Err(ENOBUFS) && s.cork.is_some() {
                    cork.data.truncate(prefix_len);
                    s.cork = Some(cork);
                } else {
                    s.cork = None;
                }
                s.flushing_cork = false;
            });
            sk.common.notify_writable();
        }
        result?;
        crate::net::drain_loopback_queue();
        Ok(msg.data.len())
    }
    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        let wants = Wants::of(sk);
        if msg.flags & MSG_ERRQUEUE != 0 {
            return crate::socket::udp::with_locked_masked(self, |s| s.errors.take(sk, msg, wants));
        }
        let deadline = sk.common.rcv_deadline();
        wait_until(
            sk,
            msg.nonblock || msg.flags & MSG_DONTWAIT != 0,
            deadline,
            || {
                let pending = sk.common.take_error();
                if pending != 0 {
                    return Some(Err(pending));
                }
                crate::socket::udp::with_locked_masked(self, |s| s.rx.take(msg, wants))
                    .or_else(|| sk.common.shut_rd().then_some(Ok(0)))
            },
        )
    }
    fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32> {
        if how > 2 {
            return Err(EINVAL);
        }
        sk.common.set_shut(how);
        let connected = crate::socket::udp::with_locked_masked(self, |s| s.peer.is_some());
        sk.common.notify();
        if connected {
            Ok(())
        } else {
            Err(ENOTCONN)
        }
    }
    fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32> {
        let v6 = sk.family == AF_INET6;
        let (addr, port) = crate::socket::udp::with_locked_masked(self, |s| {
            (s.local_ip(Ip::any(v6)), s.local.map_or(0, |(_, port)| port))
        });
        Ok(named(v6, addr, port, link_by(addr)))
    }
    fn peer_name(&self, sk: &Socket) -> Result<SockAddr, i32> {
        let (peer, zone) = crate::socket::udp::with_locked_masked(self, |s| (s.peer, s.zone));
        let (addr, port) = peer.ok_or(ENOTCONN)?;
        Ok(named(sk.family == AF_INET6, addr, port, zone.unwrap_or(Link::FIRST)))
    }
    fn poll(&self, sk: &Socket) -> u16 {
        let (readable, writable) = crate::socket::udp::with_locked_masked(self, |s| {
            (!s.rx.is_empty(), !s.flushing_cork)
        });
        let errors = crate::socket::udp::with_locked_masked(self, |s| !s.errors.is_empty());
        poll_bits(sk, readable, writable, errors)
    }
    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        if forgets_errors(sk, level, name) {
            crate::socket::udp::with_locked_masked(self, |s| s.errors.clear());
        }
        if forgets_paths(sk, level, name) {
            with_locked_masked(self, |s| s.rx.forget_paths());
        }
    }
    fn release(&self, _sk: &Socket) {
        with_registry(|registry| {
            crate::socket::udp::with_locked_masked(self, |s| {
                if let Some((_, port)) = s.local.take() {
                    registry.remove(port, s.number);
                }
                (s.address, s.peer, s.source) = (None, None, None);
                s.cork = None;
                s.rx.clear();
                s.errors.clear();
            });
        });
    }
}

fn is_this_hosts(addr: Ip) -> bool {
    match addr.as_v4() {
        Some(v4) => crate::net::is_local_addr(v4),
        None => addr.as_v6() == ipv6::LOOPBACK || inet6::is_own(&addr.as_v6()),
    }
}

/// The way connect(2) gives a socket at `local`.
fn connect_way(sk: &Socket, name: &Name, local: Ip) -> Result<Way, i32> {
    if let Some(v4) = name.addr.as_v4() {
        if !sk.common.broadcast() && crate::net::is_broadcast_addr(v4) {
            return Err(EACCES);
        }
        // `way` finds one to a group its interface.
        let leads = || {
            let wish = wish(sk, v4, None, 0);
            crate::net::with_config(|config| config.way([0; 4], v4, wish)).is_some()
        };
        if !name.addr.is_any() && !is_multicast(v4) && !leads() {
            return Err(ENETUNREACH);
        }
    }
    way(sk, name, local, &Asked::default())
}

/// The way of a send by a socket bound to `local` that connect(2) gave
/// `source`.
fn way_from(
    sk: &Socket,
    to: &Name,
    local: Option<(Bound, u16)>,
    source: Option<Ip>,
    wildcard: Ip,
    asked: &Asked,
) -> Result<Way, i32> {
    let bound = local.map_or(wildcard, |(bound, _)| bound.addr);
    if !bound.is_any() {
        return way(sk, to, bound, asked);
    }
    // A connected IPv6 socket may still send to a host of the other version.
    let source = source.filter(|source| source.is_v4() == to.addr.is_v4());
    way(sk, to, source.unwrap_or(bound), asked)
}

/// Give a datagram to IP.
fn transmit(sk: &Socket, header: &Header, data: &[u8]) -> Result<(), crate::net::TxError> {
    let Header { way: Way { src, dst, .. }, src_port, dst_port, marks } = *header;
    if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
        let packet = crate::net::udp::try_build_udp_packet(src, dst, src_port, dst_port, data)?;
        let sending = Sending::of(sk, marks);
        return crate::net::ip_output_as(src, dst, PROTOCOL_UDP, sending.fields(), &packet, sending.mode);
    }
    let (src, dst) = (&src.as_v6(), &dst.as_v6());
    let packet = crate::net::udp::try_build_udp6_packet(src, dst, src_port, dst_port, data)?;
    let sender = sk.common.with_opts(|o| Sender::Socket { loop_back: o.multicast_loop, fit: o.fit() });
    inet6::output(src, dst, ipv6::UDP, marks, &packet, sender)
}

/// Every socket bound when the first hold of the registry begins, once. Upgrade and drop
/// socket references outside the registry lock.
pub fn bound_sockets() -> Result<Vec<Weak<Socket>>, i32> {
    let mut sockets = Vec::new();
    let (mut place, mut newest) = (Some((0, 0)), u64::MAX);
    while let Some(from) = place {
        let (some, next) = bound_after(from, &mut newest)?;
        sockets.try_reserve(some.len()).map_err(|_| ENOMEM)?;
        sockets.extend(some.into_iter().map(|(_, socket)| socket));
        place = next;
    }
    Ok(sockets)
}

/// A place in the list of the bindings: a port, and the number of the last one there.
pub type BoundAt = (u16, u64);

/// The sockets that one hold of the registry finds after `from`, each with its place, and
/// where the next one begins. A first hold lowers `newest` to the last number there is:
/// one that binds again meanwhile gets a later number, and a step that meets such a number
/// goes on at the next port.
pub fn bound_after(
    from: BoundAt,
    newest: &mut u64,
) -> Result<(Vec<(BoundAt, Weak<Socket>)>, Option<BoundAt>), i32> {
    let (mut port, mut last) = from;
    let mut some = Vec::new();
    some.try_reserve_exact(COPIED_AT_ONCE).map_err(|_| ENOMEM)?;
    let more = with_registry(|registry| {
        *newest = registry.last.min(*newest);
        for _ in 0..COPIED_AT_ONCE {
            if let Some(binding) = registry.after(port, last).first().filter(|b| b.number <= *newest) {
                last = binding.number;
                some.push(((port, last), binding.owner.clone()));
            } else {
                let next = port.checked_add(1).and_then(|next| registry.used.first_from(next));
                let Some(next) = next else { return false };
                (port, last) = (next, 0);
            }
        }
        true
    });
    Ok((some, more.then_some((port, last))))
}
/// The socket of a family with these ends. One without a peer has port 0 there.
pub fn find(v6: bool, local: (Ip, u16), peer: (Ip, u16)) -> Result<Option<Arc<Socket>>, i32> {
    let (mut last, mut newest) = (0, u64::MAX);
    loop {
        let mut some = Vec::new();
        some.try_reserve_exact(COPIED_AT_ONCE).map_err(|_| ENOMEM)?;
        with_registry(|registry| {
            newest = newest.min(registry.last);
            for binding in registry.after(local.1, last).iter().take(COPIED_AT_ONCE).filter(|b| b.number <= newest) {
                last = binding.number;
                some.push(binding.owner.clone());
            }
        });
        let is_it = |sk: &Arc<Socket>| {
            let SocketProto::Udp(udp) = &sk.proto else { return false };
            (sk.family == AF_INET6) == v6 && udp.endpoints().is_some_and(|(own, other, ..)| {
                own == local && other.map_or(peer.1 == 0, |other| other == peer)
            })
        };
        let all = some.len() < COPIED_AT_ONCE;
        let found = some.iter().filter_map(Weak::upgrade).find(is_it);
        if found.is_some() || all {
            return Ok(found);
        }
    }
}
/// A socket's row in /proc/net/udp: its ends, the bytes corked, and the bytes
/// received.
pub type Row = ((Ip, u16), Option<(Ip, u16)>, usize, usize);

impl UdpSock {
    pub fn endpoints(&self) -> Option<Row> {
        with_locked_masked(self, |s| {
            let (bound, port) = s.local?;
            let corked = s.cork.as_ref().map_or(0, |cork| cork.data.len());
            Some(((s.local_ip(bound.addr), port), s.peer, corked, s.rx.bytes()))
        })
    }
}
