//! ICMP sockets: raw (raw(7), SOCK_RAW) and datagram (icmp(7), SOCK_DGRAM).
//!
//! Who may open one, and what it may then do:
//! - A raw socket sends any ICMP message and receives the ICMP messages this
//!   host does, so only a privileged process opens one (EPERM).
//! - A datagram socket belongs to a process with a group in
//!   `ping_group_range` (EACCES). It may send only echo requests (EINVAL). The
//!   kernel chooses its identifier, which no other socket has, and it receives
//!   only the echo replies that carry that identifier, so one user neither
//!   sees nor forges another's.
//!
//! Both are told of the ICMP errors their own packets drew.
//!
//! Lock order: the registry, the socket's state, the socket's options. The
//! receive path only tries the registry.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::addr::SockAddr;
use super::control::PktInfo;
use super::datagram::{
    forgets_errors, poll_bits, source_for, takes_from, too_big, Arrival, ErrorQueue, PacketQueue,
    Report, Wants, MSG_ERRQUEUE,
};
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::wait_until;
use crate::fs::permissions::Credentials;
use crate::net::icmp::{IcmpPacket, Quote, ICMP_ECHO_REPLY, ICMP_ECHO_REQUEST, ICMP_HEADER_SIZE};
use crate::net::ipv4::{internet_checksum, Ipv4Packet, IPV4_HEADER_MIN_SIZE, PROTOCOL_ICMP};
use crate::process::privilege::{require, Operation};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EACCES, EADDRNOTAVAIL, EAFNOSUPPORT, EAGAIN, EDESTADDRREQ, EINVAL, EMSGSIZE, ENETUNREACH,
    ENOBUFS, ENOTCONN, EOPNOTSUPP, EPIPE,
};

pub use super::ping_groups::{ping_groups, set_ping_groups};

const AF_INET: u16 = 2;
const SOCK_DGRAM: u16 = 2;
const SOCK_RAW: u16 = 3;
const ANY: [u8; 4] = [0; 4];
const LOCALHOST: [u8; 4] = [127, 0, 0, 1];
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_MORE: u32 = 0x8000;
/// The most an IPv4 packet carries after its header.
const MESSAGE_MAX: usize = u16::MAX as usize - IPV4_HEADER_MIN_SIZE;

/// Identifiers the kernel gives out. Those below belong to its own ping
/// (`net::ping`), which uses 1.
const FIRST_IDENT: u16 = 1024;

struct State {
    /// What bind(2) gave.
    local: [u8; 4],
    /// The address connect(2) chose to send from.
    source: [u8; 4],
    /// The peer and the port connect(2) was given, which ICMP does not use.
    peer: Option<([u8; 4], u16)>,
    /// A datagram socket's identifier, once it has one.
    ident: Option<u16>,
    rx: PacketQueue,
    errors: ErrorQueue,
}

impl State {
    const fn new() -> Self {
        Self {
            local: ANY,
            source: ANY,
            peer: None,
            ident: None,
            rx: PacketQueue::new(),
            errors: ErrorQueue::new(),
        }
    }

    fn local_ip(&self) -> [u8; 4] {
        if self.local == ANY {
            self.source
        } else {
            self.local
        }
    }

    /// Whether this is the socket's end of a packet between `local` and `peer`.
    fn matches(&self, local: [u8; 4], peer: [u8; 4]) -> bool {
        let own = self.local_ip();
        (own == ANY || own == local) && self.peer.is_none_or(|(addr, _)| addr == peer)
    }
}

pub struct IcmpSock {
    raw: bool,
    state: IrqSpinLock<State>,
}

pub(super) struct Entry {
    /// A datagram socket's identifier, which no other entry has. A raw socket is
    /// entered without one.
    ident: Option<u16>,
    socket: Weak<Socket>,
}

/// The open sockets of one IP version, `icmp6.rs`'s apart from these, so that a
/// message is looked up among its own version's.
pub(super) struct Registry {
    /// In the order of the identifiers, after the raw sockets.
    entries: IrqSpinLock<Vec<Entry>>,
    /// Their number, so that receiving takes no lock while no socket is open.
    count: AtomicUsize,
}

static ICMP_SOCKETS: Registry = Registry::new();

impl Registry {
    pub(super) const fn new() -> Self {
        Self { entries: IrqSpinLock::new(Vec::new()), count: AtomicUsize::new(0) }
    }

    pub(super) fn with<R>(&self, f: impl FnOnce(&mut Vec<Entry>) -> R) -> R {
        let mut entries = self.entries.lock();
        let result = f(&mut entries);
        self.count.store(entries.len(), Ordering::Release);
        result
    }

