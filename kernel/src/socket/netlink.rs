//! rtnetlink(7) sockets: AF_NETLINK, SOCK_RAW and SOCK_DGRAM alike, for the
//! protocol NETLINK_ROUTE.
//!
//! A send carries its requests out in the sender's thread and queues the
//! answers (`net::rtnetlink`), one datagram for each receive. When the socket
//! has no room for them it loses them all, and says so with ENOBUFS, as
//! netlink(7) has it.
//!
//! Not done, and refused with EOPNOTSUPP: the multicast groups, which tell a
//! listener of changes that others make.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use super::addr::SockAddr;
use super::datagram::poll_bits;
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::wait_until;
use crate::net::netlink::Options;
use crate::net::rtnetlink;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAGAIN, ECONNREFUSED, EINVAL, ENOBUFS, ENOMEM, ENOPROTOOPT, EOPNOTSUPP,
};

/// The libc crate's AF_NETLINK.
pub const AF_NETLINK: u16 = 16;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_ERRQUEUE: u32 = 0x2000;
// SOL_NETLINK and its options (the libc crate's numbers).
const SOL_NETLINK: i32 = 270;
const NETLINK_ADD_MEMBERSHIP: i32 = 1;
const NETLINK_DROP_MEMBERSHIP: i32 = 2;
const NETLINK_NO_ENOBUFS: i32 = 5;
const NETLINK_CAP_ACK: i32 = 10;
const NETLINK_EXT_ACK: i32 = 11;
const NETLINK_GET_STRICT_CHK: i32 = 12;

struct State {
    /// The socket's address, 0 until it has one.
    port: u32,
    options: Options,
    rx: VecDeque<Vec<u8>>,
    /// What `rx` holds.
    bytes: usize,
}

impl State {
    const fn new() -> Self {
        let options = Options { cap_ack: false, ext_ack: false };
        Self { port: 0, options, rx: VecDeque::new(), bytes: 0 }
    }

    /// The socket's address, given one now if it has none.
    fn port(&mut self) -> u32 {
        if self.port == 0 {
            // Apart from process ids, which programs choose for themselves.
            static NEXT: AtomicU32 = AtomicU32::new(0);
            self.port = 1 << 31 | NEXT.fetch_add(1, Ordering::Relaxed);
        }
        self.port
    }
}

pub struct NetlinkSock {
    state: IrqSpinLock<State>,
}

/// socket(AF_NETLINK, `kind`, NETLINK_ROUTE).
pub fn open(kind: u16) -> Result<Arc<Socket>, i32> {
    let sock = NetlinkSock { state: IrqSpinLock::new(State::new()) };
    Socket::new(AF_NETLINK, kind, 0, SocketProto::Netlink(sock))
}

/// The kernel is port 0, and each change tells the sender alone.
fn to_kernel(addr: &SockAddr) -> Result<(), i32> {
    match addr {
        SockAddr::Netlink { port: 0, groups: 0 } => Ok(()),
        SockAddr::Netlink { groups: 0, .. } => Err(ECONNREFUSED),
        SockAddr::Netlink { .. } => Err(EOPNOTSUPP),
        _ => Err(EINVAL),
    }
}

impl NetlinkSock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new());
        Self { state: IrqSpinLock::new(state) }
    }

    fn queue(&self, answers: Vec<Vec<u8>>, limit: usize) -> Result<(), i32> {
        let bytes: usize = answers.iter().map(Vec::len).sum();
        self.with_state(|s| {
            if s.bytes != 0 && s.bytes + bytes > limit {
                return Err(ENOBUFS);
            }
            s.rx.try_reserve(answers.len()).map_err(|_| ENOBUFS)?;
            s.rx.extend(answers);
            s.bytes += bytes;
            Ok(())
        })
    }
}

impl ProtoOps for NetlinkSock {
    fn notifies(&self) -> bool {
        true
    }

    /// Take the port the caller names, or any for 0. Answers go to the socket
    /// that asked, so two may have the same.
    fn bind(&self, _sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let &SockAddr::Netlink { port, groups } = addr else { return Err(EINVAL) };
        if groups != 0 {
            return Err(EOPNOTSUPP);
        }
        self.with_state(|s| {
            if port != 0 && s.port != 0 && s.port != port {
                return Err(EINVAL);
            }
            s.port = if port == 0 { s.port() } else { port };
            Ok(())
        })
    }

    fn connect(&self, _sk: &Arc<Socket>, addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        if *addr != SockAddr::Unspec {
            to_kernel(addr)?;
            self.with_state(State::port);
        }
        Ok(())
    }

    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        msg.dest.as_ref().map_or(Ok(()), to_kernel)?;
        let (port, options) = self.with_state(|s| (s.port(), s.options));
        let limit = sk.common.rcvbuf();
        let queued = rtnetlink::answer(msg.data, port, options, limit).and_then(|answers| self.queue(answers, limit));
        if let Err(errno) = queued {
            sk.common.set_error(errno);
        }
        sk.common.notify_readable();
        Ok(msg.data.len())
    }

    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if msg.flags & MSG_ERRQUEUE != 0 {
            return Err(EAGAIN);
        }
        let nonblock = msg.nonblock || msg.flags & MSG_DONTWAIT != 0;
        wait_until(sk, nonblock, sk.common.rcv_deadline(), || {
            let pending = sk.common.take_error();
            if pending != 0 {
                return Some(Err(pending));
            }
            self.with_state(|s| {
                let answer = s.rx.front()?;
                let len = answer.len();
                let n = len.min(msg.cap);
                if msg.data.try_reserve(n).is_err() {
                    return Some(Err(ENOMEM));
                }
                msg.data.extend_from_slice(&answer[..n]);
                if n < len {
                    msg.out_flags |= MSG_TRUNC;
                }
                msg.from = Some(SockAddr::Netlink { port: 0, groups: 0 });
                if msg.flags & MSG_PEEK == 0 {
                    s.rx.pop_front();
                    s.bytes -= len;
                }
                Some(Ok(if msg.flags & MSG_TRUNC != 0 { len } else { n }))
            })
        })
    }

    fn shutdown(&self, _sk: &Arc<Socket>, _how: u8) -> Result<(), i32> {
        Err(EOPNOTSUPP)
    }

    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(SockAddr::Netlink { port: self.with_state(|s| s.port), groups: 0 })
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(SockAddr::Netlink { port: 0, groups: 0 })
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let readable = self.with_state(|s| !s.rx.is_empty());
        poll_bits(sk, readable, true, false)
    }

    fn setsockopt(&self, _sk: &Socket, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
        if level != SOL_NETLINK {
            return Err(ENOPROTOOPT);
        }
        let on = i32::from_ne_bytes(*val.first_chunk().ok_or(EINVAL)?) != 0;
        self.with_state(|s| match name {
            NETLINK_CAP_ACK => s.options.cap_ack = on,
            NETLINK_EXT_ACK => s.options.ext_ack = on,
            _ => {}
        });
        match name {
            // A list's filters are always looked at, and lost answers always
            // told of.
            NETLINK_CAP_ACK | NETLINK_EXT_ACK | NETLINK_GET_STRICT_CHK | NETLINK_NO_ENOBUFS => Ok(()),
            NETLINK_ADD_MEMBERSHIP | NETLINK_DROP_MEMBERSHIP => Err(EOPNOTSUPP),
            _ => Err(ENOPROTOOPT),
        }
    }

    fn release(&self, _sk: &Socket) {
        self.with_state(|s| *s = State::new());
    }
}
