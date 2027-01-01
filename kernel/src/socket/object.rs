//! The socket object every socket descriptor refers to.
//!
//! A socket descriptor is `FdKind::Socket(Arc<Socket>)`. dup, fork and
//! SCM_RIGHTS clone the `Arc`; the protocol's `release` runs once, when the last
//! reference goes. Protocols never touch user memory, never raise signals and
//! never hold PROCESS_MANAGER: the syscall layer (syscall/socket.rs) copies
//! data, addresses and control messages, raises SIGPIPE and reports a pending
//! SO_ERROR.
//!
//! Lock order, outermost first: PROCESS_MANAGER (held only to resolve a
//! descriptor, never into a protocol call), the protocol registries, the
//! per-socket protocol state, `SocketCommon.opts` (a leaf), `wq`, the scheduler.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use super::addr::SockAddr;
use super::control::{Control6, ControlList, PktInfo};
use super::groups4::Groups4;
use super::groups6::Groups6;
use super::icmp::IcmpSock;
use super::icmp6::Icmp6Sock;
use super::netlink::NetlinkSock;
use super::packet::PacketSock;
use super::paths6;
use super::opts::SockOpts;
use super::owner::{Owner, Target};
use crate::fs::attrs::{Kgid, Kuid};
use super::tcp::TcpSock;
use super::udp::UdpSock;
use super::unix::UnixSock;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::net::interface::Link;
use crate::process::pid_ns::Named;
use crate::syscall::errno::{EBADF, ENOMEM, ENOPROTOOPT, ENOTSOCK, ENOTTY, EOPNOTSUPP, ESRCH};
use crate::task::waitqueue::WaitQueue;

/// socket(2).
const SOCK_RAW: u16 = 3;

/// A socket: its identity, the state every protocol shares, and the protocol.
pub struct Socket {
    pub family: u16,
    pub kind: u16,
    pub protocol: u16,
    pub common: SocketCommon,
    pub proto: SocketProto,
}

/// The protocol half of a socket.
pub enum SocketProto {
    Udp(UdpSock),
    Tcp(TcpSock),
    Unix(UnixSock),
    Icmp(IcmpSock),
    Icmp6(Icmp6Sock),
    Packet(PacketSock),
    Netlink(NetlinkSock),
}

impl Socket {
    /// The name of its protocol, as the attribute system.sockprotoname has it.
    pub fn protocol_name(&self) -> &'static [u8] {
        let is_new = self.family == super::addr::AF_INET6;
        const SOCK_STREAM: u16 = 1;
        let is_raw = self.kind == SOCK_RAW;
        match (&self.proto, is_new) {
            (SocketProto::Udp(_), false) => b"UDP",
            (SocketProto::Udp(_), true) => b"UDPv6",
            (SocketProto::Tcp(_), false) => b"TCP",
            (SocketProto::Tcp(_), true) => b"TCPv6",
            (SocketProto::Unix(_), _) if self.kind == SOCK_STREAM => b"UNIX-STREAM",
            (SocketProto::Unix(_), _) => b"UNIX",
            (SocketProto::Icmp(_), _) if is_raw => b"RAW",
            (SocketProto::Icmp(_), _) => b"PING",
            (SocketProto::Icmp6(_), _) if is_raw => b"RAWv6",
            (SocketProto::Icmp6(_), _) => b"PINGv6",
            (SocketProto::Packet(_), _) => b"PACKET",
            (SocketProto::Netlink(_), _) => b"NETLINK",
        }
    }
}

impl SocketProto {
    /// Move the protocol state out for a deferred release, leaving an inert
    /// value behind. Each adapter does this without allocating.
    fn detach(&mut self) -> SocketProto {
        match self {
            SocketProto::Udp(udp) => SocketProto::Udp(udp.detach()),
            SocketProto::Tcp(tcp) => SocketProto::Tcp(tcp.detach()),
            SocketProto::Unix(unix) => SocketProto::Unix(unix.detach()),
            SocketProto::Icmp(icmp) => SocketProto::Icmp(icmp.detach()),
            SocketProto::Icmp6(icmp) => SocketProto::Icmp6(icmp.detach()),
            SocketProto::Packet(packet) => SocketProto::Packet(packet.detach()),
            SocketProto::Netlink(netlink) => SocketProto::Netlink(netlink.detach()),
        }
    }
}

/// Sockets alive now. The release queue keeps capacity for each of them, so
/// a release deferred from Drop never allocates.
static LIVE_SOCKETS: AtomicUsize = AtomicUsize::new(0);

/// Those of TCP, the raw ones of IPv4, and the raw ones of IPv6 among them, for
/// /proc/net/sockstat. The other protocols count theirs by their own registries.
static LIVE_KINDS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

pub(crate) struct Live {
    pub all: usize,
    pub tcp: usize,
    pub raw: usize,
    pub raw6: usize,
}

pub(crate) fn live() -> Live {
    let [tcp, raw, raw6] = [0, 1, 2].map(|kind: usize| LIVE_KINDS[kind].load(Ordering::Relaxed));
    Live { all: LIVE_SOCKETS.load(Ordering::Relaxed), tcp, raw, raw6 }
}

