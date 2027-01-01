//! The TCP half of a socket: its place in the connection's life, and the
//! operations that move it along, over net/tcp.rs.
//!
//! A socket ties its connection or listener to itself (`tcp_set_owner`,
//! `tcp_listen`), so net/tcp.rs tells it of every change through
//! `common.notify()` and stores a reset's errno in its SO_ERROR. Every blocking
//! operation is a `wait_until` on the socket's wait queue.
//!
//! Where Linux departs from POSIX this follows Linux: listen on a socket that was
//! never bound binds it to an ephemeral port (POSIX allows EDESTADDRREQ), accept
//! on a socket that is not listening fails with EINVAL, send on a socket that
//! never connected fails with EPIPE (POSIX says ENOTCONN), a close with
//! SO_LINGER of 0 seconds, or with unread data, resets the connection, a socket
//! accept returns starts with the listener's options, connect to AF_UNSPEC
//! dissolves a connection, and MSG_TRUNC on a stream discards the bytes.

use alloc::sync::Arc;
use spin::Mutex;

use super::addr::SockAddr;
use super::addr6::{self, Asked, Name, Way};
use super::datagram::named;
use super::object::{deliver_or_stash, OptBuf, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{IPPROTO_TCP, TCP_MAXSEG, TCP_NODELAY};
use super::wait::{now_ns, wait_until};
use crate::net::interface::Link;
use crate::net::ip::{Bound, Ip};
use crate::net::tcp::signature::{self, Key, Keys};
use crate::net::tcp::{self, Claim, ConnectionId, Ends, IpFields, ListenerId, RecvInto, RecvResult};
use crate::memory::oom::with_memory;
use crate::syscall::errno;

const POLLIN: u16 = crate::ipc::poll::events::POLLIN as u16;
const POLLOUT: u16 = crate::ipc::poll::events::POLLOUT as u16;
const POLLHUP: u16 = crate::ipc::poll::events::POLLHUP as u16;
const POLLRDHUP: u16 = crate::ipc::poll::events::POLLRDHUP as u16;

const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_WAITALL: u32 = 0x100;

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
/// ECN's two bits of the traffic class, which are TCP's to set and not the
/// application's (RFC 3168 section 6.1). It sets none.
const ECN: u8 = 3;

const SHUT_RD: u8 = 0;
const SHUT_WR: u8 = 1;

/// How often a close lingering under SO_LINGER looks at its connection, which
/// no longer tells the closing socket of its changes.
const LINGER_POLL_NS: u64 = 10_000_000;

/// The length of what TCP_MD5SIG takes.
pub const KEY_VALUE: usize = 136 + signature::KEY;

#[derive(Clone, Copy, Debug)]
pub enum TcpSockState {
    Unbound,
    Bound { at: Bound, port: u16 },
    Listening { at: Bound, port: u16, id: ListenerId },
    Connected(ConnectionId),
}

struct Inner {
    state: TcpSockState,
    /// The address and port bind() gave, which connect to AF_UNSPEC returns
    /// the socket to.
    bound: Option<(Bound, u16)>,
    /// That port is one that was free, and no program named it.
    chosen: bool,
    /// What the options said when the socket was bound, which its place in the
    /// port table was made with. They change only for what comes after.
    claim: Claim,
    /// The connect that is to be made again for its outcome.
    interrupted: Option<InterruptedConnect>,
    /// Counts the changes of `state`.
    changes: u64,
    /// The keys of its peers (`set_key`).
    keys: Option<Arc<Keys>>,
}

/// A blocking connect that its thread was sent back to make once more while its
/// connection was opening, because of a stop or a signal. Made again, it waits
/// for the outcome and returns it, once: to its caller it is one call. Any
/// other connect fails with EALREADY or EISCONN (POSIX.1-2024 connect), also
/// one to the same peer after this one failed with EINTR. A connect that ends
/// leaves its place (`ThreadSignals::end_call`), so what is still kept here for
/// one made once more is nobody's after that call, whatever came of it.
#[derive(Clone, Copy, PartialEq)]
struct InterruptedConnect {
    thread: u64,
    /// Where the thread made it (`ThreadSignals::place`).
    place: (u32, u32),
    /// The address the call named.
    peer: (Ip, u16),
}

impl InterruptedConnect {
    /// The connect to `peer` that the calling thread makes now.
    fn this_call(peer: (Ip, u16)) -> Option<Self> {
        let thread = crate::task::scheduler::current_thread_id()?;
        let place = crate::task::thread::current_thread_signals()?.place();
        Some(Self { thread, place, peer })
    }
}

impl Inner {
    fn new(state: TcpSockState) -> Self {
        Inner { state, bound: None, chosen: false, claim: Claim::default(), interrupted: None, changes: 0, keys: None }
    }

    /// Give the socket its next state. An interrupted connect ends with the
    /// state it was made in, even when the next connection has the same
    /// addresses and ports, and so the same `ConnectionId`.
    fn enter(&mut self, state: TcpSockState) {
        self.state = state;
        self.interrupted = None;
        self.changes = self.changes.wrapping_add(1);
    }

    /// The claim of the listener or connection that takes over the binding.
    fn claim_now(&self, sk: &Socket) -> Claim {
        Claim { device: sk.common.device(), ..self.claim }
    }
}

/// The claim a bind makes on its port now.
fn claim(sk: &Socket) -> Claim {
    let group = sk.common.port_group();
    if group.is_some() {
        crate::net::flow::prepare();
    }
    Claim { reuse: sk.common.reuseaddr(), group, device: None }
}

pub struct TcpSock {
    inner: Mutex<Inner>,
}

impl TcpSock {
    pub fn new() -> TcpSock {
        TcpSock { inner: Mutex::new(Inner::new(TcpSockState::Unbound)) }
    }

    pub fn connected(conn: ConnectionId) -> TcpSock {
        TcpSock { inner: Mutex::new(Inner::new(TcpSockState::Connected(conn))) }
    }

    fn with_keys(mut self, keys: Option<Arc<Keys>>) -> TcpSock {
        self.inner.get_mut().keys = keys;
        self
    }

    /// Begin a connection to `to`: it, `Inner::changes`, and whether this call began
    /// it and not an earlier one that is made once more. An error leaves the socket as
    /// it was, so that a connect without memory can begin again.
    fn open(&self, sk: &Arc<Socket>, to: &Name, nonblock: bool) -> Result<(ConnectionId, u64, bool), i32> {
        let pid = super::object::caller_pid();
        let claim = claim(sk);
        let peer = (to.addr, to.port);
        let mut inner = self.inner.lock();
        let rcvbuf = sk.common.with_opts(|o| o.rcvbuf);
        let bound = match inner.state {
            TcpSockState::Unbound => None,
            TcpSockState::Bound { at, port } => Some((at, port)),
            TcpSockState::Connected(conn) => {
                let this = InterruptedConnect::this_call(peer);
                if !nonblock && this.is_some() && inner.interrupted == this {
                    inner.interrupted = None;
                    let change = inner.changes;
                    return Ok((conn, change, false));
                }
                return Err(match tcp::tcp_get_state(&conn) {
                    Some(tcp::TcpState::SynSent | tcp::TcpState::SynReceived) => {
                        errno::EALREADY
                    }
                    _ => errno::EISCONN,
                });
            }
            TcpSockState::Listening { .. } => return Err(errno::EISCONN),
        };
        let at = bound.map_or_else(|| wildcard(sk), |(at, _)| at);
        let Way { src: from, dst, wish } = way(sk, to, at.addr)?;
        let port = match bound {
            Some((_, port)) => port,
            None => {
                inner.claim = claim;
                // An exhausted ephemeral range is EADDRNOTAVAIL for connect.
                tcp::tcp_bind_ephemeral(at, claim).map_err(|error| match error {
                    errno::EADDRINUSE => errno::EADDRNOTAVAIL,
                    error => error,
                })?
            }
        };
        // The connection takes over the binding, or the socket keeps it.
        let ends = Ends { at, port, from, remote: (dst, to.port) };
        let fields = IpFields { wish, ..fields(sk) };
        let opened =
            tcp::tcp_connect_socket(ends, pid, fields, rcvbuf, inner.claim_now(sk), inner.keys.as_ref());
        let conn = match opened {
            Ok(conn) => conn,
            Err(error) => {
                if bound.is_none() {
                    tcp::tcp_unbind_port(at, port, claim);
                }
                return Err(error);
            }
        };
        tcp::tcp_set_owner(&conn, Arc::downgrade(sk));
        apply_options(sk, &conn, None);
        inner.enter(TcpSockState::Connected(conn));
        Ok((conn, inner.changes, true))
    }

    /// Take a connection that is ready. One whose socket cannot be made for want of
    /// memory goes back to its place, or is gone if it cannot.
    fn accept_once(&self, sk: &Arc<Socket>, nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32> {
        let TcpSockState::Listening { id, .. } = self.state() else {
            return Err(errno::EINVAL);
        };
        // SO_RCVTIMEO bounds accept as it bounds a receive, with EAGAIN.
        let deadline = sk.common.rcv_deadline();
        let conn = wait_until(sk, nonblock, deadline, || {
            tcp::tcp_accept_socket(id).or_else(|| {
                // Nothing more comes once the socket has stopped listening, and it can
                // listen again under another number. An error stays for SO_ERROR, as on
                // Linux.
                let listens = matches!(self.state(), TcpSockState::Listening { id: now, .. } if now == id);
                (!listens).then_some(Err(errno::EINVAL))
            })
        })?;
        // Preserve the options used for this handshake even if the listener
        // changed them while the connection waited in the accept queue.
        let (marks, rcvbuf, key) = tcp::tcp_inherited_options(&conn).ok_or(errno::ECONNABORTED)?;
        let keys = key.map_or(Ok(None), |key| Keys::of_child(&key, conn.remote_ip));
        let peer = peer(sk, &conn, marks.wish.by);
        let child = keys.map(|keys| SocketProto::Tcp(TcpSock::connected(conn).with_keys(keys)));
        match child.and_then(|child| Socket::new_child(sk, child)) {
            Ok(socket) => {
                socket.common.with_opts(|o| {
                    if conn.remote_ip.is_v4() {
                        (o.ttl, o.tos) = (marks.hop_limit, marks.traffic_class);
                    } else {
                        (o.hops, o.traffic_class) = (Some(marks.hop_limit), marks.traffic_class);
                    }
                    o.rcvbuf = rcvbuf;
                    (o.defer_accept, o.fastopen) = (0, 0);
                });
                tcp::tcp_set_owner(&conn, Arc::downgrade(&socket));
                apply_options(&socket, &conn, None);
                Ok((socket, peer))
            }
            Err(error) => {
                if tcp::tcp_unaccept(id, &conn) {
                    return Err(error);
                }
                let _ = tcp::tcp_close_connection(&conn, true, false);
                crate::net::drain_loopback_queue();
                Err(errno::ECONNABORTED)
            }
        }
    }

    /// Give the socket its place, or change nothing.
    fn bind_once(&self, sk: &Arc<Socket>, name: &Name, port: u16, claim: Claim) -> Result<(), i32> {
        let mut inner = self.inner.lock();
        if !matches!(inner.state, TcpSockState::Unbound) {
            return Err(errno::EINVAL);
        }
        addr6::check_bind(sk, name)?;
        let at = binding(sk, name.addr);
        let chosen = port == 0;
        let port = if chosen {
            tcp::tcp_bind_ephemeral(at, claim)?
        } else {
            tcp::tcp_bind_port(at, port, claim)?;
            port
        };
        inner.enter(TcpSockState::Bound { at, port });
        (inner.bound, inner.chosen) = (Some((at, port)), chosen);
        inner.claim = claim;
        Ok(())
    }

    fn listen_once(&self, sk: &Arc<Socket>, backlog: i32) -> Result<(), i32> {
        let backlog = backlog.max(0) as usize;
        let pid = super::object::caller_pid();
        let claim = claim(sk);
        let mut inner = self.inner.lock();
        let (rcvbuf, defer_seconds) = sk.common.with_opts(|o| (o.rcvbuf, o.defer_accept));
        let (at, port, autobound) = match inner.state {
            TcpSockState::Bound { at, port } => (at, port, false),
            // Linux binds a socket that was never bound to an ephemeral port.
            TcpSockState::Unbound => {
                inner.claim = claim;
                let at = wildcard(sk);
                (at, tcp::tcp_bind_ephemeral(at, claim)?, true)
            }
            // A second listen changes only the backlog.
            TcpSockState::Listening { id, .. } => {
                tcp::tcp_set_backlog(id, backlog);
                return Ok(());
            }
            TcpSockState::Connected(_) => return Err(errno::EINVAL),
        };
        match tcp::tcp_listen_signed(
            at,
            port,
            backlog,
            pid,
            inner.claim_now(sk),
            fields(sk),
            rcvbuf,
            defer_seconds,
            inner.keys.clone(),
            Some(Arc::downgrade(sk)),
        ) {
            Ok(id) => {
                inner.enter(TcpSockState::Listening { at, port, id });
                Ok(())
            }
            // A socket that bound keeps its binding; an ephemeral one gives
            // the port back.
            Err(error) => {
                if autobound {
                    tcp::tcp_unbind_port(at, port, claim);
                }
                Err(error)
            }
        }
    }

    /// Wait for `conn` to open, for a blocking connect to `peer`: its outcome.
    /// `change` is `Inner::changes` as that call found or left it.
    fn await_open(
        &self,
        sk: &Arc<Socket>,
        conn: ConnectionId,
        peer: (Ip, u16),
        change: u64,
    ) -> Result<(), i32> {
        // A refused or timed-out handshake leaves its errno in SO_ERROR; the
        // retransmission timer gives up with ETIMEDOUT. SO_SNDTIMEO bounds the
        // wait, as on Linux, after which the connect continues in the background.
        let result = wait_until(sk, false, sk.common.snd_deadline(), || {
            match tcp::tcp_get_state(&conn) {
                Some(tcp::TcpState::SynSent | tcp::TcpState::SynReceived) => None,
                Some(tcp::TcpState::Closed) | None => {
                    let error = sk.common.take_error();
                    Some(Err(if error != 0 { error } else { errno::ECONNREFUSED }))
                }
                Some(_) => Some(Ok(())),
            }
        });
        match result {
            Err(errno::EAGAIN) => Err(errno::EINPROGRESS),
            Err(errno::RESTART_CALL) => {
                let mut inner = self.inner.lock();
                if inner.changes == change {
                    inner.interrupted = InterruptedConnect::this_call(peer);
                }
                Err(errno::RESTART_CALL)
            }
            other => other,
        }
    }

    /// Fill final packet frames through the caller's validated copy-in.
    /// Each prepared frame survives send-buffer waits without a second copy.
    pub(crate) fn send_user(
        &self,
        sk: &Arc<Socket>,
        len: usize,
        flags: u32,
        nonblock: bool,
        mut fill: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        let conn = self.connection().ok_or(errno::EPIPE)?;
        let deadline = sk.common.snd_deadline();
        let oob = flags & MSG_OOB != 0;
        let mut sent = 0;
        loop {
            let result = (|| {
                let mut permit = wait_until(sk, nonblock, deadline, || {
                    send_status(sk, tcp::tcp_send_permit(&conn, len - sent))
                })?;
                let (frames, failure) = permit.prepare(|offset, frame| fill(sent + offset, frame));
                if let Some(error) = failure.filter(|_| frames.len() == 0) {
                    return Err(error);
                }
                let mut committed = 0;
                loop {
                    let queued = wait_until(sk, nonblock, deadline, || {
                        send_status(
                            sk,
                            tcp::tcp_send_user_frames(&conn, &permit, &frames, committed, oob),
                        )
                    });
                    crate::net::drain_loopback_queue();
                    tcp::send_owed_signals();
                    let queued = queued?;
                    committed += queued;
                    sent += queued;
                    if committed == frames.len() {
                        return failure.map_or(Ok(true), Err);
                    }
                    if nonblock {
                        return Ok(false);
                    }
                }
            })();
            match result {
                Ok(false) => return Ok(sent),
                Ok(true) if sent == len => return Ok(sent),
                Ok(true) => {}
                Err(_) if sent != 0 => return Ok(sent),
                // A refused waiter registration, reported as sendmsg does.
                Err(errno::ENOMEM) => return Err(errno::ENOBUFS),
                Err(error) => return Err(error),
            }
        }
    }

    /// Copy TCP fragments directly into the caller's destination.
    pub(crate) fn recv_user(
        &self,
        sk: &Arc<Socket>,
        cap: usize,
        flags: u32,
        nonblock: bool,
        mut write: impl FnMut(usize, &[u8]) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        let conn = self.connection().ok_or(errno::ENOTCONN)?;
        if cap == 0 {
            return Ok(0);
        }
        let peek = flags & MSG_PEEK != 0;
        let waitall = flags & MSG_WAITALL != 0;
        let discard = flags & MSG_TRUNC != 0;
        let min = if waitall && peek { cap } else { 0 };
        let deadline = sk.common.rcv_deadline();
        let mut received = 0;
        loop {
            use tcp::ReceiveReady::{Read, Status};
            let ready = wait_until(sk, nonblock, deadline, || {
                let room = cap - received;
                let status = if discard {
                    tcp::tcp_recvmsg(&conn, RecvInto::Discard(room), peek, min, received > 0)
                        .map(Status)
                } else {
                    tcp::tcp_reserve_receive(&conn, room, peek, min, received > 0)
                };
                match status {
                    Ok(Status(RecvResult::Empty)) => None,
                    result => Some(result),
                }
            });
            let mut fault = false;
            let result = match ready {
                Ok(Read(lease)) => lease.deliver(|offset, piece| {
                    let result = write(received + offset, piece);
                    fault = result.is_err();
                    result
                }),
                Ok(Status(RecvResult::Data(n))) => Ok(n),
                Ok(Status(RecvResult::Eof | RecvResult::Mark)) => Ok(0),
                Ok(Status(RecvResult::Closed)) if received > 0 => Ok(0),
                Ok(Status(RecvResult::Closed)) => {
                    let error = sk.common.take_error();
                    if error != 0 {
                        Err(error)
                    } else {
                        Ok(0)
                    }
                }
                Ok(Status(RecvResult::Empty)) => unreachable!("empty read must wait"),
                Err(error) => Err(error),
            };
            match result {
                Ok(0) => break,
                Ok(n) => {
                    received += n;
                    if !waitall || peek || received == cap || fault {
                        break;
                    }
                }
                Err(_) if received > 0 => break,
                Err(error) => return Err(error),
            }
        }
        crate::net::drain_loopback_queue();
        Ok(received)
    }

    /// Whether the kernel chose its port.
    pub(crate) fn has_chosen_port(&self) -> bool {
        let inner = self.inner.lock();
        inner.chosen || inner.bound.is_none()
    }

    /// Stop listening, for its program, which still has it (SOCK_DESTROY of sock_diag(7)).
    /// It keeps its port, and accept fails. A connection is `tcp_abort`'s.
    pub(crate) fn abort_listening(&self, sk: &Socket) {
        let inner = self.inner.lock();
        if matches!(inner.state, TcpSockState::Listening { .. }) {
            sk.common.set_error(errno::ECONNABORTED);
            self.leave(sk, inner);
        }
    }

    pub fn state(&self) -> TcpSockState {
        self.inner.lock().state
    }

    /// The connection this socket carries, once connect or accept made one.
    pub fn connection(&self) -> Option<ConnectionId> {
        match self.state() {
            TcpSockState::Connected(conn) => Some(conn),
            _ => None,
        }
    }

    /// TCP_INFO.
    pub fn info(&self, sk: &Socket) -> tcp::info::Info {
        let known = match self.state() {
            TcpSockState::Connected(conn) => tcp::info::of_connection(&conn),
            TcpSockState::Listening { id, .. } => tcp::info::of_listening(id),
            _ => None,
        };
        known.unwrap_or_else(|| tcp::info::unconnected(asked_segment(sk)))
    }

    /// TCP_MAXSEG: what a segment of the connection carries now, or what was asked for.
    pub fn segment(&self, sk: &Socket) -> u16 {
        let now = self.connection().and_then(|conn| tcp::info::segment_size(&conn));
        now.unwrap_or_else(|| asked_segment(sk))
    }

    /// TCP_MD5SIG, or with `network` TCP_MD5SIG_EXT, with the `struct tcp_md5sig` of the
    /// ABI: a socket address in 128 bytes, flags, the length of the peer's network, that
    /// of the key in two bytes, an interface's number, and the key. An empty key takes
    /// the one of the peer away.
    pub fn set_key(&self, sk: &Socket, value: &[u8; KEY_VALUE], network: bool) -> Result<(), i32> {
        const PREFIX: u8 = 1;
        let family = u16::from_ne_bytes([value[0], value[1]]);
        let addr = match family {
            _ if family != sk.family => return Err(errno::EINVAL),
            AF_INET => Ip::from([value[4], value[5], value[6], value[7]]),
            _ => Ip::from(core::array::from_fn::<u8, 16, _>(|at| value[8 + at])),
        };
        let prefix = match value[128] {
            _ if !network => None,
            0 => None,
            PREFIX => Some(value[129]),
            // An interface alone, by its number, is not told apart.
            _ => return Err(errno::EINVAL),
        };
        let len = usize::from(u16::from_ne_bytes([value[130], value[131]]));
        let key = value[136..].get(..len).ok_or(errno::EINVAL)?;
        let key = Key::new(addr, prefix, key).ok_or(errno::EINVAL)?;
        let mut inner = self.inner.lock();
        let keys = Keys::with(inner.keys.as_ref(), key)?;
        match inner.state {
            TcpSockState::Connected(conn) => tcp::tcp_set_keys(&conn, keys.as_ref()),
            TcpSockState::Listening { id, .. } => tcp::tcp_set_listener_keys(id, keys.clone()),
            TcpSockState::Unbound | TcpSockState::Bound { .. } => {}
        }
        let old = core::mem::replace(&mut inner.keys, keys);
        drop(inner);
        drop(old);
        Ok(())
    }

    /// The state for a deferred release, leaving this one unbound.
    pub(super) fn detach(&mut self) -> TcpSock {
        let inner = self.inner.get_mut();
        let state = core::mem::replace(&mut inner.state, TcpSockState::Unbound);
        TcpSock {
            inner: Mutex::new(Inner {
                bound: inner.bound.take(),
                claim: inner.claim,
                ..Inner::new(state)
            }),
        }
    }

    /// End the connection with a reset, or the listening, and leave a socket that may
    /// connect again, at the address bind gave it if that is still free. Who waits in
    /// another thread looks again.
    fn leave(&self, sk: &Socket, mut inner: spin::MutexGuard<'_, Inner>) {
        let reuse = sk.common.reuseaddr();
        match inner.state {
            TcpSockState::Unbound | TcpSockState::Bound { .. } => return,
            TcpSockState::Listening { id, .. } => tcp::tcp_unlisten(id),
            TcpSockState::Connected(conn) => {
                let _ = tcp::tcp_close_connection(&conn, true, reuse);
            }
        }
        let next = match inner.bound {
            Some((at, port)) if tcp::tcp_bind_port(at, port, inner.claim).is_ok() => {
                TcpSockState::Bound { at, port }
            }
            _ => {
                inner.bound = None;
                TcpSockState::Unbound
            }
        };
        inner.enter(next);
        drop(inner);
        sk.common.notify();
        crate::net::drain_loopback_queue();
    }
}

fn send_status<T>(sk: &Socket, result: Result<T, i32>) -> Option<Result<T, i32>> {
    match result {
        Err(errno::EAGAIN) | Err(errno::ENOTCONN) => None,
        Err(errno::EPIPE) => {
            let error = sk.common.take_error();
            Some(Err(if error != 0 { error } else { errno::EPIPE }))
        }
        result => Some(result),
    }
}

impl Default for TcpSock {
    fn default() -> Self {
        Self::new()
    }
}

/// Where an unbound socket listens or connects from.
fn wildcard(sk: &Socket) -> Bound {
    binding(sk, Ip::any(sk.family == AF_INET6))
}

/// `addr` as `sk` binds it now.
fn binding(sk: &Socket, addr: Ip) -> Bound {
    Bound { addr, v6only: sk.common.with_opts(|o| o.v6only) }
}

fn asked_segment(sk: &Socket) -> u16 {
    sk.common.with_opts(|o| o.segment).unwrap_or(tcp::info::UNKNOWN_MSS)
}

/// What the socket's options say of its packets.
fn fields(sk: &Socket) -> IpFields {
    sk.common.with_opts(|o| IpFields {
        ttl: o.ttl,
        tos: o.tos,
        hops: o.hops,
        traffic_class: o.traffic_class & !ECN,
        fit: o.fit(),
        wish: o.wish(),
        segment: o.segment,
    })
}

/// Apply the socket's options when a connection is made and as they change.
/// `changed` is the TCP option that was just set.
fn apply_options(sk: &Socket, conn: &ConnectionId, changed: Option<i32>) -> bool {
    tcp::tcp_set_options(conn, || {
        let fields = fields(sk);
        sk.common.with_opts(|o| tcp::ConnOptions {
            rcvbuf: o.rcvbuf,
            sndbuf: o.sndbuf,
            keepalive: o.keepalive.then_some(o.keep),
            nodelay: o.nodelay,
            cork: o.cork,
            push: changed == Some(TCP_NODELAY) && o.nodelay,
            reuse: o.reuseaddr,
            device: o.device,
            fields,
            oobinline: o.oobinline,
            signals_urgent: sk.common.owner().is_some(),
        })
    })
}

/// SO_LINGER's wait in close (POSIX XSH 2.10.16): until the peer has
/// acknowledged everything through our FIN, a signal, or `seconds` seconds.
fn linger_close(sk: &Socket, conn: &ConnectionId, seconds: u32) {
    // Only a process's own close lingers: a kernel thread that dropped the
    // last reference (ktcptimerd delivering a notice) must not stall on it.
    let user_thread = crate::task::scheduler::with_current(|sched| {
        sched
            .current_thread_mut()
            .is_some_and(|thread| thread.privilege == crate::task::thread::ThreadPrivilege::User)
    })
    .unwrap_or(false);
    if !user_thread {
        return;
    }
    let deadline = now_ns().saturating_add(u64::from(seconds).saturating_mul(1_000_000_000));
    while tcp::tcp_close_pending(conn) {
        let now = now_ns();
        if now >= deadline {
            return;
        }
        let step = deadline.min(now.saturating_add(LINGER_POLL_NS));
        if wait_until(sk, false, Some(step), || None::<Result<(), i32>>) != Err(errno::EAGAIN) {
            return;
        }
        crate::net::drain_loopback_queue();
    }
}

impl ProtoOps for TcpSock {
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        if matches!(addr, SockAddr::Unspec | SockAddr::UnspecInet { .. }) {
            return Err(errno::EAFNOSUPPORT);
        }
        let name = Name::of(sk, addr)?;
        let port = name.port;
        // Ports below 1024 are root's, so a user cannot take a service's
        // port while the service is down (TCP and UDP alike).
        if port != 0 && port < 1024 {
            crate::process::privilege::require(crate::process::privilege::Operation::LowPort)
                .map_err(|errno| errno as i32)?;
        }
        let claim = claim(sk);
        with_memory(|| self.bind_once(sk, &name, port, claim))
    }

    /// An error leaves the socket as it was.
    fn listen(&self, sk: &Arc<Socket>, backlog: i32) -> Result<(), i32> {
        with_memory(|| self.listen_once(sk, backlog))
    }

    fn accept(&self, sk: &Arc<Socket>, nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32> {
        with_memory(|| self.accept_once(sk, nonblock))
    }

    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32> {
        if matches!(addr, SockAddr::Unspec | SockAddr::UnspecInet { .. }) {
            // connect(2): the association is dissolved.
            self.leave(sk, self.inner.lock());
            return Ok(());
        }
        let to = Name::of(sk, addr)?;
        let peer = (to.addr, to.port);
        let (conn, change, opened) = with_memory(|| self.open(sk, &to, nonblock))?;
        if opened {
            // The loopback SYN, SYN+ACK and ACK go through now, with no lock held.
            crate::net::drain_loopback_queue();
            if nonblock {
                // Linux reports EINPROGRESS even when a loopback handshake has
                // already finished; the outcome is read with poll and SO_ERROR.
                return Err(errno::EINPROGRESS);
            }
        }
        self.await_open(sk, conn, peer, change)
    }

    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        let Some(conn) = self.connection() else {
            return Err(errno::EPIPE);
        };
        let oob = msg.flags & MSG_OOB != 0;
        let deadline = sk.common.snd_deadline();
        let mut sent = 0;
        loop {
            let data = &msg.data[sent..];
            let result = wait_until(sk, msg.nonblock, deadline, || {
                send_status(sk, tcp::tcp_sendmsg(&conn, data, oob))
            });
            crate::net::drain_loopback_queue();
            // Urgent data for a socket of this host has just arrived there.
            tcp::send_owed_signals();
            match result {
                Ok(n) => {
                    sent += n;
                    if sent == msg.data.len() || msg.nonblock {
                        return Ok(sent);
                    }
                }
                // What went before an interruption, a timeout or a reset counts.
                Err(_) if sent > 0 => return Ok(sent),
                Err(errno::ENOMEM) => return Err(errno::ENOBUFS),
                Err(error) => return Err(error),
            }
        }
    }

    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        let Some(conn) = self.connection() else {
            return Err(errno::ENOTCONN);
        };
        if msg.flags & MSG_OOB != 0 {
            return recv_oob(&conn, msg, &mut |_| Ok(()));
        }
        let peek = msg.flags & MSG_PEEK != 0;
        // MSG_TRUNC on a stream takes the bytes without copying them.
        let discard = msg.flags & MSG_TRUNC != 0;
        if !discard {
            if msg.data.try_reserve_exact(msg.cap).is_err() {
                return Err(errno::ENOMEM);
            }
            msg.data.resize(msg.cap, 0);
        }
        if msg.cap == 0 {
            return Ok(0);
        }
        let waitall = msg.flags & MSG_WAITALL != 0;
        // A peek cannot free receive slots. TCP also returns a short read
        // when the queue fills before the requested length is available.
        let min = if waitall && peek { msg.cap } else { 0 };
        let deadline = sk.common.rcv_deadline();
        let mut received = 0;
        loop {
            let result = wait_until(sk, msg.nonblock, deadline, || {
                let into = if discard {
                    RecvInto::Discard(msg.cap - received)
                } else {
                    RecvInto::Copy(&mut msg.data[received..])
                };
                match tcp::tcp_recvmsg(&conn, into, peek, min, received > 0) {
                    Ok(RecvResult::Data(n)) => Some(Ok(n)),
                    Ok(RecvResult::Eof | RecvResult::Mark) => Some(Ok(0)),
                    // A reset or a timeout closed the connection: its errno is
                    // reported once, after the bytes before it, and the stream
                    // reads as ended after that.
                    Ok(RecvResult::Closed) if received > 0 => Some(Ok(0)),
                    Ok(RecvResult::Closed) => {
                        let error = sk.common.take_error();
                        Some(if error != 0 { Err(error) } else { Ok(0) })
                    }
                    Ok(RecvResult::Empty) => None,
                    Err(error) => Some(Err(error)),
                }
            });
            match result {
                Ok(0) => break,
                Ok(n) => {
                    received += n;
                    if !waitall || peek || received == msg.cap {
                        break;
                    }
                }
                Err(_) if received > 0 => break,
                Err(error) => return Err(error),
            }
        }
        // A window update the read made goes out now.
        crate::net::drain_loopback_queue();
        if !discard {
            msg.data.truncate(received);
        }
        Ok(received)
    }

    /// The urgent byte stays queued until `deliver` has copied it.
    fn recvmsg_with(
        &self,
        sk: &Arc<Socket>,
        msg: &mut RecvMsg,
        deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            let conn = self.connection().ok_or(errno::ENOTCONN)?;
            return recv_oob(&conn, msg, deliver);
        }
        let received = self.recvmsg(sk, msg)?;
        deliver_or_stash(sk, msg, deliver)?;
        Ok(received)
    }

    /// A socket that listens stops when it is shut for receiving, as on Linux.
    fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32> {
        let inner = self.inner.lock();
        if matches!(inner.state, TcpSockState::Listening { .. }) {
            if how != SHUT_WR {
                self.leave(sk, inner);
            }
            return Ok(());
        }
        drop(inner);
        let Some(conn) = self.connection() else {
            return Err(errno::ENOTCONN);
        };
        tcp::tcp_shutdown(&conn, how != SHUT_WR, how != SHUT_RD);
        crate::net::drain_loopback_queue();
        Ok(())
    }

    fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32> {
        Ok(match self.state() {
            TcpSockState::Unbound => name(sk, wildcard(sk).addr, 0, wildcard(sk).addr),
            TcpSockState::Bound { at, port } | TcpSockState::Listening { at, port, .. } => {
                name(sk, at.addr, port, at.addr)
            }
            TcpSockState::Connected(conn) => name(sk, conn.local_ip, conn.local_port, conn.local_ip),
        })
    }

    fn peer_name(&self, sk: &Socket) -> Result<SockAddr, i32> {
        match self.state() {
            TcpSockState::Connected(conn) if tcp::tcp_has_peer(&conn) => {
                let by = tcp::tcp_inherited_options(&conn).and_then(|(marks, ..)| marks.wish.by);
                Ok(peer(sk, &conn, by))
            }
            _ => Err(errno::ENOTCONN),
        }
    }

    fn poll(&self, _sk: &Socket) -> u16 {
        match self.state() {
            // Linux: a socket in TCP_CLOSE with nothing shut is writable and hung up.
            TcpSockState::Unbound | TcpSockState::Bound { .. } => POLLOUT | POLLHUP,
            TcpSockState::Listening { id, .. } => {
                if tcp::tcp_has_pending(id) {
                    POLLIN
                } else {
                    0
                }
            }
            // A connection the table has let go of is closed both ways.
            TcpSockState::Connected(conn) => tcp::tcp_readiness(&conn)
                .unwrap_or(POLLIN | POLLOUT | POLLHUP | POLLRDHUP),
        }
    }

    fn getsockopt(&self, sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
        if (level, name) != (IPPROTO_TCP, TCP_MAXSEG) {
            return Err(errno::ENOPROTOOPT);
        }
        out.put_int(self.segment(sk).into());
        Ok(())
    }

    fn is_listening(&self, _sk: &Socket) -> bool {
        matches!(self.state(), TcpSockState::Listening { .. })
    }

    fn notifies(&self) -> bool {
        true
    }

    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        match self.state() {
            TcpSockState::Connected(conn) => {
                if apply_options(sk, &conn, (level == IPPROTO_TCP).then_some(name)) {
                    crate::net::drain_loopback_queue();
                }
            }
            TcpSockState::Listening { id, .. } => {
                tcp::tcp_set_listener_options(id, || {
                    let (rcvbuf, device, defer) = sk.common.with_opts(|o| (o.rcvbuf, o.device, o.defer_accept));
                    (fields(sk), rcvbuf, device, defer)
                });
            }
            _ => {}
        }
    }

    fn owner_set(&self, sk: &Socket) {
        if let TcpSockState::Connected(conn) = self.state() {
            apply_options(sk, &conn, None);
        }
    }

    /// Linux reports no mark, and no error, for a socket with no connection.
    fn at_mark(&self, sk: &Socket) -> Result<bool, i32> {
        let at_mark = self.connection().is_some_and(|conn| tcp::tcp_at_mark(&conn));
        Ok(at_mark && !sk.common.has_stash())
    }

    fn release(&self, sk: &Socket) {
        match self.state() {
            TcpSockState::Listening { id, .. } => tcp::tcp_unlisten(id),
            TcpSockState::Connected(conn) => {
                let linger = sk.common.linger();
                let _ =
                    tcp::tcp_close_connection(&conn, linger == Some(0), sk.common.reuseaddr());
                crate::net::drain_loopback_queue();
                if let Some(seconds) = linger.filter(|&seconds| seconds > 0) {
                    linger_close(sk, &conn, seconds);
                }
            }
            TcpSockState::Bound { at, port } => {
                let claim = self.inner.lock().claim;
                tcp::tcp_unbind_port(at, port, claim);
            }
            TcpSockState::Unbound => {}
        }
        // The FIN or RST goes out now.
        crate::net::drain_loopback_queue();
    }
}

