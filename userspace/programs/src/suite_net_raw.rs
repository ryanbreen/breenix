//! ICMP socket and socket option cases for the users suite: raw(7), icmp(7),
//! ip(7), socket(7), and tcp(7). Numbers and layouts are the Linux ABI that
//! `libs/libc` lists.
//!
//! Two probes leave the machine: an echo to the default gateway, and packets
//! to a documentation address (RFC 5737) whose time to live ends there.
use super::suite_net_config::{routes, Control as Interfaces};
use super::{as_user, ok, refused, sc, want, Checked, B, EACCES, EPERM, UA};
use breenix_suite::suite::{CaseError, CaseResult};
use libbreenix::io::{fcntl_cmd, OwnerEx, F_OWNER_PGRP, F_OWNER_PID};
use libbreenix::signal::{sigaction, Sigaction, SIGURG};
use libbreenix::socket::{FIOGETOWN, SIOCATMARK, SIOCSPGRP, SO_OOBINLINE};
use libbreenix::syscall::nr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AF_INET: u16 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_RAW: u64 = 3;
const ICMP: u64 = 1;

const ESRCH: i64 = 3;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ENODEV: i64 = 19;
const ENOPROTOOPT: i64 = 92;
const EADDRINUSE: i64 = 98;
const ENETUNREACH: i64 = 101;
const ECONNREFUSED: i32 = 111;
const EHOSTUNREACH: i32 = 113;

const SOL_SOCKET: i32 = 1;
const SO_REUSEPORT: i32 = 15;
const SO_BINDTODEVICE: i32 = 25;
const SO_TIMESTAMP: i32 = 29;
const IPPROTO_IP: i32 = 0;
const IP_TTL: i32 = 2;
const IP_PKTINFO: i32 = 8;
const IP_RECVERR: i32 = 11;
const IP_RECVTTL: i32 = 12;
const IPPROTO_TCP: i32 = 6;
const TCP_KEEPIDLE: i32 = 4;
const TCP_KEEPINTVL: i32 = 5;
const TCP_KEEPCNT: i32 = 6;

const MSG_OOB: u64 = 0x1;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_ERRQUEUE: u64 = 0x2000;
const POLLIN: i16 = 0x1;
const POLLPRI: i16 = 0x2;
const POLLERR: i16 = 0x8;

// RFC 792.
const ECHO_REPLY: u8 = 0;
const UNREACHABLE: u8 = 3;
const ECHO_REQUEST: u8 = 8;
const TIME_EXCEEDED: u8 = 11;
const TIMESTAMP_REQUEST: u8 = 13;

const LOCALHOST: [u8; 4] = [127, 0, 0, 1];
/// Beyond the gateway, and assigned to nobody.
const REMOTE: [u8; 4] = [198, 51, 100, 1];
/// traceroute(8)'s first port.
const PROBE_PORT: u16 = 33434;
const PING_GROUPS: &str = "/proc/sys/net/ipv4/ping_group_range";

/// struct sockaddr_in, with the port and the address in network order.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Inet {
    family: u16,
    port: [u8; 2],
    addr: [u8; 4],
    zero: [u8; 8],
}

impl Inet {
    fn new(addr: [u8; 4], port: u16) -> Self {
        Self { family: AF_INET, port: port.to_be_bytes(), addr, zero: [0; 8] }
    }

    fn port(&self) -> u16 {
        u16::from_be_bytes(self.port)
    }
}

const INET_LEN: u32 = std::mem::size_of::<Inet>() as u32;

#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

/// struct msghdr.
#[repr(C)]
struct MsgHdr {
    name: *mut Inet,
    namelen: u32,
    iov: *mut IoVec,
    iovlen: usize,
    control: *mut u64,
    controllen: usize,
    flags: i32,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

/// What one recvmsg(2) gave.
struct Received {
    data: Vec<u8>,
    from: Inet,
    /// The control messages: level, type, and data.
    control: Vec<(i32, i32, Vec<u8>)>,
    flags: u64,
}

impl Received {
    fn control(&self, level: i32, kind: i32) -> Result<&[u8], String> {
        self.control
            .iter()
            .find(|(l, k, _)| (*l, *k) == (level, kind))
            .map(|(_, _, data)| &data[..])
            .ok_or_else(|| format!("no control message {level}/{kind} among {:?}", self.control))
    }

