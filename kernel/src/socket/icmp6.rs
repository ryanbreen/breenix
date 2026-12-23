//! ICMPv6 datagram sockets: `icmp.rs`'s datagram socket over IPv6 (icmp(7),
//! ipv6(7)). A process with a group in `ping_group_range` sends echo requests
//! under an identifier the kernel chose, and receives the replies to them and
//! the errors they drew.
//!
//! A link-local address needs its link, so a send to one takes
//! the link from `sin6_scope_id`, IPV6_PKTINFO, SO_BINDTODEVICE, or the
//! address the socket is bound to. Where ipv6(7) leaves an errno open, it is
//! the one Linux gave.
//!
//! Lock order: `icmp.rs`'s, whose registry this shares.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::addr::SockAddr;
use super::datagram::{
    poll_bits, scope_of, takes_from, Address, Arrival, ErrorQueue, PacketQueue, Report, Wants,
    MSG_ERRQUEUE,
};
use super::icmp::{self, enter, forget_closed, free_ident, with_registry};
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::opts::{IPPROTO_IPV6, IPV6_RECVERR};
use super::wait::wait_until;
use crate::net::icmpv6::{self, Quote, ECHO_REQUEST, MESSAGE_HEADER};
use crate::net::inet6;
use crate::net::interface::Link;
use crate::net::ipv6::{self, Addr, Ipv6Packet, ICMPV6, LOOPBACK, UNSPECIFIED};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EADDRNOTAVAIL, EAFNOSUPPORT, EDESTADDRREQ, EINVAL, EMSGSIZE, ENETUNREACH, ENOBUFS, ENODEV,
    ENOTCONN, EOPNOTSUPP, EPIPE,
};

const AF_INET6: u16 = 10;
const SOCK_DGRAM: u16 = 2;
// send(2) and recv(2).
const MSG_OOB: u32 = 0x1;
const MSG_DONTWAIT: u32 = 0x40;

struct State {
    /// What bind(2) gave.
    local: Addr,
    /// The address connect(2) chose to send from.
    source: Addr,
    /// The peer and the port connect(2) was given, which ICMPv6 does not use.
    peer: Option<(Addr, u16)>,
    /// The socket's identifier, once it has one.
    ident: Option<u16>,
    rx: PacketQueue<Addr>,
    errors: ErrorQueue<Addr>,
}