/// The name of `addr`:`port` for a socket of `sk`'s family that is at `local`.
fn name(sk: &Socket, addr: Ip, port: u16, local: Ip) -> SockAddr {
    named(sk.family == AF_INET6, addr, port, addr6::link_by(local))
}

/// The name of the peer of `conn`, whose segments leave by the interface `by` if it has
/// one of its own.
fn peer(sk: &Socket, conn: &ConnectionId, by: Option<Link>) -> SockAddr {
    let link = by.unwrap_or_else(|| addr6::link_by(conn.local_ip));
    named(sk.family == AF_INET6, conn.remote_ip, conn.remote_port, link)
}

/// Where a connect to `to` goes from and to, for a socket at `local`. For an
/// IPv4 socket, net/tcp.rs looks whether there is such a way, and chooses the address
/// to send from while it has none.
fn way(sk: &Socket, to: &Name, local: Ip) -> Result<Way, i32> {
    if sk.family == AF_INET6 {
        return addr6::way(sk, to, local, &Asked::default());
    }
    let mut wish = sk.common.with_opts(|o| o.wish());
    // 0.0.0.0 is on no link.
    wish.near &= !to.addr.is_any();
    Ok(Way { src: local, dst: to.addr, wish })
}

/// recv(MSG_OOB): the urgent byte alone, and never a wait for it. Its room is
/// made first, so that a failure leaves the byte to be read.
fn recv_oob(
    conn: &ConnectionId,
    msg: &mut RecvMsg,
    deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
) -> Result<usize, i32> {
    if msg.cap == 0 {
        return deliver(msg).map(|()| 0);
    }
    let discard = msg.flags & MSG_TRUNC != 0;
    if !discard && msg.data.try_reserve_exact(1).is_err() {
        return Err(errno::ENOMEM);
    }
    msg.out_flags |= MSG_OOB;
    let received = tcp::tcp_recv_urgent(conn, msg.flags & MSG_PEEK != 0, |byte| {
        msg.data.clear();
        if !discard {
            msg.data.push(byte);
        }
        deliver(msg)
    })?;
    if received {
        return Ok(1);
    }
    // The end of the stream.
    msg.data.clear();
    msg.out_flags &= !MSG_OOB;
    deliver(msg).map(|()| 0)
}
