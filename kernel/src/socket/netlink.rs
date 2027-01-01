//! netlink(7) sockets: AF_NETLINK, SOCK_RAW and SOCK_DGRAM alike, for the
//! protocols NETLINK_ROUTE (rtnetlink(7)), NETLINK_SOCK_DIAG (sock_diag(7)),
//! whose groups have nothing to tell here, NETLINK_NETFILTER, of which
//! nftables is here, and NETLINK_GENERIC, whose one family is ethtool's.
//!
//! A send carries its requests out in the sender's thread and queues the
//! answers (`net::rtnetlink`, `net::sock_diag`, `net::genetlink`,
//! `net::firewall`), one datagram for each receive. The lists of the firewall and
//! of sockets are made as they are read. A socket in a group is told of changes as well
//! (`net::notices`, `net::genetlink`, `net::firewall`). When a
//! socket has no room for what comes, it loses that, and says so with ENOBUFS
//! unless NETLINK_NO_ENOBUFS is set, as netlink(7) has it.
//!
//! Programs send to the kernel alone: a message to a group is EOPNOTSUPP.
//!
//! Lock order: the sockets' list, then a socket's state.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use super::addr::SockAddr;
use super::datagram::poll_bits;
use super::object::{OptBuf, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{NETLINK_LIST_MEMBERSHIPS, SOL_NETLINK};
use super::wait::wait_until;
use crate::net::netlink::{Options, GROUPS};
use crate::net::{firewall, genetlink, notices, rtnetlink, sock_diag};
use crate::process::privilege::{require, Operation};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAGAIN, ECONNREFUSED, EINVAL, ENOBUFS, ENOMEM, ENOPROTOOPT, EOPNOTSUPP, EPERM,
};

/// The libc crate's AF_NETLINK.
pub const AF_NETLINK: u16 = 16;
/// Its protocols, also the libc crate's.
pub const NETLINK_ROUTE: u16 = 0;
const NETLINK_SOCK_DIAG: u16 = 4;
const NETLINK_NETFILTER: u16 = 12;
pub const NETLINK_GENERIC: u16 = 16;
/// The group that nftables tells of changes (NFNLGRP_NFTABLES).
const NFTABLES: u32 = 7;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_PEEK: u32 = 0x2;
const MSG_TRUNC: u32 = 0x20;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_ERRQUEUE: u32 = 0x2000;
// SOL_NETLINK's options (the libc crate's numbers).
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
    /// Lost messages are not told of (NETLINK_NO_ENOBUFS).
    quiet: bool,
    /// The groups the socket is in, each as the bit of its number less one. It
    /// counts with `notices::listen` while there are any.
    groups: u64,
    /// The messages to receive, each with the groups it was sent to.
    rx: VecDeque<(Vec<u8>, u32)>,
    /// What `rx` holds.
    bytes: usize,
    /// A list that follows `rx`, unless a reader makes its next part now.
    dump: Option<Dump>,
    /// A list was asked for and is not over. There is one at a time.
    is_listing: bool,
}

/// A list that is made as it is read.
enum Dump {
    Firewall(firewall::Dump),
    Sockets(sock_diag::Dump),
}

impl Dump {
    fn is_over(&self) -> bool {
        match self {
            Self::Firewall(dump) => dump.is_over(),
            Self::Sockets(dump) => dump.is_over(),
        }
    }

    fn next(&mut self, room: usize) -> Result<Vec<u8>, i32> {
        match self {
            Self::Firewall(dump) => dump.next(room),
            Self::Sockets(dump) => dump.next(room),
        }
    }
}

/// The open netlink sockets.
static SOCKETS: IrqSpinLock<Vec<Weak<Socket>>> = IrqSpinLock::new(Vec::new());