    /// Drop the entry of a socket that is gone, which had `ident`.
    pub(super) fn leave(&self, ident: Option<u16>) {
        self.with(|entries| {
            if ident.is_none() {
                entries.retain(|entry| entry.ident.is_some() || entry.socket.strong_count() != 0);
            } else if let Ok(at) = entries.binary_search_by_key(&ident, |entry| entry.ident) {
                entries.remove(at);
            }
        });
    }
}

#[cfg(test)]
pub(crate) fn hold_registry_for_test() -> impl Sized {
    ICMP_SOCKETS.entries.lock()
}

/// socket(AF_INET, `kind`, IPPROTO_ICMP), for a caller the rules above allow.
pub fn open(kind: u16) -> Result<Arc<Socket>, i32> {
    let raw = kind == SOCK_RAW;
    if raw {
        require(Operation::RawSocket).map_err(|errno| errno as i32)?;
    } else {
        may_ping()?;
    }
    let kind = if raw { SOCK_RAW } else { SOCK_DGRAM };
    let sock = IcmpSock { raw, state: IrqSpinLock::new(State::new()) };
    let sk = Socket::new(AF_INET, kind, u16::from(PROTOCOL_ICMP), SocketProto::Icmp(sock))?;
    if raw {
        ICMP_SOCKETS.with(|entries| enter(entries, None, &sk))?;
    }
    Ok(sk)
}

/// EACCES unless the caller has a group in `ping_group_range` (icmp(7)).
pub(super) fn may_ping() -> Result<(), i32> {
    let (low, high) = ping_groups();
    let caller = Credentials::current(false).map_err(|errno| errno as i32)?;
    if caller.in_group_between(low, high) { Ok(()) } else { Err(EACCES) }
}

pub(super) fn enter(entries: &mut Vec<Entry>, ident: Option<u16>, sk: &Arc<Socket>) -> Result<(), i32> {
    entries.try_reserve(1).map_err(|_| ENOBUFS)?;
    let at = entries.partition_point(|entry| entry.ident <= ident);
    entries.insert(at, Entry { ident, socket: Arc::downgrade(sk) });
    Ok(())
}

/// The first identifier from a random one on that no entry has; EAGAIN when
/// each is taken. The entries are walked once, in their order.
pub(super) fn free_ident(entries: &[Entry]) -> Result<u16, i32> {
    let idents = u16::MAX - FIRST_IDENT + 1;
    let start = FIRST_IDENT + (crate::random::next_u64() % u64::from(idents)) as u16;
    let free_between = |first: u16, last: u16| {
        let at = entries.partition_point(|entry| entry.ident < Some(first));
        let mut taken = entries[at..].iter().map(|entry| entry.ident);
        (first..=last).find(|&ident| taken.next().flatten() != Some(ident))
    };
    free_between(start, u16::MAX).or_else(|| free_between(FIRST_IDENT, start)).ok_or(EAGAIN)
}

/// The sockets one received ICMP message may concern, taken before anything is
/// done with the message: while the registry is held elsewhere the message has
/// to be offered again, and must not act twice.
pub struct Watchers(Vec<Weak<Socket>>);

impl Watchers {
    /// The raw sockets and the datagram socket with `ident`, unless the
    /// registry is held.
    pub fn of(ident: Option<u16>) -> Option<Self> {
        Self::in_registry(&ICMP_SOCKETS, ident)
    }

    pub(super) fn in_registry(registry: &Registry, ident: Option<u16>) -> Option<Self> {
        let mut found = Vec::new();
        if registry.count.load(Ordering::Acquire) == 0 {
            return Some(Self(found));
        }
        let entries = registry.entries.try_lock()?;
        let raw = entries.partition_point(|entry| entry.ident.is_none());
        let own = entries[raw..].binary_search_by_key(&ident, |entry| entry.ident).ok();
        // Without memory for the list the sockets miss this message.
        if found.try_reserve_exact(raw + 1).is_ok() {
            let wanted = entries[..raw].iter().chain(own.map(|at| &entries[raw + at]));
            found.extend(wanted.map(|entry| entry.socket.clone()));
        }
        Some(Self(found))
    }

    /// Each socket still open.
    pub(super) fn each_socket(&self, mut f: impl FnMut(&Socket)) {
        for weak in &self.0 {
            // Outside the registry: dropping the last reference enters it.
            if let Some(sk) = weak.upgrade() {
                f(&sk);
            }
        }
    }

