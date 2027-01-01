//! Socket options: the SOL_SOCKET options the protocols share, tcp(7)'s
//! TCP_NODELAY, TCP_MAXSEG, and keepalive times, and ip(7)'s IP_TTL, IP_TOS, IP_RECVERR,
//! IP_MTU_DISCOVER, and IP_MTU for IPv4 sockets and IP_OPTIONS, IP_PKTINFO,
//! IP_RECVTTL, IP_RECVTOS, IP_RECVOPTS, IP_RETOPTS, and the multicast ones for
//! IPv4 datagram ones, and ipv6(7)'s hop limits, IPV6_RECVERR,
//! IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT, IPV6_V6ONLY, IPV6_MULTICAST_IF, and
//! IPV6_MULTICAST_LOOP, IPV6_MTU_DISCOVER, and IPV6_MTU, and RFC 3542's
//! IPV6_PKTINFO, IPV6_TCLASS, IPV6_RECVTCLASS, IPV6_DONTFRAG, IPV6_RECVPATHMTU,
//! and IPV6_PATHMTU for IPv6 ones, with IPV6_JOIN_GROUP and IPV6_LEAVE_GROUP.
//! IP_TRANSPARENT and IPV6_TRANSPARENT are one option by two names.
//! A raw IPv6 socket has IPV6_CHECKSUM and ICMP6_FILTER itself (`icmp6.rs`).
//! TCP keeps the options about fragments but sizes its segments to its own path
//! MTU, with Don't Fragment set on each IPv4 segment.
//!
//! An IPv6 UDP or TCP socket may carry IPv4 too (IPV6_V6ONLY), so it has both
//! versions' options, each about its own version's packets.
//!
//! The values and errors follow Linux, which fixes what POSIX leaves open: a
//! buffer size is stored doubled and read back doubled, a timeout is a 16-byte
//! struct timeval whose microseconds must be below a million (EDOM), an int
//! option shorter than 4 bytes is EINVAL, and an option no layer knows is
//! ENOPROTOOPT. An option this module does not know at SOL_SOCKET, and any
//! other level, goes to the protocol (SO_PEERCRED and SO_PASSCRED are AF_UNIX's). AF_UNIX has
//! no protocol options, so any level but SOL_SOCKET is EOPNOTSUPP there.
//!
//! Changing SO_BINDTODEVICE takes privilege (socket(7)), clearing it included:
//! a socket its creator confined to one interface stays there. SO_MARK and a high
//! SO_PRIORITY take it too. Nothing here goes by either yet: they read back, and
//! a packet leaves as it would without them.

use alloc::sync::Arc;

use super::addr::SockAddr;
use super::control::{Control6, PktInfo6};
use super::addr6::scoped;
use super::datagram::mtu_info;
use super::{groups4, groups6};
use super::object::{OptBuf, Socket};
use super::paths6;
use crate::net::interface::{self, Link, Wish, IFNAMSIZ};
use crate::net::inet6::{self, Fit};
use crate::net::ip::Ip;
use crate::net::ip_options::{self, Options};
use crate::net::ipv4::DEFAULT_TTL;
use crate::net::ipv6::MIN_MTU;
use crate::process::privilege::{require, Operation};
use crate::syscall::errno::{
    EACCES, EDOM, EINVAL, ENODEV, ENOPROTOOPT, ENOTCONN, EOPNOTSUPP, EPERM, EPROTO,
};

pub const SOL_SOCKET: i32 = 1;
pub const SO_DEBUG: i32 = 1;
pub const SO_REUSEADDR: i32 = 2;
pub const SO_TYPE: i32 = 3;
pub const SO_ERROR: i32 = 4;
pub const SO_DONTROUTE: i32 = 5;
pub const SO_BROADCAST: i32 = 6;
pub const SO_SNDBUF: i32 = 7;
pub const SO_RCVBUF: i32 = 8;
pub const SO_KEEPALIVE: i32 = 9;
pub const SO_OOBINLINE: i32 = 10;
pub const SO_PRIORITY: i32 = 12;
pub const SO_LINGER: i32 = 13;
pub const SO_REUSEPORT: i32 = 15;
/// SO_SNDBUF and SO_RCVBUF without their most, for CAP_NET_ADMIN (socket(7)).
pub const SO_SNDBUFFORCE: i32 = 32;
pub const SO_RCVBUFFORCE: i32 = 33;
/// Any family but AF_UNIX's is EOPNOTSUPP.
pub const SO_PASSCRED: i32 = 16;
pub const SO_PEERCRED: i32 = 17;
pub const SO_RCVTIMEO: i32 = 20;
pub const SO_SNDTIMEO: i32 = 21;
pub const SO_BINDTODEVICE: i32 = 25;
/// Reading this number gives the filter back (SO_GET_FILTER), which is refused.
pub const SO_ATTACH_FILTER: i32 = 26;
pub const SO_DETACH_FILTER: i32 = 27;
/// Also the type of its control message, SCM_TIMESTAMP.
pub const SO_TIMESTAMP: i32 = 29;
pub const SO_ACCEPTCONN: i32 = 30;
/// With nanoseconds, and SCM_TIMESTAMPNS.
pub const SO_TIMESTAMPNS: i32 = 35;
pub const SO_MARK: i32 = 36;
pub const SO_PROTOCOL: i32 = 38;
pub const SO_DOMAIN: i32 = 39;
pub const SO_LOCK_FILTER: i32 = 44;

/// Netlink sockets' options, which `netlink.rs` has, and the one of them whose
/// length says more than what was written.
pub const SOL_NETLINK: i32 = 270;
pub const NETLINK_LIST_MEMBERSHIPS: i32 = 9;

pub const IPPROTO_IP: i32 = 0;
pub const IP_TOS: i32 = 1;
pub const IP_TTL: i32 = 2;
/// A raw socket's sends have their header (raw(7)); `icmp.rs` has it.
pub const IP_HDRINCL: i32 = 3;
pub const IP_OPTIONS: i32 = 4;
pub const IP_RECVOPTS: i32 = 6;
pub const IP_RETOPTS: i32 = 7;
pub const IP_PKTINFO: i32 = 8;
pub const IP_RECVERR: i32 = 11;
pub const IP_RECVTTL: i32 = 12;
pub const IP_RECVTOS: i32 = 13;
/// The socket's own address can be another host's (ip(7)).
pub const IP_TRANSPARENT: i32 = 19;
pub const IP_MULTICAST_IF: i32 = 32;
pub const IP_MULTICAST_TTL: i32 = 33;
pub const IP_MULTICAST_LOOP: i32 = 34;
pub const IP_ADD_MEMBERSHIP: i32 = 35;
pub const IP_DROP_MEMBERSHIP: i32 = 36;
pub const IP_MULTICAST_ALL: i32 = 49;
/// The libc crate's IP_MTU_DISCOVER and IP_MTU, and IP_PMTUDISC_WANT, the
/// default (IP_MTU_DISCOVER(2const)), and IP_PMTUDISC_PROBE, the largest
/// mode this stack takes.
pub const IP_MTU_DISCOVER: i32 = 10;
pub const IP_MTU: i32 = 14;
const IP_PMTUDISC_WANT: u8 = 1;
const IP_PMTUDISC_DO: u8 = 2;
const IP_PMTUDISC_PROBE: u8 = 3;

