//! What UDP and ICMP sockets share: received packets with what their control
//! messages tell, ip(7)'s error queue, and where a send may go. The queues are
//! IPv4's and IPv6's alike: `Address` is what differs.
//!
//! The queues are part of a socket's state, under its protocol's lock. What
//! takes an interface-table lock (`Arrival::of`) runs before that lock.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::addr::SockAddr;
use super::control::{ControlList, PktInfo, PktInfo6};
use super::object::{RecvMsg, Socket};
use super::opts::{
    IPPROTO_IP, IPPROTO_IPV6, IPV6_HOPLIMIT, IPV6_PKTINFO, IPV6_RECVERR, IP_PKTINFO, IP_RECVERR,
    IP_TTL, SOL_SOCKET, SO_TIMESTAMP,
};
use crate::net::icmp::Cause;
use crate::net::interface::{Link, NetConfig};
use crate::net::ipv4::Ipv4Packet;
use crate::net::ipv6::{self, Ipv6Packet};
use crate::syscall::errno::{EACCES, EAGAIN, EINVAL, EMSGSIZE, ENETUNREACH, ENOMEM};

const ANY: [u8; 4] = [0; 4];
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
// recv(2) and send(2).
const MSG_PEEK: u32 = 0x2;
const MSG_DONTROUTE: u32 = 0x4;
const MSG_TRUNC: u32 = 0x20;
pub const MSG_ERRQUEUE: u32 = 0x2000;
/// ip(7): this host found the error, or it came in an ICMP or ICMPv6 packet.
const SO_EE_ORIGIN_LOCAL: u8 = 1;
const SO_EE_ORIGIN_ICMP: u8 = 2;
const SO_EE_ORIGIN_ICMP6: u8 = 3;
/// The longest `ErrorQueue` message: struct sock_extended_err and struct
/// sockaddr_in6.
const EXTENDED_MAX: usize = 16 + 28;
// poll(2).
const POLLIN: u16 = 0x1;
const POLLOUT: u16 = 0x4;
const POLLERR: u16 = 0x8;
const POLLHUP: u16 = 0x10;
const POLLRDHUP: u16 = 0x2000;

/// An IP version's addresses, and what its control messages say about a
/// packet.
pub trait Address: Copy {
    const ANY: Self;
    /// IP_RECVERR or IPV6_RECVERR: the level and type of an error's message.
    const RECVERR: (i32, i32);
    /// `ee_origin` of an error that arrived.
    const ORIGIN: u8;
    /// The socket address of `self` on `link`.
    fn named(self, port: u16, link: Link) -> SockAddr;
    fn tell_pktinfo(arrival: &Arrival<Self>, control: &mut ControlList);
    fn tell_ttl(arrival: &Arrival<Self>, control: &mut ControlList);
    /// The size of an error's message with `offender`, if one reported it,
    /// whose socket address goes to `out`.
    fn put_offender(offender: Option<Self>, link: Link, out: &mut [u8; EXTENDED_MAX - 16]) -> usize;
}

impl Address for [u8; 4] {
    const ANY: Self = ANY;
    const RECVERR: (i32, i32) = (IPPROTO_IP, IP_RECVERR);
    const ORIGIN: u8 = SO_EE_ORIGIN_ICMP;

    fn named(self, port: u16, _link: Link) -> SockAddr {
        SockAddr::Inet { addr: self, port }
    }

    fn tell_pktinfo(arrival: &Arrival, control: &mut ControlList) {
        let info = PktInfo::bytes(arrival.link, arrival.local, arrival.dst);
        control.push(IPPROTO_IP, IP_PKTINFO, &info);
    }

    fn tell_ttl(arrival: &Arrival, control: &mut ControlList) {
        control.push(IPPROTO_IP, IP_TTL, &i32::from(arrival.ttl).to_ne_bytes());
    }

    fn put_offender(offender: Option<Self>, _link: Link, out: &mut [u8; EXTENDED_MAX - 16]) -> usize {
        if let Some(offender) = offender {
            out[..2].copy_from_slice(&AF_INET.to_ne_bytes());
            out[4..8].copy_from_slice(&offender);
        }
        16
    }
}