    fn each(&self, mut f: impl FnMut(&Socket, &IcmpSock)) {
        self.each_socket(|sk| {
            if let SocketProto::Icmp(sock) = &sk.proto {
                f(sk, sock);
            }
        });
    }

    /// Give a message to the sockets that receive it. Raw sockets see also one
    /// whose checksum is wrong (not `intact`), and the IP header.
    pub fn deliver(&self, ip: &Ipv4Packet, icmp: &IcmpPacket, intact: bool) {
        if self.0.is_empty() {
            return;
        }
        let arrival = Arrival::of(ip);
        self.each(|sk, sock| {
            let header = if sock.raw { ip.header } else { &[] };
            let queued = sock.with_state(|s| {
                let wanted = sock.raw
                    || intact
                        && icmp.icmp_type == ICMP_ECHO_REPLY
                        && s.ident == Some(icmp.identifier);
                wanted
                    && takes_from(sk, ip.link)
                    && s.matches(ip.dst_ip, ip.src_ip)
                    && s.rx
                        .push_back(sk.common.rcvbuf(), &arrival, (ip.src_ip.into(), 0), &[header, ip.payload])
                        .is_ok()
            });
            if queued {
                sk.common.notify_readable();
            }
        });
    }

    /// Tell the sockets about an error that quotes an ICMP message of theirs.
    pub fn report(&self, ip: &Ipv4Packet, quote: &Quote) {
        if self.0.is_empty() {
            return;
        }
        let arrival = Arrival::of(ip);
        let report = Report {
            cause: quote.cause,
            offender: Some(ip.src_ip.into()),
            arrival: &arrival,
            to: (quote.dst.into(), 0),
            payload: quote.l4,
        };
        self.each(|sk, sock| {
            let told = sock.with_state(|s| {
                (sock.raw || s.ident.is_some() && s.ident == quote.echo_ident())
                    && takes_from(sk, ip.link)
                    && s.matches(quote.src, quote.dst)
                    && report.tell(sk, &mut s.errors, &mut s.rx, s.peer.is_some())
            });
            if told {
                sk.common.notify();
            }
        });
    }
}

impl IcmpSock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new());
        Self { raw: self.raw, state: IrqSpinLock::new(state) }
    }

    /// Give a datagram socket its identifier, if it still lacks one.
    fn identify(&self, sk: &Arc<Socket>) -> Result<(), i32> {
        if self.raw || self.with_state(|s| s.ident.is_some()) {
            return Ok(());
        }
        ICMP_SOCKETS.with(|entries| {
            self.with_state(|s| {
                if s.ident.is_none() {
                    let ident = free_ident(entries)?;
                    enter(entries, Some(ident), sk)?;
                    s.ident = Some(ident);
                }
                Ok(())
            })
        })
    }

    /// The echo request a datagram socket sends for `data`: its identifier and
    /// checksum are the kernel's.
    fn echo_request(&self, data: &[u8]) -> Result<Vec<u8>, i32> {
        let ident = self.with_state(|s| s.ident).ok_or(EINVAL)?;
        let mut message = Vec::new();
        message.try_reserve_exact(data.len()).map_err(|_| ENOBUFS)?;
        message.extend_from_slice(data);
        message[2..4].fill(0);
        message[4..6].copy_from_slice(&ident.to_be_bytes());
        let checksum = internet_checksum(&message);
        message[2..4].copy_from_slice(&checksum.to_be_bytes());
        Ok(message)
    }
}

/// The address of `addr`, whose port ICMP does not use.
fn host(addr: &SockAddr) -> Result<[u8; 4], i32> {
    match addr {
        SockAddr::Inet { addr, .. } | SockAddr::UnspecInet { addr, .. } => Ok(*addr),
        _ => Err(EAFNOSUPPORT),
    }
}

/// Sending to 0.0.0.0 is sending to this host.
fn destination(addr: [u8; 4]) -> [u8; 4] {
    if addr == ANY {
        LOCALHOST
    } else {
        addr
    }
}

impl ProtoOps for IcmpSock {
    fn notifies(&self) -> bool {
        true
    }