// ipv6(7), and RFC 3542 for the control messages; the libc crate's numbers.
pub const IPPROTO_IPV6: i32 = 41;
pub const IPV6_CHECKSUM: i32 = 7;
pub const IPV6_UNICAST_HOPS: i32 = 16;
pub const IPV6_MULTICAST_IF: i32 = 17;
pub const IPV6_MULTICAST_HOPS: i32 = 18;
pub const IPV6_MULTICAST_LOOP: i32 = 19;
pub const IPV6_JOIN_GROUP: i32 = 20;
pub const IPV6_LEAVE_GROUP: i32 = 21;
/// IPv6's own, with ip(7)'s modes.
pub const IPV6_MTU_DISCOVER: i32 = 23;
pub const IPV6_MTU: i32 = 24;
pub const IPV6_RECVERR: i32 = 25;
pub const IPV6_V6ONLY: i32 = 26;
pub const IPV6_RECVPKTINFO: i32 = 49;
/// The control message IPV6_RECVPKTINFO asks for, and a send may give. As an
/// option it is what each send without the message uses.
pub const IPV6_PKTINFO: i32 = 50;
pub const IPV6_RECVHOPLIMIT: i32 = 51;
pub const IPV6_HOPLIMIT: i32 = 52;
/// RFC 3542 section 11: a socket is told of the MTU of a path that its datagram
/// did not fit, in the control message IPV6_PATHMTU. As an option that is the
/// MTU to a connected socket's peer.
pub const IPV6_RECVPATHMTU: i32 = 60;
pub const IPV6_PATHMTU: i32 = 61;
/// RFC 3542 section 11.2: a datagram too big for the path is EMSGSIZE.
pub const IPV6_DONTFRAG: i32 = 62;
pub const IPV6_RECVTCLASS: i32 = 66;
/// The traffic class of the socket's packets, and the control message for one.
pub const IPV6_TCLASS: i32 = 67;
pub const IPV6_TRANSPARENT: i32 = 75;
pub const IPPROTO_ICMPV6: i32 = 58;
/// RFC 3542 section 3.2.
pub const ICMP6_FILTER: i32 = 1;
/// A raw socket's options that are no protocol's.
pub const SOL_RAW: i32 = 255;
const IPPROTO_UDP: i32 = 17;
/// A multicast packet stays on its link unless told otherwise (RFC 3493
/// section 5.2).
pub(super) const MULTICAST_HOPS_DEFAULT: u8 = 1;

pub const IPPROTO_TCP: i32 = 6;
pub const TCP_NODELAY: i32 = 1;
pub const TCP_MAXSEG: i32 = 2;
pub const TCP_CORK: i32 = 3;
pub const TCP_KEEPIDLE: i32 = 4;
pub const TCP_KEEPINTVL: i32 = 5;
pub const TCP_KEEPCNT: i32 = 6;
pub const TCP_DEFER_ACCEPT: i32 = 9;
pub const TCP_INFO: i32 = 11;
/// The keys of RFC 2385's signatures (`TcpSock::set_key`), for a peer and for a network.
pub const TCP_MD5SIG: i32 = 14;
pub const TCP_MD5SIG_EXT: i32 = 32;
/// TCP Fast Open (RFC 7413) is off, as /proc/sys/net/ipv4/tcp_fastopen says. A
/// listener may name the length of its queue, and nothing comes of it; a
/// connection cannot ask for it.
pub const TCP_FASTOPEN: i32 = 23;
pub const TCP_FASTOPEN_CONNECT: i32 = 30;
/// Linux caps the length at net.core.somaxconn.
const FASTOPEN_MAX: i32 = 4096;

const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
const AF_PACKET: u16 = 17;
const SOCK_STREAM: u16 = 1;

pub(crate) const BUF_MAX: usize = 212_992;
const RCVBUF_MIN: usize = 2_304;
const SNDBUF_MIN: usize = 4_608;
pub(crate) const BUF_DEFAULT: usize = 212_992;

/// The most seconds TCP_KEEPIDLE and TCP_KEEPINTVL take, and the most probes
/// TCP_KEEPCNT does, as observed on Linux; tcp(7) gives only the defaults.
const KEEPALIVE_SECONDS_MAX: i32 = 32_767;
const KEEPALIVE_PROBES_MAX: i32 = 127;

const NS_PER_SEC: u64 = 1_000_000_000;

/// How a receive tells when a packet came: SO_TIMESTAMP's struct timeval, or
/// SO_TIMESTAMPNS's struct timespec. Setting either takes back the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamp {
    Micros,
    Nanos,
}

/// The options a socket has set.
#[derive(Clone)]
pub struct SockOpts {
    pub reuseaddr: bool,
    pub broadcast: bool,
    pub keepalive: bool,
    /// SO_OOBINLINE: urgent data stays in the stream.
    pub oobinline: bool,
    pub nodelay: bool,
    pub cork: bool,
    /// TCP_MAXSEG, for the connections that the socket opens or accepts.
    pub segment: Option<u16>,
    /// TCP_DEFER_ACCEPT's seconds, as they read back.
    pub defer_accept: u16,
    /// TCP_FASTOPEN's queue length.
    pub fastopen: u16,
    /// Some(seconds) when SO_LINGER is on.
    pub linger: Option<u32>,
    pub rcvbuf: usize,
    pub sndbuf: usize,
    /// None means no timeout; Some(0) fails at once, as Linux treats a
    /// negative tv_sec.
    pub rcvtimeo_ns: Option<u64>,
    pub sndtimeo_ns: Option<u64>,
    /// IP_TTL and IPV6_UNICAST_HOPS: how many hops the socket's packets may
    /// take over each version. None is the default, which a router can set.
    pub ttl: u8,
    pub hops: Option<u8>,
    pub reuseport: bool,
    /// SO_BINDTODEVICE: the only interface the socket uses.
    pub device: Option<Link>,
    pub debug: bool,
    /// SO_DONTROUTE: the socket sends only to the hosts of its own links.
    pub dontroute: bool,
    /// IP_TRANSPARENT and IPV6_TRANSPARENT: the address it is bound to need not be
    /// this host's.
    pub transparent: bool,
    pub priority: i32,
    pub mark: u32,
    pub stamp: Option<Stamp>,
    /// IP_TOS and IP_OPTIONS.
    pub tos: u8,
    pub options: Options,
    /// IP_PKTINFO and IPV6_RECVPKTINFO.
    pub pktinfo: bool,
    pub pktinfo6: bool,
    /// IP_RECVERR and IPV6_RECVERR.
    pub recverr: bool,
    pub recverr6: bool,
    /// IP_RECVTTL and IPV6_RECVHOPLIMIT.
    pub recvttl: bool,
    pub recvhops: bool,
    pub recvtos: bool,
    pub recvopts: bool,
    pub retopts: bool,
    /// IPV6_TCLASS and IPV6_RECVTCLASS.
    pub traffic_class: u8,
    pub recvtclass: bool,
    /// IPV6_PKTINFO as an option: the interface and the source of each send
    /// that does not name its own.
    pub sticky: Option<PktInfo6>,
    /// IPV6_MULTICAST_HOPS, IPV6_MULTICAST_IF, and IPV6_MULTICAST_LOOP.
    pub multicast_hops: u8,
    pub multicast_if: Option<Link>,
    pub multicast_loop: bool,
    /// IP_MULTICAST_TTL, IP_MULTICAST_IF with the address to send from, or
    /// 0.0.0.0, IP_MULTICAST_LOOP, and IP_MULTICAST_ALL: the socket has the
    /// datagrams of groups that others joined.
    pub multicast_ttl4: u8,
    pub multicast_if4: Option<(Link, [u8; 4])>,
    pub multicast_loop4: bool,
    pub multicast_all4: bool,
    /// IPV6_V6ONLY: the socket carries no IPv4. An ICMPv6 socket never does,
    /// whatever this says.
    pub v6only: bool,
    /// IP_MTU_DISCOVER: how the socket's datagrams meet an MTU too small
    /// for them (`net::ip_output_as`).
    pub pmtudisc: u8,
    /// IPV6_MTU_DISCOVER, IPV6_DONTFRAG, and IPV6_MTU, the most a packet of the
    /// socket's may have (`net::inet6::Fit`).
    pub pmtudisc6: u8,
    pub dontfrag6: bool,
    pub mtu6: Option<u32>,
    pub recvpathmtu: bool,
    /// Its number among `paths6`'s followers, or 0 when it is not one.
    pub path_follower: u64,
    /// TCP_KEEPIDLE, TCP_KEEPINTVL, and TCP_KEEPCNT.
    pub keep: Keepalive,
}