/// The count that a socket of this protocol and type belongs in.
fn live_kind(proto: &SocketProto, kind: u16) -> Option<&'static AtomicUsize> {
    let raw = kind == SOCK_RAW;
    match proto {
        SocketProto::Tcp(_) => Some(&LIVE_KINDS[0]),
        SocketProto::Icmp(_) if raw => Some(&LIVE_KINDS[1]),
        SocketProto::Icmp6(_) if raw => Some(&LIVE_KINDS[2]),
        _ => None,
    }
}

/// Sockets whose last reference went where a release may not run: under
/// PROCESS_MANAGER, in interrupt context or inside a scheduler scope.
static SOCKET_RELEASE_QUEUE: spin::Mutex<Vec<Socket>> = spin::Mutex::new(Vec::new());

/// A number for fstat's st_ino, unique per socket.
static NEXT_SOCKET_INO: AtomicU64 = AtomicU64::new(0x5000);

fn with_release_queue<R>(f: impl FnOnce(&mut Vec<Socket>) -> R) -> R {
    crate::arch_without_interrupts(|| f(&mut SOCKET_RELEASE_QUEUE.lock()))
}

// The Unix namespace alone misses unnamed sockets, pairs and accepted
// endpoints. Weak entries let closed sockets expire. Reclaim expired
// entries before growing and upgrade outside the registry lock.
static UNIX_SOCKETS: crate::sync::SpinLock<Vec<Weak<Socket>>> = crate::sync::SpinLock::new(Vec::new());

pub(crate) fn unix_sockets() -> Result<Vec<Weak<Socket>>, i32> {
    let mut sockets = UNIX_SOCKETS.lock();
    sockets.retain(|weak| weak.strong_count() != 0);
    let mut result = Vec::new();
    result.try_reserve_exact(sockets.len()).map_err(|_| ENOMEM)?;
    result.extend(sockets.iter().cloned());
    Ok(result)
}

/// The UNIX sockets that one hold of the list finds before `end`, the last one first and
/// each with its place, and the place where the next hold goes on, or 0 at the end. An
/// entry moves only towards the start, so none that stays open is missed, though one can
/// be found twice.
pub(crate) fn unix_sockets_before(end: usize) -> Result<(Vec<(usize, Weak<Socket>)>, usize), i32> {
    const AT_ONCE: usize = 64;
    let mut found = Vec::new();
    found.try_reserve_exact(AT_ONCE).map_err(|_| ENOMEM)?;
    let sockets = UNIX_SOCKETS.lock();
    let end = end.min(sockets.len());
    let start = end.saturating_sub(AT_ONCE);
    found.extend((start..end).rev().map(|at| (at, sockets[at].clone())));
    Ok((found, start))
}

/// The number that the next socket will have. Those there are have lower ones.
pub(crate) fn next_ino() -> u64 {
    NEXT_SOCKET_INO.load(Ordering::Relaxed)
}

impl Socket {
    /// The socket accept makes from the listener `parent`: as on Linux, it
    /// starts with the listener's options (buffer sizes, timeouts, linger,
    /// keepalive, TCP_NODELAY and the rest).
    pub fn new_child(parent: &Socket, proto: SocketProto) -> Result<Arc<Socket>, i32> {
        let socket = Socket::new(parent.family, parent.kind, parent.protocol, proto)?;
        let opts = parent.common.with_opts(|o| o.clone());
        socket.common.with_opts(|o| *o = opts);
        Ok(socket)
    }

    /// A new socket. ENOMEM when the object or its release slot cannot be
    /// allocated; then no socket existed, so nothing was released, and the
    /// caller still owns whatever `proto` refers to.
    pub fn new(
        family: u16,
        kind: u16,
        protocol: u16,
        proto: SocketProto,
    ) -> Result<Arc<Socket>, i32> {
        let mut slot = Arc::<Socket>::try_new_uninit().map_err(|_| ENOMEM)?;
        with_release_queue(|queue| {
            let need = queue.len() + LIVE_SOCKETS.load(Ordering::Relaxed) + 1;
            if queue.capacity() < need {
                queue.try_reserve(need - queue.len()).map_err(|_| ENOMEM)?;
            }
            LIVE_SOCKETS.fetch_add(1, Ordering::Relaxed);
            Ok::<(), i32>(())
        })?;
        if let Some(live) = live_kind(&proto, kind) {
            live.fetch_add(1, Ordering::Relaxed);
        }
        Arc::get_mut(&mut slot)
            .expect("a new Arc has no other reference")
            .write(Socket {
                family,
                kind,
                protocol,
                common: SocketCommon::new(),
                proto,
            });
        // SAFETY: the value was written just above.
        let socket = unsafe { slot.assume_init() };
        if matches!(socket.proto, SocketProto::Unix(_)) {
            let mut sockets = UNIX_SOCKETS.lock();
            if sockets.len() == sockets.capacity() {
                sockets.retain(|weak| weak.strong_count() != 0);
                sockets.try_reserve(1).map_err(|_| ENOMEM)?;
            }
            sockets.push(Arc::downgrade(&socket));
        }
        Ok(socket)
    }