    /// Choose the local address. A datagram socket's port is its identifier,
    /// so it may not name one, and it binds once.
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let addr_ip = host(addr)?;
        if matches!(addr, SockAddr::UnspecInet { .. }) && addr_ip != ANY {
            return Err(EAFNOSUPPORT);
        }
        if addr_ip != ANY && !crate::net::is_local_addr(addr_ip) {
            return Err(EADDRNOTAVAIL);
        }
        if !self.raw {
            let named = matches!(
                addr,
                SockAddr::Inet { port, .. } | SockAddr::UnspecInet { port, .. } if *port != 0
            );
            if named || self.with_state(|s| s.ident.is_some()) {
                return Err(EINVAL);
            }
            self.identify(sk)?;
        }
        self.with_state(|s| s.local = addr_ip);
        Ok(())
    }

    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        match addr {
            SockAddr::Unspec | SockAddr::UnspecInet { .. } => self.with_state(|s| {
                s.peer = None;
                s.source = ANY;
            }),
            SockAddr::Inet { addr, port } => {
                let dst = destination(*addr);
                let config = crate::net::config();
                if !crate::net::reaches_in(&config, dst) {
                    return Err(ENETUNREACH);
                }
                let local = self.with_state(|s| s.local);
                let source = source_for(&config, sk, dst, local, 0, None)?;
                self.identify(sk)?;
                self.with_state(|s| {
                    s.peer = Some((dst, *port));
                    s.source = source;
                });
            }
            _ => return Err(EAFNOSUPPORT),
        }
        sk.common.notify();
        Ok(())
    }

    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & (MSG_OOB | MSG_MORE) != 0 {
            return Err(EOPNOTSUPP);
        }
        if msg.data.len() > MESSAGE_MAX {
            return Err(EMSGSIZE);
        }
        if sk.common.shut_wr() {
            return Err(EPIPE);
        }
        let allowed = match *msg.data {
            [] => false,
            [ICMP_ECHO_REQUEST, 0, ..] => msg.data.len() >= ICMP_HEADER_SIZE || self.raw,
            _ => self.raw,
        };
        if !allowed {
            return Err(EINVAL);
        }
        let (local, peer) = self.with_state(|s| (s.local_ip(), s.peer));
        let dst = match &msg.dest {
            Some(addr) => destination(host(addr)?),
            None => peer.ok_or(EDESTADDRREQ)?.0,
        };
        let config = crate::net::config();
        let info: Option<&PktInfo> = msg.info.as_ref();
        let src = source_for(&config, sk, dst, local, msg.flags, info)?;
        self.identify(sk)?;
        let request;
        let message = if self.raw {
            msg.data
        } else {
            request = self.echo_request(msg.data)?;
            &request
        };
        let mode = sk.common.with_opts(|o| o.pmtudisc);
        let sent = crate::net::icmp::send_as(src, dst, sk.common.ttl(), message, mode)
            .map_err(crate::net::TxError::errno);
        if sent == Err(EMSGSIZE) {
            too_big(sk, (dst.into(), 0), |report| {
                self.with_state(|s| report.tell(sk, &mut s.errors, &mut s.rx, s.peer.is_some()))
            });
        }
        sent?;
        crate::net::drain_loopback_queue();
        Ok(msg.data.len())
    }

    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        let wants = Wants::of(sk);
        if msg.flags & MSG_ERRQUEUE != 0 {
            return self.with_state(|s| s.errors.take(sk, msg, wants));
        }
        let nonblock = msg.nonblock || msg.flags & MSG_DONTWAIT != 0;
        wait_until(sk, nonblock, sk.common.rcv_deadline(), || {
            let pending = sk.common.take_error();
            if pending != 0 {
                return Some(Err(pending));
            }
            self.with_state(|s| s.rx.take(msg, wants))
                .or_else(|| sk.common.shut_rd().then_some(Ok(0)))
        })
    }

    fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32> {
        if how > 2 {
            return Err(EINVAL);
        }
        if self.with_state(|s| s.peer.is_none()) {
            return Err(ENOTCONN);
        }
        sk.common.set_shut(how);
        sk.common.notify();
        Ok(())
    }

    /// The port is a raw socket's protocol, and a datagram socket's identifier.
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(self.with_state(|s| SockAddr::Inet {
            addr: s.local_ip(),
            port: if self.raw { u16::from(PROTOCOL_ICMP) } else { s.ident.unwrap_or(0) },
        }))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let (addr, port) = self.with_state(|s| s.peer).ok_or(ENOTCONN)?;
        Ok(SockAddr::Inet { addr, port })
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let (readable, errors) =
            self.with_state(|s| (!s.rx.is_empty(), !s.errors.is_empty()));
        poll_bits(sk, readable, true, errors)
    }

    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        if forgets_errors(sk, level, name) {
            self.with_state(|s| s.errors.clear());
        }
    }

    fn release(&self, _sk: &Socket) {
        // The socket this one's entry refers to is gone by now.
        let ident = self.with_state(|s| {
            s.rx.clear();
            s.errors.clear();
            s.ident.take()
        });
        ICMP_SOCKETS.leave(ident);
    }
}