impl State {
    const fn new() -> Self {
        Self {
            local: UNSPECIFIED,
            source: UNSPECIFIED,
            peer: None,
            ident: None,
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
}

pub struct Icmp6Sock {
    state: IrqSpinLock<State>,
}

/// socket(AF_INET6, SOCK_DGRAM, IPPROTO_ICMPV6), for a caller `icmp.rs`'s rule
/// allows.
pub fn open() -> Result<Arc<Socket>, i32> {
    icmp::may_ping()?;
    let sock = Icmp6Sock { state: IrqSpinLock::new(State::new()) };
    Socket::new(AF_INET6, SOCK_DGRAM, u16::from(ICMPV6), SocketProto::Icmp6(sock))
}

/// The socket one received ICMPv6 message concerns, taken as `icmp::Watchers`
/// is.
pub struct Watchers(icmp::Watchers);

impl Watchers {
    /// The socket with `ident`, unless the registry is held. The raw ICMP
    /// sockets it also gives have no part in ICMPv6 (`each`).
    pub fn of(ident: u16) -> Option<Self> {
        icmp::Watchers::of(Some(ident)).map(Self)
    }

    fn each(&self, mut f: impl FnMut(&Socket, &Icmp6Sock)) {
        self.0.each_socket(|sk| {
            if let SocketProto::Icmp6(sock) = &sk.proto {
                f(sk, sock);
            }
        });
    }

    /// Give `message`, an intact echo reply in `ip`, to the socket it answers.
    pub fn deliver(&self, ip: &Ipv6Packet, message: &[u8]) {
        self.each(|sk, sock| {
            let arrival = Arrival::of_v6(ip);
            let queued = sock.with_state(|s| {
                takes_from(sk, ip.link)
                    && s.matches(&ip.dst, &ip.src)
                    && s.rx.push_back(sk.common.rcvbuf(), &arrival, (ip.src, 0), &[message]).is_ok()
            });
            if queued {
                sk.common.notify_readable();
            }
        });
    }

    /// Tell the socket about an error that quotes an echo request of its.
    pub fn report(&self, ip: &Ipv6Packet, quote: &Quote) {
        self.each(|sk, sock| {
            let arrival = Arrival::of_v6(ip);
            let report = Report {
                cause: quote.cause,
                offender: Some(ip.src),
                arrival: &arrival,
                to: (quote.dst, 0),
                payload: quote.message,
            };
            let told = sock.with_state(|s| {
                takes_from(sk, ip.link)
                    && s.matches(&quote.src, &quote.dst)
                    && report.tell(sk, &mut s.errors, s.peer.is_some())
            });
            if told {
                sk.common.notify();
            }
        });
    }
}

/// The one of `links` they agree on, if any names one; EINVAL when they
/// differ.
fn agreed(links: &[Option<Link>]) -> Result<Option<Link>, i32> {
    let mut named = links.iter().flatten();
    let first = named.next().copied();
    if named.any(|link| Some(*link) != first) {
        return Err(EINVAL);
    }
    Ok(first)
}

/// The address to send from to `dst`, whose `sin6_scope_id` is `scope_id`,
/// for a socket at `local` (`::` while unbound) and a send with `msg`'s
/// IPV6_PKTINFO.
fn source_for(
    sk: &Socket,
    dst: &Addr,
    scope_id: u32,
    local: Addr,
    msg: Option<&SendMsg>,
) -> Result<Addr, i32> {
    let info = msg.and_then(|msg| msg.info6);
    let group = ipv6::is_multicast(dst);
    if *dst == UNSPECIFIED {
        return Err(ENETUNREACH);
    }
    if ipv6::is_v4_mapped(dst) {
        return Err(EINVAL);
    }
    let own = inet6::own();
    let own_addr = own.map(|own| own.addr);
    // RFC 3542 section 6.1: the source has to be on the interface named with
    // it.
    if let Some(source) = info.and_then(|info| info.source) {
        let at = match source {
            LOOPBACK => Link::Loopback,
            _ if Some(source) == own_addr => Link::Ethernet,
            _ => return Err(EINVAL),
        };
        agreed(&[Some(at), info.and_then(|info| info.link)])?;
    }
    let source = info.and_then(|info| info.source).or((local != UNSPECIFIED).then_some(local));
    let named = agreed(&[sk.common.device(), info.and_then(|info| info.link)])?;
    if *dst == LOOPBACK {
        return match source {
            _ if named == Some(Link::Ethernet) => Err(ENETUNREACH),
            None | Some(LOOPBACK) => Ok(LOOPBACK),
            Some(_) => Err(ENETUNREACH),
        };
    }
    let named = named
        .or_else(|| group.then(|| sk.common.with_opts(|o| o.multicast_if)).flatten())
        .or_else(|| source.filter(ipv6::is_link_local).map(|_| Link::Ethernet));
    let link = if scope_of(dst, Link::Ethernet) == 0 {
        // Of the rest, only a wider group has a way out.
        if !group {
            return Err(ENETUNREACH);
        }
        named.unwrap_or(Link::Ethernet)
    } else {
        match (i32::try_from(scope_id).ok().and_then(Link::from_index), named) {
            (None, None) if scope_id == 0 => return Err(EINVAL),
            (None, Some(named)) if scope_id == 0 => named,
            (scoped, named) if named.is_some() && scoped != named => return Err(EINVAL),
            (scoped, _) => scoped.ok_or(ENETUNREACH)?,
        }
    };
    let own = own.filter(|_| link == Link::Ethernet).ok_or(ENETUNREACH)?;
    if inet6::own_valid() != Some(own.addr) {
        return Err(EADDRNOTAVAIL);
    }
    match source {
        // `::1` stays on this host.
        Some(LOOPBACK) if *dst == own.addr => Ok(LOOPBACK),
        Some(LOOPBACK) => Err(EINVAL),
        _ => Ok(own.addr),
    }
}

/// The parts of an address given to this socket.
fn parts(addr: &SockAddr) -> Result<(Addr, u16, u32), i32> {
    match addr {
        SockAddr::Inet6 { addr, port, scope_id } => Ok((*addr, *port, *scope_id)),
        _ => Err(EAFNOSUPPORT),
    }
}

/// Whether a socket may be bound to `addr`: `::`, `::1`, or `eth0`'s address
/// with its link named.
fn bindable(sk: &Socket, addr: &Addr, scope_id: u32) -> Result<(), i32> {
    if ipv6::is_multicast(addr) || ipv6::is_v4_mapped(addr) {
        return Err(EINVAL);
    }
    if *addr == UNSPECIFIED || *addr == LOOPBACK {
        return Ok(());
    }
    if !ipv6::is_link_local(addr) {
        return Err(EADDRNOTAVAIL);
    }
    let scoped = match scope_id {
        0 => None,
        index => Some(i32::try_from(index).ok().and_then(Link::from_index).ok_or(ENODEV)?),
    };
    let link = agreed(&[scoped, sk.common.device()])?.ok_or(EINVAL)?;
    if link == Link::Ethernet && inet6::own_valid() == Some(*addr) {
        Ok(())
    } else {
        Err(EADDRNOTAVAIL)
    }
}

impl Icmp6Sock {
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock())
    }