    /// The protocol's operations.
    pub fn ops(&self) -> &dyn ProtoOps {
        match &self.proto {
            SocketProto::Udp(udp) => udp,
            SocketProto::Tcp(tcp) => tcp,
            SocketProto::Unix(unix) => unix,
            SocketProto::Icmp(icmp) => icmp,
            SocketProto::Icmp6(icmp) => icmp,
            SocketProto::Packet(packet) => packet,
            SocketProto::Netlink(netlink) => netlink,
        }
    }

    /// Whether the protocol reports every state change through
    /// `common.notify()`; poll and select keep a short rescan for one that
    /// does not.
    pub(crate) fn notifies(&self) -> bool {
        self.ops().notifies()
    }

    /// Called by a poll-style wait once its thread is on `common`'s waiters and
    /// before it looks. An error says that a change may come without a wake, so
    /// that the wait has to look again.
    pub(crate) fn expect_changes(self: &Arc<Self>) -> Result<(), i32> {
        self.ops().expect_changes(self)
    }

    /// The change counts that edge-triggered epoll compares.
    pub(crate) fn edges(&self) -> (u64, u64) {
        self.ops().edges(self)
    }

    /// The protocol's readiness, with POLLIN while a receive left stream
    /// bytes in the stash, and POLLERR while an error is pending.
    pub fn poll(&self) -> u16 {
        let mut bits = self.ops().poll(self);
        if self.common.has_stash() {
            bits |= POLLIN;
        }
        if self.common.peek_error() != 0 {
            bits |= POLLERR;
        }
        bits
    }
}

const POLLIN: u16 = 0x001;
const POLLERR: u16 = 0x008;
const SOCK_STREAM: u16 = 1;
const MSG_PEEK: u32 = 0x2;

/// Whether a close made here may finish: it can wait for a lock and send.
pub(crate) fn release_may_run_here() -> bool {
    !(crate::per_cpu::in_irq_context()
        || crate::process::process_manager_held_on_current_cpu()
        || crate::tracing::providers::teardown::scheduler_scope_active()
        || DEFER_RELEASE_DEPTH[defer_slot()].load(Ordering::Relaxed) != 0)
}

const DEFER_RELEASE_CPUS: usize = crate::tracing::MAX_CPUS;

/// Per CPU: open `DeferRelease` scopes.
static DEFER_RELEASE_DEPTH: [AtomicUsize; DEFER_RELEASE_CPUS] =
    [const { AtomicUsize::new(0) }; DEFER_RELEASE_CPUS];

fn defer_slot() -> usize {
    crate::task::deferred_work::current_cpu().min(DEFER_RELEASE_CPUS - 1)
}

/// A region in which a socket's last reference goes to the release queue
/// rather than releasing inline: poll and select looking at their sources
/// after they published the thread blocked (`syscall::multiplex`), where a
/// release could block or take the scheduler as a blocked thread, and
/// loopback delivery with preemption off (`net::drain_loopback_rounds`).
/// Open and closed on the same CPU.
pub(crate) struct DeferRelease {
    slot: usize,
}

impl DeferRelease {
    pub(crate) fn enter() -> Self {
        let slot = defer_slot();
        DEFER_RELEASE_DEPTH[slot].fetch_add(1, Ordering::Relaxed);
        DeferRelease { slot }
    }
}

impl Drop for DeferRelease {
    fn drop(&mut self) {
        DEFER_RELEASE_DEPTH[self.slot].fetch_sub(1, Ordering::Relaxed);
    }
}

impl Socket {
    /// O_ASYNC on or off; false for a socket that does not have it. A Unix-domain
    /// one alone does: a softirq, which may not signal, tells of the others.
    pub(crate) fn set_async(&self, on: bool) -> bool {
        const AF_UNIX: u16 = 1;
        if self.family == AF_UNIX {
            if on {
                self.common.state_flags.fetch_or(ASYNC_BIT, Ordering::AcqRel);
            } else {
                self.common.state_flags.fetch_and(!ASYNC_BIT, Ordering::AcqRel);
            }
        }
        self.family == AF_UNIX
    }

    /// The protocol's release, then its groups and the descriptors a failed
    /// receive left in the stash. Thread context, PROCESS_MANAGER not held.
    fn finish(&self) {
        self.ops().release(self);
        self.common.groups4.leave_all();
        self.common.groups6.leave_all();
        paths6::forget(self);
        self.common.discard_stash();
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if self.common.released.load(Ordering::Relaxed) {
            return;
        }
        if let Some(live) = live_kind(&self.proto, self.kind) {
            live.fetch_sub(1, Ordering::Relaxed);
        }
        if release_may_run_here() {
            LIVE_SOCKETS.fetch_sub(1, Ordering::Relaxed);
            self.finish();
            return;
        }
        // The carcass takes the socket's own common state, so the release
        // sees its linger, shutdown directions and pending error.
        let carcass = Socket {
            family: self.family,
            kind: self.kind,
            protocol: self.protocol,
            common: core::mem::replace(&mut self.common, SocketCommon::inert()),
            proto: self.proto.detach(),
        };
        // Capacity for this push was reserved when the socket was created.
        // The count moves to the queue under its lock, so a concurrent
        // reservation never sees the socket in neither place.
        with_release_queue(|queue| {
            LIVE_SOCKETS.fetch_sub(1, Ordering::Relaxed);
            queue.push(carcass);
        });
        crate::task::process_task::release_deferred();
    }
}