    /// IP_RECVERR's error, origin, type, code, and offender (ip(7)).
    fn error(&self) -> Result<(i32, [u8; 3], [u8; 4]), String> {
        let data = self.control(IPPROTO_IP, IP_RECVERR)?;
        want(data.len() == 32 && self.flags & MSG_ERRQUEUE != 0, format!("error message {data:?}"))?;
        Ok((int(data), [data[4], data[5], data[6]], [data[20], data[21], data[22], data[23]]))
    }
}

fn int(data: &[u8]) -> i32 {
    i32::from_ne_bytes([data[0], data[1], data[2], data[3]])
}

struct Sock(i64);

impl Drop for Sock {
    fn drop(&mut self) {
        super::close(self.0);
    }
}

fn socket(kind: u64, protocol: u64) -> i64 {
    sc(nr::SOCKET, &[u64::from(AF_INET), kind, protocol])
}

impl Sock {
    fn open(kind: u64, protocol: u64) -> Result<Self, String> {
        ok("socket", socket(kind, protocol)).map(Self)
    }

    /// A socket bound to `addr` at a port of the kernel's choosing.
    fn bound(kind: u64, addr: [u8; 4]) -> Result<Self, String> {
        let sock = Self::open(kind, 0)?;
        ok("bind", sock.bind(Inet::new(addr, 0)))?;
        Ok(sock)
    }

    fn named(&self, call: u64, addr: Inet) -> i64 {
        sc(call, &[self.0 as u64, &addr as *const Inet as u64, u64::from(INET_LEN)])
    }

    fn bind(&self, addr: Inet) -> i64 {
        self.named(nr::BIND, addr)
    }

    fn connect(&self, addr: Inet) -> i64 {
        self.named(nr::CONNECT, addr)
    }

    fn name(&self) -> Result<Inet, String> {
        let (mut addr, mut len) = (Inet::default(), INET_LEN);
        ok("getsockname", sc(nr::GETSOCKNAME, &[self.0 as u64, &mut addr as *mut Inet as u64, &mut len as *mut u32 as u64]))?;
        Ok(addr)
    }

    fn set(&self, level: i32, name: i32, value: &[u8]) -> i64 {
        sc(nr::SETSOCKOPT, &[self.0 as u64, level as u64, name as u64, value.as_ptr() as u64, value.len() as u64])
    }

    fn set_int(&self, level: i32, name: i32, value: i32) -> i64 {
        self.set(level, name, &value.to_ne_bytes())
    }

    fn get(&self, level: i32, name: i32) -> Result<Vec<u8>, String> {
        let (mut value, mut len) = ([0u8; 32], 32u32);
        let at = [self.0 as u64, level as u64, name as u64, value.as_mut_ptr() as u64, &mut len as *mut u32 as u64];
        ok(&format!("getsockopt {level}/{name}"), sc(nr::GETSOCKOPT, &at))?;
        Ok(value[..len as usize].to_vec())
    }

    /// Set an int option from `old`, its value so far, to `new`, and read it back.
    fn change(&self, (level, name): (i32, i32), old: i32, new: i32) -> Checked {
        let expect = |value: i32| {
            let got = self.get(level, name)?;
            want(got == value.to_ne_bytes(), format!("option {level}/{name} reads {got:?}, expected {value}"))
        };
        expect(old)?;
        ok(&format!("setsockopt {level}/{name}"), self.set_int(level, name, new))?;
        expect(new)
    }

    fn sendto(&self, data: &[u8], flags: u64, to: Option<Inet>) -> i64 {
        let (addr, len) = to.as_ref().map_or((0, 0), |to| (to as *const Inet as u64, u64::from(INET_LEN)));
        sc(nr::SENDTO, &[self.0 as u64, data.as_ptr() as u64, data.len() as u64, flags, addr, len])
    }

    fn send(&self, data: &[u8], to: Inet) -> Checked {
        let sent = ok("sendto", self.sendto(data, 0, Some(to)))?;
        want(sent == data.len() as i64, format!("sendto took {sent} of {} bytes", data.len()))
    }

    /// sendmsg(2) with an IP_PKTINFO naming interface `index` and address `source`.
    fn send_from(&self, data: &[u8], to: Inet, index: i32, source: [u8; 4]) -> i64 {
        // struct cmsghdr (a length, the level, and the type), and struct in_pktinfo.
        let mut control = [0u64; 4];
        control[0] = 28;
        control[1] = (IP_PKTINFO as u64) << 32 | IPPROTO_IP as u64;
        control[2] = u64::from(u32::from_ne_bytes(source)) << 32 | index as u64;
        let mut to = to;
        let mut part = IoVec { base: data.as_ptr() as *mut u8, len: data.len() };
        let msg = MsgHdr {
            name: &mut to,
            namelen: INET_LEN,
            iov: &mut part,
            iovlen: 1,
            control: control.as_mut_ptr(),
            controllen: 32,
            flags: 0,
        };
        sc(nr::SENDMSG, &[self.0 as u64, &msg as *const MsgHdr as u64, 0])
    }