/// The `sin6_scope_id` that goes with `addr` in a packet on `link`: its link's
/// index where the address needs one, and 0 elsewhere (ipv6(7)). `lo` has no
/// link-local address, so one in a packet there is this host's own, whose link
/// is `eth0`'s (RFC 4007 section 8): the source of an answer to `::1`, for one.
pub fn scope_of(addr: &ipv6::Addr, link: Link) -> u32 {
    if ipv6::is_link_local(addr) {
        Link::Ethernet.index() as u32
    } else if ipv6::is_multicast(addr) && ipv6::group_scope(addr) <= 2 {
        link.index() as u32
    } else {
        0
    }
}

impl Address for ipv6::Addr {
    const ANY: Self = ipv6::UNSPECIFIED;
    const RECVERR: (i32, i32) = (IPPROTO_IPV6, IPV6_RECVERR);
    const ORIGIN: u8 = SO_EE_ORIGIN_ICMP6;

    fn named(self, port: u16, link: Link) -> SockAddr {
        SockAddr::Inet6 { addr: self, port, scope_id: scope_of(&self, link) }
    }

    fn tell_pktinfo(arrival: &Arrival<Self>, control: &mut ControlList) {
        control.push(IPPROTO_IPV6, IPV6_PKTINFO, &PktInfo6::bytes(arrival.link, arrival.dst));
    }

    fn tell_ttl(arrival: &Arrival<Self>, control: &mut ControlList) {
        control.push(IPPROTO_IPV6, IPV6_HOPLIMIT, &i32::from(arrival.ttl).to_ne_bytes());
    }

    fn put_offender(offender: Option<Self>, link: Link, out: &mut [u8; EXTENDED_MAX - 16]) -> usize {
        if let Some(offender) = offender {
            out[..2].copy_from_slice(&AF_INET6.to_ne_bytes());
            out[8..24].copy_from_slice(&offender);
            out[24..28].copy_from_slice(&scope_of(&offender, link).to_ne_bytes());
        }
        28
    }
}

/// How a packet came in.
#[derive(Clone, Copy)]
pub struct Arrival<A = [u8; 4]> {
    pub link: Link,
    pub dst: A,
    /// `dst`, or for a broadcast the address of the interface it arrived on.
    local: A,
    pub broadcast: bool,
    ttl: u8,
    /// CLOCK_REALTIME: seconds and nanoseconds.
    time: (i64, i64),
}

impl Arrival {
    pub fn of(ip: &Ipv4Packet) -> Self {
        let config = crate::net::config();
        let broadcast = crate::net::is_broadcast_addr_in(&config, ip.dst_ip);
        Self {
            link: ip.link,
            dst: ip.dst_ip,
            local: if broadcast { config.ip_addr } else { ip.dst_ip },
            broadcast,
            ttl: ip.ttl,
            time: crate::time::get_real_time_ns(),
        }
    }
}

impl Arrival<ipv6::Addr> {
    pub fn of_v6(ip: &Ipv6Packet) -> Self {
        Self {
            link: ip.link,
            dst: ip.dst,
            local: ip.dst,
            broadcast: false,
            ttl: ip.hop_limit,
            time: crate::time::get_real_time_ns(),
        }
    }
}

/// The control messages a socket asked for.
#[derive(Clone, Copy)]
pub struct Wants {
    timestamp: bool,
    pktinfo: bool,
    ttl: bool,
}

impl Wants {
    pub fn of(sk: &Socket) -> Self {
        sk.common.with_opts(|o| Self {
            timestamp: o.timestamp,
            pktinfo: o.pktinfo,
            ttl: o.recvttl,
        })
    }

