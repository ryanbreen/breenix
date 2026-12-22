//! UDP endpoints and a bounded address/port registry, independent of fd tables.
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

use super::addr::SockAddr;
use super::datagram::{
    poll_bits, source_for, takes_from, too_big, Arrival, ErrorQueue, PacketQueue, Refused, Report,
    Wants, MSG_ERRQUEUE,
};
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{IPPROTO_IP, IP_RECVERR};
use super::wait::wait_until;
use crate::net::counters::{self, Mib};
use crate::net::flow::{self, Flow};
use crate::net::icmp::Quote;
use crate::syscall::errno::{
    EACCES, EADDRINUSE, EADDRNOTAVAIL, EAFNOSUPPORT, EAGAIN, EDESTADDRREQ, EINVAL, EMSGSIZE,
    ENETUNREACH, ENOBUFS, ENOMEM, ENOTCONN, EOPNOTSUPP, EPIPE,
};

const ANY: [u8; 4] = [0; 4];
const MSG_OOB: u32 = 1;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_MORE: u32 = 0x8000;
const FIRST_EPHEMERAL: u16 = 49152;

struct UdpCork {
    src: [u8; 4],
    dst: [u8; 4],
    src_port: u16,
    dst_port: u16,
    data: Vec<u8>,
}
enum SendPlan {
    Immediate {
        src: [u8; 4],
        dst: [u8; 4],
        src_port: u16,
        dst_port: u16,
    },
    Buffered,
    Flush {
        cork: UdpCork,
        prefix_len: usize,
    },
}