    /// poll(2) for `events`, for at most `wait`: what happened.
    fn poll(&self, events: i16, wait: Duration) -> Result<i16, String> {
        let mut fd = PollFd { fd: self.0 as i32, events, revents: 0 };
        // SAFETY: `fd` is one pollfd that outlives the call.
        let n = unsafe { poll(&mut fd, 1, wait.as_millis() as i32) };
        want(n >= 0, "poll failed")?;
        Ok(fd.revents)
    }

    /// recvmsg(2) without waiting, or its error.
    fn try_recv(&self, flags: u64) -> Result<Received, i64> {
        let (mut data, mut from, mut control) = ([0u8; 2048], Inet::default(), [0u64; 32]);
        let mut part = IoVec { base: data.as_mut_ptr(), len: data.len() };
        let mut msg = MsgHdr {
            name: &mut from,
            namelen: INET_LEN,
            iov: &mut part,
            iovlen: 1,
            control: control.as_mut_ptr(),
            controllen: std::mem::size_of_val(&control),
            flags: 0,
        };
        let n = sc(nr::RECVMSG, &[self.0 as u64, &mut msg as *mut MsgHdr as u64, flags | MSG_DONTWAIT]);
        if n < 0 {
            return Err(n);
        }
        let (mut rest, mut messages) = (&control[..msg.controllen / 8], Vec::new());
        while let [len, kind, body @ ..] = rest {
            let (len, words) = (*len as usize - 16, (*len as usize).div_ceil(8) - 2);
            let bytes: Vec<u8> = body[..words].iter().flat_map(|word| word.to_ne_bytes()).collect();
            messages.push((*kind as u32 as i32, (*kind >> 32) as i32, bytes[..len].to_vec()));
            rest = &body[words..];
        }
        Ok(Received { data: data[..n as usize].to_vec(), from, control: messages, flags: msg.flags as u64 })
    }

    /// The first message within `wait` that `wanted` takes; others are dropped.
    fn recv(&self, what: &str, flags: u64, wait: Duration, wanted: impl Fn(&Received) -> bool) -> Result<Received, String> {
        // An error queue polls as POLLERR, which needs no asking for.
        let events = if flags & MSG_ERRQUEUE != 0 { 0 } else { POLLIN };
        let end = Instant::now() + wait;
        let mut dropped = 0;
        loop {
            match self.try_recv(flags) {
                Ok(got) if wanted(&got) => return Ok(got),
                Ok(_) => dropped += 1,
                // EAGAIN.
                Err(-11) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(format!("no {what} within {wait:?}, and {dropped} other messages"));
                    }
                    self.poll(events, left)?;
                }
                Err(error) => return Err(format!("receiving {what} failed with {}", super::errname(-error))),
            }
        }
    }
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

const SOON: Duration = Duration::from_secs(1);

pub(super) fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = data.chunks(2).map(|pair| u32::from(pair[0]) << 8 | u32::from(*pair.get(1).unwrap_or(&0))).sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An ICMP message: type, code 0, checksum, `word`, and `body`.
pub(super) fn message(kind: u8, word: [u8; 4], body: &[u8]) -> Vec<u8> {
    let mut data = vec![kind, 0, 0, 0];
    data.extend(word);
    data.extend(body);
    let sum = checksum(&data).to_be_bytes();
    data[2..4].copy_from_slice(&sum);
    data
}

fn echo(ident: u16, sequence: u16) -> Vec<u8> {
    let (ident, sequence) = (ident.to_be_bytes(), sequence.to_be_bytes());
    message(ECHO_REQUEST, [ident[0], ident[1], sequence[0], sequence[1]], b"breenix ping")
}

/// The ICMP message in what a raw socket received, after the IP header (raw(7)).
fn raw_icmp(got: &Received) -> &[u8] {
    let header = usize::from(got.data.first().map_or(0, |byte| byte & 15)) * 4;
    got.data.get(header..).unwrap_or(&[])
}

/// Whether a raw socket received ICMP `kind` quoting a packet of `protocol`
/// whose header has `bytes` at `at`.
fn quotes(got: &Received, kind: u8, protocol: u8, at: usize, bytes: &[u8]) -> bool {
    let icmp = raw_icmp(got);
    icmp.first() == Some(&kind)
        && icmp.get(17) == Some(&protocol)
        && icmp.get(28 + at..28 + at + bytes.len()) == Some(bytes)
}