/// Release sockets whose last reference went under PROCESS_MANAGER or in
/// interrupt context. Called from the PM-free reclamation boundary; a bounded
/// pass leaves the rest for the next one.
pub(crate) fn drain_release_queue() {
    if !release_may_run_here() {
        return;
    }
    for _ in 0..64 {
        let Some(carcass) = with_release_queue(|queue| queue.pop()) else {
            break;
        };
        carcass.finish();
        carcass.common.released.store(true, Ordering::Relaxed);
    }
    if with_release_queue(|queue| !queue.is_empty()) {
        crate::task::process_task::release_deferred();
    }
}

/// The calling process's identity, for SO_PEERCRED and SCM credentials.
/// Takes PROCESS_MANAGER briefly: call it before any protocol lock.
pub fn caller_ucred() -> UCred {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return UCred::KERNEL;
    };
    let guard = crate::process::manager();
    guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(tid))
        .map(|(_, process)| UCred { pid: process.named(), user: Some((process.cred.euid, process.cred.egid)) })
        .unwrap_or(UCred::KERNEL)
}

/// The identity that the caller names in SCM_CREDENTIALS, by the numbers of its own
/// namespaces. unix(7): without a privilege it names its own process, and a real,
/// effective, or saved user and group of its own.
/// Takes PROCESS_MANAGER briefly: call it before any protocol lock.
pub fn named_ucred([pid, uid, gid]: [u32; 3]) -> Result<UCred, i32> {
    use crate::process::{capability::{SETGID, SETUID, SYS_ADMIN}, user_ns::Over};
    use crate::syscall::errno::{EINVAL, EPERM, ESRCH};
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(ESRCH)?;
    let (_, caller) = manager.find_process_by_thread(tid).ok_or(ESRCH)?;
    let cred = &caller.cred;
    let user = cred.user_ns.user(uid).ok_or(EINVAL)?;
    let group = cred.user_ns.group(gid).ok_or(EINVAL)?;
    let space = crate::task::thread::current_pid_ns();
    let named = space.process(u64::from(pid));
    let may = (named == caller.thread_group() || cred.has(SYS_ADMIN, Over::Owner(&space.owner())))
        && ([cred.uid, cred.euid, cred.suid].contains(&user) || cred.has(SETUID, Over::Own))
        && ([cred.gid, cred.egid, cred.sgid].contains(&group) || cred.has(SETGID, Over::Own));
    if !may {
        return Err(EPERM);
    }
    let row = manager.get_process(named).ok_or(ESRCH)?;
    let pid = if named == caller.thread_group() { caller.named() } else { Named::new(named, row.pid_ns.names(named)?) };
    Ok(UCred { pid, user: Some((user, group)) })
}

/// Whom the rights that the calling process sends are charged to, or ESRCH.
/// Takes PROCESS_MANAGER briefly: call it before any protocol lock.
pub(super) fn rights_sender() -> Result<super::unix_msg::RightsSender, i32> {
    use crate::process::limits::NOFILE;
    use crate::syscall::errno::ESRCH;
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let (_, process) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(ESRCH)?;
    Ok(super::unix_msg::RightsSender {
        uid: process.cred.uid,
        limit: (!process.cred.past_user_limits()).then(|| process.limits.get(NOFILE).soft),
    })
}

/// The calling process's id, for the protocol tables that record an owner.
pub(crate) fn caller_pid() -> crate::process::ProcessId {
    caller_ucred().pid.process()
}

/// Resolve `fd` to its socket under PROCESS_MANAGER and return with PM
/// released: EBADF for a closed descriptor, ENOTSOCK for one that is not a
/// socket. The second value is the descriptor's status flags (O_NONBLOCK).
pub fn socket_from_fd(fd: i32) -> Result<(Arc<Socket>, u32), i32> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(ESRCH)?;
    let (_, process) = manager.find_process_by_thread(tid).ok_or(ESRCH)?;
    let entry = process.fd_table.get_io(fd).ok_or(EBADF)?;
    match &entry.kind {
        FdKind::Socket(socket) => Ok((socket.clone(), entry.status_flags())),
        _ => Err(ENOTSOCK),
    }
}

