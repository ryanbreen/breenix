//! ICMPv6 datagram sockets: `icmp.rs`'s datagram socket over IPv6 (icmp(7),
//! ipv6(7)). A process with a group in `ping_group_range` sends echo requests
//! under an identifier the kernel chose, and receives the replies to them and
//! the errors they drew.
//!

//! Lock order: `icmp.rs`'s, whose registry this shares.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::addr::SockAddr;
use super::addr6::{bindable, marks, source_for};
use super::datagram::{
    forgets_errors, named, poll_bits, scope_of, takes_from, too_big, Arrival, ErrorQueue,
    PacketQueue, Report, Wants, MSG_ERRQUEUE,
};
use super::icmp::{self, enter, forget_closed, free_ident, with_registry};
use super::object::{ProtoOps, RecvMsg, SendMsg, Socket, SocketProto};
use super::wait::wait_until;
use crate::net::icmpv6::{self, Quote, ECHO_REQUEST, MESSAGE_HEADER};
use crate::net::inet6::{self, Sender};
use crate::net::interface::Link;
use crate::net::ipv6::{self, Addr, Ipv6Packet, ICMPV6, LOOPBACK, UNSPECIFIED};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EAFNOSUPPORT, EDESTADDRREQ, EINVAL, EMSGSIZE, ENOBUFS, ENOTCONN, EOPNOTSUPP, EPIPE,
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
    rx: PacketQueue,
    errors: ErrorQueue,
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
                    && s.rx.push_back(sk.common.rcvbuf(), &arrival, (ip.src.into(), 0), &[message]).is_ok()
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
                offender: Some(ip.src.into()),
                arrival: &arrival,
                to: (quote.dst.into(), 0),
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
            let sticky = sk.common.with_opts(|o| o.sticky);
            let source = source_for(sk, &dst, scope_id, local, sticky, 0)?;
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
        let info = msg.control6.info.or_else(|| sk.common.with_opts(|o| o.sticky));
        let src = source_for(sk, &dst, scope_id, local, info, msg.flags)?;
        let ident = self.identify(sk)?;
        // The identifier and the checksum are the kernel's.
        let mut message = Vec::new();
        message.try_reserve_exact(msg.data.len()).map_err(|_| ENOBUFS)?;
        message.extend_from_slice(msg.data);
        message[4..6].copy_from_slice(&ident.to_be_bytes());
        icmpv6::seal(&src, &dst, &mut message);
        let marks = marks(sk, dst.into(), &msg.control6);
        let sender = sk.common.with_opts(|o| Sender::Socket { loop_back: o.multicast_loop, fit: o.fit() });
        let sent = inet6::output(&src, &dst, ICMPV6, marks, &message, sender)
            .map_err(crate::net::TxError::errno);
        if sent == Err(EMSGSIZE) {
            too_big(sk, (dst.into(), 0), |report| {
                self.with_state(|s| report.tell(sk, &mut s.errors, s.peer.is_some()))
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

    /// The port is the socket's identifier.
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(self.with_state(|s| {
            named(true, s.local_ip().into(), s.ident.unwrap_or(0), Link::Ethernet)
        }))
    }

    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let (addr, port) = self.with_state(|s| s.peer).ok_or(ENOTCONN)?;
        Ok(named(true, addr.into(), port, Link::Ethernet))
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
        forget_closed();
        self.with_state(|s| {
            s.rx.clear();
            s.errors.clear();
        });
    }
}