fn gateway() -> Result<[u8; 4], CaseError> {
    Interfaces::open()?.wait_for_eth0()?;
    let rows = routes()?;
    let row = rows.iter().find(|row| row[1] == "00000000").ok_or("there is no default route")?;
    Ok(u32::from_str_radix(&row[2], 16).map_err(|_| "the default route's gateway")?.to_ne_bytes())
}

/// Run `probe` until it succeeds, three times at most: the network may drop a
/// packet, and routers limit how often they report an error.
fn retried<T>(mut probe: impl FnMut(u16) -> Result<T, String>) -> Result<T, String> {
    probe(1).or_else(|_| probe(2)).or_else(|_| probe(3))
}

pub(super) fn icmp_raw() -> CaseResult {
    let sock = Sock::open(SOCK_RAW, ICMP)?;
    want(sock.name()?.port() == ICMP as u16, "a raw socket's port is not its protocol")?;
    // raw(7): the request arrives here too, and both come with the IP header.
    let request = echo(77, 1);
    sock.send(&request, Inet::new(LOCALHOST, 0))?;
    let ours = |kind: u8| move |got: &Received| {
        let icmp = raw_icmp(got);
        icmp.len() > 8 && icmp[0] == kind && icmp[4..8] == [0, 77, 0, 1]
    };
    for kind in [ECHO_REQUEST, ECHO_REPLY] {
        let got = sock.recv("loopback echo", 0, SOON, ours(kind))?;
        want(
            got.data[0] >> 4 == 4
                && got.data[9] == ICMP as u8
                && got.from.addr == LOCALHOST
                && raw_icmp(&got)[8..] == request[8..]
                && checksum(raw_icmp(&got)) == 0,
            format!("ICMP type {kind} arrived as {:?}", got.data),
        )?;
    }
    let gateway = gateway()?;
    retried(|sequence| {
        sock.send(&echo(78, sequence), Inet::new(gateway, 0))?;
        sock.recv("echo reply from the gateway", 0, SOON, |got| {
            got.from.addr == gateway && raw_icmp(got).starts_with(&[ECHO_REPLY, 0]) && raw_icmp(got)[4..6] == [0, 78]
        })
    })?;
    // A user may not open one, though the same user's UDP socket opens.
    as_user(super::A, || {
        drop(Sock::open(SOCK_DGRAM, 0)?);
        refused("a user's raw ICMP socket", socket(SOCK_RAW, ICMP), EPERM)
    })
}

/// Run `f` with the groups `low` to `high` allowed to ping, and put back what
/// was there before however `f` ends.
pub(super) fn with_ping_groups(low: u32, high: u32, f: impl FnOnce() -> CaseResult) -> CaseResult {
    let read = || std::fs::read_to_string(PING_GROUPS).map_err(|e| format!("{PING_GROUPS}: {e}"));
    let write = |text: &str| std::fs::write(PING_GROUPS, text).map_err(|e| format!("write {PING_GROUPS}: {e}"));
    let before = read()?;
    write(&format!("{low} {high}"))?;
    let result = read()
        .and_then(|text| want(text == format!("{low}\t{high}\n"), format!("the range reads {text:?}")))
        .map_err(CaseError::from)
        .and_then(|()| f());
    write(&before)?;
    result?;
    Ok(want(read()? == before, "the range was not put back")?)
}

