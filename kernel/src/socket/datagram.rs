//! What UDP and ICMP sockets share: received packets with what their control
//! messages tell, ip(7)'s error queue, and where a send may go. An IPv6 socket
//! may hold packets of both versions (ipv6(7)), so the queues keep an `Ip`, and
//! the socket's family says how an address is named.
//!
//! The queues are part of a socket's state, under its protocol's lock. What
//! takes an interface-table lock (`Arrival::of`) runs before that lock.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::addr::SockAddr;
use super::addr6::Way;
use super::control::{ControlList, PktInfo, PktInfo6};
use super::object::{RecvMsg, Socket};
use super::opts::{
    IPPROTO_IP, IPPROTO_IPV6, IPV6_HOPLIMIT, IPV6_PATHMTU, IPV6_PKTINFO, IPV6_RECVERR,
    IPV6_RECVPATHMTU, IPV6_TCLASS, IP_PKTINFO, IP_RECVERR, IP_RECVOPTS, IP_RETOPTS, IP_TOS, IP_TTL,
    SOL_SOCKET, SO_TIMESTAMP, SO_TIMESTAMPNS, Stamp,
};
use crate::net::icmp::Cause;
use crate::net::inet6;
use crate::net::interface::{Link, Wish};
use crate::net::ip::Ip;
use crate::net::ip_options::Options;
use crate::net::ipv4::{is_multicast, Fields, Ipv4Packet};
use crate::net::ipv6::{self, Ipv6Packet, Marks};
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

/// The `sin6_scope_id` that goes with `addr` in a packet on `link`: its link's
/// index where the address needs one, and 0 elsewhere (ipv6(7)). `lo` has no
/// link-local address, so one in a packet there is this host's own, of another link
/// (RFC 4007 section 8): the source of an answer to `::1`, for one.
pub fn scope_of(addr: &ipv6::Addr, link: Link) -> u32 {
    if ipv6::is_link_local(addr) {
        let own = || crate::net::inet6::link_of(addr).unwrap_or_else(crate::net::inet6::usual);
        (if link == Link::Loopback { own() } else { link }).index() as u32
    } else if ipv6::is_multicast(addr) && ipv6::group_scope(addr) <= 2 {
        link.index() as u32
    } else {
        0
    }
}

/// The socket address of `addr` for a socket of the family `v6` says, in a
/// packet on `link`. An IPv4 address is IPv4-mapped to an IPv6 socket.
pub fn named(v6: bool, addr: Ip, port: u16, link: Link) -> SockAddr {
    if v6 {
        let addr = addr.as_v6();
        SockAddr::Inet6 { addr, port, scope_id: scope_of(&addr, link) }
    } else {
        SockAddr::Inet { addr: addr.v4_part(), port }
    }
}

/// RFC 3542 section 11's struct ip6_mtuinfo: a struct sockaddr_in6 and the MTU
/// of the path to it, which begins at `link`.
pub fn mtu_info(addr: &ipv6::Addr, port: u16, link: Link, mtu: u32) -> [u8; 32] {
    let mut info = [0; 32];
    info[..2].copy_from_slice(&AF_INET6.to_ne_bytes());
    info[2..4].copy_from_slice(&port.to_be_bytes());
    info[8..24].copy_from_slice(addr);
    info[24..28].copy_from_slice(&scope_of(addr, link).to_ne_bytes());
    info[28..].copy_from_slice(&mtu.to_ne_bytes());
    info
}

/// How a packet came in.
#[derive(Clone, Copy)]
pub struct Arrival {
    note: Note,
    /// Sent to a broadcast address or a multicast group, whose packets go to
    /// each socket bound to receive them.
    pub to_many: bool,
    /// An IPv4 packet's, with this host in their records.
    options: Options,
}

