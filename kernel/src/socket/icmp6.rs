//! ICMPv6 datagram sockets and raw IPv6 sockets: `icmp.rs`'s over IPv6 (icmp(7),
//! raw(7), and ipv6(7)).
//!
//! - A process with a group in `ping_group_range` has datagram sockets. One
//!   sends echo requests under an identifier the kernel chose, and receives the
//!   replies to them and the errors they drew.
//! - A privileged process has raw sockets, each for one protocol. One sends any
//!   message of it, and receives each that comes to this host, without the
//!   headers before it (RFC 3542 section 3). ICMP6_FILTER says which types of
//!   ICMPv6 message it does not want. IPV6_CHECKSUM has the kernel fill in and
//!   check another protocol's checksum, as it always does ICMPv6's.
//!
//! Lock order: `icmp.rs`'s, with a registry of its own.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use super::addr::SockAddr;
use super::addr6::{bindable, link_by, marks, source_for, Name, Way};
use super::datagram::{
    forgets_errors, forgets_paths, named, poll_bits, takes_from, too_big, Arrival, ErrorQueue,
    PacketQueue, Report, Wants, MSG_ERRQUEUE,
};
use super::icmp::{self, enter, free_ident, Registry};
use super::object::{OptBuf, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{ICMP6_FILTER, IPPROTO_ICMPV6, IPPROTO_IPV6, IPV6_CHECKSUM, SOL_RAW};
use super::wait::wait_until;
use crate::net::icmpv6::{self, Quote, ECHO_REPLY, ECHO_REQUEST, MESSAGE_HEADER};
use crate::net::inet6::{self, Sender};
use crate::net::interface::Link;
use crate::net::ip::Ip;
use crate::net::ipv6::{self, Addr, Ipv6Packet, ICMPV6, LOOPBACK, UNSPECIFIED};
use crate::net::socket_rows::Inet;
use crate::process::privilege::{require, Operation};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAFNOSUPPORT, ECONNABORTED, EDESTADDRREQ, EINVAL, EMSGSIZE, ENOBUFS, ENOPROTOOPT, ENOTCONN, EOPNOTSUPP, EPIPE,
};

const AF_INET6: u16 = 10;
const SOCK_DGRAM: u16 = 2;
const SOCK_RAW: u16 = 3;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_DONTWAIT: u32 = 0x40;

/// The open ICMPv6 and raw IPv6 sockets.
static ICMP6_SOCKETS: Registry = Registry::new();

/// Whether any is open, and so may take a packet beside its protocol.
#[cfg(target_arch = "aarch64")]
pub fn any_open() -> bool {
    ICMP6_SOCKETS.is_used()
}

#[cfg(test)]
pub(crate) fn hold_registry_for_test() -> impl Sized {
    ICMP6_SOCKETS.hold()
}

struct State {
    /// What bind(2) gave.
    local: Addr,
    /// The address connect(2) chose to send from.
    source: Addr,
    /// The peer and the port connect(2) was given, which ICMPv6 does not use.
    peer: Option<(Addr, u16)>,
    /// The peer's `Way::zone`.
    zone: Option<Link>,
    /// A datagram socket's identifier, once it has one.
    ident: Option<u16>,
    /// The ICMPv6 types that a raw socket does not want: bit `type % 32` of word
    /// `type / 32` (ICMP6_FILTER).
    unwanted: [u32; 8],
    /// Where the checksum of a raw socket's messages is.
    checksum_at: Option<u16>,
    /// It was closed for its program (`abort`).
    closed: bool,
    rx: PacketQueue,
    errors: ErrorQueue,
}

impl State {
    const fn new() -> Self {
        Self {
            local: UNSPECIFIED,
            source: UNSPECIFIED,
            peer: None,
            zone: None,
            ident: None,
            unwanted: [0; 8],
            checksum_at: None,
            closed: false,
            rx: PacketQueue::new(),
            errors: ErrorQueue::new(),
        }
    }

    fn local_ip(&self) -> Addr {
        if self.local == UNSPECIFIED {
            self.source
        } else {
            self.local
        }
    }