    fn tell<A: Address>(self, arrival: &Arrival<A>, control: &mut ControlList) {
        if self.timestamp {
            // struct timeval.
            let mut time = [0; 16];
            time[..8].copy_from_slice(&arrival.time.0.to_ne_bytes());
            time[8..].copy_from_slice(&(arrival.time.1 / 1_000).to_ne_bytes());
            control.push(SOL_SOCKET, SO_TIMESTAMP, &time);
        }
        if self.pktinfo {
            A::tell_pktinfo(arrival, control);
        }
        if self.ttl {
            A::tell_ttl(arrival, control);
        }
    }
}

/// Why a queue did not take a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The receive buffer is full.
    Full,
    NoMemory,
}

/// The bytes of `parts`, joined.
fn copy(parts: &[&[u8]]) -> Result<Vec<u8>, Refused> {
    let mut data = Vec::new();
    data.try_reserve_exact(parts.iter().map(|part| part.len()).sum())
        .map_err(|_| Refused::NoMemory)?;
    for part in parts {
        data.extend_from_slice(part);
    }
    Ok(data)
}

/// Copy `data` to the message as far as it fits, flagging what does not.
fn give(data: &[u8], msg: &mut RecvMsg) -> Result<usize, i32> {
    let n = data.len().min(msg.cap);
    msg.data.try_reserve(n).map_err(|_| ENOMEM)?;
    msg.data.extend_from_slice(&data[..n]);
    if n < data.len() {
        msg.out_flags |= MSG_TRUNC;
    }
    Ok(n)
}

struct Packet<A> {
    src: (A, u16),
    arrival: Arrival<A>,
    data: Vec<u8>,
}

/// Received packets, in order. A queue admits packets until what it holds,
/// with each packet's overhead, exceeds the receive buffer.
pub struct PacketQueue<A = [u8; 4]> {
    packets: VecDeque<Packet<A>>,
    bytes: usize,
}

impl<A: Address> PacketQueue<A> {
    const OVERHEAD: usize = core::mem::size_of::<Packet<A>>();

    pub const fn new() -> Self {
        Self { packets: VecDeque::new(), bytes: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
    }

    /// Queue a packet from `src` whose bytes are `parts`, joined.
    pub fn push_back(
        &mut self,
        limit: usize,
        arrival: &Arrival<A>,
        src: (A, u16),
        parts: &[&[u8]],
    ) -> Result<(), Refused> {
        if self.bytes > limit {
            return Err(Refused::Full);
        }
        let data = copy(parts)?;
        self.packets.try_reserve(1).map_err(|_| Refused::NoMemory)?;
        self.bytes += data.len() + Self::OVERHEAD;
        self.packets.push_back(Packet { src, arrival: *arrival, data });
        Ok(())
    }

    /// Give the oldest packet to a receive, and forget it unless the receive
    /// only peeks.
    pub fn take(&mut self, msg: &mut RecvMsg, wants: Wants) -> Option<Result<usize, i32>> {
        let packet = self.packets.front()?;
        let len = packet.data.len();
        let n = match give(&packet.data, msg) {
            Ok(n) => n,
            Err(errno) => return Some(Err(errno)),
        };
        msg.from = Some(packet.src.0.named(packet.src.1, packet.arrival.link));
        wants.tell(&packet.arrival, &mut msg.control);
        if msg.flags & MSG_PEEK == 0 {
            self.packets.pop_front();
            self.bytes -= len + Self::OVERHEAD;
        }
        Some(Ok(if msg.flags & MSG_TRUNC != 0 { len } else { n }))
    }

    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    pub fn count(&self, data: &[u8]) -> usize {
        self.packets.iter().filter(|packet| packet.data == data).count()
    }
}

/// An error about a packet this socket sent.
struct QueuedError<A> {
    cause: Cause,
    /// Who reported it, unless this host found it.
    offender: Option<A>,
    arrival: Arrival<A>,
    /// Where the packet was going.
    to: (A, u16),
    /// What the report quotes of the packet's payload.
    data: Vec<u8>,
}

/// ip(7)'s error queue, under IP_RECVERR or IPV6_RECVERR: what MSG_ERRQUEUE receives. Bounded
/// as `PacketQueue` is, and apart from it.
pub struct ErrorQueue<A = [u8; 4]> {
    errors: VecDeque<QueuedError<A>>,
    bytes: usize,
}

impl<A: Address> ErrorQueue<A> {
    const OVERHEAD: usize = core::mem::size_of::<QueuedError<A>>();