/// When TCP probes an idle connection, and when it gives up on it (tcp(7)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keepalive {
    /// Seconds without traffic before the first probe.
    pub idle: u32,
    /// Seconds between probes.
    pub interval: u32,
    /// Unanswered probes before the connection is dropped.
    pub count: u32,
}

impl Keepalive {
    /// tcp(7): tcp_keepalive_time, tcp_keepalive_intvl, tcp_keepalive_probes.
    pub const DEFAULT: Self = Self { idle: 7200, interval: 75, count: 9 };
}

impl SockOpts {
    pub const fn new() -> Self {
        SockOpts {
            reuseaddr: false,
            broadcast: false,
            keepalive: false,
            oobinline: false,
            nodelay: false,
            cork: false,
            segment: None,
            defer_accept: 0,
            fastopen: 0,
            linger: None,
            rcvbuf: BUF_DEFAULT,
            sndbuf: BUF_DEFAULT,
            rcvtimeo_ns: None,
            sndtimeo_ns: None,
            ttl: DEFAULT_TTL,
            hops: None,
            reuseport: false,
            device: None,
            debug: false,
            dontroute: false,
            transparent: false,
            priority: 0,
            mark: 0,
            stamp: None,
            tos: 0,
            options: Options::NONE,
            pktinfo: false,
            pktinfo6: false,
            recverr: false,
            recverr6: false,
            recvttl: false,
            recvhops: false,
            recvtos: false,
            recvopts: false,
            retopts: false,
            traffic_class: 0,
            recvtclass: false,
            sticky: None,
            multicast_hops: MULTICAST_HOPS_DEFAULT,
            multicast_if: None,
            multicast_loop: true,
            multicast_ttl4: MULTICAST_HOPS_DEFAULT,
            multicast_if4: None,
            multicast_loop4: true,
            multicast_all4: true,
            // ipv6(7): /proc/sys/net/ipv6/bindv6only is 0.
            v6only: false,
            pmtudisc: IP_PMTUDISC_WANT,
            pmtudisc6: IP_PMTUDISC_WANT,
            dontfrag6: false,
            mtu6: None,
            recvpathmtu: false,
            path_follower: 0,
            keep: Keepalive::DEFAULT,
        }
    }

    /// What each of the socket's packets wishes of its way. A send, or the peer's
    /// address, can name an interface when these options do not.
    pub fn wish(&self) -> Wish {
        let by = self.device.or_else(|| self.sticky.and_then(|info| info.link));
        Wish { by, near: self.dontroute, foreign: self.transparent, mark: self.mark, came: None }
    }

    /// How the socket's IPv6 packets meet an MTU too small for them.
    pub fn fit(&self) -> Fit {
        let refuses = self.dontfrag6 && self.pmtudisc6 < IP_PMTUDISC_DO;
        Fit {
            mode: if refuses { IP_PMTUDISC_DO } else { self.pmtudisc6 },
            most: self.mtu6.unwrap_or(u32::MAX),
        }
    }
}

impl Default for SockOpts {
    fn default() -> Self {
        Self::new()
    }
}

fn is_tcp(sk: &Socket) -> bool {
    is_ip(sk) && sk.kind == SOCK_STREAM
}

/// Whether the socket has ip(7)'s options: an IPv6 one of TCP or UDP carries
/// IPv4 too.
fn has_ipv4_options(sk: &Socket) -> bool {
    let both = matches!(i32::from(sk.protocol), IPPROTO_TCP | IPPROTO_UDP);
    sk.family == AF_INET || sk.family == AF_INET6 && both
}

fn is_ip(sk: &Socket) -> bool {
    matches!(sk.family, AF_INET | AF_INET6)
}

/// The sockets that receive IP packets one at a time, so can say how each
/// came.
fn is_inet_datagram(sk: &Socket) -> bool {
    is_ip(sk) && sk.kind != SOCK_STREAM
}

/// The sockets whose receives can tell when a packet came.
fn is_stamped(sk: &Socket) -> bool {
    is_inet_datagram(sk) || sk.family == AF_PACKET
}

/// Linux's AF_UNIX sockets have no protocol options: every level but
/// SOL_SOCKET is EOPNOTSUPP for them, to setsockopt and getsockopt alike.
fn unix_protocol_level(sk: &Socket, level: i32) -> bool {
    sk.family == AF_UNIX && level != SOL_SOCKET
}

/// A value given as an int or one byte.
fn int_or_byte(val: &[u8]) -> Result<i32, i32> {
    match val {
        [byte] => Ok(i32::from(*byte)),
        _ => int_value(val),
    }
}

/// IP_TTL's value: 1 to 255, or -1 for the default (ip(7)).
fn ttl_value(val: &[u8]) -> Result<u8, i32> {
    match int_or_byte(val)? {
        -1 => Ok(DEFAULT_TTL),
        value @ 1..=255 => Ok(value as u8),
        _ => Err(EINVAL),
    }
}

/// The SO_PRIORITY of a type of service (tc-prio(8)): 0, bulk, interactive, or
/// interactive bulk.
fn priority_of(tos: u8) -> i32 {
    [0, 2, 6, 4][usize::from(tos >> 3 & 3)]
}

/// IP_MTU_DISCOVER's value, one of ip(7)'s modes.
fn pmtudisc_value(val: &[u8]) -> Result<u8, i32> {
    u8::try_from(int_or_byte(val)?).ok().filter(|&mode| mode <= IP_PMTUDISC_PROBE).ok_or(EINVAL)
}

/// An on-off IPv4 option's value, given as an int or one byte: on unless zero.
pub fn flag_value(val: &[u8]) -> bool {
    val.iter().any(|&byte| byte != 0)
}

/// The address that a connected socket sends from.
fn own_address(sk: &Socket) -> Result<Ip, i32> {
    match sk.ops().try_local_name(sk)? {
        SockAddr::Inet { addr, .. } => Ok(addr.into()),
        SockAddr::Inet6 { addr, .. } => Ok(addr.into()),
        _ => Err(ENOTCONN),
    }
}

