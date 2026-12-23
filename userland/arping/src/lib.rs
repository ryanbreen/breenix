//! arping(8): send ARP requests to a neighbour and report its replies.
//!
//! arping sends ARP (RFC 826) requests, or with -A replies, on a packet
//! socket (packet(7), SOCK_DGRAM, so the kernel adds the link header) bound
//! to one interface. It starts with link-layer broadcasts and, unless -b,
//! switches to the first replier's address. A packet socket needs
//! CAP_NET_RAW; without it, opening one fails as socket(2) fails.
//!
//! The options, the output, and the exit statuses follow the reference as
//! observed (see the suite's README).
#![forbid(unsafe_code)]
use bu_sys::netcfg::packet::LinkAddress;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::Ipv4Addr,
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};

const NAME: &str = "arping";
const USAGE: &str = "
Usage:
  arping [options] <destination>

Options:
  -f            quit on first reply
  -q            be quiet
  -b            keep on broadcasting, do not unicast
  -D            duplicate address detection mode
  -U            unsolicited ARP mode, update your neighbours
  -A            ARP answer mode, update your neighbours
  -V            print version and exit
  -c <count>    how many packets to send
  -w <timeout>  how long to wait for a reply
  -i <interval> set interval between packets (default: 1 second)
  -I <device>   which ethernet device to use
  -s <source>   source IP address
  <destination> DNS name or IP address

For more details see arping(8).
";
/// Setup failures and usage mistakes; a bad option value exits with 1.
const FAILURE: u8 = 2;
/// if_ether.h: the ARP protocol number, and ARP's IPv4 protocol type.
const ETH_P_ARP: u16 = 0x0806;
const ETH_P_IP: u16 = 0x0800;
const REQUEST: u16 = 1;
const REPLY: u16 = 2;
/// packet(7)'s packet types.
const PACKET_BROADCAST: u8 = 1;
const PACKET_OTHERHOST: u8 = 3;
const PACKET_OUTGOING: u8 = 4;
/// netdevice(7)'s interface flags.
const IFF_UP: u16 = 0x1;
const IFF_LOOPBACK: u16 = 0x8;
const IFF_NOARP: u16 = 0x80;

/// An interface, as SIOCGIFINDEX, SIOCGIFFLAGS, and SIOCGIFHWADDR report it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub name: Vec<u8>,
    pub index: i32,
    pub flags: u16,
    pub hatype: u16,
    pub address: Vec<u8>,
}

/// One frame received, with when it arrived.
pub struct Frame {
    pub payload: Vec<u8>,
    pub from: LinkAddress,
    pub at: Duration,
}

/// What arping asks of the network and the clock.
pub trait Network {
    /// Open the packet socket.
    fn open(&mut self) -> io::Result<()>;
    /// An IPv4 address for a host name, or the resolver's reason.
    fn resolve(&mut self, host: &OsStr) -> Result<Ipv4Addr, String>;
    fn device(&mut self, name: &[u8]) -> io::Result<Device>;
    /// The source address the kernel picks for `to`. It needs no route
    /// lookup of its own, so it works where `link` does not.
    fn source(&mut self, to: Ipv4Addr) -> io::Result<Ipv4Addr>;
    /// The output interface of the route the kernel resolves for `to`, from
    /// `source` when one is given, and the source address the route prefers
    /// when the kernel names one.
    fn link(&mut self, to: Ipv4Addr, source: Option<Ipv4Addr>) -> io::Result<(Vec<u8>, Option<Ipv4Addr>)>;
    /// Whether this host holds `source` (bind(2) on it).
    fn claim(&mut self, source: Ipv4Addr) -> io::Result<()>;
    fn bind(&mut self, device: &Device) -> io::Result<()>;
    fn send(&mut self, payload: &[u8], to: &LinkAddress) -> io::Result<()>;
    /// The next frame before `until`, measured from arping's start.
    fn receive(&mut self, until: Duration) -> io::Result<Option<Frame>>;
    /// Time since arping's start.
    fn now(&self) -> Duration;
    /// Whether SIGINT has arrived.
    fn interrupted(&self) -> bool;
}