pub struct UdpState {
    local: Option<([u8; 4], u16)>,
    peer: Option<([u8; 4], u16)>,
    source: Option<[u8; 4]>,
    autobound: bool,
    // Holds the original allocation identity across deferred Socket release.
    owner: Weak<Socket>,
    /// The SO_REUSEPORT group it is bound in.
    group: Option<u32>,
    rx: PacketQueue,
    errors: ErrorQueue,
    cork: Option<UdpCork>,
    flushing_cork: bool,
}
impl UdpState {
    const fn new() -> Self {
        Self {
            local: None,
            peer: None,
            source: None,
            autobound: false,
            owner: Weak::new(),
            group: None,
            rx: PacketQueue::new(),
            errors: ErrorQueue::new(),
            cork: None,
            flushing_cork: false,
        }
    }
    fn local_ip(&self) -> [u8; 4] {
        let addr = self.local.map_or(ANY, |(addr, _)| addr);
        if addr == ANY {
            self.source.unwrap_or(ANY)
        } else {
            addr
        }
    }
    fn matches(&self, dst: [u8; 4], src: [u8; 4], src_port: u16) -> bool {
        let local = self.local_ip();
        (local == ANY || local == dst) && self.peer.is_none_or(|peer| peer == (src, src_port))
    }
    /// How specifically the binding names the flow, if the flow is its own.
    fn score(&self, dst: [u8; 4], src: [u8; 4], src_port: u16) -> Option<u8> {
        (self.local.is_some() && self.matches(dst, src, src_port))
            .then(|| u8::from(self.peer.is_some()) * 2 + u8::from(self.local_ip() != ANY))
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
        Self::reserve(self, sk, ANY, 0, true)
    }
    fn reserve(
        &self,
        sk: &Arc<Socket>,
        addr: [u8; 4],
        port: u16,
        automatic: bool,
    ) -> Result<u16, i32> {
        // Any upgrades acquired under the registry survive until it is released:
        // last-Arc Drop may unbind and must never run holding the registry.
        let mut held = Vec::new();
        let group = sk.common.port_group();
        if group.is_some() {
            flow::prepare();
        }
        let result = with_registry(|registry| {
            crate::socket::udp::with_locked_masked(self, |state| {
                if let Some((_, p)) = state.local {
                    return if automatic { Ok(p) } else { Err(EINVAL) };
                }
                registry.prune();
                let actual_port = if port == 0 {
                    // Randomized start and odd stride visit every ephemeral port once.
                    let random = crate::random::next_u64();
                    let start = random as u16 & 16383;
                    let stride = ((random >> 16) as u16 & 16383) | 1;
                    let mut found = None;
                    for n in 0..=16383u16 {
                        let candidate =
                            FIRST_EPHEMERAL + start.wrapping_add(n.wrapping_mul(stride)) % 16384;
                        if !registry.occupied(candidate) {
                            found = Some(candidate);
                            break;
                        }
                    }
                    found.ok_or(if automatic { EAGAIN } else { EADDRINUSE })?
                } else {
                    let range = registry.range(port);
                    held.try_reserve(range.len()).map_err(|_| ENOBUFS)?;
                    for binding in &registry.ports[range] {
                        if !(addr == ANY || binding.addr == ANY || binding.addr == addr) {
                            continue;
                        }
                        if let Some(socket) = binding.owner.upgrade() {
                            let reusable = sk.common.reuseaddr() && socket.common.reuseaddr()
                                || group.is_some() && group == binding.group;
                            held.push(socket);
                            if !reusable {
                                return Err(EADDRINUSE);
                            }
                        }
                    }
                    port
                };
                registry.ports.try_reserve(1).map_err(|_| ENOBUFS)?;
                let owner = Arc::downgrade(sk);
                let index = registry.ports.partition_point(|b| b.port <= actual_port);
                registry.ports.insert(
                    index,
                    Binding {
                        addr,
                        port: actual_port,
                        group,
                        owner: owner.clone(),
                    },
                );
                registry.mark(actual_port, true);
                state.autobound = automatic;
                state.group = group;
                state.local = Some((addr, actual_port));
                state.owner = owner;
                Ok(actual_port)
            })
        });
        drop(held);
        result
    }
    fn enqueue(
        &self,
        sk: &Socket,
        arrival: &Arrival,
        src: [u8; 4],
        src_port: u16,
        data: &[u8],
    ) -> bool {
        let accepted = crate::socket::udp::with_locked_masked(self, |state| {
            if !state.matches(arrival.dst, src, src_port) {
                return false;
            }
            match state.rx.push_back(sk.common.rcvbuf(), arrival, (src, src_port), &[data]) {
                Ok(()) => counters::count(Mib::UdpInDatagrams),
                Err(Refused::Full) => {
                    counters::count(Mib::UdpInErrors);
                    counters::count(Mib::UdpRcvbufErrors);
                    return false;
                }
                Err(Refused::NoMemory) => {
                    UDP_RX_ALLOC_DROPS.fetch_add(1, Ordering::Relaxed);
                    counters::count(Mib::UdpInErrors);
                    counters::count(Mib::UdpMemErrors);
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
    addr: [u8; 4],
    port: u16,
    group: Option<u32>,
    owner: Weak<Socket>,
}
pub struct SocketRegistry {
    // Sorted by port: RX visits only this destination's bindings.
    ports: Vec<Binding>,
    used: [u64; 1024],
}
impl SocketRegistry {
    fn range(&self, port: u16) -> core::ops::Range<usize> {
        self.ports.partition_point(|b| b.port < port)
            ..self.ports.partition_point(|b| b.port <= port)
    }
    fn occupied(&self, port: u16) -> bool {
        self.used[port as usize / 64] & (1 << (port % 64)) != 0
    }
    fn mark(&mut self, port: u16, used: bool) {
        let mask = 1 << (port % 64);
        if used {
            self.used[port as usize / 64] |= mask;
        } else {
            self.used[port as usize / 64] &= !mask;
        }
    }
    fn prune(&mut self) {
        self.ports.retain(|b| b.owner.strong_count() != 0);
        self.used.fill(0);
        for b in &self.ports {
            self.used[b.port as usize / 64] |= 1 << (b.port % 64);
        }
    }
}
pub static SOCKET_REGISTRY: Mutex<SocketRegistry> = Mutex::new(SocketRegistry {
    ports: Vec::new(),
    used: [0; 1024],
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

fn receivers(dst: [u8; 4], port: u16) -> Result<Vec<Weak<Socket>>, Delivery> {
    crate::arch_without_interrupts(|| {
        let registry = match SOCKET_REGISTRY.try_lock() {
            Some(registry) => registry,
            None => {
                UDP_PORTS_LOOKUP_REFUSED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                return Err(Delivery::RegistryBusy);
            }
        };
        let mut out = Vec::new();
        let range = registry.range(port);
        out.try_reserve(range.len()).map_err(|_| {
            UDP_RX_ALLOC_DROPS.fetch_add(1, Ordering::Relaxed);
            Delivery::Taken
        })?;
        for binding in &registry.ports[range] {
            if binding.addr == ANY || binding.addr == dst {
                out.push(binding.owner.clone());
            }
        }
        Ok(out)
    })
}

/// The one socket of `sockets` that `flow`'s packets are for. `score` is how
/// specifically a socket's binding names the flow, if it is that socket's at
/// all. Among equals the most recently bound takes it, as on Linux,
/// and within an SO_REUSEPORT group the member that ranks the flow highest.
fn select(
    sockets: Vec<Weak<Socket>>,
    flow: &Flow,
    score: impl Fn(&UdpState) -> Option<u8>,
    arrival: &Arrival,
) -> Option<Arc<Socket>> {
    let mut selected: Option<(Arc<Socket>, u8, Option<u32>)> = None;
    for weak in sockets.into_iter().rev() {
        let Some(sk) = weak.upgrade() else {
            continue;
        };
        let SocketProto::Udp(udp) = &sk.proto else {
            continue;
        };
        let found = with_locked_masked(udp, |s| score(s).map(|score| (score, s.group)));
        let Some((score, group)) = found.filter(|_| takes_from(&sk, arrival.link)) else {
            continue;
        };
        let rank = |sk: &Arc<Socket>| flow::rank(flow, Arc::as_ptr(sk) as usize as u64);
        let better = match &selected {
            None => true,
            Some((best, high, held)) => {
                score > *high
                    || score == *high && group.is_some() && group == *held && rank(&sk) > rank(best)
            }
        };
        if better {
            selected = Some((sk, score, group));
        }
    }
    selected.map(|(sk, ..)| sk)
}

/// Give a datagram to the one socket it is for (`select`), or a broadcast to
/// each socket bound to receive it. A full receive queue drops this input, not
/// a previously queued one.
pub fn deliver(
    arrival: &Arrival,
    port: u16,
    src: [u8; 4],
    src_port: u16,
    data: &[u8],
) -> Delivery {
    let dst = arrival.dst;
    let sockets = match receivers(dst, port) {
        Ok(sockets) => sockets,
        Err(outcome) => return outcome,
    };
    let score = |s: &UdpState| s.score(dst, src, src_port);
    let mut found = false;
    let mut give = |sk: Arc<Socket>| {
        if let SocketProto::Udp(udp) = &sk.proto {
            found = true;
            udp.enqueue(&sk, arrival, src, src_port, data);
        }
    };
    if arrival.broadcast {
        for sk in sockets.iter().rev().filter_map(|weak| weak.upgrade()) {
            let SocketProto::Udp(udp) = &sk.proto else {
                continue;
            };
            if takes_from(&sk, arrival.link) && with_locked_masked(udp, |s| score(s).is_some()) {
                give(sk);
            }
        }
    } else {
        let flow = flow::flow((dst, port), (src, src_port));
        if let Some(sk) = select(sockets, &flow, score, arrival) {
            give(sk);
        }
    }
    if found {
        Delivery::Taken
    } else {
        Delivery::NoReceiver
    }
}

/// Tell the socket that sent the datagram `quote` returns of the error about
/// it, which `offender` reported in the packet `arrival` describes.
pub fn report(arrival: &Arrival, offender: [u8; 4], quote: &Quote) -> Delivery {
    let Some((src_port, dst_port, payload)) = quote.udp() else {
        return Delivery::NoReceiver;
    };
    let sockets = match receivers(quote.src, src_port) {
        Ok(sockets) => sockets,
        Err(outcome) => return outcome,
    };
    let to = (quote.dst, dst_port);
    let flow = flow::flow((quote.src, src_port), to);
    let score = |s: &UdpState| s.score(quote.src, quote.dst, dst_port);
    let Some(sk) = select(sockets, &flow, score, arrival) else {
        return Delivery::NoReceiver;
    };
    let SocketProto::Udp(udp) = &sk.proto else {
        return Delivery::NoReceiver;
    };
    let report = Report { cause: quote.cause, offender: Some(offender), arrival, to, payload };
    let told = with_locked_masked(udp, |s| report.tell(&sk, &mut s.errors, s.peer.is_some()));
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
        if matches!(addr, SockAddr::UnspecInet { addr, .. } if *addr != ANY) {
            return Err(EAFNOSUPPORT);
        }
        let (SockAddr::Inet { addr, port } | SockAddr::UnspecInet { addr, port }) = addr else {
            return Err(EAFNOSUPPORT);
        };
        let config = crate::net::config();
        if *addr != ANY
            && !crate::net::is_local_addr_in(&config, *addr)
            && !crate::net::is_broadcast_addr_in(&config, *addr)
        {
            return Err(EADDRNOTAVAIL);
        } // EADDRNOTAVAIL
        if *port != 0 && *port < 1024 {
            crate::process::privilege::require(crate::process::privilege::Operation::LowPort)
                .map_err(|errno| errno as i32)?;
        }
        if crate::socket::udp::with_locked_masked(self, |s| s.local.is_some()) {
            return Err(EINVAL);
        }
        Self::reserve(self, sk, *addr, *port, false)?;
        sk.common.notify();
        Ok(())
    }
    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        let config = crate::net::config();
        match addr {
            SockAddr::Unspec | SockAddr::UnspecInet { .. } => {
                let automatic = with_locked_masked(self, |s| s.autobound);
                if automatic {
                    with_registry(|registry| {
                        with_locked_masked(self, |s| {
                            registry.ports.retain(|b| !Weak::ptr_eq(&b.owner, &s.owner));
                            registry.prune();
                            s.local = None;
                            s.autobound = false;
                            s.cork = None;
                        });
                    });
                }
                crate::socket::udp::with_locked_masked(self, |s| {
                    s.peer = None;
                    s.source = None;
                });
            }
            SockAddr::Inet { addr, port } => {
                let dst = if *addr == ANY { [127, 0, 0, 1] } else { *addr };
                if crate::net::is_broadcast_addr_in(&config, dst) && !sk.common.broadcast() {
                    return Err(EACCES);
                }
                if !crate::net::reaches_in(&config, dst) {
                    return Err(ENETUNREACH);
                }
                if !crate::net::leaves_by_in(&config, dst, sk.common.device()) {
                    return Err(ENETUNREACH);
                }
                self.ensure_bound(sk)?;
                let source = crate::net::source_ip_in(&config, dst);
                crate::socket::udp::with_locked_masked(self, |s| {
                    s.peer = Some((dst, *port));
                    s.source = Some(source);
                });
            }
            _ => return Err(EAFNOSUPPORT),
        }
        sk.common.notify();
        Ok(())
    }
    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if msg.data.len() > 65507 {
            return Err(EMSGSIZE);
        }
        // Resolve the peer, route and any existing cork in one state hold so
        // concurrent send/connect calls cannot append using a stale destination.
        let plan = |s: &mut UdpState, config| {
            let dest = if let Some(cork) = &s.cork {
                (cork.dst, cork.dst_port)
            } else {
                match &msg.dest {
                    Some(SockAddr::Inet { addr, port } | SockAddr::UnspecInet { addr, port }) => {
                        if *port == 0 {
                            return Err(EINVAL);
                        }
                        (*addr, *port)
                    }
                    Some(_) => return Err(EAFNOSUPPORT),
                    None => s.peer.ok_or(EDESTADDRREQ)?, // EDESTADDRREQ
                }
            };
            let dst = if dest.0 == ANY {
                [127, 0, 0, 1]
            } else {
                dest.0
            };
            let src = source_for(&config, sk, dst, s.local_ip(), msg.flags, msg.info.as_ref())?;
            let port = s.local.ok_or(EADDRNOTAVAIL)?.1;
            if s.cork.is_none() && msg.flags & MSG_MORE == 0 {
                return Ok(SendPlan::Immediate {
                    src,
                    dst,
                    src_port: port,
                    dst_port: dest.1,
                });
            }
            let mut fresh = UdpCork {
                src,
                dst,
                src_port: port,
                dst_port: dest.1,
                data: Vec::new(),
            };
            let cork = s.cork.as_mut().unwrap_or(&mut fresh);
            // Linux discards an unfinished cork if the combined datagram overflows.
            if msg.data.len() > 65507 - cork.data.len() {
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
            let config = crate::net::config();
            crate::socket::udp::with_locked_masked(self, |s| {
                (!s.flushing_cork).then(|| plan(s, config))
            })
        };
        // The wait returns ENOMEM when registering this sender is refused, which
        // a send reports as ENOBUFS like its other refused allocations.
        let plan = check().unwrap_or_else(|| {
            wait_until(sk, msg.nonblock, sk.common.snd_deadline(), check)
                .map_err(|error| if error == ENOMEM { ENOBUFS } else { error })
        })?;
        let (src, dst, src_port, dst_port, data) = match &plan {
            SendPlan::Buffered => return Ok(msg.data.len()),
            SendPlan::Immediate {
                src,
                dst,
                src_port,
                dst_port,
            } => (*src, *dst, *src_port, *dst_port, msg.data),
            SendPlan::Flush { cork, .. } => (
                cork.src,
                cork.dst,
                cork.src_port,
                cork.dst_port,
                cork.data.as_slice(),
            ),
        };
        let result = crate::net::udp::try_build_udp_packet(src, dst, src_port, dst_port, data)
            .and_then(|packet| {
                crate::net::ip_output_as(
                    src,
                    dst,
                    crate::net::ipv4::PROTOCOL_UDP,
                    sk.common.ttl(),
                    &packet,
                    sk.common.with_opts(|o| o.pmtudisc),
                )
            })
            .map_err(crate::net::TxError::errno);
        match result {
            Ok(()) => counters::count(Mib::UdpOutDatagrams),
            Err(ENOBUFS) => counters::count(Mib::UdpSndbufErrors),
            Err(EMSGSIZE) => too_big(sk, (dst, dst_port), |report| {
                with_locked_masked(self, |s| report.tell(sk, &mut s.errors, s.peer.is_some()))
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
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(crate::socket::udp::with_locked_masked(self, |s| SockAddr::Inet {
            addr: s.local_ip(),
            port: s.local.map_or(0, |(_, p)| p),
        }))
    }
    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        crate::socket::udp::with_locked_masked(self, |s| {
            s.peer
                .map(|(addr, port)| SockAddr::Inet { addr, port })
                .ok_or(ENOTCONN)
        })
    }
    fn poll(&self, sk: &Socket) -> u16 {
        let (readable, writable) = crate::socket::udp::with_locked_masked(self, |s| {
            (!s.rx.is_empty(), !s.flushing_cork)
        });
        let errors = crate::socket::udp::with_locked_masked(self, |s| !s.errors.is_empty());
        poll_bits(sk, readable, writable, errors)
    }
    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        if (level, name) == (IPPROTO_IP, IP_RECVERR) && !sk.common.recverr() {
            crate::socket::udp::with_locked_masked(self, |s| s.errors.clear());
        }
    }
    fn release(&self, _sk: &Socket) {
        with_registry(|registry| {
            crate::socket::udp::with_locked_masked(self, |s| {
                registry.ports.retain(|b| !Weak::ptr_eq(&b.owner, &s.owner));
                registry.prune();
                s.local = None;
                s.autobound = false;
                s.peer = None;
                s.source = None;
                s.cork = None;
                s.rx.clear();
                s.errors.clear();
            });
        });
    }
}

/// Upgrade and drop socket references outside the registry lock.
pub fn bound_sockets() -> Result<Vec<Weak<Socket>>, i32> {
    with_registry(|registry| {
        let mut sockets = Vec::new();
        sockets.try_reserve_exact(registry.ports.len()).map_err(|_| ENOMEM)?;
        sockets.extend(registry.ports.iter().map(|b| b.owner.clone()));
        Ok(sockets)
    })
}
impl UdpSock {
    pub fn endpoints(&self) -> Option<(([u8; 4], u16), Option<([u8; 4], u16)>, usize, usize)> {
        with_locked_masked(self, |s| {
            Some(((s.local_ip(), s.local?.1), s.peer, s.cork.as_ref().map_or(0, |c| c.data.len()), s.rx.bytes()))
        })
    }
}