/// A protocol's operations. `sk` is the socket the operation is on; the
/// syscall layer has already copied every user argument.
pub trait ProtoOps: Send + Sync {
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32>;
    fn listen(&self, _sk: &Arc<Socket>, _backlog: i32) -> Result<(), i32> {
        Err(EOPNOTSUPP)
    }
    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32>;
    fn accept(&self, _sk: &Arc<Socket>, _nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32> {
        Err(EOPNOTSUPP)
    }
    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32>;
    /// Bytes received; a datagram's whole length under MSG_TRUNC.
    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32>;
    /// A receive that hands the message to `deliver`, which copies it to the
    /// caller. A protocol that can leave the message queued until `deliver`
    /// succeeds overrides this. The default receives, and when `deliver`
    /// fails on a stream it puts the bytes and descriptors back in the
    /// socket's stash, ahead of the queue, as Linux leaves stream bytes it
    /// could not copy queued. A datagram that could not be copied is gone,
    /// as on Linux.
    fn recvmsg_with(
        &self,
        sk: &Arc<Socket>,
        msg: &mut RecvMsg,
        deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        let received = self.recvmsg(sk, msg)?;
        deliver_or_stash(sk, msg, deliver)?;
        Ok(received)
    }
    fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32>;
    /// The address, or ENOMEM when an owned name cannot be copied.
    fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
    #[cfg(any(test, feature = "boot_tests", feature = "btrt"))]
    fn local_name(&self, sk: &Socket) -> SockAddr {
        self.try_local_name(sk).expect("test: local socket name")
    }
    /// ENOTCONN when there is no peer.
    fn peer_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
    /// POLLIN, POLLOUT, POLLERR, POLLHUP and POLLRDHUP bits.
    fn poll(&self, sk: &Socket) -> u16;
    /// Change counts that differ from earlier ones once `poll` can say something
    /// new (`SocketCommon::edges`). A protocol overrides this for a change that no
    /// `notify` comes with.
    fn edges(&self, sk: &Socket) -> (u64, u64) {
        sk.common.edges()
    }
    fn is_listening(&self, _sk: &Socket) -> bool {
        false
    }
    /// True when every change `poll` can see is published through
    /// `sk.common.notify()`, so a poll or select may sleep on `sk.common.wq`
    /// until its deadline. A protocol that still wakes waiters by thread id
    /// leaves this false and is rescanned every millisecond.
    fn notifies(&self) -> bool {
        false
    }
    /// A wait on `sk` begins (`Socket::expect_changes`). A protocol asks here for
    /// the changes that another socket makes and tells only those who asked of.
    fn expect_changes(&self, _sk: &Arc<Socket>) -> Result<(), i32> {
        Ok(())
    }
    fn getsockopt(
        &self,
        _sk: &Socket,
        _level: i32,
        _name: i32,
        _out: &mut OptBuf,
    ) -> Result<(), i32> {
        Err(ENOPROTOOPT)
    }
    fn setsockopt(&self, _sk: &Socket, _level: i32, _name: i32, _val: &[u8]) -> Result<(), i32> {
        Err(ENOPROTOOPT)
    }
    /// A shared option (`socket::opts`) changed: the protocol applies it to
    /// state it already has (a connection's buffers, keepalive, Nagle).
    fn option_set(&self, _sk: &Socket, _level: i32, _name: i32) {}
    /// The socket's owner changed (`socket::owner`): the protocol notes whether
    /// anyone is to be told of urgent data.
    fn owner_set(&self, _sk: &Socket) {}
    /// Whether the next byte to read is the urgent one (SIOCATMARK). ENOTTY for
    /// a protocol without urgent data.
    fn at_mark(&self, _sk: &Socket) -> Result<bool, i32> {
        Err(ENOTTY)
    }
    /// Thread context, PROCESS_MANAGER not held. Runs once per socket.
    fn release(&self, sk: &Socket);
}

/// Hand a message that has left its queue to `deliver`. What a stream could not
/// copy goes back in the socket's stash, unless it was only peeked at.
pub(super) fn deliver_or_stash(
    sk: &Socket,
    msg: &mut RecvMsg,
    deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
) -> Result<(), i32> {
    let result = deliver(msg);
    if result.is_err() && sk.kind == SOCK_STREAM && msg.flags & MSG_PEEK == 0 {
        let data = core::mem::take(&mut msg.data);
        let rights = core::mem::take(&mut msg.rights);
        if let Err((data, rights)) = sk.common.put_back(data, rights) {
            msg.data = data;
            msg.rights = rights;
        }
    }
    result
}

/// One send: the bytes, the destination when the caller named one, MSG_*
/// flags, the descriptors and credentials an AF_UNIX message carries, and what
/// the control messages of ip(7) and ipv6(7) ask of an IP datagram.
/// A protocol that queues `rights` takes them out of the vector; the syscall
/// layer closes whatever is left.
pub struct SendMsg<'a> {
    pub data: &'a [u8],
    pub dest: Option<SockAddr>,
    pub flags: u32,
    pub nonblock: bool,
    pub rights: Vec<FileDescriptor>,
    pub cred: UCred,
    pub info: Option<PktInfo>,
    pub control6: Control6,
}

/// One receive: room for `cap` bytes, which the protocol puts in `data`.
pub struct RecvMsg {
    pub cap: usize,
    pub data: Vec<u8>,
    pub flags: u32,
    pub nonblock: bool,
    pub out_flags: u32,
    pub from: Option<SockAddr>,
    pub rights: Vec<FileDescriptor>,
    /// Who sent it, over AF_UNIX with SO_PASSCRED.
    pub cred: Option<UCred>,
    /// What the socket's options ask to be told of a datagram.
    pub control: ControlList,
}