/// inet_aton(3): one to four parts, each decimal, octal, or hexadecimal,
/// the last filling the remaining bytes.
fn inet_aton(text: &[u8]) -> Option<Ipv4Addr> {
    let parts: Vec<&[u8]> = text.split(|&b| b == b'.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut values = Vec::new();
    for part in &parts {
        let (digits, radix) = match part {
            [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
            [b'0', rest @ ..] if !rest.is_empty() => (rest, 8),
            _ => (*part, 10),
        };
        if digits.is_empty() && radix != 16 {
            return None;
        }
        let text = std::str::from_utf8(digits).ok()?;
        let value = if digits.is_empty() { 0 } else { u64::from_str_radix(text, radix).ok()? };
        if text.starts_with(['+', '-']) {
            return None;
        }
        values.push(value);
    }
    let (last, leading) = values.split_last()?;
    if leading.iter().any(|&v| v > 255) || *last >= 1u64 << (8 * (4 - leading.len())) {
        return None;
    }
    let mut word = *last as u32;
    for (i, &v) in leading.iter().enumerate() {
        word |= (v as u32) << (24 - 8 * i);
    }
    Some(Ipv4Addr::from(word))
}

/// rtnetlink(7) RTM_GETROUTE: ask the kernel to resolve the route to `to`,
/// from `source` when one is given, as a socket sending there resolves it
/// (local and policy rules included), and to answer with that one route.
/// netlink(7)'s header is the length, the type, NLM_F_REQUEST (1), a
/// sequence number, and a port; rtmsg follows (family AF_INET, and a /32
/// prefix for each address given), then the RTA_DST (1) attribute and, with
/// a source, RTA_SRC (2). The numbers are the rust-lang libc crate's.
#[cfg_attr(not(any(target_os = "linux", target_os = "breenix", test)), allow(dead_code))]
fn route_request(to: Ipv4Addr, source: Option<Ipv4Addr>) -> Vec<u8> {
    const RTM_GETROUTE: u16 = 26;
    let (length, source_prefix) = if source.is_some() { (44u32, 32) } else { (36, 0) };
    let mut b = Vec::with_capacity(44);
    b.extend(length.to_ne_bytes());
    b.extend(RTM_GETROUTE.to_ne_bytes());
    b.extend(1u16.to_ne_bytes());
    b.extend(1u32.to_ne_bytes());
    b.extend(0u32.to_ne_bytes());
    b.extend([2, 32, source_prefix, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    for (kind, address) in [(1u16, to)].into_iter().chain(source.map(|s| (2, s))) {
        b.extend(8u16.to_ne_bytes());
        b.extend(kind.to_ne_bytes());
        b.extend(address.octets());
    }
    b
}

/// The output interface's index and the preferred source address in the
/// kernel's answer to `route_request`: an RTM_NEWROUTE (24) message's
/// RTA_OIF (4) and RTA_PREFSRC (7) attributes. An NLMSG_ERROR (2) answer is
/// its errno; an answer without an output interface means the link cannot
/// be told, which is an error, never a guess.
#[cfg_attr(not(any(target_os = "linux", target_os = "breenix", test)), allow(dead_code))]
fn route_answer(reply: &[u8]) -> io::Result<(u32, Option<Ipv4Addr>)> {
    const NLMSG_ERROR: u16 = 2;
    const RTM_NEWROUTE: u16 = 24;
    const RTA_OIF: u16 = 4;
    const RTA_PREFSRC: u16 = 7;
    let word = |at: usize| reply.get(at..at + 4).map(|b| u32::from_ne_bytes(b.try_into().expect("four bytes")));
    let half = |at: usize| reply.get(at..at + 2).map(|b| u16::from_ne_bytes([b[0], b[1]]));
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let length = word(0).ok_or_else(bad)? as usize;
    if length < 16 || length > reply.len() {
        return Err(bad());
    }
    match half(4) {
        Some(NLMSG_ERROR) => {
            let code = word(16).ok_or_else(bad)? as i32;
            return Err(if code < 0 { io::Error::from_raw_os_error(-code) } else { bad() });
        }
        Some(RTM_NEWROUTE) => (),
        _ => return Err(bad()),
    }
    // The attributes follow the 16-byte header and the 12-byte rtmsg, each
    // its length, its type, and its data, padded to four bytes.
    let mut at = 28;
    let (mut interface, mut source) = (None, None);
    while at + 4 <= length {
        let size = half(at).ok_or_else(bad)? as usize;
        if size < 4 || at + size > length {
            return Err(bad());
        }
        match half(at + 2) {
            Some(RTA_OIF) if size == 8 => interface = word(at + 4),
            // An address is in network order, so its bytes are its octets.
            Some(RTA_PREFSRC) if size == 8 => source = word(at + 4).map(|w| Ipv4Addr::from(w.to_ne_bytes())),
            _ => (),
        }
        at += (size + 3) & !3;
    }
    let interface = interface.ok_or_else(|| io::Error::from(io::ErrorKind::NetworkUnreachable))?;
    Ok((interface, source))
}

#[derive(Default)]
struct Options {
    count: Option<u32>,
    deadline: Option<u32>,
    interval: u32,
    device: Option<Vec<u8>>,
    source: Option<OsString>,
    first: bool,
    quiet: bool,
    broadcast: bool,
    dad: bool,
    unsolicited: bool,
    advert: bool,
}

fn number(text: &OsStr, low: i64) -> Result<u32, String> {
    let shown = text.to_string_lossy();
    let invalid = || format!("invalid argument: '{shown}'");
    let trimmed = shown.trim_start();
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let range = || format!("{}: out of range: {low} <= value <= {}", invalid(), i32::MAX);
    let value: i64 = trimmed.parse().map_err(|_| range())?;
    if value < low || value > i64::from(i32::MAX) {
        return Err(range());
    }
    Ok(value as u32)
}

struct Counts {
    sent: u32,
    broadcasts_sent: u32,
    received: u32,
    requests_received: u32,
    broadcasts_received: u32,
}

fn hardware(address: &[u8]) -> String {
    address.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

pub fn run(args: &[OsString], net: &mut dyn Network, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut o = Options { interval: 1, ..Options::default() };
    let mut operands = Vec::new();
    let mut words = args.iter();
    let mut options = true;
    while let Some(arg) = words.next() {
        let bytes = arg.as_bytes();
        if !options || bytes.len() < 2 || bytes[0] != b'-' {
            operands.push(arg);
            continue;
        }
        if bytes == b"--" {
            options = false;
            continue;
        }
        // The conventions' long forms, which the reference lacks: help on
        // standard output, and the version, each with status 0.
        if bytes == b"--help" {
            let _ = out.write_all(USAGE.as_bytes());
            return 0;
        }
        if bytes == b"--version" {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
        let mut at = 1;
        while at < bytes.len() {
            let letter = bytes[at];
            at += 1;
            match letter {
                b'A' => {
                    o.advert = true;
                    o.unsolicited = true;
                }
                b'b' => o.broadcast = true,
                b'D' => {
                    o.dad = true;
                    o.first = true;
                }
                b'f' => o.first = true,
                b'q' => o.quiet = true,
                b'U' => o.unsolicited = true,
                b'V' => {
                    let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                    return 0;
                }
                b'h' => {
                    let _ = err.write_all(USAGE.as_bytes());
                    return FAILURE;
                }
                b'c' | b'w' | b'i' | b'I' | b's' => {
                    let value = if at < bytes.len() {
                        OsStr::from_bytes(&bytes[at..]).to_owned()
                    } else if let Some(next) = words.next() {
                        next.clone()
                    } else {
                        let _ = write!(err, "{NAME}: option requires an argument -- '{}'\n{USAGE}", letter as char);
                        return FAILURE;
                    };
                    at = bytes.len();
                    let parsed = match letter {
                        b'c' => number(&value, 1).map(|n| o.count = Some(n)),
                        b'w' => number(&value, 0).map(|n| o.deadline = Some(n)),
                        b'i' => number(&value, 0).map(|n| o.interval = n),
                        b'I' => {
                            o.device = Some(value.as_bytes().to_vec());
                            Ok(())
                        }
                        _ => {
                            o.source = Some(value);
                            Ok(())
                        }
                    };
                    if let Err(message) = parsed {
                        let _ = writeln!(err, "{NAME}: {message}");
                        return 1;
                    }
                }
                other => {
                    let _ = write!(err, "{NAME}: invalid option -- '{}'\n{USAGE}", other as char);
                    return FAILURE;
                }
            }
        }
    }
    let [target] = operands[..] else {
        let _ = err.write_all(USAGE.as_bytes());
        return FAILURE;
    };
    match setup(&o, target, net, out) {
        Ok(session) => session.ping(&o, net, out, err),
        Err(Stop::Status(status)) => status,
        Err(Stop::Message(message)) => {
            let _ = writeln!(err, "{NAME}: {message}");
            FAILURE
        }
    }
}

enum Stop {
    Status(u8),
    Message(String),
}

/// The strerror(3) text of a socket error, with the one arping reports for
/// a foreign source named, so no libc's own wording leaks into it.
fn reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::AddrNotAvailable => "Cannot assign requested address".into(),
        _ => bu_inet::reason(e),
    }
}

fn address(net: &mut dyn Network, host: &OsStr) -> Result<Ipv4Addr, Stop> {
    if let Some(ip) = inet_aton(host.as_bytes()) {
        return Ok(ip);
    }
    net.resolve(host).map_err(|why| Stop::Message(format!("{}: {why}", host.to_string_lossy())))
}

/// The address -s names, which must be this host's.
fn own_address(net: &mut dyn Network, text: &OsStr) -> Result<Ipv4Addr, Stop> {
    let source = address(net, text)?;
    net.claim(source).map_err(|e| Stop::Message(format!("bind: {}", reason(&e))))?;
    Ok(source)
}

struct Session {
    device: Device,
    source: Ipv4Addr,
    target: Ipv4Addr,
}

fn setup(o: &Options, target: &OsStr, net: &mut dyn Network, out: &mut dyn Write) -> Result<Session, Stop> {
    net.open().map_err(|e| Stop::Message(format!("socket: {}", reason(&e))))?;
    let target = address(net, target)?;
    let unroutable = |e: io::Error| Stop::Message(format!("connect: {}", reason(&e)));
    // With -I, the link is known and no route is looked up. Without it, a
    // source rule can decide the link, so -s goes into the lookup.
    let (name, given, preferred) = match &o.device {
        Some(name) => (name.clone(), None, None),
        None => {
            let given = o.source.as_ref().map(|text| own_address(net, text)).transpose()?;
            let (name, preferred) = net.link(target, given).map_err(unroutable)?;
            (name, given, preferred)
        }
    };
    let device = net.device(&name).map_err(|_| {
        Stop::Message(format!("Device {} not available.", String::from_utf8_lossy(&name)))
    })?;
    let shown = String::from_utf8_lossy(&device.name).into_owned();
    if device.flags & IFF_UP == 0 {
        let _ = writeln!(out, "Interface \"{shown}\" is down");
        return Err(Stop::Status(FAILURE));
    }
    if device.flags & (IFF_LOOPBACK | IFF_NOARP) != 0 {
        let _ = writeln!(out, "Interface \"{shown}\" is not ARPable");
        // Duplicate address detection succeeds where no neighbour can answer.
        return Err(Stop::Status(if o.dad { 0 } else { FAILURE }));
    }
    let source = if let Some(source) = given {
        source
    } else if let Some(text) = &o.source {
        own_address(net, text)?
    } else if o.dad {
        Ipv4Addr::UNSPECIFIED
    } else if o.unsolicited {
        target
    } else {
        match preferred {
            Some(source) => source,
            None => net.source(target).map_err(unroutable)?,
        }
    };
    net.bind(&device).map_err(|e| Stop::Message(format!("bind: {}", reason(&e))))?;
    Ok(Session { device, source, target })
}

impl Session {
    fn probe(&self, o: &Options, peer: &[u8]) -> Vec<u8> {
        let length = self.device.address.len();
        let mut p = Vec::with_capacity(8 + 2 * (length + 4));
        p.extend_from_slice(&self.device.hatype.to_be_bytes());
        p.extend_from_slice(&ETH_P_IP.to_be_bytes());
        p.push(length as u8);
        p.push(4);
        p.extend_from_slice(&(if o.advert { REPLY } else { REQUEST }).to_be_bytes());
        p.extend_from_slice(&self.device.address);
        p.extend_from_slice(&self.source.octets());
        p.extend_from_slice(if o.advert { &self.device.address } else { peer });
        p.extend_from_slice(&self.target.octets());
        p
    }

    /// An answer from the target: its operation, its sender's address, and
    /// whether it was a link-layer broadcast.
    fn answer(&self, o: &Options, frame: &Frame) -> Option<(u16, Vec<u8>)> {
        if matches!(frame.from.pkttype, PACKET_OTHERHOST | PACKET_OUTGOING) {
            return None;
        }
        let p = &frame.payload;
        let length = self.device.address.len();
        if p.len() < 8 + 2 * (length + 4) || p[4] as usize != length || p[5] != 4 {
            return None;
        }
        let word = |at: usize| u16::from_be_bytes([p[at], p[at + 1]]);
        if word(0) != self.device.hatype || word(2) != ETH_P_IP {
            return None;
        }
        let operation = word(6);
        if operation != REQUEST && operation != REPLY {
            return None;
        }
        let sender = &p[8..8 + length];
        let sender_ip = Ipv4Addr::new(p[8 + length], p[9 + length], p[10 + length], p[11 + length]);
        let at = 12 + 2 * length;
        let target_ip = Ipv4Addr::new(p[at], p[at + 1], p[at + 2], p[at + 3]);
        if sender_ip != self.target {
            return None;
        }
        if o.dad {
            // Our own probe, looped back, is no answer.
            if sender == self.device.address.as_slice() {
                return None;
            }
        } else if target_ip != self.source {
            return None;
        }
        Some((operation, sender.to_vec()))
    }

    fn ping(&self, o: &Options, net: &mut dyn Network, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
        if !o.quiet {
            let _ = writeln!(out, "ARPING {} from {} {}", self.target, self.source, String::from_utf8_lossy(&self.device.name));
            let _ = out.flush();
        }
        let broadcast = vec![0xff; self.device.address.len()];
        let mut peer = broadcast.clone();
        let mut c = Counts { sent: 0, broadcasts_sent: 0, received: 0, requests_received: 0, broadcasts_received: 0 };
        let interval = Duration::from_secs(u64::from(o.interval));
        let deadline = o.deadline.map(|s| Duration::from_secs(u64::from(s)));
        let mut next = net.now();
        let mut last_sent = None;
        'run: while !net.interrupted() {
            let now = net.now();
            // At the deadline, a probe falls due no later than it or none
            // is sent; after it, none is sent, however late a wait ended.
            if deadline.is_some_and(|d| now > d || (now == d && next > d)) {
                break;
            }
            if now >= next {
                // Without a deadline, the count is of probes, and arping
                // waits one interval after the last.
                if deadline.is_none() && o.count.is_some_and(|n| c.sent >= n) {
                    break;
                }
                let to = LinkAddress {
                    ifindex: self.device.index,
                    protocol: ETH_P_ARP,
                    hatype: self.device.hatype,
                    pkttype: 0,
                    address: peer.clone(),
                };
                if let Err(e) = net.send(&self.probe(o, &peer), &to) {
                    let _ = writeln!(err, "{NAME}: sendto: {}", reason(&e));
                    return FAILURE;
                }
                c.sent += 1;
                if peer == broadcast {
                    c.broadcasts_sent += 1;
                }
                last_sent = Some(now);
                next = now + interval;
                if deadline.is_some_and(|d| now >= d) {
                    break;
                }
            }
            // No wait runs past the deadline, whatever the interval.
            let until = deadline.map_or(next, |d| next.min(d));
            let frame = match net.receive(until) {
                Ok(Some(frame)) => frame,
                Ok(None) => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => continue,
            };
            let Some((operation, sender)) = self.answer(o, &frame) else { continue };
            c.received += 1;
            if operation == REQUEST {
                c.requests_received += 1;
            }
            if frame.from.pkttype == PACKET_BROADCAST {
                c.broadcasts_received += 1;
            }
            if !o.quiet {
                let kind = if frame.from.pkttype == PACKET_BROADCAST { "Broadcast" } else { "Unicast" };
                let what = if operation == REPLY { "reply" } else { "request" };
                let _ = write!(out, "{kind} {what} from {} [{}] ", Ipv4Addr::from(frame.payload_ip(sender.len())), hardware(&sender));
                match last_sent {
                    Some(sent) => {
                        let us = frame.at.saturating_sub(sent).as_micros();
                        let _ = writeln!(out, " {}.{:03}ms", us / 1000, us % 1000);
                    }
                    None => {
                        let _ = writeln!(out, " UNSOLICITED?");
                    }
                }
                let _ = out.flush();
            }
            if o.first {
                break 'run;
            }
            if !o.broadcast {
                peer = sender;
            }
            if deadline.is_some() && o.count.is_some_and(|n| c.received >= n) {
                break;
            }
            if deadline.is_none() && o.count.is_some_and(|n| c.sent >= n && c.received >= n) {
                break;
            }
        }
        if !o.quiet {
            let _ = writeln!(out, "Sent {} probes ({} broadcast(s))", c.sent, c.broadcasts_sent);
            let _ = write!(out, "Received {} response(s)", c.received);
            if c.requests_received > 0 || c.broadcasts_received > 0 {
                let mut parts = Vec::new();
                if c.requests_received > 0 {
                    parts.push(format!("{} request(s)", c.requests_received));
                }
                if c.broadcasts_received > 0 {
                    parts.push(format!("{} broadcast(s)", c.broadcasts_received));
                }
                let _ = write!(out, " ({})", parts.join(", "));
            }
            let _ = writeln!(out);
        }
        let answered = if o.dad {
            c.received == 0
        } else if o.unsolicited {
            true
        } else if let (Some(_), Some(n)) = (deadline, o.count) {
            c.received >= n
        } else {
            c.received > 0
        };
        u8::from(!answered)
    }
}

impl Frame {
    /// The sender's protocol address, which follows its hardware address.
    fn payload_ip(&self, length: usize) -> [u8; 4] {
        let at = 8 + length;
        [self.payload[at], self.payload[at + 1], self.payload[at + 2], self.payload[at + 3]]
    }
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod host;
#[cfg(any(target_os = "linux", target_os = "breenix"))]
use host::Host;

/// Hosts without packet sockets: opening one fails as it fails there.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
struct Host;

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
impl Host {
    fn new() -> Self {
        Host
    }
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
impl Network for Host {
    fn open(&mut self) -> io::Result<()> {
        bu_sys::netcfg::packet::PacketSocket::open(ETH_P_ARP).map(drop)
    }
    fn resolve(&mut self, _: &OsStr) -> Result<Ipv4Addr, String> {
        Err("Address family for hostname not supported".into())
    }
    fn device(&mut self, _: &[u8]) -> io::Result<Device> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn source(&mut self, _: Ipv4Addr) -> io::Result<Ipv4Addr> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn link(&mut self, _: Ipv4Addr, _: Option<Ipv4Addr>) -> io::Result<(Vec<u8>, Option<Ipv4Addr>)> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn claim(&mut self, _: Ipv4Addr) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn bind(&mut self, _: &Device) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn send(&mut self, _: &[u8], _: &LinkAddress) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn receive(&mut self, _: Duration) -> io::Result<Option<Frame>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn now(&self) -> Duration {
        Duration::ZERO
    }
    fn interrupted(&self) -> bool {
        false
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut host = Host::new();
    let status = run(&args, &mut host, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