/// SO_BINDTODEVICE's value: a name up to its first NUL, where an empty one
/// means "any". ENODEV for an unknown name.
fn device_value(val: &[u8]) -> Result<Option<Link>, i32> {
    let name = val.split(|&byte| byte == 0).next().unwrap_or(&[]);
    if name.is_empty() {
        return Ok(None);
    }
    let named = crate::net::control::names().named(name);
    named.ok_or(ENODEV).map(Some)
}

pub(super) fn int_value(val: &[u8]) -> Result<i32, i32> {
    if val.len() < 4 {
        return Err(EINVAL);
    }
    Ok(i32::from_ne_bytes([val[0], val[1], val[2], val[3]]))
}

/// A size given to SO_RCVBUF or SO_SNDBUF: Linux reads it as unsigned, caps
/// it, and stores twice that, at least `min`.
fn doubled(value: i32, min: usize) -> usize {
    ((value as u32 as usize).min(BUF_MAX) * 2).max(min)
}

/// A size given to SO_RCVBUFFORCE or SO_SNDBUFFORCE, which only an int's most
/// caps.
fn forced(value: i32, min: usize) -> Result<usize, i32> {
    require(Operation::NetAdmin).map_err(|_| EPERM)?;
    Ok((value.max(0) as usize).min(i32::MAX as usize / 2).saturating_mul(2).max(min))
}

/// A struct timeval given to SO_RCVTIMEO or SO_SNDTIMEO, in nanoseconds. Zero
/// is no timeout, and EDOM one with an impossible fraction (POSIX setsockopt).
/// A negative time has already passed.
fn timeout_value(val: &[u8]) -> Result<Option<u64>, i32> {
    let Some((seconds, rest)) = val.split_first_chunk::<8>() else {
        return Err(EINVAL);
    };
    let Some((micros, _)) = rest.split_first_chunk::<8>() else {
        return Err(EINVAL);
    };
    let (seconds, micros) = (i64::from_ne_bytes(*seconds), i64::from_ne_bytes(*micros));
    if !(0..1_000_000).contains(&micros) {
        return Err(EDOM);
    }
    if seconds < 0 {
        return Ok(Some(0));
    }
    let ns = (seconds as u64).saturating_mul(NS_PER_SEC).saturating_add(micros as u64 * 1_000);
    Ok((ns != 0).then_some(ns))
}

fn put_timeout(out: &mut OptBuf, timeout: Option<u64>) {
    let ns = timeout.unwrap_or(0);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&((ns / NS_PER_SEC) as i64).to_ne_bytes());
    bytes[8..].copy_from_slice(&((ns % NS_PER_SEC / 1_000) as i64).to_ne_bytes());
    out.put(&bytes);
}

/// Whether ip(7)'s option `name` is a number that Linux takes and gives as one
/// byte, too.
fn is_small(name: i32) -> bool {
    matches!(
        name,
        IP_TOS | IP_TTL | IP_HDRINCL | IP_RECVOPTS | IP_RETOPTS | IP_PKTINFO | IP_MTU_DISCOVER | IP_RECVERR
            | IP_RECVTTL | IP_RECVTOS | IP_MTU | IP_TRANSPARENT | IP_MULTICAST_TTL | IP_MULTICAST_LOOP | IP_MULTICAST_ALL
    )
}

/// The bytes of optval setsockopt reads for `level` and `name`, given
/// `optlen`: as on Linux, none when optlen is below an int's 4, the int alone
/// when optlen is below the option's own size (the option then fails with
/// EINVAL), and otherwise exactly the option's size, so a value that ends at
/// a page boundary is never read past. A level this module leaves to the
/// protocol reads up to 16 bytes.
pub fn value_len(level: i32, name: i32, optlen: usize) -> usize {
    let size = match (level, name) {
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => 16,
        (SOL_SOCKET, SO_LINGER) => 8,
        // A name and its NUL: what is longer names no interface.
        (SOL_SOCKET, SO_BINDTODEVICE) => return optlen.min(IFNAMSIZ - 1),
        // Linux takes one byte as well as an int.
        // One byte more than there can be, which tells that there are too many.
        (IPPROTO_IP, IP_OPTIONS) => return optlen.min(ip_options::MAX + 1),
        (IPPROTO_IP, IP_ADD_MEMBERSHIP | IP_DROP_MEMBERSHIP | IP_MULTICAST_IF) => {
            return optlen.min(groups4::REQUEST)
        }
        (IPPROTO_IP, name) if is_small(name) => return if optlen < 4 { optlen.min(1) } else { 4 },
        (IPPROTO_IPV6, IPV6_PKTINFO) => PktInfo6::SIZE,
        (IPPROTO_IPV6, IPV6_JOIN_GROUP | IPV6_LEAVE_GROUP) => groups6::REQUEST,
        (IPPROTO_ICMPV6, ICMP6_FILTER) => 32,
        (SOL_SOCKET, _) | (IPPROTO_TCP, _) | (IPPROTO_IPV6, _) => 4,
        _ => return optlen.min(16),
    };
    if optlen < 4 {
        0
    } else if optlen < size {
        4
    } else {
        size
    }
}

/// The bytes of a `len`-byte value getsockopt returns in `room`. Linux returns
/// an IP_TTL or an on-off IPv4 option as one byte when there is not room for an
/// int, and EINVAL when an interface's name may not fit.
pub fn result_len(level: i32, name: i32, room: usize, len: usize) -> Result<usize, i32> {
    match (level, name) {
        (IPPROTO_IP, name) if is_small(name) && room < 4 => Ok(room.min(1)),
        (SOL_SOCKET, SO_BINDTODEVICE) if len != 0 && room < IFNAMSIZ => Err(EINVAL),
        _ => Ok(room.min(len)),
    }
}

/// What getsockopt says a `len`-byte value has once `written` bytes of it are:
/// those, or for the groups of a netlink socket all of it, so that a caller
/// learns how much room they take (netlink(7)).
pub fn told_len(level: i32, name: i32, written: usize, len: usize) -> usize {
    if (level, name) == (SOL_NETLINK, NETLINK_LIST_MEMBERSHIPS) { len } else { written }
}