/// A getsockopt value of up to `MAX` bytes.
pub struct OptBuf {
    pub bytes: [u8; Self::MAX],
    pub len: usize,
}

impl OptBuf {
    /// IP_OPTIONS's, the longest, and one byte that is too many.
    pub const MAX: usize = 41;

    pub const fn new() -> Self {
        OptBuf {
            bytes: [0; Self::MAX],
            len: 0,
        }
    }

    pub fn put_int(&mut self, value: i32) {
        self.bytes[..4].copy_from_slice(&value.to_ne_bytes());
        self.len = 4;
    }

    pub fn put(&mut self, value: &[u8]) {
        let n = value.len().min(self.bytes.len());
        self.bytes[..n].copy_from_slice(&value[..n]);
        self.len = n;
    }
}

impl Default for OptBuf {
    fn default() -> Self {
        Self::new()
    }
}

/// The process that a message or a connection comes from, and its effective user and
/// group, as the kernel knows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UCred {
    pub pid: Named,
    /// None for a socket without a peer.
    pub user: Option<(Kuid, Kgid)>,
}

impl UCred {
    pub const NONE: Self = Self { pid: Named::NONE, user: None };
    pub const KERNEL: Self = Self { pid: Named::NONE, user: Some((Kuid::ROOT, Kgid::ROOT)) };

    /// `struct ucred` as the caller reads it: the process, the user, and the group, by
    /// the numbers of its namespaces, and -1 for no user.
    pub fn shown(&self) -> [u32; 3] {
        let pid = self.pid.number(&crate::task::thread::current_pid_ns()) as u32;
        let own = crate::process::namespaces::user_ns();
        self.user.map_or([pid, u32::MAX, u32::MAX], |(user, group)| [pid, own.uid(user), own.gid(group)])
    }
}

const SHUT_RD_BIT: u8 = 1;
const SHUT_WR_BIT: u8 = 2;
const ROOT_ONLY_BIT: u8 = 4;
/// O_ASYNC: each `notify` sends the owner SIGIO.
const ASYNC_BIT: u8 = 8;
/// SO_PASSCRED: a receive tells who sent.
const PASS_CRED_BIT: u8 = 16;

/// Stream bytes a receive took from the protocol but could not copy to the
/// caller, and the descriptors that rode with them. The next receive takes
/// them before the protocol's queue, as Linux leaves bytes it could not copy
/// on the queue.
#[derive(Default)]
struct Stash {
    data: Vec<u8>,
    rights: Vec<FileDescriptor>,
}

/// The side of a socket that a change is on. Exclusive waits are queued by it,
/// so that the one woken for data is one that waits for data.
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Receive,
    Send,
}

/// Shared options, the pending error, endpoint flags and the wait queues that
/// `notify` wakes.
pub struct SocketCommon {
    opts: spin::Mutex<SockOpts>,
    /// Who SIGURG and SIGIO go to. A leaf lock, like `opts`.
    owner: spin::Mutex<Option<Owner>>,
    so_error: AtomicI32,
    state_flags: AtomicU8,
    seq: AtomicU64,
    rx_seq: AtomicU64,
    tx_seq: AtomicU64,
    ino: u64,
    /// The effective user that made it.
    pub(crate) uid: Kuid,
    released: AtomicBool,
    stash: spin::Mutex<Stash>,
    /// The IPv4 and the IPv6 groups it is in.
    pub groups4: Groups4,
    pub groups6: Groups6,
    pub wq: WaitQueue,
    /// The waits a change wakes one of (EPOLLEXCLUSIVE), by `Side`, and whether
    /// there ever was one: most sockets have none, and their changes skip these.
    exclusive: [WaitQueue; 2],
    has_exclusive: AtomicBool,
}

impl SocketCommon {
    fn new() -> Self {
        SocketCommon {
            ino: NEXT_SOCKET_INO.fetch_add(1, Ordering::Relaxed),
            uid: caller_ucred().user.map_or(Kuid::ROOT, |(user, _)| user),
            ..SocketCommon::inert()
        }
    }

    /// State left in a socket whose own moved to its release carcass.
    fn inert() -> Self {
        SocketCommon {
            opts: spin::Mutex::new(SockOpts::new()),
            owner: spin::Mutex::new(None),
            so_error: AtomicI32::new(0),
            state_flags: AtomicU8::new(0),
            seq: AtomicU64::new(0),
            rx_seq: AtomicU64::new(0),
            tx_seq: AtomicU64::new(0),
            ino: 0,
            uid: Kuid::ROOT,
            released: AtomicBool::new(false),
            stash: spin::Mutex::new(Stash {
                data: Vec::new(),
                rights: Vec::new(),
            }),
            groups4: Groups4::new(),
            groups6: Groups6::new(),
            wq: WaitQueue::new(),
            exclusive: [WaitQueue::new(), WaitQueue::new()],
            has_exclusive: AtomicBool::new(false),
        }
    }

    fn with_stash<R>(&self, f: impl FnOnce(&mut Stash) -> R) -> R {
        crate::arch_without_interrupts(|| f(&mut self.stash.lock()))
    }

    /// Whether a receive left bytes for the next one.
    pub(crate) fn has_stash(&self) -> bool {
        self.with_stash(|stash| !stash.data.is_empty())
    }