pub(super) fn icmp_datagram() -> CaseResult {
    // icmp(7): by default nobody may, root included.
    let before = std::fs::read_to_string(PING_GROUPS).map_err(|e| format!("{PING_GROUPS}: {e}"))?;
    want(before == "1\t0\n", format!("the range starts as {before:?}"))?;
    refused("root's ICMP datagram socket", socket(SOCK_DGRAM, ICMP), EACCES)?;
    with_ping_groups(UA, UA, || {
        as_user(B, || refused("a socket for a user of no such group", socket(SOCK_DGRAM, ICMP), EACCES))?;
        as_user(super::A, || {
            match std::fs::write(PING_GROUPS, "0 4294967294") {
                Err(error) if error.raw_os_error() == Some(EACCES as i32) => {}
                other => return Err(format!("a user's write of the range returned {other:?}")),
            }
            let (sock, other) = (Sock::open(SOCK_DGRAM, ICMP)?, Sock::open(SOCK_DGRAM, ICMP)?);
            let to = Inet::new(LOCALHOST, 0);
            // Only echo requests go out, under an identifier the kernel chose.
            for (what, data) in [
                ("an echo reply", message(ECHO_REPLY, [0; 4], b"x")),
                ("a time exceeded", message(TIME_EXCEEDED, [0; 4], &[0; 28])),
                ("a timestamp request", message(TIMESTAMP_REQUEST, [0; 4], &[0; 12])),
                ("an echo request cut short", vec![ECHO_REQUEST, 0, 0, 0]),
            ] {
                refused(what, sock.sendto(&data, 0, Some(to)), EINVAL)?;
            }
            refused("naming an identifier", sock.bind(Inet::new(LOCALHOST, 77)), EINVAL)?;
            let request = echo(77, 5);
            other.send(&request, to)?;
            sock.send(&request, to)?;
            let (ident, others) = (sock.name()?.port(), other.name()?.port());
            want(ident != 0 && ident != 77 && ident != others, format!("identifiers {ident} and {others}"))?;
            let got = sock.recv("echo reply", 0, SOON, |_| true)?;
            want(
                got.data[..2] == [ECHO_REPLY, 0]
                    && got.data[4..6] == ident.to_be_bytes()
                    && got.data[6..] == request[6..]
                    && got.from == Inet::new(LOCALHOST, 0),
                format!("the reply from {:?} is {:?}", got.from, got.data),
            )?;
            // The other socket's reply goes to the other socket alone.
            want(sock.try_recv(0).is_err(), "a socket received another's reply")
        })
    })
}

pub(super) fn icmp_errors() -> CaseResult {
    let raw = Sock::open(SOCK_RAW, ICMP)?;
    let exceeded = |what: &str, got: &Received, to: Inet, gateway: [u8; 4]| {
        want(
            got.error()? == (EHOSTUNREACH, [2, TIME_EXCEEDED, 0], gateway) && got.from == to,
            format!("{what}'s error is {:?}, about a packet to {:?}", got.error()?, got.from),
        )
    };

    // traceroute(8)'s UDP probe: a closed port here, then a router's report.
    let udp = Sock::bound(SOCK_DGRAM, [0; 4])?;
    udp.change((IPPROTO_IP, IP_RECVERR), 0, 1)?;
    let port = udp.name()?.port;
    let closed = Sock::bound(SOCK_DGRAM, LOCALHOST)?.name()?;
    udp.send(b"closed", closed)?;
    let got = udp.recv("port unreachable", MSG_ERRQUEUE, SOON, |_| true)?;
    // No payload comes back: our port unreachable quotes the header and the
    // 64 bits RFC 792 asks for, which here are the UDP header.
    want(
        got.error()? == (ECONNREFUSED, [2, UNREACHABLE, 3], LOCALHOST) && got.from == closed,
        format!("a closed port's error is {:?}, about a packet to {:?}", got.error()?, got.from),
    )?;
    raw.recv("the port unreachable", 0, SOON, |got| quotes(got, UNREACHABLE, 17, 0, &port))?;

    let gateway = gateway()?;
    udp.change((IPPROTO_IP, IP_TTL), 64, 1)?;
    let to = Inet::new(REMOTE, PROBE_PORT);
    let got = retried(|_| {
        udp.send(b"probe", to)?;
        udp.recv("time exceeded for a UDP probe", MSG_ERRQUEUE, SOON, |_| true)
    })?;
    exceeded("the UDP probe", &got, to, gateway)?;
    raw.recv("the time exceeded", 0, SOON, |got| quotes(got, TIME_EXCEEDED, 17, 0, &port))?;

    // An echo request with a time to live of 1, from the raw socket and from a
    // datagram one, which is told of its own packet's error alone.
    raw.change((IPPROTO_IP, IP_TTL), 64, 1)?;
    let to = Inet::new(REMOTE, 0);
    retried(|sequence| {
        raw.send(&echo(79, sequence), to)?;
        raw.recv("time exceeded for a raw probe", 0, SOON, |got| {
            got.from.addr == gateway && quotes(got, TIME_EXCEEDED, 1, 4, &[0, 79])
        })
    })?;
    with_ping_groups(UA, UA, || {
        as_user(super::A, || {
            let ping = Sock::open(SOCK_DGRAM, ICMP)?;
            ping.change((IPPROTO_IP, IP_RECVERR), 0, 1)?;
            ping.change((IPPROTO_IP, IP_TTL), 64, 1)?;
            let got = retried(|sequence| {
                ping.send(&echo(0, sequence), to)?;
                ping.recv("time exceeded for a user's probe", MSG_ERRQUEUE, SOON, |_| true)
            })?;
            exceeded("the user's probe", &got, to, gateway)
        })
    })
}