/// What a queue keeps of that, for each packet.
#[derive(Clone, Copy)]
pub struct Note {
    pub link: Link,
    /// The port of who sent a queued packet, here because there is room for it.
    port: u16,
    pub dst: Ip,
    /// Of an IPv4 packet: `dst`, or for a broadcast the address of the
    /// interface it arrived on.
    local: [u8; 4],
    /// The TTL or the hop limit.
    ttl: u8,
    traffic_class: u8,
    /// The length of its options.
    options: u8,
    /// CLOCK_REALTIME, in nanoseconds.
    time: u64,
}

pub(super) fn now() -> u64 {
    let (seconds, nanos) = crate::time::get_real_time_ns();
    seconds as u64 * 1_000_000_000 + nanos as u64
}

impl core::ops::Deref for Arrival {
    type Target = Note;

    fn deref(&self) -> &Note {
        &self.note
    }
}

impl Arrival {
    pub fn of(ip: &Ipv4Packet) -> Self {
        let to_many = is_multicast(ip.dst_ip) || crate::net::with_config(|cfg| cfg.is_broadcast(ip.dst_ip));
        let options = ip.options().unwrap_or(Options::NONE);
        let note = Note {
            link: ip.link,
            port: 0,
            dst: ip.dst_ip.into(),
            local: match ip.link {
                _ if !to_many => ip.dst_ip,
                Link::Loopback => [127, 0, 0, 1],
                link => crate::net::with_config(|cfg| cfg.speaks_as(link)),
            },
            ttl: ip.ttl,
            traffic_class: ip.tos,
            options: options.len() as u8,
            time: now(),
        };
        Self { note, to_many, options }
    }

    pub fn of_v6(ip: &Ipv6Packet) -> Self {
        let note = Note {
            link: ip.link,
            port: 0,
            dst: ip.dst.into(),
            local: ANY,
            ttl: ip.marks.hop_limit,
            traffic_class: ip.marks.traffic_class,
            options: 0,
            time: now(),
        };
        Self { note, to_many: ipv6::is_multicast(&ip.dst), options: Options::NONE }
    }
}

impl Stamp {
    /// Add the message of a packet that came at `time`, CLOCK_REALTIME in
    /// nanoseconds: a struct timeval or a struct timespec.
    pub fn tell(self, time: u64, control: &mut ControlList) {
        const SECOND: u64 = 1_000_000_000;
        let (kind, part) = match self {
            Self::Micros => (SO_TIMESTAMP, time % SECOND / 1_000),
            Self::Nanos => (SO_TIMESTAMPNS, time % SECOND),
        };
        let mut data = [0; 16];
        data[..8].copy_from_slice(&(time / SECOND).to_ne_bytes());
        data[8..].copy_from_slice(&part.to_ne_bytes());
        control.push(SOL_SOCKET, kind, &data);
    }
}

/// The control messages a socket asked for.
#[derive(Clone, Copy)]
pub struct Wants {
    /// The socket is an IPv6 one. It is told what its IPv4 options ask of an
    /// IPv4 packet, too.
    v6: bool,
    stamp: Option<Stamp>,
    pktinfo: bool,
    ttl: bool,
    tos: bool,
    recvopts: bool,
    retopts: bool,
    pktinfo6: bool,
    hop_limit: bool,
    traffic_class: bool,
}

impl Wants {
    pub fn of(sk: &Socket) -> Self {
        let v6 = sk.family == AF_INET6;
        sk.common.with_opts(|o| Self {
            v6,
            stamp: o.stamp,
            pktinfo: o.pktinfo,
            ttl: o.recvttl,
            tos: o.recvtos,
            recvopts: o.recvopts,
            retopts: o.retopts,
            pktinfo6: v6 && o.pktinfo6,
            hop_limit: v6 && o.recvhops,
            traffic_class: v6 && o.recvtclass,
        })
    }

    /// The messages about an error this host found: no packet arrived.
    fn without_packet(self) -> Self {
        Self { v6: self.v6, stamp: self.stamp, ..Self::NONE }
    }