    pub const fn new() -> Self {
        Self { errors: VecDeque::new(), bytes: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn clear(&mut self) {
        self.errors.clear();
        self.bytes = 0;
    }

    fn push(&mut self, limit: usize, report: &Report<A>) -> Result<(), Refused> {
        if self.bytes > limit {
            return Err(Refused::Full);
        }
        let data = copy(&[report.payload])?;
        self.errors.try_reserve(1).map_err(|_| Refused::NoMemory)?;
        self.bytes += data.len() + Self::OVERHEAD;
        self.errors.push_back(QueuedError {
            cause: report.cause,
            offender: report.offender,
            // The report was not sent to an address the socket uses.
            arrival: Arrival { local: A::ANY, ..*report.arrival },
            to: report.to,
            data,
        });
        Ok(())
    }

    /// recv(2) with MSG_ERRQUEUE: the oldest error, or EAGAIN at once. The
    /// socket's pending error becomes the next one's, if one is queued that no
    /// send returned.
    pub fn take(&mut self, sk: &Socket, msg: &mut RecvMsg, wants: Wants) -> Result<usize, i32> {
        let error = self.errors.front().ok_or(EAGAIN)?;
        // Only a report arrived, from an interface and with a TTL.
        let arrived = error.offender.is_some();
        let wants = Wants { pktinfo: wants.pktinfo && arrived, ttl: wants.ttl && arrived, ..wants };
        let n = give(&error.data, msg)?;
        msg.out_flags |= MSG_ERRQUEUE;
        msg.from = Some(error.to.0.named(error.to.1, error.arrival.link));
        wants.tell(&error.arrival, &mut msg.control);
        let (extended, len) = error.extended();
        msg.control.push(A::RECVERR.0, A::RECVERR.1, &extended[..len]);
        if let Some(error) = self.errors.pop_front() {
            self.bytes -= error.data.len() + Self::OVERHEAD;
        }
        let next = self.errors.front().filter(|next| next.offender.is_some());
        sk.common.set_error(next.map_or(0, |next| next.cause.errno));
        Ok(n)
    }
}

impl<A: Address> QueuedError<A> {
    /// ip(7)'s struct sock_extended_err, and the offender's socket address
    /// where SO_EE_OFFENDER finds it, with their length.
    fn extended(&self) -> ([u8; EXTENDED_MAX], usize) {
        let mut bytes = [0; EXTENDED_MAX];
        let origin = if self.offender.is_some() { A::ORIGIN } else { SO_EE_ORIGIN_LOCAL };
        bytes[..4].copy_from_slice(&self.cause.errno.to_ne_bytes());
        bytes[4..7].copy_from_slice(&[origin, self.cause.kind, self.cause.code]);
        bytes[8..12].copy_from_slice(&self.cause.mtu.to_ne_bytes());
        let mut offender = [0; EXTENDED_MAX - 16];
        let len = A::put_offender(self.offender, self.arrival.link, &mut offender);
        bytes[16..].copy_from_slice(&offender);
        (bytes, 16 + len)
    }
}

/// An error about a packet one of this host's sockets sent.
pub struct Report<'a, A = [u8; 4]> {
    pub cause: Cause,
    /// Who reported it by ICMP, unless this host found it. The send returns the
    /// latter.
    pub offender: Option<A>,
    pub arrival: &'a Arrival<A>,
    pub to: (A, u16),
    pub payload: &'a [u8],
}

impl<A: Address> Report<'_, A> {
    /// Tell the socket that sent the packet. With IP_RECVERR each error is
    /// queued and pending; without it, only a hard error on a connected socket
    /// is pending (udp(7), raw(7)). Returns whether there is something to wake
    /// it for.
    pub fn tell(&self, sk: &Socket, errors: &mut ErrorQueue<A>, connected: bool) -> bool {
        let (recverr, rcvbuf) = sk.common.with_opts(|o| (o.recverr, o.rcvbuf));
        if recverr {
            // One that does not fit is still the socket's pending error.
            let _ = errors.push(rcvbuf, self);
        } else if !(connected && self.cause.hard) {
            return false;
        }
        if self.offender.is_some() {
            sk.common.set_error(self.cause.errno);
        }
        true
    }
}

/// A send to `to` fails with EMSGSIZE: the socket's IP_MTU_DISCOVER mode
/// refuses to fragment it, and it is over the MTU the report carries: the
/// path's for DO, the interface's for PROBE. `tell` gives the report of that
/// to the socket.
pub fn too_big(sk: &Socket, to: ([u8; 4], u16), tell: impl FnOnce(&Report) -> bool) {
    let mode = sk.common.with_opts(|o| o.pmtudisc);
    let mtu = crate::net::path_mtu(to.0, mode);
    let arrival = Arrival {
        link: Link::Ethernet,
        dst: ANY,
        local: ANY,
        broadcast: false,
        ttl: 0,
        time: crate::time::get_real_time_ns(),
    };
    let cause = Cause { kind: 0, code: 0, errno: EMSGSIZE, hard: false, mtu };
    if tell(&Report { cause, offender: None, arrival: &arrival, to, payload: &[] }) {
        sk.common.notify();
    }
}

/// Whether the socket takes packets from `link` (SO_BINDTODEVICE, socket(7)).
pub fn takes_from(sk: &Socket, link: Link) -> bool {
    sk.common.device().is_none_or(|device| device == link)
}

/// The address to send from to `dst`, for a socket at `local` (0.0.0.0 while
/// unbound) and a send with `flags` and IP_PKTINFO `info`.
///
/// EACCES for a broadcast without SO_BROADCAST, ENETUNREACH when the route
/// does not leave by the interface the socket or the send names, or `info`
/// names an address this host does not have, and EINVAL when a loopback
/// address would leave the host.
pub fn source_for(
    config: &NetConfig,
    sk: &Socket,
    dst: [u8; 4],
    local: [u8; 4],
    flags: u32,
    info: Option<&PktInfo>,
) -> Result<[u8; 4], i32> {
    let to_self = crate::net::is_local_addr_in(config, dst);
    let broadcast = crate::net::is_broadcast_addr_in(config, dst);
    if flags & MSG_DONTROUTE != 0
        && !to_self
        && !broadcast
        && !crate::net::on_link_in(config, dst)
    {
        return Err(ENETUNREACH);
    }
    if broadcast && !sk.common.broadcast() {
        return Err(EACCES);
    }
    for device in [sk.common.device(), info.and_then(|info| info.link)] {
        if !crate::net::leaves_by_in(config, dst, device) {
            return Err(ENETUNREACH);
        }
    }
    let source = match info.and_then(|info| info.source) {
        Some(source) if !crate::net::is_local_addr_in(config, source) => return Err(ENETUNREACH),
        Some(source) => source,
        None if local != ANY => local,
        None => crate::net::source_ip_in(config, dst),
    };
    if source[0] == 127 && !to_self {
        return Err(EINVAL);
    }
    Ok(source)
}

/// poll(2)'s events for a datagram socket. An error waiting in the error queue
/// is POLLERR even once the pending error was taken.
pub fn poll_bits(sk: &Socket, readable: bool, writable: bool, errors: bool) -> u16 {
    let (shut_rd, shut_wr) = (sk.common.shut_rd(), sk.common.shut_wr());
    let mut bits = if writable { POLLOUT } else { 0 };
    if readable || shut_rd {
        bits |= POLLIN;
    }
    if shut_rd {
        bits |= POLLRDHUP;
    }
    if errors || sk.common.peek_error() != 0 {
        bits |= POLLERR;
    }
    if shut_rd && shut_wr {
        bits |= POLLHUP;
    }
    bits
}