/// SO_TIMESTAMP, IP_PKTINFO, and IP_RECVTTL on received and sent datagrams.
fn packet_options(eth0: [u8; 4]) -> Checked {
    let (sock, peer) = (Sock::bound(SOCK_DGRAM, [0; 4])?, Sock::bound(SOCK_DGRAM, [0; 4])?);
    for option in [(SOL_SOCKET, SO_TIMESTAMP), (IPPROTO_IP, IP_PKTINFO), (IPPROTO_IP, IP_RECVTTL)] {
        sock.change(option, 0, 1)?;
    }
    peer.change((IPPROTO_IP, IP_TTL), 64, 42)?;
    let to = Inet::new(LOCALHOST, sock.name()?.port());
    // The address to send from, with the interface left open.
    ok("sendmsg from eth0's address", peer.send_from(b"told", to, 0, eth0))?;
    let got = sock.recv("datagram", 0, SOON, |_| true)?;
    let info = got.control(IPPROTO_IP, IP_PKTINFO)?;
    want(
        got.from.addr == eth0 && info.len() == 12 && int(info) == 1 && info[4..8] == LOCALHOST && info[8..] == LOCALHOST,
        format!("IP_PKTINFO is {info:?}, from {:?}", got.from),
    )?;
    want(got.control(IPPROTO_IP, IP_TTL)? == 42i32.to_ne_bytes(), "the received TTL is not the one sent")?;
    let time = got.control(SOL_SOCKET, SO_TIMESTAMP)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
    let stamp = u64::from(u32::from_ne_bytes([time[0], time[1], time[2], time[3]]));
    want(time.len() == 16 && now.abs_diff(stamp) <= 2, format!("the timestamp is {stamp}, and the time {now}"))?;

    refused("sending from another host's address", peer.send_from(b"x", to, 0, REMOTE), ENETUNREACH)?;
    refused("sending to this host by eth0", peer.send_from(b"x", to, 2, [0; 4]), ENETUNREACH)?;
    refused("sending by an unknown interface", peer.send_from(b"x", to, 77, [0; 4]), ENODEV)
}

fn device() -> CaseResult {
    const DEVICE: (i32, i32) = (SOL_SOCKET, SO_BINDTODEVICE);
    let (sock, peer) = (Sock::bound(SOCK_DGRAM, [0; 4])?, Sock::bound(SOCK_DGRAM, [0; 4])?);
    let to = Inet::new(LOCALHOST, peer.name()?.port());
    want(sock.get(DEVICE.0, DEVICE.1)?.is_empty(), "a new socket has a device")?;
    for (name, sends) in [("lo", true), ("eth0", false), ("", true)] {
        ok("setsockopt SO_BINDTODEVICE", sock.set(DEVICE.0, DEVICE.1, name.as_bytes()))?;
        let got = sock.get(DEVICE.0, DEVICE.1)?;
        let shown = if name.is_empty() { String::new() } else { format!("{name}\0") };
        want(got == shown.as_bytes(), format!("SO_BINDTODEVICE {name:?} reads {got:?}"))?;
        let sent = sock.sendto(b"x", 0, Some(to));
        if sends {
            ok("a send on this host", sent)?;
        } else {
            refused("a send that does not leave by eth0", sent, ENETUNREACH)?;
        }
    }
    refused("an unknown interface", sock.set(DEVICE.0, DEVICE.1, b"eth7"), ENODEV)?;
    as_user(super::A, || {
        let sock = Sock::open(SOCK_DGRAM, 0)?;
        refused("a user's SO_BINDTODEVICE", sock.set(DEVICE.0, DEVICE.1, b"lo"), EPERM)
    })
}