    const NONE: Self = Self {
        v6: false,
        stamp: None,
        pktinfo: false,
        ttl: false,
        tos: false,
        recvopts: false,
        retopts: false,
        pktinfo6: false,
        hop_limit: false,
        traffic_class: false,
    };

    fn tell(self, arrival: &Note, options: Options, control: &mut ControlList) {
        if let Some(stamp) = self.stamp {
            stamp.tell(arrival.time, control);
        }
        // An IPv4 packet's address is IPv4-mapped here (RFC 3542 section 6).
        if self.pktinfo6 {
            let info = PktInfo6::bytes(arrival.link, arrival.dst.as_v6());
            control.push(IPPROTO_IPV6, IPV6_PKTINFO, &info);
        }
        let ttl = i32::from(arrival.ttl).to_ne_bytes();
        if arrival.dst.is_v4() {
            if self.pktinfo {
                let info = PktInfo::bytes(arrival.link, arrival.local, arrival.dst.v4_part());
                control.push(IPPROTO_IP, IP_PKTINFO, &info);
            }
            if self.ttl {
                control.push(IPPROTO_IP, IP_TTL, &ttl);
            }
            if self.tos {
                control.push(IPPROTO_IP, IP_TOS, &[arrival.traffic_class]);
            }
            if !options.is_empty() {
                if self.recvopts {
                    control.push(IPPROTO_IP, IP_RECVOPTS, options.bytes());
                }
                if self.retopts {
                    control.push(IPPROTO_IP, IP_RETOPTS, options.returned().bytes());
                }
            }
            return;
        }
        if self.hop_limit {
            control.push(IPPROTO_IPV6, IPV6_HOPLIMIT, &ttl);
        }
        if self.traffic_class {
            let class = i32::from(arrival.traffic_class).to_ne_bytes();
            control.push(IPPROTO_IPV6, IPV6_TCLASS, &class);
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

/// The bytes of `parts`, joined. The vector is exactly as long, so boxing it
/// allocates nothing.
fn copy(parts: &[&[u8]]) -> Result<Box<[u8]>, Refused> {
    let mut data = Vec::new();
    data.try_reserve_exact(parts.iter().map(|part| part.len()).sum())
        .map_err(|_| Refused::NoMemory)?;
    for part in parts {
        data.extend_from_slice(part);
    }
    Ok(data.into_boxed_slice())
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

struct Packet {
    src: Ip,
    arrival: Note,
    /// Its bytes, and its options behind them.
    data: Box<[u8]>,
}

/// What a receive gives.
enum Item {
    Packet(Packet),
    /// Where a packet did not fit and the path's MTU, for a socket with
    /// IPV6_RECVPATHMTU. `link` is of use for a link-local address alone.
    Path { to: (Ip, u16), link: Link, mtu: u32 },
}

/// The most notices of paths that one queue has. The oldest makes room.
const PATHS: usize = 32;

/// Received packets and notices of paths, in order. A queue admits packets
/// until what it holds, with each packet's overhead, exceeds the receive
/// buffer.
pub struct PacketQueue {
    items: VecDeque<Item>,
    /// How many of them are notices.
    paths: usize,
    bytes: usize,
    /// How many packets found no room.
    drops: u32,
}

impl PacketQueue {
    const OVERHEAD: usize = core::mem::size_of::<Packet>();

    pub const fn new() -> Self {
        Self { items: VecDeque::new(), paths: 0, bytes: 0, drops: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn drops(&self) -> u32 {
        self.drops
    }

    pub fn clear(&mut self) {
        self.items.clear();
        (self.paths, self.bytes) = (0, 0);
    }

    /// Queue for `sk` that a packet to `to` by `link` did not fit, and what does. It is
    /// the one notice about that address, behind what came before it. False
    /// when the socket did not ask, or there is no memory for it.
    pub fn push_path(&mut self, sk: &Socket, to: (Ip, u16), link: Link, mtu: u32) -> bool {
        if to.0.is_v4() || !sk.common.with_opts(|o| o.recvpathmtu) {
            return false;
        }
        if self.paths != 0 {
            let of = |addr: Option<Ip>| move |item: &Item| matches!(item, Item::Path { to, .. } if addr.is_none_or(|addr| addr == to.0));
            let same = self.items.iter().position(of(Some(to.0)));
            let old = same.or_else(|| self.items.iter().position(of(None)).filter(|_| self.paths == PATHS));
            if let Some(at) = old {
                self.items.remove(at);
                self.paths -= 1;
            }
        }
        if self.items.try_reserve(1).is_err() {
            return false;
        }
        self.items.push_back(Item::Path { to, link, mtu });
        self.paths += 1;
        true
    }

    /// Forget the notices of paths.
    pub fn forget_paths(&mut self) {
        self.items.retain(|item| matches!(item, Item::Packet(_)));
        self.paths = 0;
    }

    /// Queue a packet from `src` whose bytes are the at most two `parts`, joined.
    pub fn push_back(
        &mut self,
        limit: usize,
        arrival: &Arrival,
        src: (Ip, u16),
        parts: &[&[u8]],
    ) -> Result<(), Refused> {
        let result = self.admit(limit, arrival, src, parts);
        if result.is_err() {
            self.drops = self.drops.wrapping_add(1);
        }
        result
    }

    fn admit(&mut self, limit: usize, arrival: &Arrival, src: (Ip, u16), parts: &[&[u8]]) -> Result<(), Refused> {
        if self.bytes > limit {
            return Err(Refused::Full);
        }
        let mut all: [&[u8]; 3] = [&[], &[], arrival.options.bytes()];
        all[..parts.len()].copy_from_slice(parts);
        let data = copy(&all)?;
        self.items.try_reserve(1).map_err(|_| Refused::NoMemory)?;
        self.bytes += data.len() + Self::OVERHEAD;
        self.items.push_back(Item::Packet(Packet { src: src.0, arrival: Note { port: src.1, ..arrival.note }, data }));
        Ok(())
    }

    /// Give the oldest packet or notice to a receive, and forget it unless the
    /// receive only peeks. A notice is no data and an IPV6_PATHMTU message (RFC
    /// 3542 section 11.3).
    pub fn take(&mut self, msg: &mut RecvMsg, wants: Wants) -> Option<Result<usize, i32>> {
        let packet = match self.items.front()? {
            Item::Packet(packet) => packet,
            &Item::Path { to: (addr, port), link, mtu } => {
                msg.control.push(IPPROTO_IPV6, IPV6_PATHMTU, &mtu_info(&addr.as_v6(), port, link, mtu));
                if msg.flags & MSG_PEEK == 0 {
                    self.items.pop_front();
                    self.paths -= 1;
                }
                return Some(Ok(0));
            }
        };
        let kept = packet.data.len();
        let len = kept - usize::from(packet.arrival.options);
        let (data, options) = packet.data.split_at(len);
        let n = match give(data, msg) {
            Ok(n) => n,
            Err(errno) => return Some(Err(errno)),
        };
        msg.from = Some(named(wants.v6, packet.src, packet.arrival.port, packet.arrival.link));
        wants.tell(&packet.arrival, Options::received(options).unwrap_or(Options::NONE), &mut msg.control);
        if msg.flags & MSG_PEEK == 0 {
            self.items.pop_front();
            self.bytes -= kept + Self::OVERHEAD;
        }
        Some(Ok(if msg.flags & MSG_TRUNC != 0 { len } else { n }))
    }

    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    pub fn count(&self, data: &[u8]) -> usize {
        self.items.iter().filter(|item| matches!(item, Item::Packet(packet) if *packet.data == *data)).count()
    }
}

/// An error about a packet this socket sent.
struct QueuedError {
    cause: Cause,
    /// Who reported it, unless this host found it.
    offender: Option<Ip>,
    arrival: Note,
    /// Where the packet was going.
    to: (Ip, u16),
    /// What the report quotes of the packet's payload.
    data: Box<[u8]>,
}

/// ip(7)'s error queue, under IP_RECVERR or IPV6_RECVERR: what MSG_ERRQUEUE receives. Bounded
/// as `PacketQueue` is, and apart from it.
pub struct ErrorQueue {
    errors: VecDeque<QueuedError>,
    bytes: usize,
}

impl ErrorQueue {
    const OVERHEAD: usize = core::mem::size_of::<QueuedError>();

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

    fn push(&mut self, limit: usize, report: &Report) -> Result<(), Refused> {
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
            arrival: Note { local: ANY, ..report.arrival.note },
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
        let wants = if error.offender.is_some() { wants } else { wants.without_packet() };
        let n = give(&error.data, msg)?;
        msg.out_flags |= MSG_ERRQUEUE;
        msg.from = Some(named(wants.v6, error.to.0, error.to.1, error.arrival.link));
        wants.tell(&error.arrival, Options::NONE, &mut msg.control);
        let (extended, len) = error.extended(wants.v6);
        let (level, kind) = if wants.v6 { (IPPROTO_IPV6, IPV6_RECVERR) } else { (IPPROTO_IP, IP_RECVERR) };
        msg.control.push(level, kind, &extended[..len]);
        if let Some(error) = self.errors.pop_front() {
            self.bytes -= error.data.len() + Self::OVERHEAD;
        }
        let next = self.errors.front().filter(|next| next.offender.is_some());
        sk.common.set_error(next.map_or(0, |next| next.cause.errno));
        Ok(n)
    }
}

impl QueuedError {
    /// ip(7)'s struct sock_extended_err, and the offender's socket address
    /// where SO_EE_OFFENDER finds it, with their length: a struct sockaddr_in6
    /// for an IPv6 socket.
    fn extended(&self, v6: bool) -> ([u8; EXTENDED_MAX], usize) {
        let mut bytes = [0; EXTENDED_MAX];
        let origin = match self.offender {
            None => SO_EE_ORIGIN_LOCAL,
            Some(offender) if offender.is_v4() => SO_EE_ORIGIN_ICMP,
            Some(_) => SO_EE_ORIGIN_ICMP6,
        };
        bytes[..4].copy_from_slice(&self.cause.errno.to_ne_bytes());
        bytes[4..7].copy_from_slice(&[origin, self.cause.kind, self.cause.code]);
        bytes[8..12].copy_from_slice(&self.cause.mtu.to_ne_bytes());
        let name = &mut bytes[16..];
        if let Some(offender) = self.offender {
            if v6 {
                let offender = offender.as_v6();
                let scope = scope_of(&offender, self.arrival.link);
                name[..2].copy_from_slice(&AF_INET6.to_ne_bytes());
                name[8..24].copy_from_slice(&offender);
                name[24..28].copy_from_slice(&scope.to_ne_bytes());
            } else {
                name[..2].copy_from_slice(&AF_INET.to_ne_bytes());
                name[4..8].copy_from_slice(&offender.v4_part());
            }
        }
        (bytes, if v6 { EXTENDED_MAX } else { 32 })
    }
}

/// An error about a packet one of this host's sockets sent.
pub struct Report<'a> {
    pub cause: Cause,
    /// Who reported it by ICMP, unless this host found it. The send returns the
    /// latter.
    pub offender: Option<Ip>,
    pub arrival: &'a Arrival,
    pub to: (Ip, u16),
    pub payload: &'a [u8],
}

impl Report<'_> {
    /// Tell the socket that sent the packet. With IP_RECVERR or IPV6_RECVERR
    /// each error is queued and pending; without it, only a hard error on a
    /// connected socket is pending (udp(7), raw(7)). IPV6_RECVPATHMTU adds a
    /// notice to `rx` for one that this host found; one that came by ICMPv6 is
    /// for more sockets than this (`paths6.rs`). Returns whether there is
    /// something to wake it for.
    pub fn tell(&self, sk: &Socket, errors: &mut ErrorQueue, rx: &mut PacketQueue, connected: bool) -> bool {
        let v4 = self.to.0.is_v4();
        let (recverr, rcvbuf) = sk.common.with_opts(|o| {
            // An IPv6 socket's packets over IPv4 are under either option.
            (sk.family == AF_INET6 && o.recverr6 || v4 && o.recverr, o.rcvbuf)
        });
        let path = self.offender.is_none()
            && self.cause.errno == EMSGSIZE
            && rx.push_path(sk, self.to, self.arrival.note.link, self.cause.mtu);
        if recverr {
            // One that does not fit is still the socket's pending error.
            let _ = errors.push(rcvbuf, self);
        } else if !(connected && self.cause.hard) {
            return path;
        }
        if self.offender.is_some() {
            sk.common.set_error(self.cause.errno);
        }
        true
    }
}

/// Whether `sk` has neither IP_RECVERR nor IPV6_RECVERR any more: turning one
/// off forgets the errors queued (`ProtoOps::option_set`).
pub fn forgets_errors(sk: &Socket, level: i32, name: i32) -> bool {
    matches!((level, name), (IPPROTO_IP, IP_RECVERR) | (IPPROTO_IPV6, IPV6_RECVERR))
        && sk.common.with_opts(|o| !o.recverr && !o.recverr6)
}

/// Whether `sk` has no IPV6_RECVPATHMTU any more: turning it off forgets the
/// notices queued (`ProtoOps::option_set`).
pub fn forgets_paths(sk: &Socket, level: i32, name: i32) -> bool {
    (level, name) == (IPPROTO_IPV6, IPV6_RECVPATHMTU) && sk.common.with_opts(|o| !o.recvpathmtu)
}

/// A send that goes `way`, to `port` there, fails with EMSGSIZE: the socket's
/// IP_MTU_DISCOVER or IPV6_MTU_DISCOVER mode refuses to fragment it, and it is over the
/// MTU the report carries: the path's for DO, the interface's for PROBE. `tell` gives
/// the report of that to the socket.
pub fn too_big(sk: &Socket, way: &Way, port: u16, tell: impl FnOnce(&Report) -> bool) {
    let (&Way { src, dst, wish }, to) = (way, (way.dst, port));
    let (link, mtu) = match dst.as_v4() {
        // An IPv4 address needs no link beside it.
        Some(dst) => {
            let mode = sk.common.with_opts(|o| o.pmtudisc);
            (Link::FIRST, crate::net::path_mtu(src.v4_part(), dst, wish, mode))
        }
        None => {
            let (src, dst, fit) = (src.as_v6(), dst.as_v6(), sk.common.with_opts(|o| o.fit()));
            (inet6::way(Some(&src), &dst, wish), inet6::path_mtu(Some(&src), &dst, wish, fit))
        }
    };
    let note = Note {
        link,
        port: 0,
        dst: Ip::ANY_V4,
        local: ANY,
        ttl: 0,
        traffic_class: 0,
        options: 0,
        time: now(),
    };
    let arrival = Arrival { note, to_many: false, options: Options::NONE };
    let cause = Cause { kind: 0, code: 0, errno: EMSGSIZE, hard: false, mtu };
    if tell(&Report { cause, offender: None, arrival: &arrival, to, payload: &[] }) {
        sk.common.notify();
    }
}

/// Whether the socket takes packets from `link` (SO_BINDTODEVICE, socket(7)).
pub fn takes_from(sk: &Socket, link: Link) -> bool {
    sk.common.device().is_none_or(|device| device == link)
}

/// Whether the socket receives the packet that `arrival` tells of, as far as its
/// options go: with IP_MULTICAST_ALL off, one to a group only if it joined.
pub fn hears(sk: &Socket, arrival: &Arrival) -> bool {
    let joined = |group| {
        sk.common.with_opts(|o| o.multicast_all4) || sk.common.groups4.has(arrival.link, group)
    };
    takes_from(sk, arrival.link)
        && arrival.dst.as_v4().is_none_or(|dst| !is_multicast(dst) || joined(dst))
}

/// What a send with `flags` wishes of its way, beside the interface `by`.
pub fn wish_by(sk: &Socket, by: Option<Link>, flags: u32) -> Wish {
    sk.common.with_opts(|o| Wish { by, near: flags & MSG_DONTROUTE != 0 || o.dontroute, ..o.wish() })
}

/// What a send with `flags` to the IPv4 address `dst` wishes of its way: the socket's
/// interface, or the one that the send names.
pub fn wish(sk: &Socket, dst: [u8; 4], named: Option<Link>, flags: u32) -> Wish {
    let set = || sk.common.with_opts(|o| o.multicast_if4.map(|(link, _)| link));
    let by = sk.common.device().or(named).or_else(|| if is_multicast(dst) { set() } else { None });
    wish_by(sk, by, flags)
}

/// What an IPv4 packet leaves a socket with, beyond where it goes.
pub struct Sending {
    marks: Marks,
    options: Options,
    loops: bool,
    /// IP_MTU_DISCOVER.
    pub mode: u8,
}

impl Sending {
    pub fn of(sk: &Socket, marks: Marks) -> Self {
        sk.common.with_opts(|o| Self {
            marks,
            options: o.options,
            loops: o.multicast_loop4,
            mode: o.pmtudisc,
        })
    }

    pub fn fields(&self) -> Fields<'_> {
        Fields { options: &self.options, loops: self.loops, ..self.marks.into() }
    }
}

/// The address to send from to `dst`, and what the packet wishes of its way, for a
/// socket at `local` (0.0.0.0 while unbound) and a send with `flags` and IP_PKTINFO
/// `info`.
///
/// EACCES for a broadcast without SO_BROADCAST, ENETUNREACH when the route
/// does not leave by the interface the socket or the send names, or `info`
/// names an address this host does not have, and EINVAL when a loopback
/// address would leave the host.
pub fn source_for(
    sk: &Socket,
    dst: [u8; 4],
    local: [u8; 4],
    flags: u32,
    info: Option<&PktInfo>,
) -> Result<([u8; 4], Wish), i32> {
    // With a source route, the way is the one to its first address.
    let dst = sk.common.with_opts(|o| o.options.first_hop(dst));
    let group = is_multicast(dst);
    let named = info.and_then(|info| info.link);
    let wish = wish(sk, dst, named, flags);
    let set = if group { sk.common.with_opts(|o| o.multicast_if4) } else { None };
    let broadcasts = sk.common.broadcast();
    let given = info.and_then(|info| info.source);
    let source = crate::net::with_config(|config| {
        // A socket bound to an address of many hosts sends from its own.
        let own = local != ANY && !is_multicast(local) && !config.is_broadcast(local);
        let asked = given.or(own.then_some(local));
        let way = config.way(asked.unwrap_or(ANY), dst, wish);
        if wish.near && way.is_none() {
            return Err(ENETUNREACH);
        }
        if !broadcasts && config.is_broadcast(dst) {
            return Err(EACCES);
        }
        // Without a way that somebody named, output says that there is none.
        if named.is_some() && named != wish.by || way.is_none() && (group || wish.by.is_some()) {
            return Err(ENETUNREACH);
        }
        let set = way.and_then(|way| set.filter(|(at, addr)| *at == way.link && *addr != ANY));
        if given.is_some_and(|source| !config.is_local(source)) {
            return Err(ENETUNREACH);
        }
        let first = || way.map_or(config.ip_addr, |way| way.source);
        let source = asked.or(set.map(|(_, addr)| addr)).unwrap_or_else(first);
        if source[0] == 127 && !config.is_local(dst) && !group {
            return Err(EINVAL);
        }
        Ok(source)
    })?;
    Ok((source, wish))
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