    /// The state for a deferred release, leaving this one empty.
    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(self.state.get_mut(), State::new());
        Self { state: IrqSpinLock::new(state) }
    }

    /// The socket's identifier, chosen now if it still lacks one.
    fn identify(&self, sk: &Arc<Socket>) -> Result<u16, i32> {
        if let Some(ident) = self.with_state(|s| s.ident) {
            return Ok(ident);
        }
        with_registry(|entries| {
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

impl ProtoOps for Icmp6Sock {
    fn notifies(&self) -> bool {
        true
    }

    /// Choose the local address. The port is the identifier, so a caller may
    /// not name one, and the socket binds once.
    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let (addr, port, scope_id) = parts(addr)?;
        if port != 0 || self.with_state(|s| s.ident.is_some()) {
            return Err(EINVAL);
        }
        bindable(sk, &addr, scope_id)?;
        with_registry(|entries| {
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
            let source = source_for(sk, &dst, scope_id, local, None)?;
            self.identify(sk)?;
            self.with_state(|s| {
                s.peer = Some((dst, port));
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
        if msg.data.len() < MESSAGE_HEADER || msg.data[..2] != [ECHO_REQUEST, 0] {
            return Err(EINVAL);
        }
        let (local, peer) = self.with_state(|s| (s.local_ip(), s.peer));
        let (dst, scope_id) = match &msg.dest {
            Some(addr) => {
                let (addr, _, scope_id) = parts(addr)?;
                (addr, scope_id)
            }
            None => {
                let (addr, _) = peer.ok_or(EDESTADDRREQ)?;
                (addr, scope_of(&addr, Link::Ethernet))
            }
        };
        let src = source_for(sk, &dst, scope_id, local, Some(msg))?;
        let ident = self.identify(sk)?;
        // The identifier and the checksum are the kernel's.
        let mut message = Vec::new();
        message.try_reserve_exact(msg.data.len()).map_err(|_| ENOBUFS)?;
        message.extend_from_slice(msg.data);
        message[4..6].copy_from_slice(&ident.to_be_bytes());
        icmpv6::seal(&src, &dst, &mut message);
        let (hop_limit, loop_back) = sk.common.with_opts(|o| {
            (if ipv6::is_multicast(&dst) { o.multicast_hops } else { o.ttl }, o.multicast_loop)
        });
        inet6::output(&src, &dst, hop_limit, &message, loop_back).map_err(crate::net::TxError::errno)?;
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

    /// The port is the socket's identifier.
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(self.with_state(|s| s.local_ip().named(s.ident.unwrap_or(0), Link::Ethernet)))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let (addr, port) = self.with_state(|s| s.peer).ok_or(ENOTCONN)?;
        Ok(addr.named(port, Link::Ethernet))
    }

    fn poll(&self, sk: &Socket) -> u16 {
        let (readable, errors) =
            self.with_state(|s| (!s.rx.is_empty(), !s.errors.is_empty()));
        poll_bits(sk, readable, true, errors)
    }

    fn option_set(&self, sk: &Socket, level: i32, name: i32) {
        if (level, name) == (IPPROTO_IPV6, IPV6_RECVERR) && !sk.common.recverr() {
            self.with_state(|s| s.errors.clear());
        }
    }

    fn release(&self, _sk: &Socket) {
        // The socket this one's entry refers to is gone by now.
        forget_closed();
        self.with_state(|s| {
            s.rx.clear();
            s.errors.clear();
        });
    }
}