    /// Whether this is the socket's end of a packet between `local` and
    /// `peer`. Any host may answer a socket connected to a group.
    fn matches(&self, local: &Addr, peer: &Addr) -> bool {
        let own = self.local_ip();
        (own == UNSPECIFIED || own == *local)
            && self.peer.is_none_or(|(addr, _)| addr == *peer || ipv6::is_multicast(&addr))
    }

    /// Whether a raw socket of protocol `next` takes `message`, from `ip`: a
    /// type it wants, and with a right checksum where it has one.
    fn wants(&self, ip: &Ipv6Packet, next: u8, message: &[u8]) -> bool {
        if next == ICMPV6 {
            let kind = message[0];
            return self.unwanted[usize::from(kind / 32)] & 1 << (kind % 32) == 0;
        }
        self.checksum_at.is_none_or(|at| {
            message.len() >= usize::from(at) + 2 && ipv6::checksum(&ip.src, &ip.dst, next, message) == 0
        })
    }
}

/// The raw sockets, or ENOMEM without memory for the list.
pub fn raw_sockets() -> Result<Vec<Weak<Socket>>, i32> {
    let mut sockets = Vec::new();
    ICMP6_SOCKETS.copy_raw(&mut sockets)?;
    Ok(sockets)
}

pub struct Icmp6Sock {
    raw: bool,
    state: IrqSpinLock<State>,
}

/// socket(AF_INET6, SOCK_DGRAM, IPPROTO_ICMPV6), for a caller `icmp.rs`'s rule
/// allows.
pub fn open() -> Result<Arc<Socket>, i32> {
    icmp::may_ping()?;
    let sock = Icmp6Sock { raw: false, state: IrqSpinLock::new(State::new()) };
    Socket::new(AF_INET6, SOCK_DGRAM, u16::from(ICMPV6), SocketProto::Icmp6(sock))
}

/// Whether a raw IPv6 socket may be for `protocol`: not what names an extension
/// header, which no message is of. No socket gives a whole packet to send, so
/// there is no IPPROTO_RAW.
pub fn raw_protocol(protocol: i32) -> bool {
    const IPPROTO_RAW: u8 = 255;
    u8::try_from(protocol).is_ok_and(|next| {
        next != IPPROTO_RAW && !ipv6::is_extension(next)
    })
}

/// socket(AF_INET6, SOCK_RAW, `protocol`), one that `raw_protocol` allows.
pub fn open_raw(protocol: u16) -> Result<Arc<Socket>, i32> {
    require(Operation::RawSocket).map_err(|errno| errno as i32)?;
    let mut state = State::new();
    if protocol == u16::from(ICMPV6) {
        state.checksum_at = Some(2);
    }
    let sock = Icmp6Sock { raw: true, state: IrqSpinLock::new(state) };
    let sk = Socket::new(AF_INET6, SOCK_RAW, protocol, SocketProto::Icmp6(sock))?;
    ICMP6_SOCKETS.with(|entries| enter(entries, None, &sk))?;
    Ok(sk)
}

/// The sockets one received message concerns, taken as `icmp::Watchers` are.
pub struct Watchers(icmp::Watchers);

impl Watchers {
    /// The raw sockets and the datagram socket with `ident`, unless the
    /// registry is held.
    pub fn of(ident: Option<u16>) -> Option<Self> {
        icmp::Watchers::in_registry(&ICMP6_SOCKETS, ident).map(Self)
    }

    /// The raw sockets, for a packet that is not ICMPv6's.
    pub fn raw() -> Self {
        Self(icmp::Watchers::entered_as(&ICMP6_SOCKETS, None))
    }

    fn each(&self, mut f: impl FnMut(&Socket, &Icmp6Sock)) {
        self.0.each_socket(|sk| {
            if let SocketProto::Icmp6(sock) = &sk.proto {
                f(sk, sock);
            }
        });
    }