impl State {
    const fn new() -> Self {
        let options = Options { cap_ack: false, ext_ack: false };
        Self { port: 0, options, quiet: false, groups: 0, rx: VecDeque::new(), bytes: 0, dump: None, is_listing: false }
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

/// Whether this host has the netlink protocol of this number.
pub fn has_protocol(protocol: i32) -> bool {
    matches!(u16::try_from(protocol), Ok(NETLINK_ROUTE | NETLINK_SOCK_DIAG | NETLINK_NETFILTER | NETLINK_GENERIC))
}

pub struct NetlinkSock {
    state: IrqSpinLock<State>,
}

/// socket(AF_NETLINK, `kind`, `protocol`).
pub fn open(kind: u16, protocol: u16) -> Result<Arc<Socket>, i32> {
    let sock = NetlinkSock { state: IrqSpinLock::new(State::new()) };
    let sk = Socket::new(AF_NETLINK, kind, protocol, SocketProto::Netlink(sock))?;
    let mut sockets = SOCKETS.lock();
    sockets.try_reserve(1).map_err(|_| ENOBUFS)?;
    sockets.push(Arc::downgrade(&sk));
    drop(sockets);
    Ok(sk)
}

/// The open sockets, or ENOBUFS without memory for the list.
pub fn sockets() -> Result<Vec<Weak<Socket>>, i32> {
    let sockets = SOCKETS.lock();
    let mut list = Vec::new();
    list.try_reserve_exact(sockets.len()).map_err(|_| ENOBUFS)?;
    list.extend(sockets.iter().cloned());
    Ok(list)
}

/// The address, the first 32 groups, and the bytes to receive of a socket that
/// has an address, for /proc/net/netlink.
pub fn proc_state(sk: &Socket) -> Option<(u32, u32, usize)> {
    let SocketProto::Netlink(sock) = &sk.proto else { return None };
    sock.with_state(|s| (s.port != 0).then_some((s.port, s.groups as u32, s.bytes)))
}

/// The sockets of a protocol that notices are for. They are told outside the
/// list's lock, because the last reference to one may go meanwhile. Thread
/// context.
pub struct Listeners(Vec<Weak<Socket>>, u16);

impl Listeners {
    /// Those there are now, or ENOBUFS without memory for the list.
    pub fn of(protocol: u16) -> Result<Self, i32> {
        sockets().map(|sockets| Self(sockets, protocol))
    }

    /// Send `notice` to the group with the number `group`. An error says that
    /// it is lost.
    pub fn tell(&self, group: u32, notice: &Result<Vec<u8>, i32>) {
        let bit = 1u64 << (group - 1);
        for sk in self.0.iter().filter_map(Weak::upgrade) {
            let SocketProto::Netlink(sock) = &sk.proto else { continue };
            if sk.protocol != self.1 || sock.with_state(|s| s.groups & bit) == 0 {
                continue;
            }
            let queued = notice.as_ref().map_err(|errno| *errno).and_then(|notice| {
                let mut copy = Vec::new();
                copy.try_reserve_exact(notice.len()).map_err(|_| ENOBUFS)?;
                copy.extend_from_slice(notice);
                sock.queue([copy].into_iter(), notice.len(), bit as u32, sk.common.rcvbuf())
            });
            sock.queued(&sk, queued);
        }
    }
}

/// One more socket of `protocol` is in a group.
fn listen(protocol: u16) -> Result<(), i32> {
    match protocol {
        NETLINK_NETFILTER => {}
        // Whoever changes something there tells of it.
        NETLINK_GENERIC => return Ok(()),
        _ => return notices::listen(),
    }
    // The rules are nobody else's to see (netlink(7)).
    require(Operation::NetAdmin).map_err(|_| EPERM)?;
    firewall::listen();
    Ok(())
}

/// One less.
fn unlisten(protocol: u16) {
    match protocol {
        NETLINK_NETFILTER => firewall::unlisten(),
        NETLINK_GENERIC => {}
        _ => notices::unlisten(),
    }
}

/// Tell the firewall's listeners of a change, or that it is lost.
fn tell_nftables(told: Result<Vec<Vec<u8>>, i32>) {
    // Without memory for the list of sockets nobody can be told even that.
    let Ok(listeners) = Listeners::of(NETLINK_NETFILTER) else { return };
    match told {
        Ok(notices) => notices.into_iter().for_each(|notice| listeners.tell(NFTABLES, &Ok(notice))),
        Err(errno) => listeners.tell(NFTABLES, &Err(errno)),
    }
}

/// The kernel is port 0, and no program tells a group anything.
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

    /// Queue `messages` of `bytes` bytes in all, sent to `groups`.
    fn queue(
        &self,
        messages: impl ExactSizeIterator<Item = Vec<u8>>,
        bytes: usize,
        groups: u32,
        limit: usize,
    ) -> Result<(), i32> {
        self.with_state(|s| {
            if s.bytes != 0 && s.bytes + bytes > limit {
                return Err(ENOBUFS);
            }
            s.rx.try_reserve(messages.len()).map_err(|_| ENOBUFS)?;
            s.rx.extend(messages.map(|message| (message, groups)));
            s.bytes += bytes;
            Ok(())
        })
    }

    /// Wake the readers after `result` of a `queue`.
    fn queued(&self, sk: &Socket, result: Result<(), i32>) {
        if let Err(errno) = result {
            if self.with_state(|s| s.quiet) {
                return;
            }
            sk.common.set_error(errno);
        }
        sk.common.notify_readable();
    }

    /// Have `f` change the groups of `sk`, or leave them with an error.
    fn regroup(&self, sk: &Socket, f: impl FnOnce(&mut State) -> Result<(), i32>) -> Result<(), i32> {
        // Listening starts first, so that nothing is missed once the socket is
        // in its groups.
        listen(sk.protocol)?;
        let (before, result, after) = self.with_state(|s| (s.groups, f(s), s.groups));
        // One is counted for a socket in any group.
        for _ in 0..1 + usize::from(before != 0) - usize::from(after != 0) {
            unlisten(sk.protocol);
        }
        result
    }

    /// Carry out what a program sends to the firewall.
    fn ask_firewall(&self, sk: &Socket, data: &[u8], port: u32, options: Options) -> Result<(), i32> {
        let busy = self.with_state(|s| s.is_listing);
        let reply = firewall::answer(data, &firewall::asker(port, options, busy), tell_nftables)?;
        self.reply(sk, reply.answers, reply.dump.map(Dump::Firewall))
    }

    /// Carry out what a program asks about sockets. The first part of a list is made and
    /// queued here, so the list is this thread's before that, and another's is refused.
    fn ask_sockets(&self, sk: &Socket, data: &[u8], port: u32, options: Options) -> Result<(), i32> {
        let (room, mut ours) = (sk.common.rcvbuf(), false);
        let asked = sock_diag::answer(data, port, options, room, || {
            ours = ours || self.with_state(|s| !core::mem::replace(&mut s.is_listing, true));
            ours
        });
        let goes_on = matches!(asked, Ok((_, Some(_))));
        if ours && !goes_on {
            self.with_state(|s| s.is_listing = false);
        }
        let (answers, dump) = asked?;
        let bytes = answers.iter().map(Vec::len).sum();
        let queued = self.queue(answers.into_iter(), bytes, 0, room);
        if goes_on {
            // Without its first part there is no rest.
            let rest = dump.filter(|_| queued.is_ok()).map(Dump::Sockets);
            self.with_state(|s| (s.is_listing, s.dump) = (rest.is_some(), rest));
        }
        queued
    }

    /// Queue the answers to a program, and have a list follow them.
    fn reply(&self, sk: &Socket, answers: Vec<Vec<u8>>, dump: Option<Dump>) -> Result<(), i32> {
        let bytes = answers.iter().map(Vec::len).sum();
        self.queue(answers.into_iter(), bytes, 0, sk.common.rcvbuf())?;
        let Some(dump) = dump else { return Ok(()) };
        // Another thread may have asked for one since. This one is dropped outside the
        // lock then.
        let late = self.with_state(|s| {
            if s.is_listing {
                return Some(dump);
            }
            (s.dump, s.is_listing) = (Some(dump), true);
            None
        });
        if late.is_some() { Err(ENOBUFS) } else { Ok(()) }
    }

    /// Queue the next part of a list when nothing else is there, for a reader
    /// with this much room.
    fn list(&self, sk: &Socket, room: usize) -> Result<(), i32> {
        // One reader makes it, outside the lock, and wakes the others then.
        let Some(mut dump) = self.with_state(|s| if s.rx.is_empty() { s.dump.take() } else { None }) else {
            return Ok(());
        };
        let room = if room < 4096 { 8192 } else { room.min(32768) };
        let part = dump.next(room);
        self.with_state(|s| {
            // Without this part there is no rest: its reader hears of that.
            s.is_listing = false;
            let part = part?;
            s.rx.try_reserve(1).map_err(|_| ENOBUFS)?;
            s.bytes += part.len();
            s.rx.push_back((part, 0));
            if !dump.is_over() {
                (s.dump, s.is_listing) = (Some(dump), true);
            }
            Ok::<(), i32>(())
        })?;
        sk.common.notify_readable();
        Ok(())
    }
}

impl ProtoOps for NetlinkSock {
    fn notifies(&self) -> bool {
        true
    }

