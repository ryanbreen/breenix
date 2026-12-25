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
use super::object::{deliver_or_stash, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::{now_ns, wait_until};
use crate::net::tcp::{self, Claim, ConnectionId, ListenerId, RecvInto, RecvResult};
use crate::syscall::errno;

const POLLIN: u16 = crate::ipc::poll::events::POLLIN as u16;
const POLLOUT: u16 = crate::ipc::poll::events::POLLOUT as u16;
const POLLHUP: u16 = crate::ipc::poll::events::POLLHUP as u16;
const POLLRDHUP: u16 = crate::ipc::poll::events::POLLRDHUP as u16;

const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_WAITALL: u32 = 0x100;

const SHUT_RD: u8 = 0;
const SHUT_WR: u8 = 1;

/// How often a close lingering under SO_LINGER looks at its connection, which
/// no longer tells the closing socket of its changes.
const LINGER_POLL_NS: u64 = 10_000_000;

#[derive(Clone, Copy, Debug)]
pub enum TcpSockState {
    Unbound,
    Bound { addr: [u8; 4], port: u16 },
    Listening { addr: [u8; 4], port: u16, id: ListenerId },
    Connected(ConnectionId),
}

struct Inner {
    state: TcpSockState,
    /// The address and port bind() gave, which connect to AF_UNSPEC returns
    /// the socket to.
    bound: Option<([u8; 4], u16)>,
    /// What the options said when the socket was bound, which its place in the
    /// port table was made with. They change only for what comes after.
    claim: Claim,
    /// The connect that is to be made again for its outcome.
    interrupted: Option<InterruptedConnect>,
    /// Counts the changes of `state`.
    changes: u64,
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
    peer: ([u8; 4], u16),
}

impl InterruptedConnect {
    /// The connect to `peer` that the calling thread makes now.
    fn this_call(peer: ([u8; 4], u16)) -> Option<Self> {
        let thread = crate::task::scheduler::current_thread_id()?;
        let place = crate::task::thread::current_thread_signals()?.place();
        Some(Self { thread, place, peer })
    }
}

impl Inner {
    fn new(state: TcpSockState) -> Self {
        Inner { state, bound: None, claim: Claim::default(), interrupted: None, changes: 0 }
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

    /// Wait for `conn` to open, for a blocking connect to `peer`: its outcome.
    /// `change` is `Inner::changes` as that call found or left it.
    fn await_open(
        &self,
        sk: &Arc<Socket>,
        conn: ConnectionId,
        peer: ([u8; 4], u16),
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

    /// connect() to AF_UNSPEC: end the connection with a reset, or the
    /// listening, and leave a socket that may connect again (connect(2)), at
    /// the address bind gave it if that is still free.
    fn disconnect(&self, sk: &Socket) -> Result<(), i32> {
        let reuse = sk.common.reuseaddr();
        let mut inner = self.inner.lock();
        match inner.state {
            TcpSockState::Unbound | TcpSockState::Bound { .. } => return Ok(()),
            TcpSockState::Listening { id, .. } => tcp::tcp_unlisten(id),
            TcpSockState::Connected(conn) => {
                let _ = tcp::tcp_close_connection(&conn, true, reuse);
            }
        }
        let next = match inner.bound {
            Some((addr, port)) if tcp::tcp_bind_port(addr, port, inner.claim).is_ok() => {
                TcpSockState::Bound { addr, port }
            }
            _ => {
                inner.bound = None;
                TcpSockState::Unbound
            }
        };
        inner.enter(next);
        drop(inner);
        crate::net::drain_loopback_queue();
        Ok(())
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

/// True for an address a socket on this host may bind: INADDR_ANY, the
/// loopback network, or an interface's address.
fn is_local_addr(addr: [u8; 4]) -> bool {
    addr == [0; 4] || crate::net::is_local_addr(addr)
}

/// Apply the socket's options when a connection is made and as they change.
fn apply_options(sk: &Socket, conn: &ConnectionId) -> bool {
    tcp::tcp_set_options(conn, || {
        sk.common.with_opts(|o| tcp::ConnOptions {
            rcvbuf: o.rcvbuf,
            sndbuf: o.sndbuf,
            keepalive: o.keepalive.then_some(o.keep),
            nodelay: o.nodelay,
            reuse: o.reuseaddr,
            device: o.device,
            ttl: o.ttl,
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
        let SockAddr::Inet { addr, port } = *addr else {
            return Err(errno::EAFNOSUPPORT);
        };
        // Ports below 1024 are root's, so a user cannot take a service's
        // port while the service is down (TCP and UDP alike).
        if port != 0 && port < 1024 {
            crate::process::privilege::require(crate::process::privilege::Operation::LowPort)
                .map_err(|errno| errno as i32)?;
        }
        let claim = claim(sk);
        let mut inner = self.inner.lock();
        if !matches!(inner.state, TcpSockState::Unbound) {
            return Err(errno::EINVAL);
        }
        if !is_local_addr(addr) {
            return Err(errno::EADDRNOTAVAIL);
        }
        let port = if port == 0 {
            tcp::tcp_bind_ephemeral(addr, claim)?
        } else {
            tcp::tcp_bind_port(addr, port, claim)?;
            port
        };
        inner.enter(TcpSockState::Bound { addr, port });
        inner.bound = Some((addr, port));
        inner.claim = claim;
        Ok(())
    }

    fn listen(&self, sk: &Arc<Socket>, backlog: i32) -> Result<(), i32> {
        let backlog = backlog.max(0) as usize;
        let pid = super::object::caller_pid();
        let claim = claim(sk);
        let mut inner = self.inner.lock();
        let (ttl, rcvbuf) = sk.common.with_opts(|o| (o.ttl, o.rcvbuf));
        let (addr, port, autobound) = match inner.state {
            TcpSockState::Bound { addr, port } => (addr, port, false),
            // Linux binds a socket that was never bound to an ephemeral port.
            TcpSockState::Unbound => {
                inner.claim = claim;
                ([0; 4], tcp::tcp_bind_ephemeral([0; 4], claim)?, true)
            }
            // A second listen changes only the backlog.
            TcpSockState::Listening { id, .. } => {
                tcp::tcp_set_backlog(id, backlog);
                return Ok(());
            }
            TcpSockState::Connected(_) => return Err(errno::EINVAL),
        };
        match tcp::tcp_listen(
            addr,
            port,
            backlog,
            pid,
            inner.claim_now(sk),
            ttl,
            rcvbuf,
            Some(Arc::downgrade(sk)),
        ) {
            Ok(id) => {
                inner.enter(TcpSockState::Listening { addr, port, id });
                Ok(())
            }
            // A socket that bound keeps its binding; an ephemeral one gives
            // the port back.
            Err(error) => {
                if autobound {
                    tcp::tcp_unbind_port(addr, port, claim);
                }
                Err(error)
            }
        }
    }

    fn accept(&self, sk: &Arc<Socket>, nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32> {
        let TcpSockState::Listening { id, .. } = self.state() else {
            return Err(errno::EINVAL);
        };
        // SO_RCVTIMEO bounds accept as it bounds a receive, with EAGAIN.
        let deadline = sk.common.rcv_deadline();
        let conn = wait_until(sk, nonblock, deadline, || tcp::tcp_accept_socket(id))?;
        let peer = SockAddr::Inet {
            addr: conn.remote_ip,
            port: conn.remote_port,
        };
        // Preserve the options used for this handshake even if the listener
        // changed them while the connection waited in the accept queue.
        let (ttl, rcvbuf) = tcp::tcp_inherited_options(&conn).ok_or(errno::ECONNABORTED)?;
        match Socket::new_child(sk, SocketProto::Tcp(TcpSock::connected(conn))) {
            Ok(socket) => {
                socket.common.with_opts(|o| {
                    o.ttl = ttl;
                    o.rcvbuf = rcvbuf;
                });
                tcp::tcp_set_owner(&conn, Arc::downgrade(&socket));
                apply_options(&socket, &conn);
                Ok((socket, peer))
            }
            Err(error) => {
                let _ = tcp::tcp_close_connection(&conn, true, false);
                crate::net::drain_loopback_queue();
                Err(error)
            }
        }
    }

    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32> {
        let (remote_ip, remote_port) = match *addr {
            SockAddr::Inet { addr, port } => (addr, port),
            SockAddr::Unspec => return self.disconnect(sk),
            _ => return Err(errno::EAFNOSUPPORT),
        };
        let pid = super::object::caller_pid();
        let claim = claim(sk);
        let peer = (remote_ip, remote_port);
        let (conn, change) = {
            let mut inner = self.inner.lock();
            let (ttl, rcvbuf) = sk.common.with_opts(|o| (o.ttl, o.rcvbuf));
            let (bind_addr, local_port, autobound) = match inner.state {
                // An exhausted ephemeral range is EADDRNOTAVAIL for connect.
                TcpSockState::Unbound => {
                    inner.claim = claim;
                    match tcp::tcp_bind_ephemeral([0; 4], claim) {
                        Ok(port) => ([0; 4], port, true),
                        Err(errno::EADDRINUSE) => return Err(errno::EADDRNOTAVAIL),
                        Err(error) => return Err(error),
                    }
                }
                TcpSockState::Bound { addr, port } => (addr, port, false),
                TcpSockState::Connected(conn) => {
                    let this = InterruptedConnect::this_call(peer);
                    if !nonblock && this.is_some() && inner.interrupted == this {
                        inner.interrupted = None;
                        let change = inner.changes;
                        drop(inner);
                        return self.await_open(sk, conn, peer, change);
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
            // The connection takes over the binding, or the socket keeps it.
            let conn = match tcp::tcp_connect_socket(
                bind_addr, local_port, remote_ip, remote_port, pid, ttl, rcvbuf,
                inner.claim_now(sk),
            ) {
                Ok(conn) => conn,
                Err(error) => {
                    if autobound {
                        tcp::tcp_unbind_port(bind_addr, local_port, claim);
                    }
                    return Err(error);
                }
            };
            tcp::tcp_set_owner(&conn, Arc::downgrade(sk));
            apply_options(sk, &conn);
            inner.enter(TcpSockState::Connected(conn));
            (conn, inner.changes)
        };
        // The loopback SYN, SYN+ACK and ACK go through now, with no lock held.
        crate::net::drain_loopback_queue();
        if nonblock {
            // Linux reports EINPROGRESS even when a loopback handshake has
            // already finished; the outcome is read with poll and SO_ERROR.
            return Err(errno::EINPROGRESS);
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

    fn shutdown(&self, _sk: &Arc<Socket>, how: u8) -> Result<(), i32> {
        let Some(conn) = self.connection() else {
            return Err(errno::ENOTCONN);
        };
        tcp::tcp_shutdown(&conn, how != SHUT_WR, how != SHUT_RD);
        crate::net::drain_loopback_queue();
        Ok(())
    }

    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(match self.state() {
            TcpSockState::Unbound => SockAddr::Inet {
                addr: [0; 4],
                port: 0,
            },
            TcpSockState::Bound { addr, port } | TcpSockState::Listening { addr, port, .. } => {
                SockAddr::Inet { addr, port }
            }
            TcpSockState::Connected(conn) => SockAddr::Inet {
                addr: conn.local_ip,
                port: conn.local_port,
            },
        })
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        match self.state() {
            TcpSockState::Connected(conn) if tcp::tcp_has_peer(&conn) => Ok(SockAddr::Inet {
                addr: conn.remote_ip,
                port: conn.remote_port,
            }),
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

    fn is_listening(&self, _sk: &Socket) -> bool {
        matches!(self.state(), TcpSockState::Listening { .. })
    }

    fn notifies(&self) -> bool {
        true
    }

    fn option_set(&self, sk: &Socket, _level: i32, _name: i32) {
        match self.state() {
            TcpSockState::Connected(conn) => {
                if apply_options(sk, &conn) {
                    crate::net::drain_loopback_queue();
                }
            }
            TcpSockState::Listening { id, .. } => {
                tcp::tcp_set_listener_options(id, || {
                    sk.common.with_opts(|o| (o.ttl, o.rcvbuf, o.device))
                });
            }
            _ => {}
        }
    }

    fn owner_set(&self, sk: &Socket) {
        if let TcpSockState::Connected(conn) = self.state() {
            apply_options(sk, &conn);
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
            TcpSockState::Bound { addr, port } => {
                let claim = self.inner.lock().claim;
                tcp::tcp_unbind_port(addr, port, claim);
            }
            TcpSockState::Unbound => {}
        }
        // The FIN or RST goes out now.
        crate::net::drain_loopback_queue();
    }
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