    /// Give `message`, of the protocol `next` in `ip`, to the raw sockets of
    /// that protocol, and an echo reply to the socket it answers. An ICMPv6
    /// message is intact. Returns whether it is for a raw socket, by its addresses.
    pub fn deliver(&self, ip: &Ipv6Packet, next: u8, message: &[u8]) -> bool {
        let mut known = false;
        self.each(|sk, sock| {
            if sk.protocol != u16::from(next) || !sock.raw && message[0] != ECHO_REPLY {
                return;
            }
            let arrival = Arrival::of_v6(ip);
            let queued = sock.with_state(|s| {
                let own = takes_from(sk, ip.link) && s.matches(&ip.dst, &ip.src);
                known |= own && sock.raw;
                own && (!sock.raw || s.wants(ip, next, message))
                    && s.rx.push_back(sk.common.rcvbuf(), &arrival, (ip.src.into(), 0), &[message]).is_ok()
            });
            if queued {
                sk.common.notify_readable();
            }
        });
        known
    }

    /// Tell the sockets about an error that quotes a message of theirs.
    pub fn report(&self, ip: &Ipv6Packet, quote: &Quote) {
        self.each(|sk, sock| {
            if sk.protocol != u16::from(quote.next) {
                return;
            }
            let arrival = Arrival::of_v6(ip);
            let report = Report {
                cause: quote.cause,
                offender: Some(ip.src.into()),
                arrival: &arrival,
                to: (quote.dst.into(), 0),
                payload: quote.message,
            };
            let told = sock.with_state(|s| {
                takes_from(sk, ip.link)
                    && s.matches(&quote.src, &quote.dst)
                    && report.tell(sk, &mut s.errors, &mut s.rx, s.peer.is_some())
            });
            if told {
                sk.common.notify();
            }
        });
    }
}

/// The parts of an address given to this socket.
fn parts(addr: &SockAddr) -> Result<(Addr, u16, u32), i32> {
    match addr {
        SockAddr::Inet6 { addr, port, scope_id } => Ok((*addr, *port, *scope_id)),
        _ => Err(EAFNOSUPPORT),
    }
}

impl Icmp6Sock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// What a raw socket's row in /proc/net/raw6 and sock_diag(7) says: its ends,
    /// with its protocol for a port, and the bytes received. The second part is how
    /// many packets found no room.
    pub(crate) fn row(&self, sk: &Socket) -> (Inet, u32) {
        self.with_state(|s| {
            let peer = s.peer.map(|(addr, port)| (addr.into(), port));
            let row = Inet::udp((s.local_ip().into(), sk.protocol), peer, 0, s.rx.bytes());
            (row, s.rx.drops())
        })
    }

    /// Close a raw socket for its program, which still has it, as `icmp.rs` does.
    pub(crate) fn abort(&self, sk: &Socket) {
        ICMP6_SOCKETS.expel(sk);
        self.with_state(|s| {
            s.peer = None;
            (s.local, s.source, s.closed) = (UNSPECIFIED, UNSPECIFIED, true);
        });
        sk.common.set_error(ECONNABORTED);
        sk.common.notify();
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new());
        Self { raw: self.raw, state: IrqSpinLock::new(state) }
    }

    /// The path to `to` takes packets of `mtu` bytes at most. Returns whether
    /// that is for this socket, which is `sk`.
    pub(super) fn path_changed(&self, sk: &Socket, to: (Ip, u16), mtu: u32) -> bool {
        self.with_state(|s| s.peer.is_none_or(|(addr, _)| to.0 == addr.into()) && s.rx.push_path(sk, to, Link::FIRST, mtu))
    }

    /// The echo request a datagram socket sends for `data`: its identifier and
    /// checksum are the kernel's.
    fn echo_request(&self, sk: &Arc<Socket>, src: &Addr, dst: &Addr, data: &[u8]) -> Result<Vec<u8>, i32> {
        let ident = self.identify(sk)?;
        let mut message = copy(data)?;
        message[4..6].copy_from_slice(&ident.to_be_bytes());
        icmpv6::seal(src, dst, &mut message);
        Ok(message)
    }

    /// A datagram socket's identifier, chosen now if it still lacks one.
    fn identify(&self, sk: &Arc<Socket>) -> Result<u16, i32> {
        if let Some(ident) = self.with_state(|s| s.ident) {
            return Ok(ident);
        }
        ICMP6_SOCKETS.with(|entries| {
            self.with_state(|s| match s.ident {
                Some(ident) => Ok(ident),
                None => Self::choose(s, entries, sk),
            })
        })
    }

    fn choose(s: &mut State, entries: &mut Vec<icmp::Entry>, sk: &Arc<Socket>) -> Result<u16, i32> {
        let ident = free_ident(entries)?;
        enter(entries, Some(ident), sk)?;
        s.ident = Some(ident);
        Ok(ident)
    }
}