    /// Take the port the caller names, or any for 0, and the groups. Answers go
    /// to the socket that asked, so two may have the same port. One that has a
    /// port keeps it, and a bind that asks for another changes nothing.
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let &SockAddr::Netlink { port, groups } = addr else { return Err(EINVAL) };
        let take = |s: &mut State| {
            if port != 0 && s.port != 0 && s.port != port {
                return Err(EINVAL);
            }
            s.port = if port == 0 { s.port() } else { port };
            Ok(())
        };
        if groups == self.with_state(|s| s.groups as u32) {
            return self.with_state(take);
        }
        self.regroup(sk, |s| {
            take(s)?;
            // An address has no room for the higher ones.
            s.groups = s.groups >> 32 << 32 | u64::from(groups);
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
        let room = sk.common.rcvbuf();
        let reply = |answers| self.reply(sk, answers, None);
        let queued = match sk.protocol {
            NETLINK_NETFILTER => self.ask_firewall(sk, msg.data, port, options),
            NETLINK_SOCK_DIAG => self.ask_sockets(sk, msg.data, port, options),
            NETLINK_GENERIC => genetlink::answer(msg.data, port, options, room).and_then(reply),
            _ => rtnetlink::answer(msg.data, port, options, room).and_then(reply),
        };
        self.queued(sk, queued);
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
            if let Err(errno) = self.list(sk, msg.cap) {
                return Some(Err(errno));
            }
            self.with_state(|s| {
                let (answer, groups) = s.rx.front()?;
                let len = answer.len();
                let n = len.min(msg.cap);
                if msg.data.try_reserve(n).is_err() {
                    return Some(Err(ENOMEM));
                }
                msg.data.extend_from_slice(&answer[..n]);
                if n < len {
                    msg.out_flags |= MSG_TRUNC;
                }
                msg.from = Some(SockAddr::Netlink { port: 0, groups: *groups });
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
        Ok(self.with_state(|s| SockAddr::Netlink { port: s.port, groups: s.groups as u32 }))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(SockAddr::Netlink { port: 0, groups: 0 })
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let readable = self.with_state(|s| !s.rx.is_empty() || s.dump.is_some());
        poll_bits(sk, readable, true, false)
    }

    fn setsockopt(&self, sk: &Socket, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
        if level != SOL_NETLINK {
            return Err(ENOPROTOOPT);
        }
        let value = i32::from_ne_bytes(*val.first_chunk().ok_or(EINVAL)?);
        let on = value != 0;
        match name {
            NETLINK_CAP_ACK => self.with_state(|s| s.options.cap_ack = on),
            NETLINK_EXT_ACK => self.with_state(|s| s.options.ext_ack = on),
            NETLINK_NO_ENOBUFS => self.with_state(|s| s.quiet = on),
            // A list's filters are always looked at.
            NETLINK_GET_STRICT_CHK => {}
            NETLINK_ADD_MEMBERSHIP | NETLINK_DROP_MEMBERSHIP => {
                let group = u32::try_from(value).ok().filter(|group| (1..=GROUPS).contains(group)).ok_or(EINVAL)?;
                let bit = 1 << (group - 1);
                let joins = name == NETLINK_ADD_MEMBERSHIP;
                return self.regroup(sk, |s| {
                    s.groups = if joins { s.groups | bit } else { s.groups & !bit };
                    Ok(())
                });
            }
            _ => return Err(ENOPROTOOPT),
        }
        Ok(())
    }

    fn getsockopt(&self, _sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
        if level != SOL_NETLINK {
            return Err(ENOPROTOOPT);
        }
        let (options, quiet, groups) = self.with_state(|s| (s.options, s.quiet, s.groups));
        match name {
            NETLINK_CAP_ACK => out.put_int(options.cap_ack.into()),
            NETLINK_EXT_ACK => out.put_int(options.ext_ack.into()),
            NETLINK_NO_ENOBUFS => out.put_int(quiet.into()),
            NETLINK_LIST_MEMBERSHIPS => out.put(&groups.to_ne_bytes()),
            _ => return Err(ENOPROTOOPT),
        }
        Ok(())
    }

    fn release(&self, sk: &Socket) {
        // The socket the list refers to is gone by now.
        SOCKETS.lock().retain(|sk| sk.strong_count() != 0);
        let last = self.with_state(|s| core::mem::replace(s, State::new()));
        if last.groups != 0 {
            unlisten(sk.protocol);
        }
    }
}