    /// Up to `cap` stashed bytes, and with them the stashed descriptors;
    /// `peek` leaves both in place and returns no descriptors. None when
    /// nothing is stashed; ENOMEM when a part cannot be split off.
    pub(crate) fn take_stash(
        &self,
        cap: usize,
        peek: bool,
    ) -> Option<Result<(Vec<u8>, Vec<FileDescriptor>), i32>> {
        self.with_stash(|stash| {
            if stash.data.is_empty() {
                return None;
            }
            if !peek && cap >= stash.data.len() {
                return Some(Ok((
                    core::mem::take(&mut stash.data),
                    core::mem::take(&mut stash.rights),
                )));
            }
            let n = cap.min(stash.data.len());
            let mut part = Vec::new();
            if part.try_reserve_exact(n).is_err() {
                return Some(Err(ENOMEM));
            }
            part.extend_from_slice(&stash.data[..n]);
            if peek {
                return Some(Ok((part, Vec::new())));
            }
            stash.data.drain(..n);
            Some(Ok((part, core::mem::take(&mut stash.rights))))
        })
    }

    /// Put bytes a receive could not copy back at the front of the stream,
    /// before anything stashed since. Gives them back when the two cannot be
    /// joined.
    pub(crate) fn put_back(
        &self,
        mut data: Vec<u8>,
        mut rights: Vec<FileDescriptor>,
    ) -> Result<(), (Vec<u8>, Vec<FileDescriptor>)> {
        let result = self.with_stash(|stash| {
            if data.try_reserve_exact(stash.data.len()).is_err()
                || rights.try_reserve_exact(stash.rights.len()).is_err()
            {
                return Err((data, rights));
            }
            data.append(&mut stash.data);
            rights.append(&mut stash.rights);
            stash.data = data;
            stash.rights = rights;
            Ok(())
        });
        if result.is_ok() {
            self.notify();
        }
        result
    }

    /// Close the descriptors a stash still holds. Thread context, no PM.
    fn discard_stash(&self) {
        let stash = self.with_stash(core::mem::take);
        for right in stash.rights {
            crate::task::process_task::close_extracted_fd(right);
        }
    }

    /// Run `f` on the options. The lock is a leaf and is held masked, since
    /// the receive path may read an option from the NetRx softirq.
    pub(crate) fn with_opts<R>(&self, f: impl FnOnce(&mut SockOpts) -> R) -> R {
        crate::arch_without_interrupts(|| f(&mut self.opts.lock()))
    }

    pub(super) fn set_owner(&self, owner: Option<Owner>) {
        let former = crate::arch_without_interrupts(|| core::mem::replace(&mut *self.owner.lock(), owner));
        drop(former);
    }

    fn current_owner(&self) -> Option<Owner> {
        crate::arch_without_interrupts(|| self.owner.lock().clone())
    }

    /// F_GETOWN: what the socket's SIGURG and SIGIO go to.
    pub fn owner(&self) -> Option<Target> {
        self.current_owner().map(|owner| owner.target)
    }

    /// Send `sig` to the owner, if there is one that its setter may signal.
    /// Thread context, with no protocol lock and no PROCESS_MANAGER held.
    pub(crate) fn signal_owner(&self, sig: u32) {
        if let Some(Owner { target, setter }) = self.current_owner() {
            crate::syscall::signal::signal_owner(target, setter, sig);
        }
    }

    /// SIGIO to the owner of a socket with O_ASYNC, for a change of its state.
    fn signal_change(&self) {
        if self.state_flags.load(Ordering::Relaxed) & ASYNC_BIT != 0 {
            self.signal_owner(crate::signal::constants::SIGIO);
        }
    }

    pub fn set_error(&self, errno: i32) {
        self.so_error.store(errno, Ordering::Release);
    }

    /// The pending error, cleared by reading it (SO_ERROR).
    pub fn take_error(&self) -> i32 {
        self.so_error.swap(0, Ordering::AcqRel)
    }

    pub(crate) fn peek_error(&self) -> i32 {
        self.so_error.load(Ordering::Acquire)
    }

    /// Record shutdown(`how`): SHUT_RD 0, SHUT_WR 1, SHUT_RDWR 2.
    pub fn set_shut(&self, how: u8) {
        let bits = match how {
            0 => SHUT_RD_BIT,
            1 => SHUT_WR_BIT,
            _ => SHUT_RD_BIT | SHUT_WR_BIT,
        };
        self.state_flags.fetch_or(bits, Ordering::AcqRel);
    }

    pub fn shut_rd(&self) -> bool {
        self.state_flags.load(Ordering::Acquire) & SHUT_RD_BIT != 0
    }

    pub fn shut_wr(&self) -> bool {
        self.state_flags.load(Ordering::Acquire) & SHUT_WR_BIT != 0
    }

    pub fn root_only(&self) -> bool {
        self.state_flags.load(Ordering::Acquire) & ROOT_ONLY_BIT != 0
    }
    pub fn set_root_only(&self, on: bool) {
        if on { self.state_flags.fetch_or(ROOT_ONLY_BIT, Ordering::AcqRel); }
        else { self.state_flags.fetch_and(!ROOT_ONLY_BIT, Ordering::AcqRel); }
    }