fn reuse_port() -> CaseResult {
    const SHARE: (i32, i32) = (SOL_SOCKET, SO_REUSEPORT);
    for kind in [SOCK_DGRAM, SOCK_STREAM] {
        let first = Sock::open(kind, 0)?;
        first.change(SHARE, 0, 1)?;
        ok("bind", first.bind(Inet::new(LOCALHOST, 0)))?;
        let at = first.name()?;
        let (second, third) = (Sock::open(kind, 0)?, Sock::open(kind, 0)?);
        second.change(SHARE, 0, 1)?;
        ok("bind a shared port", second.bind(at))?;
        refused("a socket that does not share", third.bind(at), EADDRINUSE)?;
        // socket(7): against hijacking, only the same user shares a port.
        as_user(super::A, || {
            let sock = Sock::open(kind, 0)?;
            sock.change(SHARE, 0, 1)?;
            refused("another user's share of the port", sock.bind(at), EADDRINUSE)
        })?;
        if kind == SOCK_DGRAM {
            let peer = Sock::bound(kind, LOCALHOST)?;
            peer.send(b"one", at)?;
            let got = [&first, &second].map(|sock| sock.try_recv(0).is_ok());
            want(got[0] != got[1], format!("one datagram, and the sharing sockets received {got:?}"))?;
        }
    }
    Ok(())
}

fn keepalive() -> Checked {
    let (tcp, udp) = (Sock::open(SOCK_STREAM, 0)?, Sock::open(SOCK_DGRAM, 0)?);
    for (name, old, new, most) in [(TCP_KEEPIDLE, 7200, 60, 32767), (TCP_KEEPINTVL, 75, 5, 32767), (TCP_KEEPCNT, 9, 3, 127)] {
        tcp.change((IPPROTO_TCP, name), old, new)?;
        for value in [0, most + 1] {
            refused(&format!("{value} for option {name}"), tcp.set_int(IPPROTO_TCP, name, value), EINVAL)?;
        }
        refused(&format!("option {name} on UDP"), udp.set_int(IPPROTO_TCP, name, new), ENOPROTOOPT)?;
    }
    Ok(())
}

pub(super) fn socket_options() -> CaseResult {
    let eth0 = Interfaces::open()?.wait_for_eth0()?;
    packet_options(eth0)?;
    device()?;
    reuse_port()?;
    Ok(keepalive()?)
}

/// The ends of a new TCP connection: the client's, and the server's.
fn connection() -> Result<(Sock, Sock), String> {
    let listener = Sock::bound(SOCK_STREAM, LOCALHOST)?;
    ok("listen", sc(nr::LISTEN, &[listener.0 as u64, 1]))?;
    let client = Sock::open(SOCK_STREAM, 0)?;
    ok("connect", client.connect(listener.name()?))?;
    let server = Sock(ok("accept", sc(nr::ACCEPT, &[listener.0 as u64, 0, 0]))?);
    Ok((client, server))
}

/// ioctl(2) with an int: its answer.
fn int_ioctl(fd: i64, request: u64, mut value: i32) -> Result<i32, i64> {
    let ret = sc(nr::IOCTL, &[fd as u64, request, &mut value as *mut i32 as u64]);
    if ret < 0 { Err(ret) } else { Ok(value) }
}

/// SIOCATMARK and SO_OOBINLINE (sockatmark(3), socket(7)): the mark is found
/// before, at, and after the urgent byte, which stays in its place.
fn urgent_mark() -> Checked {
    let (client, server) = connection()?;
    let at = |place: &str, expected: i32| {
        let got = int_ioctl(server.0, SIOCATMARK, -1);
        want(got == Ok(expected), format!("SIOCATMARK {place} gives {got:?}"))
    };
    let read = |expected: &[u8]| {
        let got = server.recv("the stream", 0, SOON, |_| true)?.data;
        want(got == expected, format!("a read gave {got:?}, expected {expected:?}"))
    };
    at("with nothing sent", 0)?;
    server.change((SOL_SOCKET, SO_OOBINLINE), 0, 1)?;
    // The byte goes in one segment with what came before it, and then alone.
    ok("send", client.sendto(b"ab!", MSG_OOB, None))?;
    want(server.poll(POLLPRI, SOON)? & POLLPRI != 0, "the urgent byte did not come")?;
    at("before the mark", 0)?;
    refused("MSG_OOB with SO_OOBINLINE", server.try_recv(MSG_OOB).map_or_else(|e| e, |_| 0), EINVAL)?;
    read(b"ab")?;
    at("at the mark", 1)?;
    read(b"!")?;
    at("after the mark", 0)?;
    ok("send", client.sendto(b"?", MSG_OOB, None))?;
    want(server.poll(POLLPRI, SOON)? & POLLPRI != 0, "the second urgent byte did not come")?;
    at("at a byte that came alone", 1)?;
    read(b"?")?;
    at("at the end", 0)?;

    let udp = Sock::open(SOCK_DGRAM, 0)?;
    want(int_ioctl(udp.0, SIOCATMARK, 0) == Err(-ENOTTY), "a UDP socket has a mark")
}