fn copy(data: &[u8]) -> Result<Vec<u8>, i32> {
    let mut message = Vec::new();
    message.try_reserve_exact(data.len()).map_err(|_| ENOBUFS)?;
    message.extend_from_slice(data);
    Ok(message)
}

/// The message a raw socket of protocol `next` sends for `data`, with its
/// checksum at `at`.
fn checksummed(src: &Addr, dst: &Addr, next: u8, at: u16, data: &[u8]) -> Result<Vec<u8>, i32> {
    let field = usize::from(at)..usize::from(at) + 2;
    if data.len() < field.end {
        return Err(EINVAL);
    }
    let mut message = copy(data)?;
    message[field.clone()].fill(0);
    let checksum = ipv6::checksum(src, dst, next, &message);
    message[field].copy_from_slice(&checksum.to_be_bytes());
    Ok(message)
}

impl ProtoOps for Icmp6Sock {
    fn notifies(&self) -> bool {
        true
    }

    /// Choose the local address. A datagram socket's port is its identifier, so
    /// a caller may not name one, and it binds once.
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let (addr, port, scope_id) = parts(addr)?;
        if self.raw {
            bindable(sk, &addr, scope_id)?;
            self.with_state(|s| s.local = addr);
            return Ok(());
        }
        if port != 0 || self.with_state(|s| s.ident.is_some()) {
            return Err(EINVAL);
        }
        bindable(sk, &addr, scope_id)?;
        ICMP6_SOCKETS.with(|entries| {
            self.with_state(|s| {
                // Another bind or send may have been first.
                if s.ident.is_some() {
                    return Err(EINVAL);
                }
                Self::choose(s, entries, sk)?;
                s.local = addr;
                Ok(())
            })
        })
    }

    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, _nonblock: bool) -> Result<(), i32> {
        if matches!(addr, SockAddr::Unspec) {
            self.with_state(|s| {
                s.peer = None;
                s.source = UNSPECIFIED;
            });
        } else {
            let (addr, port, scope_id) = parts(addr)?;
            // Connecting to `::` is connecting to this host.
            let dst = if addr == UNSPECIFIED { LOOPBACK } else { addr };
            let local = self.with_state(|s| s.local);
            let sticky = sk.common.with_opts(|o| o.sticky);
            let (source, wish) = source_for(sk, &dst, scope_id, local, sticky, 0)?;
            let way = Way { src: source.into(), dst: dst.into(), wish };
            if !self.raw {
                self.identify(sk)?;
            }
            self.with_state(|s| {
                s.peer = Some((dst, port));
                s.zone = way.zone();
                s.source = source;
            });
        }
        sk.common.notify();
        Ok(())
    }

    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if msg.data.len() > ipv6::PAYLOAD_MAX {
            return Err(EMSGSIZE);
        }
        if sk.common.shut_wr() {
            return Err(EPIPE);
        }
        if !self.raw && (msg.data.len() < MESSAGE_HEADER || msg.data[..2] != [ECHO_REQUEST, 0]) {
            return Err(EINVAL);
        }
        let (local, peer, zone) = self.with_state(|s| (s.local_ip(), s.peer, s.zone));
        let (dst, scope_id) = match &msg.dest {
            Some(addr) => {
                let (addr, _, scope_id) = parts(addr)?;
                (addr, scope_id)
            }
            None => {
                let (addr, port) = peer.ok_or(EDESTADDRREQ)?;
                (addr, Name::kept(addr.into(), port, zone).scope_id)
            }
        };
        let info = msg.control6.info.or_else(|| sk.common.with_opts(|o| o.sticky));
        let (src, wish) = source_for(sk, &dst, scope_id, local, info, msg.flags)?;
        let way = Way { src: src.into(), dst: dst.into(), wish };
        let next = sk.protocol as u8;
        let built;
        let message = match self.with_state(|s| s.checksum_at) {
            _ if !self.raw => {
                built = self.echo_request(sk, &src, &dst, msg.data)?;
                &built
            }
            Some(at) => {
                built = checksummed(&src, &dst, next, at, msg.data)?;
                &built
            }
            None => msg.data,
        };
        let marks = marks(sk, &way, &msg.control6);
        let sender = sk.common.with_opts(|o| Sender::Socket { loop_back: o.multicast_loop, fit: o.fit() });
        let sent = inet6::output(&src, &dst, next, marks, message, sender)
            .map_err(crate::net::TxError::errno);
        if sent == Err(EMSGSIZE) {
            too_big(sk, &way, 0, |report| {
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
    fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32> {
        Ok(self.with_state(|s| {
            let port = if self.raw && !s.closed { sk.protocol } else { s.ident.unwrap_or(0) };
            let local = s.local_ip().into();
            named(true, local, port, link_by(local))
        }))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let (peer, zone) = self.with_state(|s| (s.peer, s.zone));
        let (addr, port) = peer.ok_or(ENOTCONN)?;
        Ok(named(true, addr.into(), port, zone.unwrap_or(Link::FIRST)))
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let (readable, errors) = self.with_state(|s| (!s.rx.is_empty(), !s.errors.is_empty()));
        poll_bits(sk, readable, true, errors)
    }

    fn setsockopt(&self, sk: &Socket, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
        let icmp = sk.protocol == u16::from(ICMPV6);
        match (level, name) {
            (IPPROTO_ICMPV6, ICMP6_FILTER) if self.raw && icmp => {
                let (words, rest) = val.as_chunks::<4>();
                let words: &[[u8; 4]; 8] = words.try_into().map_err(|_| EINVAL)?;
                if !rest.is_empty() {
                    return Err(EINVAL);
                }
                self.with_state(|s| s.unwanted = words.map(u32::from_ne_bytes));
                Ok(())
            }
            // ICMPv6's checksum is not a program's to turn off (RFC 3542
            // section 3.1), and -1 turns another off.
            (IPPROTO_IPV6 | SOL_RAW, IPV6_CHECKSUM) if self.raw => {
                let at = match i32::from_ne_bytes(*val.first_chunk().ok_or(EINVAL)?) {
                    _ if icmp => return Err(EINVAL),
                    -1 => None,
                    at if at % 2 == 0 => Some(u16::try_from(at).map_err(|_| EINVAL)?),
                    _ => return Err(EINVAL),
                };
                self.with_state(|s| s.checksum_at = at);
                Ok(())
            }
            _ => Err(ENOPROTOOPT),
        }
    }

    fn getsockopt(&self, sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
        match (level, name) {
            (IPPROTO_ICMPV6, ICMP6_FILTER) if self.raw && sk.protocol == u16::from(ICMPV6) => {
                let words = self.with_state(|s| s.unwanted).map(u32::to_ne_bytes);
                out.put(words.as_flattened());
            }
            (IPPROTO_IPV6 | SOL_RAW, IPV6_CHECKSUM) if self.raw => {
                out.put_int(self.with_state(|s| s.checksum_at).map_or(-1, i32::from));
            }
            _ => return Err(ENOPROTOOPT),
        }
        Ok(())
    }

    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        if forgets_errors(sk, level, name) {
            self.with_state(|s| s.errors.clear());
        }
        if forgets_paths(sk, level, name) {
            self.with_state(|s| s.rx.forget_paths());
        }
    }

    fn release(&self, _sk: &Socket) {
        // The socket this one's entry refers to is gone by now.
        let ident = self.with_state(|s| {
            s.rx.clear();
            s.errors.clear();
            s.ident.take()
        });
        ICMP6_SOCKETS.leave(ident);
    }
}