/// setsockopt(sk, level, name, val). An option stored here is then handed
/// to the protocol's `option_set`, so it reaches state the protocol already
/// has.
pub fn setsockopt(sk: &Arc<Socket>, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
    if store(sk, level, name, val)? {
        sk.ops().option_set(sk, level, name);
        // Another thread may wait for what the option gives at once: a larger
        // buffer has room, and a read may now return the urgent byte.
        match (level, name) {
            (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => sk.common.notify_writable(),
            (SOL_SOCKET, SO_OOBINLINE) => sk.common.notify_readable(),
            _ => {}
        }
    }
    Ok(())
}

/// Store a shared option: true when stored here, false when the protocol
/// took it.
fn store(sk: &Arc<Socket>, level: i32, name: i32, val: &[u8]) -> Result<bool, i32> {
    if unix_protocol_level(sk, level) {
        return Err(EOPNOTSUPP);
    }
    if level == IPPROTO_TCP {
        return set_tcp(sk, name, val);
    }
    if level == IPPROTO_IPV6 && sk.family == AF_INET6 {
        return set_ipv6(sk, name, val).map(|()| true);
    }
    if level == IPPROTO_IP && has_ipv4_options(sk) && set_ipv4(sk, name, val)? {
        return Ok(true);
    }
    if level != SOL_SOCKET {
        return sk.ops().setsockopt(sk, level, name, val).map(|()| false);
    }
    let common = &sk.common;
    match name {
        SO_DEBUG => {
            let on = int_value(val)? != 0;
            if on {
                require(Operation::NetAdmin).map_err(|_| EACCES)?;
            }
            common.with_opts(|o| o.debug = on);
            Ok(true)
        }
        SO_PRIORITY => {
            let priority = int_value(val)?;
            if !(0..=6).contains(&priority) {
                require(Operation::NetAdmin).map_err(|_| EPERM)?;
            }
            common.with_opts(|o| o.priority = priority);
            Ok(true)
        }
        SO_MARK => {
            let mark = int_value(val)? as u32;
            require(Operation::NetAdmin).map_err(|_| EPERM)?;
            common.with_opts(|o| o.mark = mark);
            Ok(true)
        }
        SO_REUSEADDR | SO_BROADCAST | SO_KEEPALIVE | SO_OOBINLINE | SO_DONTROUTE => {
            let on = int_value(val)? != 0;
            common.with_opts(|o| match name {
                SO_REUSEADDR => o.reuseaddr = on,
                SO_BROADCAST => o.broadcast = on,
                SO_DONTROUTE => o.dontroute = on,
                SO_OOBINLINE => o.oobinline = on,
                _ => o.keepalive = on,
            });
            Ok(true)
        }
        SO_REUSEPORT => {
            let on = int_value(val)? != 0;
            if !is_ip(sk) {
                return Err(EOPNOTSUPP);
            }
            common.with_opts(|o| o.reuseport = on);
            Ok(true)
        }
        SO_TIMESTAMP | SO_TIMESTAMPNS if is_stamped(sk) => {
            let on = int_value(val)? != 0;
            let stamp = if name == SO_TIMESTAMP { Stamp::Micros } else { Stamp::Nanos };
            common.with_opts(|o| o.stamp = on.then_some(stamp));
            Ok(true)
        }
        SO_BINDTODEVICE if is_ip(sk) => {
            require(Operation::BindToDevice).map_err(|errno| errno as i32)?;
            let device = device_value(val)?;
            common.with_opts(|o| o.device = device);
            Ok(true)
        }
        SO_PASSCRED if sk.family != AF_UNIX => Err(EOPNOTSUPP),
        SO_RCVBUF => {
            let size = doubled(int_value(val)?, RCVBUF_MIN);
            common.with_opts(|o| o.rcvbuf = size);
            Ok(true)
        }
        SO_SNDBUF => {
            let size = doubled(int_value(val)?, SNDBUF_MIN);
            common.with_opts(|o| o.sndbuf = size);
            Ok(true)
        }
        SO_RCVBUFFORCE => {
            let size = forced(int_value(val)?, RCVBUF_MIN)?;
            common.with_opts(|o| o.rcvbuf = size);
            Ok(true)
        }
        SO_SNDBUFFORCE => {
            let size = forced(int_value(val)?, SNDBUF_MIN)?;
            common.with_opts(|o| o.sndbuf = size);
            Ok(true)
        }
        SO_RCVTIMEO | SO_SNDTIMEO => {
            let timeout = timeout_value(val)?;
            common.with_opts(|o| {
                if name == SO_RCVTIMEO {
                    o.rcvtimeo_ns = timeout;
                } else {
                    o.sndtimeo_ns = timeout;
                }
            });
            Ok(true)
        }
        SO_LINGER => {
            if val.len() < 8 {
                return Err(EINVAL);
            }
            let onoff = i32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
            // Linux reads l_linger as unsigned: a negative one is a long
            // linger, never the abortive close that zero asks for.
            let seconds = u32::from_ne_bytes([val[4], val[5], val[6], val[7]]);
            let linger = (onoff != 0).then_some(seconds);
            common.with_opts(|o| o.linger = linger);
            Ok(true)
        }
        // The rest is the protocol's to take or refuse. No protocol takes an
        // option that socket(7) calls read-only (`reported`, SO_PEERCRED), so
        // setting one ends in ENOPROTOOPT.
        _ => {
            int_value(val)?;
            sk.ops().setsockopt(sk, level, name, val).map(|()| false)
        }
    }
}

/// Turn IP_TRANSPARENT or IPV6_TRANSPARENT on, which takes CAP_NET_ADMIN or CAP_NET_RAW,
/// or off, which takes neither, as on Linux.
fn set_transparent(sk: &Socket, on: bool) -> Result<(), i32> {
    if on {
        require(Operation::NetAdmin).or_else(|_| require(Operation::RawSocket)).map_err(|_| EPERM)?;
    }
    sk.common.with_opts(|o| o.transparent = on);
    Ok(())
}

/// Store one of ip(7)'s options: false for one that the protocol may have. As
/// Linux has it, a connection has no groups to be in or to send to.
fn set_ipv4(sk: &Arc<Socket>, name: i32, val: &[u8]) -> Result<bool, i32> {
    let common = &sk.common;
    let datagram = is_inet_datagram(sk);
    match name {
        IP_TTL => {
            let ttl = ttl_value(val)?;
            common.with_opts(|o| o.ttl = ttl);
        }
        IP_TOS => {
            // TCP says itself what it knows of congestion (RFC 3168).
            let tos = if val.is_empty() { 0 } else { int_or_byte(val)? as u8 };
            let tos = if datagram { tos } else { tos & !3 };
            common.with_opts(|o| (o.tos, o.priority) = (tos, priority_of(tos)));
        }
        IP_MTU_DISCOVER => {
            let mode = pmtudisc_value(val)?;
            common.with_opts(|o| o.pmtudisc = mode);
        }
        IP_TRANSPARENT => set_transparent(sk, int_or_byte(val)? != 0)?,
        // IP_MTU only reads (IP_MTU(2const)); Linux answered ENOPROTOOPT.
        IP_MTU => return Err(ENOPROTOOPT),
        IP_OPTIONS if datagram => {
            let privileged = require(Operation::RawSocket).is_ok();
            let options = Options::parse(val, privileged)?;
            common.with_opts(|o| o.options = options);
        }
        IP_MULTICAST_TTL | IP_MULTICAST_IF if !datagram => return Err(EINVAL),
        IP_ADD_MEMBERSHIP | IP_DROP_MEMBERSHIP if !datagram => return Err(EPROTO),
        IP_MULTICAST_TTL => {
            let ttl = match int_or_byte(val)? {
                -1 => MULTICAST_HOPS_DEFAULT,
                ttl => u8::try_from(ttl).map_err(|_| EINVAL)?,
            };
            common.with_opts(|o| o.multicast_ttl4 = ttl);
        }
        IP_MULTICAST_LOOP => {
            let on = int_or_byte(val)? != 0;
            common.with_opts(|o| o.multicast_loop4 = on);
        }
        IP_MULTICAST_ALL => {
            let on = match int_or_byte(val)? {
                0 => false,
                1 => true,
                _ => return Err(EINVAL),
            };
            common.with_opts(|o| o.multicast_all4 = on);
        }
        IP_MULTICAST_IF => {
            let named = groups4::interface(val)?;
            common.with_opts(|o| o.multicast_if4 = named);
        }
        IP_ADD_MEMBERSHIP => common.groups4.join(val)?,
        IP_DROP_MEMBERSHIP => common.groups4.leave(val)?,
        _ => {
            let on = flag_value(val);
            return Ok(common.with_opts(|o| {
                match name {
                    IP_RECVERR => o.recverr = on,
                    IP_PKTINFO if datagram => o.pktinfo = on,
                    IP_RECVTTL if datagram => o.recvttl = on,
                    IP_RECVTOS if datagram => o.recvtos = on,
                    IP_RECVOPTS if datagram => o.recvopts = on,
                    IP_RETOPTS if datagram => o.retopts = on,
                    _ => return false,
                }
                true
            }));
        }
    }
    Ok(true)
}

/// Store one of ipv6(7)'s options. Linux took no value shorter than an int
/// (EINVAL), and -1 restores a hop limit's default (RFC 3493 section 5.1).
fn set_ipv6(sk: &Arc<Socket>, name: i32, val: &[u8]) -> Result<(), i32> {
    let hops = || match int_value(val)? {
        -1 => Ok(None),
        value => u8::try_from(value).map(Some).map_err(|_| EINVAL),
    };
    let on = || int_value(val).map(|value| value != 0);
    let common = &sk.common;
    match name {
        IPV6_UNICAST_HOPS => {
            let hops = hops()?;
            common.with_opts(|o| o.hops = hops);
        }
        IPV6_TCLASS => {
            let class = Control6::byte(val.get(..4).ok_or(EINVAL)?)?.unwrap_or(0);
            common.with_opts(|o| o.traffic_class = class);
        }
        IPV6_RECVTCLASS => {
            let on = on()?;
            common.with_opts(|o| o.recvtclass = on);
        }
        // Without an address or an interface it takes the option back (RFC
        // 3542 section 6). A TCP connection keeps one address, which bind
        // gives it, so its socket takes none here (section 6.2).
        IPV6_PKTINFO => {
            let info = PktInfo6::parse(val)?;
            if info.source.is_some() && is_tcp(sk) {
                return Err(EINVAL);
            }
            let named = info.link.is_some() || info.source.is_some();
            common.with_opts(|o| o.sticky = named.then_some(info));
        }
        IPV6_MULTICAST_HOPS => {
            let hops = hops()?.unwrap_or(MULTICAST_HOPS_DEFAULT);
            common.with_opts(|o| o.multicast_hops = hops);
        }
        IPV6_MULTICAST_IF => {
            // 0 leaves the interface to the route again.
            let link = match int_value(val)? {
                0 => None,
                index => Some(crate::net::link_of(index).ok_or(ENODEV)?),
            };
            common.with_opts(|o| o.multicast_if = link);
        }
        IPV6_MULTICAST_LOOP => {
            let on = match int_value(val)? {
                0 => false,
                1 => true,
                _ => return Err(EINVAL),
            };
            common.with_opts(|o| o.multicast_loop = on);
        }
        IPV6_RECVERR => {
            let on = on()?;
            common.with_opts(|o| o.recverr6 = on);
        }
        IPV6_MTU_DISCOVER => {
            let mode = pmtudisc_value(&int_value(val)?.to_ne_bytes())?;
            common.with_opts(|o| o.pmtudisc6 = mode);
        }
        IPV6_DONTFRAG => {
            let on = on()?;
            common.with_opts(|o| o.dontfrag6 = on);
        }
        // 0 leaves it to the path again; Linux took no less than IPv6's
        // minimum.
        IPV6_MTU => {
            let most = match u32::try_from(int_value(val)?) {
                Ok(0) => None,
                Ok(most) if most as usize >= MIN_MTU => Some(most),
                _ => return Err(EINVAL),
            };
            common.with_opts(|o| o.mtu6 = most);
        }
        // What a bound socket's port is shared with is settled.
        IPV6_V6ONLY => {
            let on = on()?;
            let name = sk.ops().try_local_name(sk)?;
            if matches!(name, SockAddr::Inet6 { port, .. } if port != 0) {
                return Err(EINVAL);
            }
            common.with_opts(|o| o.v6only = on);
        }
        IPV6_RECVPKTINFO => {
            let on = on()?;
            common.with_opts(|o| o.pktinfo6 = on);
        }
        IPV6_RECVHOPLIMIT => {
            let on = on()?;
            common.with_opts(|o| o.recvhops = on);
        }
        IPV6_RECVPATHMTU => {
            let on = on()?;
            paths6::follow(sk, on)?;
        }
        IPV6_TRANSPARENT => set_transparent(sk, on()?)?,
        IPV6_JOIN_GROUP => common.groups6.join(val)?,
        IPV6_LEAVE_GROUP => common.groups6.leave(val)?,
        _ => return sk.ops().setsockopt(sk, IPPROTO_IPV6, name, val),
    }
    Ok(())
}

fn get_ipv6(sk: &Socket, name: i32) -> Result<i32, i32> {
    sk.common.with_opts(|o| {
        Ok(match name {
            IPV6_UNICAST_HOPS => {
                o.hops.unwrap_or_else(|| inet6::hop_limit(o.device.unwrap_or_else(inet6::usual))).into()
            }
            IPV6_TCLASS => i32::from(o.traffic_class),
            IPV6_RECVTCLASS => i32::from(o.recvtclass),
            IPV6_MULTICAST_HOPS => i32::from(o.multicast_hops),
            IPV6_MULTICAST_IF => o.multicast_if.map_or(0, Link::index),
            IPV6_MULTICAST_LOOP => i32::from(o.multicast_loop),
            IPV6_RECVERR => i32::from(o.recverr6),
            IPV6_MTU_DISCOVER => i32::from(o.pmtudisc6),
            IPV6_DONTFRAG => i32::from(o.dontfrag6),
            IPV6_V6ONLY => i32::from(o.v6only),
            IPV6_RECVPKTINFO => i32::from(o.pktinfo6),
            IPV6_RECVHOPLIMIT => i32::from(o.recvhops),
            IPV6_RECVPATHMTU => i32::from(o.recvpathmtu),
            IPV6_TRANSPARENT => i32::from(o.transparent),
            _ => return Err(ENOPROTOOPT),
        })
    })
}

/// The seconds a listener waits for data, as TCP_DEFER_ACCEPT reads them back.
/// Linux counts them in the SYN+ACKs it would send, each at twice the wait of
/// the one before and at most two minutes later, so it rounds up to 1, 3, 7,
/// and so on to 127, and then in steps of 120, for 255 of them at most.
fn defer_seconds(asked: i32) -> u16 {
    if asked <= 0 {
        return 0;
    }
    let (mut wait, mut total) = (1, 1);
    for _ in 1..255 {
        if total >= asked {
            break;
        }
        wait = (wait * 2).min(120);
        total += wait;
    }
    total as u16
}

/// What TCP_MAXSEG takes, as observed on Linux.
const SEGMENTS: core::ops::RangeInclusive<i32> = 88..=32767;

fn set_tcp(sk: &Socket, name: i32, val: &[u8]) -> Result<bool, i32> {
    if !is_tcp(sk) {
        return Err(ENOPROTOOPT);
    }
    match name {
        TCP_NODELAY => {
            let on = int_value(val)? != 0;
            sk.common.with_opts(|o| o.nodelay = on);
            Ok(true)
        }
        TCP_CORK => {
            let on = int_value(val)? != 0;
            sk.common.with_opts(|o| o.cork = on);
            Ok(true)
        }
        TCP_MAXSEG => {
            let most = match int_value(val)? {
                0 => None,
                most if SEGMENTS.contains(&most) => Some(most as u16),
                _ => return Err(EINVAL),
            };
            sk.common.with_opts(|o| o.segment = most);
            Ok(true)
        }
        TCP_DEFER_ACCEPT => {
            let seconds = defer_seconds(int_value(val)?);
            sk.common.with_opts(|o| o.defer_accept = seconds);
            Ok(true)
        }
        TCP_FASTOPEN => {
            let len = int_value(val)?;
            if len < 0 || sk.ops().peer_name(sk).is_ok() {
                return Err(EINVAL);
            }
            sk.common.with_opts(|o| o.fastopen = len.min(FASTOPEN_MAX) as u16);
            Ok(true)
        }
        TCP_FASTOPEN_CONNECT => Err(EOPNOTSUPP),
        TCP_KEEPIDLE | TCP_KEEPINTVL | TCP_KEEPCNT => {
            let max = if name == TCP_KEEPCNT { KEEPALIVE_PROBES_MAX } else { KEEPALIVE_SECONDS_MAX };
            let value = int_value(val)?;
            if !(1..=max).contains(&value) {
                return Err(EINVAL);
            }
            sk.common.with_opts(|o| match name {
                TCP_KEEPIDLE => o.keep.idle = value as u32,
                TCP_KEEPINTVL => o.keep.interval = value as u32,
                _ => o.keep.count = value as u32,
            });
            Ok(true)
        }
        _ => sk.ops().setsockopt(sk, IPPROTO_TCP, name, val).map(|()| false),
    }
}

/// A SOL_SOCKET option that tells about the socket itself and that nothing
/// sets (socket(7)): the arguments socket() made it with, whether it listens,
/// or the error it holds, which reading takes away. None for another option.
fn reported(sk: &Socket, name: i32) -> Option<i32> {
    let argument = match name {
        SO_DOMAIN => sk.family,
        SO_TYPE => sk.kind,
        SO_PROTOCOL => sk.protocol,
        SO_ACCEPTCONN => return Some(i32::from(sk.ops().is_listening(sk))),
        SO_ERROR => return Some(sk.common.take_error()),
        _ => return None,
    };
    Some(i32::from(argument))
}

/// getsockopt(sk, level, name): the value, in `out`.
pub fn getsockopt(sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
    if unix_protocol_level(sk, level) {
        return Err(EOPNOTSUPP);
    }
    if level == IPPROTO_TCP {
        if !is_tcp(sk) {
            return Err(ENOPROTOOPT);
        }
        return match name {
            TCP_NODELAY => {
                out.put_int(sk.common.nodelay() as i32);
                Ok(())
            }
            TCP_CORK | TCP_DEFER_ACCEPT | TCP_FASTOPEN | TCP_FASTOPEN_CONNECT => {
                out.put_int(sk.common.with_opts(|o| match name {
                    TCP_CORK => i32::from(o.cork),
                    TCP_DEFER_ACCEPT => o.defer_accept.into(),
                    TCP_FASTOPEN => o.fastopen.into(),
                    _ => 0,
                }));
                Ok(())
            }
            TCP_KEEPIDLE | TCP_KEEPINTVL | TCP_KEEPCNT => {
                let keep = sk.common.with_opts(|o| o.keep);
                out.put_int(match name {
                    TCP_KEEPIDLE => keep.idle,
                    TCP_KEEPINTVL => keep.interval,
                    _ => keep.count,
                } as i32);
                Ok(())
            }
            _ => sk.ops().getsockopt(sk, level, name, out),
        };
    }
    if level == IPPROTO_IPV6 && sk.family == AF_INET6 {
        if name == IPV6_PKTINFO {
            let info = sk.common.with_opts(|o| o.sticky);
            out.put(&info.map_or([0; PktInfo6::SIZE], |info| info.option()));
            return Ok(());
        }
        if name == IPV6_CHECKSUM {
            return sk.ops().getsockopt(sk, level, name, out);
        }
        // The path MTU to a connected socket's peer, whatever the socket has a
        // packet be.
        if matches!(name, IPV6_MTU | IPV6_PATHMTU) {
            let SockAddr::Inet6 { addr, port, scope_id } = sk.ops().peer_name(sk)? else {
                return Err(ENOTCONN);
            };
            let (mode, mode4, mut wish) = sk.common.with_opts(|o| (o.pmtudisc6, o.pmtudisc, o.wish()));
            wish.by = wish.by.or_else(|| scoped(scope_id));
            let local = own_address(sk)?;
            let mtu = match Ip::from(addr).as_v4() {
                Some(v4) => crate::net::path_mtu(local.v4_part(), v4, wish, mode4),
                None => inet6::path_mtu(Some(&local.as_v6()), &addr, wish, Fit { mode, most: u32::MAX }),
            };
            match name {
                IPV6_MTU => out.put_int(mtu as i32),
                _ => out.put(&mtu_info(&addr, port, inet6::way(Some(&local.as_v6()), &addr, wish), mtu)),
            }
            return Ok(());
        }
        out.put_int(get_ipv6(sk, name)?);
        return Ok(());
    }
    let ipv4 = level == IPPROTO_IP && has_ipv4_options(sk);
    if ipv4 && name == IP_OPTIONS && is_inet_datagram(sk) {
        out.put(sk.common.with_opts(|o| o.options).bytes());
        return Ok(());
    }
    if ipv4 && name == IP_MULTICAST_IF {
        out.put(&sk.common.with_opts(|o| o.multicast_if4).map_or([0; 4], |(_, addr)| addr));
        return Ok(());
    }
    if ipv4 && name == IP_MTU_DISCOVER {
        out.put_int(i32::from(sk.common.with_opts(|o| o.pmtudisc)));
        return Ok(());
    }
    // The path MTU to a connected socket's peer (IP_MTU(2const)); Linux
    // answered ENOTCONN without one.
    if ipv4 && name == IP_MTU {
        let peer = match sk.ops().peer_name(sk)? {
            SockAddr::Inet { addr, .. } => Some(addr),
            SockAddr::Inet6 { addr, .. } => Ip::from(addr).as_v4(),
            _ => None,
        };
        let addr = peer.ok_or(ENOTCONN)?;
        let (mode, wish) = sk.common.with_opts(|o| (o.pmtudisc, o.wish()));
        out.put_int(crate::net::path_mtu(own_address(sk)?.v4_part(), addr, wish, mode) as i32);
        return Ok(());
    }
    if ipv4 {
        let datagram = is_inet_datagram(sk);
        let value = sk.common.with_opts(|o| match name {
            IP_TTL => Some(o.ttl.into()),
            IP_TOS => Some(o.tos.into()),
            IP_MULTICAST_TTL => Some(o.multicast_ttl4.into()),
            IP_MULTICAST_LOOP => Some(o.multicast_loop4.into()),
            IP_MULTICAST_ALL => Some(o.multicast_all4.into()),
            IP_RECVERR => Some(o.recverr.into()),
            IP_TRANSPARENT => Some(o.transparent.into()),
            IP_PKTINFO if datagram => Some(o.pktinfo.into()),
            IP_RECVTTL if datagram => Some(o.recvttl.into()),
            IP_RECVTOS if datagram => Some(o.recvtos.into()),
            IP_RECVOPTS if datagram => Some(o.recvopts.into()),
            IP_RETOPTS if datagram => Some(o.retopts.into()),
            _ => None,
        });
        if let Some(value) = value {
            out.put_int(value);
            return Ok(());
        }
    }
    if level != SOL_SOCKET {
        return sk.ops().getsockopt(sk, level, name, out);
    }
    if let Some(value) = reported(sk, name) {
        out.put_int(value);
        return Ok(());
    }
    let common = &sk.common;
    match name {
        SO_REUSEADDR => out.put_int(common.reuseaddr() as i32),
        SO_BROADCAST => out.put_int(common.broadcast() as i32),
        SO_KEEPALIVE => out.put_int(common.keepalive() as i32),
        SO_OOBINLINE => out.put_int(common.with_opts(|o| o.oobinline) as i32),
        SO_REUSEPORT if !is_ip(sk) => return Err(EOPNOTSUPP),
        SO_REUSEPORT => out.put_int(common.with_opts(|o| o.reuseport) as i32),
        SO_DEBUG => out.put_int(common.with_opts(|o| o.debug) as i32),
        SO_DONTROUTE => out.put_int(common.with_opts(|o| o.dontroute) as i32),
        SO_PRIORITY => out.put_int(common.with_opts(|o| o.priority)),
        SO_MARK => out.put_int(common.with_opts(|o| o.mark) as i32),
        SO_TIMESTAMP | SO_TIMESTAMPNS if is_stamped(sk) => {
            let stamp = if name == SO_TIMESTAMP { Stamp::Micros } else { Stamp::Nanos };
            out.put_int(common.with_opts(|o| o.stamp == Some(stamp)) as i32)
        }
        SO_BINDTODEVICE if is_ip(sk) => {
            if let Some(link) = common.device() {
                let names = crate::net::control::names();
                let name = names.get(link);
                out.put(&name[..interface::text(name).len() + 1]);
            }
        }
        SO_PASSCRED if sk.family != AF_UNIX => return Err(EOPNOTSUPP),
        SO_RCVBUF => out.put_int(common.rcvbuf() as i32),
        SO_SNDBUF => out.put_int(common.sndbuf() as i32),
        SO_RCVTIMEO => put_timeout(out, common.with_opts(|o| o.rcvtimeo_ns)),
        SO_SNDTIMEO => put_timeout(out, common.with_opts(|o| o.sndtimeo_ns)),
        SO_LINGER => {
            let linger = common.linger();
            let mut bytes = [0u8; 8];
            bytes[..4].copy_from_slice(&(linger.is_some() as i32).to_ne_bytes());
            bytes[4..].copy_from_slice(&(linger.unwrap_or(0) as i32).to_ne_bytes());
            out.put(&bytes);
        }
        _ => return sk.ops().getsockopt(sk, level, name, out),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_sizes_double_with_linux_limits() {
        assert_eq!(doubled(32_768, RCVBUF_MIN), 65_536);
        assert_eq!(doubled(1, RCVBUF_MIN), RCVBUF_MIN);
        assert_eq!(doubled(-1, SNDBUF_MIN), BUF_MAX * 2);
    }

    #[test]
    fn timeouts_follow_linux() {
        let tv = |sec: i64, usec: i64| {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&sec.to_ne_bytes());
            b[8..].copy_from_slice(&usec.to_ne_bytes());
            b
        };
        assert_eq!(timeout_value(&tv(0, 250_000)), Ok(Some(250_000_000)));
        assert_eq!(timeout_value(&tv(0, 1_000_000)), Err(EDOM));
        assert_eq!(timeout_value(&tv(0, -1)), Err(EDOM));
        assert_eq!(timeout_value(&tv(0, 0)), Ok(None));
        assert_eq!(timeout_value(&tv(-1, 0)), Ok(Some(0)));
        assert_eq!(timeout_value(&tv(0, 1)[..15]), Err(EINVAL));
    }

    #[test]
    fn setsockopt_reads_only_the_option() {
        assert_eq!(value_len(SOL_SOCKET, SO_REUSEADDR, 64), 4);
        assert_eq!(value_len(SOL_SOCKET, SO_REUSEADDR, 3), 0);
        assert_eq!(value_len(SOL_SOCKET, SO_RCVTIMEO, 64), 16);
        assert_eq!(value_len(SOL_SOCKET, SO_RCVTIMEO, 8), 4);
        assert_eq!(value_len(SOL_SOCKET, SO_LINGER, 8), 8);
        assert_eq!(value_len(IPPROTO_TCP, TCP_NODELAY, 64), 4);
        assert_eq!(value_len(IPPROTO_IP, 60, 64), 16);
        assert_eq!(value_len(IPPROTO_IP, 60, 2), 2);
        assert_eq!(value_len(IPPROTO_IP, IP_TTL, 64), 4);
        assert_eq!(value_len(IPPROTO_IP, IP_TTL, 1), 1);
        for room in 0..8 {
            let expected = if room < 4 { room.min(1) } else { 4 };
            assert_eq!(value_len(IPPROTO_IP, IP_TTL, room), expected);
            assert_eq!(result_len(IPPROTO_IP, IP_TTL, room, 4), Ok(expected));
        }
        assert_eq!(value_len(SOL_SOCKET, SO_BINDTODEVICE, 2), 2);
        assert_eq!(value_len(SOL_SOCKET, SO_BINDTODEVICE, 64), 15);
        assert_eq!(result_len(SOL_SOCKET, SO_BINDTODEVICE, 15, 3), Err(EINVAL));
        assert_eq!(result_len(SOL_SOCKET, SO_BINDTODEVICE, 16, 3), Ok(3));
        assert_eq!(result_len(SOL_SOCKET, SO_BINDTODEVICE, 4, 0), Ok(0));
        // A caller asks how much room a list takes with none.
        assert_eq!(result_len(SOL_NETLINK, NETLINK_LIST_MEMBERSHIPS, 0, 8), Ok(0));
        assert_eq!([0, 4].map(|written| told_len(SOL_NETLINK, NETLINK_LIST_MEMBERSHIPS, written, 8)), [8, 8]);
        assert_eq!(told_len(SOL_SOCKET, SO_REUSEADDR, 0, 4), 0);
    }

    #[test]
    fn deferred_accept_reads_back_as_on_linux() {
        let asked = [i32::MIN, 0, 1, 2, 4, 8, 30, 100, 1000, i32::MAX];
        assert_eq!(asked.map(defer_seconds), [0, 0, 1, 3, 7, 15, 31, 127, 1087, 29_887]);
    }

    #[test]
    fn ttl_follows_linux() {
        assert_eq!(ttl_value(&42i32.to_ne_bytes()), Ok(42));
        assert_eq!(ttl_value(&255i32.to_ne_bytes()), Ok(255));
        assert_eq!(ttl_value(&(-1i32).to_ne_bytes()), Ok(DEFAULT_TTL));
        assert_eq!(ttl_value(&0i32.to_ne_bytes()), Err(EINVAL));
        assert_eq!(ttl_value(&256i32.to_ne_bytes()), Err(EINVAL));
        assert_eq!(ttl_value(&(-2i32).to_ne_bytes()), Err(EINVAL));
        assert_eq!(ttl_value(&[7]), Ok(7));
        assert_eq!(ttl_value(&[0]), Err(EINVAL));
        assert_eq!(ttl_value(&[]), Err(EINVAL));
    }
}