static URGENT_SIGNALS: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_urgent(_signal: i32) {
    URGENT_SIGNALS.fetch_add(1, Ordering::Relaxed);
}

/// SIGURG goes to the owner of the socket, a process or a group, and to nobody
/// when it has none (POSIX fcntl).
fn urgent_signal() -> Checked {
    sigaction(SIGURG, Some(&Sigaction::new(on_urgent)), None).map_err(|e| format!("sigaction: {e}"))?;
    let result = urgent_owners();
    sigaction(SIGURG, Some(&Sigaction::default_action()), None).map_err(|e| format!("sigaction: {e}"))?;
    result
}

fn urgent_owners() -> Checked {
    let (client, server) = connection()?;
    let fcntl = |cmd: i32, arg: u64| sc(nr::FCNTL, &[server.0 as u64, cmd as u64, arg]);
    let pid = ok("getpid", sc(nr::GETPID, &[]))? as i32;
    let group = ok("getpgid", sc(nr::GETPGID, &[0]))? as i32;
    let owner = |kind: i32, pid: i32| {
        let mut got = OwnerEx::default();
        ok("F_GETOWN_EX", fcntl(fcntl_cmd::F_GETOWN_EX, &mut got as *mut OwnerEx as u64))?;
        want(got == OwnerEx { kind, pid }, format!("the owner is {got:?}, expected {kind} {pid}"))
    };
    // One more urgent byte, and how many signals there are once it is here.
    let hurry = |expected: u32| {
        ok("send", client.sendto(b"!", MSG_OOB, None))?;
        want(server.poll(POLLPRI, SOON)? & POLLPRI != 0, "the urgent byte did not come")?;
        let end = Instant::now() + SOON;
        while URGENT_SIGNALS.load(Ordering::Relaxed) < expected && Instant::now() < end {
            std::thread::yield_now();
        }
        let got = URGENT_SIGNALS.load(Ordering::Relaxed);
        want(got == expected, format!("{got} SIGURG came, expected {expected}"))?;
        let byte = server.try_recv(MSG_OOB).map(|got| got.data);
        want(byte.as_deref() == Ok(b"!"), format!("MSG_OOB gave {byte:?}"))
    };
    URGENT_SIGNALS.store(0, Ordering::Relaxed);
    owner(F_OWNER_PID, 0)?;
    hurry(0)?;
    ok("F_SETOWN", fcntl(fcntl_cmd::F_SETOWN, pid as u64))?;
    owner(F_OWNER_PID, pid)?;
    hurry(1)?;
    want(int_ioctl(server.0, SIOCSPGRP, -group).is_ok(), "SIOCSPGRP failed")?;
    owner(F_OWNER_PGRP, group)?;
    want(int_ioctl(server.0, FIOGETOWN, 0) == Ok(-group), "FIOGETOWN names another owner")?;
    hurry(2)?;
    refused("an owner that is not there", fcntl(fcntl_cmd::F_SETOWN, i32::MAX as u64), ESRCH)?;
    ok("F_SETOWN", fcntl(fcntl_cmd::F_SETOWN, 0))?;
    hurry(2)
}

pub(super) fn tcp_urgent() -> CaseResult {
    let (client, server) = connection()?;
    let soon = |events: i16| server.poll(events, SOON);
    let recv = |flags: u64| server.try_recv(flags).map(|got| got.data);

    let mut sent = Vec::new();
    for (data, flags) in [(&b"ab"[..], 0), (b"!", MSG_OOB), (b"cd", 0)] {
        sent.push(ok("send", client.sendto(data, flags, None))?);
    }
    want(sent == [2, 1, 2], format!("the sends took {sent:?} bytes"))?;
    // tcp(7): POLLPRI tells of urgent data, and a read stops at the mark.
    let events = soon(POLLPRI)?;
    want(events & (POLLPRI | POLLERR) == POLLPRI, format!("urgent data polls as {events:#x}"))?;
    let first = recv(0);
    want(first.as_deref() == Ok(b"ab"), format!("the read up to the mark gave {first:?}"))?;
    let urgent = recv(MSG_OOB);
    want(urgent.as_deref() == Ok(b"!"), format!("MSG_OOB gave {urgent:?}"))?;
    want(recv(MSG_OOB) == Err(-EINVAL), "MSG_OOB gave the byte twice")?;
    soon(POLLIN)?;
    let rest = recv(0);
    want(rest.as_deref() == Ok(b"cd"), format!("the read after the mark gave {rest:?}"))?;
    urgent_mark()?;
    Ok(urgent_signal()?)
}