    pub fn passes_cred(&self) -> bool {
        self.state_flags.load(Ordering::Acquire) & PASS_CRED_BIT != 0
    }
    pub fn set_passes_cred(&self, on: bool) {
        if on { self.state_flags.fetch_or(PASS_CRED_BIT, Ordering::AcqRel); }
        else { self.state_flags.fetch_and(!PASS_CRED_BIT, Ordering::AcqRel); }
    }

    /// The queue whose waiters a change on `side` wakes one at a time.
    pub(crate) fn exclusive(&self, side: Side) -> &WaitQueue {
        // A change made before this is seen by the look that a waiter takes at
        // the socket once it is on the queue: both take the protocol's lock.
        self.has_exclusive.store(true, Ordering::Release);
        &self.exclusive[side as usize]
    }

    fn wake(&self, sides: &[Side]) {
        self.signal_change();
        self.wq.notify_all();
        if self.has_exclusive.load(Ordering::Acquire) {
            for &side in sides {
                self.exclusive[side as usize].notify_one();
            }
        }
    }

    /// `notify`, and each exclusive wait wakes, not one: for a change of the peer of
    /// a Unix datagram socket, which each wait asks to hear of once.
    pub(crate) fn notify_every_wait(&self) {
        self.notify();
        if self.has_exclusive.load(Ordering::Acquire) {
            self.exclusive.iter().for_each(WaitQueue::notify_all);
        }
    }

    /// Publish a state change and wake every waiter. Thread or softirq
    /// context, with no protocol lock and no PROCESS_MANAGER held.
    pub fn notify(&self) {
        self.rx_seq.fetch_add(1, Ordering::AcqRel);
        self.tx_seq.fetch_add(1, Ordering::AcqRel);
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.wake(&[Side::Receive, Side::Send]);
    }

    /// `notify` for a change on the receive side only (data, a FIN, a queued
    /// connection): an edge-triggered epoll watching only for output does
    /// not report it.
    pub fn notify_readable(&self) {
        self.rx_seq.fetch_add(1, Ordering::AcqRel);
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.wake(&[Side::Receive]);
    }

    /// `notify` for send space freed: an edge-triggered epoll watching only
    /// for input does not report it.
    pub fn notify_writable(&self) {
        self.tx_seq.fetch_add(1, Ordering::AcqRel);
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.wake(&[Side::Send]);
    }

    /// The receive-side and send-side change counts, for edge-triggered
    /// epoll.
    pub(crate) fn edges(&self) -> (u64, u64) {
        (
            self.rx_seq.load(Ordering::Acquire),
            self.tx_seq.load(Ordering::Acquire),
        )
    }

    /// The number of state changes published so far.
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub fn reuseaddr(&self) -> bool {
        self.with_opts(|o| o.reuseaddr)
    }

    pub fn broadcast(&self) -> bool {
        self.with_opts(|o| o.broadcast)
    }

    pub fn keepalive(&self) -> bool {
        self.with_opts(|o| o.keepalive)
    }

    pub fn nodelay(&self) -> bool {
        self.with_opts(|o| o.nodelay)
    }

    /// SO_BINDTODEVICE: the only interface the socket uses, if it has one.
    pub fn device(&self) -> Option<Link> {
        self.with_opts(|o| o.device)
    }

    /// IP_RECVERR.
    pub fn recverr(&self) -> bool {
        self.with_opts(|o| o.recverr)
    }

    /// The SO_REUSEPORT group the socket binds in, if it set the option: its
    /// creator's effective user ID, since only one user's sockets may share a
    /// port this way (socket(7)).
    pub fn port_group(&self) -> Option<Kuid> {
        self.with_opts(|o| o.reuseport).then_some(self.uid)
    }

    /// Some(seconds) when SO_LINGER is on.
    pub fn linger(&self) -> Option<u32> {
        self.with_opts(|o| o.linger)
    }

    /// The receive buffer size, as SO_RCVBUF reports it (Linux's doubled value).
    pub fn rcvbuf(&self) -> usize {
        self.with_opts(|o| o.rcvbuf)
    }

    /// The send buffer size, as SO_SNDBUF reports it (Linux's doubled value).
    pub fn sndbuf(&self) -> usize {
        self.with_opts(|o| o.sndbuf)
    }

    /// When a receive started now gives up under SO_RCVTIMEO, in monotonic
    /// nanoseconds; None without a timeout.
    pub fn rcv_deadline(&self) -> Option<u64> {
        self.with_opts(|o| o.rcvtimeo_ns)
            .map(|timeout| super::wait::now_ns().saturating_add(timeout))
    }

    /// When a send started now gives up under SO_SNDTIMEO.
    pub fn snd_deadline(&self) -> Option<u64> {
        self.with_opts(|o| o.sndtimeo_ns)
            .map(|timeout| super::wait::now_ns().saturating_add(timeout))
    }

    /// fstat's st_ino for this socket.
    pub(crate) fn ino(&self) -> u64 {
        self.ino
    }
}
