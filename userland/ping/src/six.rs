//! IPv6 echo requests, in the form of iputils: ping -6, and ping6.
use bu_inet::{echo::Sent, reason};
use bu_sys::{
    handlers::caught,
    icmp6::{interface_index, interface_name, source, Message, Setting, Socket, Trouble},
    signal::{sigaction, Sigaction, SIGINT, SIGQUIT},
};
pub use options::{operand, selected};
use options::{Options, Parsed};
use report::{loss, reply_time, trouble, Millis, Times};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6},
    os::fd::AsFd,
    process::ExitCode,
    time::{Duration, Instant, SystemTime},
};
mod options;
mod report;
#[cfg(test)]
mod tests;

/// The shortest interval for a user who is not root.
const USER_INTERVAL: Duration = Duration::from_millis(2);
/// The same for a multicast destination.
const USER_MULTICAST: Duration = Duration::from_secs(1);
/// How long a flood waits for a reply before the next request.
const FLOOD_WAIT: Duration = Duration::from_millis(10);
/// How long to wait for a name server.
const NAME_WAIT: Duration = Duration::from_secs(2);
/// The payload starts with the time it was sent when it has this much room.
const STAMP: usize = 16;

/// The end of a run that cannot start or go on.
pub struct Stop {
    status: u8,
    reason: OsString,
    /// Whether to point to --help.
    usage: bool,
}

impl Stop {
    fn new(status: u8, reason: impl Into<OsString>) -> Self {
        Self { status, reason: reason.into(), usage: false }
    }
    fn usage(reason: OsString) -> Self {
        Self { status: bu_diag::TROUBLE, reason, usage: true }
    }
    /// A system call that failed.
    fn call(what: &str, error: &io::Error) -> Self {
        Self::new(bu_diag::TROUBLE, format!("{what}: {}", reason(error)))
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::new(bu_diag::FAILURE, format!("write error: {}", bu_diag::file_error(&error)))
    }
}

/// Whether an address is good on one link only, so that it needs a scope.
fn link_local(ip: Ipv6Addr) -> bool {
    let [first, second, ..] = ip.octets();
    first == 0xfe && second & 0xc0 == 0x80 || first == 0xff && second & 0x0f == 2
}

/// An address with its interface's name if it is link-local, or with the
/// number of any other scope.
fn scoped(address: SocketAddrV6) -> String {
    let (ip, scope) = (address.ip(), address.scope_id());
    match scope {
        0 => ip.to_string(),
        _ => match interface_name(scope).filter(|_| link_local(*ip)) {
            Some(name) => format!("{ip}%{}", String::from_utf8_lossy(&name)),
            None => format!("{ip}%{scope}"),
        },
    }
}

/// Whether a word is an IPv4 address in one of the short forms of inet_aton(3).
fn ipv4_form(host: &str) -> bool {
    let part = |part: &str| match part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()),
    };
    host.split('.').count() <= 4 && host.split('.').all(part)
}

struct Target {
    address: SocketAddrV6,
    /// Whether the user gave the address itself.
    numeric: bool,
}

/// Find a host's IPv6 address. What follows a `%` is a scope: a number, or the
/// name of an interface for a link-local address.
fn resolve(host: &OsStr) -> Result<Target, Stop> {
    let fail = |reason: &str| {
        let mut text = host.to_os_string();
        text.push(": ");
        text.push(reason);
        Stop::new(bu_diag::TROUBLE, text)
    };
    let unknown = || fail("Name or service not known");
    let wrong_family = || fail("Address family for hostname not supported");
    let text = host.to_str().unwrap_or("");
    let (literal, scope) = text.split_once('%').map_or((text, None), |(ip, scope)| (ip, Some(scope)));
    if let Ok(ip) = literal.parse::<Ipv6Addr>() {
        let scope = match scope {
            None => 0,
            Some(scope) => interface_index(scope.as_bytes())
                .ok()
                .filter(|_| link_local(ip))
                .or_else(|| scope.parse().ok())
                .ok_or_else(unknown)?,
        };
        return Ok(Target { address: SocketAddrV6::new(ip, 0, 0, scope), numeric: true });
    }
    if ipv4_form(text) {
        return Err(wrong_family());
    }
    if text.is_empty() || text.contains([':', '%']) {
        return Err(unknown());
    }
    match bu_inet::endpoints(host.as_encoded_bytes(), 0) {
        Ok(addresses) => addresses
            .into_iter()
            .find_map(|address| match address {
                SocketAddr::V6(address) => Some(Target { address, numeric: false }),
                SocketAddr::V4(_) => None,
            })
            .ok_or_else(wrong_family),
        // glibc's words for EAI_AGAIN, and then musl's.
        Err(error) if ["Temporary failure", "Try again"].iter().any(|words| error.to_string().contains(words)) => {
            Err(fail("Temporary failure in name resolution"))
        }
        Err(_) => Err(unknown()),
    }
}

/// Whether a host has an IPv6 address.
pub fn has_address(host: &OsStr) -> bool {
    resolve(host).is_ok()
}

/// One request, which its sequence number finds.
#[derive(Clone, Copy)]
struct Request {
    sent: Sent,
    /// The number of this request, counted from 1.
    number: u64,
    answered: bool,
}

/// What a payload holds: the time it was sent, where there is room for it, and
/// then the pattern over and over, or bytes that count up from their place.
fn payload(size: usize, pattern: Option<&[u8]>, sent: SystemTime) -> Vec<u8> {
    let start = if size >= STAMP { STAMP } else { 0 };
    let fill = |at: usize| match pattern {
        Some(pattern) if !pattern.is_empty() => pattern[(at - start) % pattern.len()],
        _ => at as u8,
    };
    let since = sent.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let mut data = Vec::with_capacity(size);
    if start > 0 {
        data.extend(since.as_secs().to_ne_bytes());
        data.extend(u64::from(since.subsec_micros()).to_ne_bytes());
    }
    data.extend((start..size).map(fill));
    data
}

/// The identifier and the sequence number of an echo message of this type.
fn echo(data: &[u8], kind: u8) -> Option<(u16, u16)> {
    let header = data.first_chunk::<8>().filter(|header| header[..2] == [kind, 0])?;
    Some((u16::from_be_bytes([header[4], header[5]]), u16::from_be_bytes([header[6], header[7]])))
}

const REQUEST: u8 = 128;
const REPLY: u8 = 129;

/// When to send, and when to stop.
struct Schedule {
    count: Option<u64>,
    /// The time between two requests, or the least of it.
    interval: Duration,
    /// Send as soon as a reply arrives.
    on_reply: bool,
    /// How long to wait for that reply.
    patience: Duration,
    preload: u64,
    linger: Option<Duration>,
    /// Whether there is a deadline, which keeps requests going past the count.
    deadline: bool,
}

/// What happened so far.
#[derive(Default)]
struct Progress {
    sent: u64,
    received: u64,
    duplicates: u64,
    errors: u64,
    /// The highest request that got a reply.
    answered: u64,
    /// The times of the first and the last request.
    first: Option<Instant>,
    last: Option<Instant>,
    /// The most requests that were under way when a reply arrived.
    pipe: u64,
    times: Times,
}

enum Next {
    Send,
    Finish,
    /// Wait for a message until then, or without a limit.
    Wait(Option<Instant>),
}

impl Schedule {
    fn new(o: &Options, root: bool) -> Self {
        let least = if root { Duration::ZERO } else { USER_INTERVAL };
        let interval = match o.interval {
            Some(interval) if o.adaptive => interval.max(least),
            Some(interval) => interval,
            None if o.adaptive => least,
            None if o.flood => Duration::ZERO,
            None => Duration::from_secs(1),
        };
        Self {
            count: o.count,
            interval,
            on_reply: o.adaptive || interval.is_zero(),
            patience: if o.adaptive { Duration::from_secs(1) } else { FLOOD_WAIT },
            preload: o.preload,
            linger: o.linger,
            deadline: o.deadline.is_some(),
        }
    }

    fn next(&self, progress: &Progress, now: Instant) -> Next {
        let Some(last) = progress.last else {
            return Next::Send;
        };
        let enough = self.count.is_some_and(|count| {
            let all_sent = progress.sent >= count && !self.deadline;
            progress.received >= count || all_sent && progress.received + progress.errors >= count
        });
        if enough || self.deadline && progress.errors > 0 {
            return Next::Finish;
        }
        if self.deadline || self.count.is_none_or(|count| progress.sent < count) {
            let at = if progress.sent < self.preload {
                last
            } else if self.on_reply && progress.sent - progress.answered >= self.preload {
                last + self.interval.max(self.patience)
            } else {
                last + self.interval
            };
            return if now >= at { Next::Send } else { Next::Wait(Some(at)) };
        }
        // All are sent. Without any reply the linger time counts, and else
        // twice the longest round trip so far.
        let wait = if progress.received == 0 {
            self.linger
        } else {
            Some(Duration::from_micros(2 * progress.times.max).max(self.interval).max(FLOOD_WAIT))
        };
        match wait.map(|wait| last + wait) {
            Some(at) if now >= at => Next::Finish,
            at => Next::Wait(at),
        }
    }
}

struct Run<'a> {
    name: &'a str,
    o: &'a Options,
    socket: Socket,
    target: Target,
    identifier: u16,
    schedule: Schedule,
    progress: Progress,
    /// The latest requests, by sequence number.
    requests: Vec<Option<Request>>,
    buffer: Vec<u8>,
    /// The names found so far, where names are wanted.
    names: Option<HashMap<Ipv6Addr, Option<Vec<u8>>>>,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

impl Run<'_> {
    /// Whether to print a line for each message.
    fn lines(&self) -> bool {
        !self.o.quiet && !self.o.flood
    }

    fn stamp(&mut self) -> io::Result<()> {
        if self.o.stamps {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            write!(self.out, "[{}.{:06}] ", now.as_secs(), now.subsec_micros())?;
        }
        Ok(())
    }

    /// Print an address, after its name if it has one.
    fn who(&mut self, address: SocketAddrV6) -> io::Result<()> {
        let text = scoped(address);
        if let Some(names) = &mut self.names {
            let ip = *address.ip();
            let name = names.entry(ip).or_insert_with(|| bu_dns::name_of(ip.into(), NAME_WAIT));
            if let Some(name) = name {
                self.out.write_all(name)?;
                return write!(self.out, " ({text})");
            }
        }
        self.out.write_all(text.as_bytes())
    }

    /// Print what a flood shows for one event.
    fn mark(&mut self, text: &str) -> io::Result<()> {
        if self.o.flood && !self.o.quiet {
            self.out.write_all(text.as_bytes())?;
            self.out.flush()?;
        }
        Ok(())
    }

    fn send(&mut self) -> io::Result<()> {
        let number = self.progress.sent + 1;
        let sequence = number as u16;
        if self.o.missing && number > 1 && self.lines() {
            let last = usize::from(sequence.wrapping_sub(1));
            if self.requests[last].is_some_and(|request| !request.answered) {
                self.stamp()?;
                writeln!(self.out, "no answer yet for icmp_seq={last}")?;
            }
        }
        let sent = Sent::now();
        let mut packet = vec![REQUEST, 0, 0, 0];
        packet.extend(self.identifier.to_be_bytes());
        packet.extend(sequence.to_be_bytes());
        packet.extend(payload(self.o.size, self.o.pattern.as_deref(), sent.wall()));
        let at = usize::from(sequence);
        if self.requests.len() <= at {
            self.requests.resize(at + 1, None);
        }
        self.requests[at] = Some(Request { sent, number, answered: false });
        let now = Instant::now();
        self.progress.first.get_or_insert(now);
        self.progress.last = Some(now);
        self.progress.sent = number;
        self.mark(".")?;
        let target = (!self.o.connect).then_some(self.target.address);
        let mut result = self.socket.send(&packet, target);
        // A send also reports an error that an earlier request met. That one
        // waits in the queue, and this request was not sent.
        if result.is_err() && self.errors()? {
            result = self.socket.send(&packet, target);
        }
        if let Err(error) = result {
            self.progress.errors += 1;
            if self.o.flood {
                self.mark("E")?;
            } else {
                writeln!(self.err, "{}: sendmsg: {}", self.name, reason(&error))?;
            }
        }
        if let Some(identifier) = self.socket.identifier() {
            self.identifier = identifier;
        }
        Ok(())
    }

    /// Report the errors that wait in the queue. True if there was one.
    fn errors(&mut self) -> io::Result<bool> {
        let mut found = false;
        while let Ok(Some(message)) = self.socket.error(&mut self.buffer) {
            found = true;
            if let (Some(trouble), Some(from)) = (message.trouble, message.from) {
                let request = echo(&self.buffer[..message.size], REQUEST);
                self.trouble(request, trouble, from)?;
            }
        }
        Ok(found)
    }

    /// Report an error about one of this run's requests.
    fn trouble(&mut self, request: Option<(u16, u16)>, error: Trouble, from: SocketAddrV6) -> io::Result<()> {
        let Some((_, sequence)) = request.filter(|(identifier, _)| *identifier == self.identifier) else {
            return Ok(());
        };
        if error.target != *self.target.address.ip() {
            return Ok(());
        }
        if self.requests.get(usize::from(sequence)).is_none_or(Option::is_none) {
            return Ok(());
        }
        self.progress.errors += 1;
        self.mark("\x08E")?;
        if self.lines() {
            self.stamp()?;
            write!(self.out, "From ")?;
            self.who(from)?;
            writeln!(self.out, " icmp_seq={sequence} {}", trouble(error))?;
        }
        Ok(())
    }

    /// An error on a host without an error queue arrives as a message, with
    /// the packet it is about after its own header.
    fn quoted(&mut self, message: &Message, from: SocketAddrV6) -> io::Result<()> {
        if cfg!(any(target_os = "linux", target_os = "breenix")) {
            return Ok(());
        }
        let data = &self.buffer[..message.size];
        let (Some(header), Some(packet)) = (data.first_chunk::<8>(), data.get(8..)) else {
            return Ok(());
        };
        let Some(target) = packet.get(24..40).and_then(|ip| ip.first_chunk::<16>()) else {
            return Ok(());
        };
        // The next header is ICMPv6.
        if packet[6] != 58 {
            return Ok(());
        }
        let info = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let error = Trouble { target: Ipv6Addr::from(*target), kind: header[0], code: header[1], info };
        let request = echo(&packet[40..], REQUEST);
        self.trouble(request, error, from)
    }

    fn reply(&mut self, message: &Message, from: SocketAddrV6) -> io::Result<()> {
        let data = &self.buffer[..message.size];
        let Some((identifier, sequence)) = echo(data, REPLY).filter(|(id, _)| *id == self.identifier) else {
            return Ok(());
        };
        let Some(Some(request)) = self.requests.get_mut(usize::from(sequence)) else {
            return Ok(());
        };
        let body = &data[8..];
        let sent = payload(self.o.size, self.o.pattern.as_deref(), request.sent.wall());
        let multicast = self.target.address.ip().is_multicast();
        let stranger = !multicast && from.ip() != self.target.address.ip();
        // Another host's reply with another payload answers another command
        // that uses the same identifier.
        if stranger && body != sent {
            return Ok(());
        }
        let damaged = body.iter().zip(&sent).position(|(got, want)| got != want);
        let damaged = damaged.or((body.len() != sent.len()).then(|| body.len().min(sent.len())));
        let duplicate = std::mem::replace(&mut request.answered, true);
        let arrival = message.time.filter(|_| !self.o.user_time);
        let micros = u64::try_from(request.sent.elapsed(arrival).as_micros()).unwrap_or(u64::MAX);
        let number = request.number;
        let progress = &mut self.progress;
        if duplicate {
            progress.duplicates += 1;
        } else {
            progress.received += 1;
            progress.answered = progress.answered.max(number);
            progress.pipe = progress.pipe.max(progress.sent - number + 1);
        }
        let timed = self.o.size >= STAMP;
        if timed {
            progress.times.add(micros);
        }
        self.mark("\x08 \x08")?;
        if self.lines() {
            self.stamp()?;
            write!(self.out, "{} bytes from ", message.size)?;
            self.who(from)?;
            write!(self.out, ": icmp_seq={sequence}")?;
            if self.o.verbose && (self.socket.raw || self.o.identifier.is_some()) {
                write!(self.out, " ident={identifier}")?;
            }
            if let Some(hops) = message.hops {
                write!(self.out, " ttl={hops}")?;
            }
            if timed {
                write!(self.out, " time={} ms", reply_time(micros, self.o.precise))?;
            }
            if duplicate && (!multicast || self.o.verbose) {
                write!(self.out, " (DUP!)")?;
            }
            if stranger {
                write!(self.out, " (DIFFERENT ADDRESS!)")?;
            }
            if let Some(at) = damaged {
                write!(self.out, " (damaged at data byte {at})")?;
            }
        }
        if self.o.audible && !self.o.quiet {
            write!(self.out, "\x07")?;
        }
        if self.lines() {
            writeln!(self.out)?;
        }
        Ok(())
    }

    /// Handle the messages that have arrived, up to the last one wanted.
    fn drain(&mut self) -> io::Result<()> {
        loop {
            self.errors()?;
            if matches!(self.schedule.next(&self.progress, Instant::now()), Next::Finish) {
                return Ok(());
            }
            let message = match self.socket.receive(&mut self.buffer) {
                Ok(message) => message,
                // Nothing waits, or an earlier request met an error, which the
                // queue details.
                Err(_) => return Ok(()),
            };
            let Some(from) = message.from else {
                continue;
            };
            match self.buffer.first() {
                Some(1..=4) => self.quoted(&message, from)?,
                _ => self.reply(&message, from)?,
            }
        }
    }

    fn run(&mut self) -> io::Result<()> {
        let (stops, asks) = (caught(SIGINT), caught(SIGQUIT));
        let mut answered_asks = asks;
        sigaction(SIGINT, Some(&Sigaction::counted()), None)?;
        sigaction(SIGQUIT, Some(&Sigaction::counted()), None)?;
        let end = self.o.deadline.map(|time| Instant::now() + time);
        while caught(SIGINT) == stops {
            if caught(SIGQUIT) != answered_asks {
                answered_asks = caught(SIGQUIT);
                self.status()?;
            }
            let now = Instant::now();
            if end.is_some_and(|end| now >= end) {
                break;
            }
            let until = match self.schedule.next(&self.progress, now) {
                Next::Finish => break,
                Next::Send => {
                    self.send()?;
                    if self.progress.sent >= self.o.preload {
                        self.drain()?;
                    }
                    continue;
                }
                Next::Wait(until) => until,
            };
            let until = [until, end].into_iter().flatten().min();
            let wait = until.map_or(Duration::from_secs(3600), |until| until.saturating_duration_since(now));
            match bu_sys::screen::poll_input(Some(self.socket.as_fd()), wait) {
                Ok(true) => self.drain()?,
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The totals so far, for the quit signal.
    fn status(&mut self) -> io::Result<()> {
        let Progress { sent, received, times, .. } = &self.progress;
        let lost = sent.saturating_sub(*received) * 100 / sent.max(&1);
        write!(self.err, "\r{received}/{sent} packets, {lost}% loss")?;
        if !times.is_empty() {
            write!(self.err, ", min/avg/ewma/max = {} ms", times.status())?;
        }
        writeln!(self.err)
    }

    fn summary(&mut self) -> io::Result<()> {
        let Progress { sent, received, duplicates, errors, pipe, times, .. } = &self.progress;
        let out = &mut *self.out;
        write!(out, "\n--- ")?;
        out.write_all(self.o.host.as_encoded_bytes())?;
        write!(out, " ping statistics ---\n{sent} packets transmitted, {received} received")?;
        if *duplicates > 0 {
            write!(out, ", +{duplicates} duplicates")?;
        }
        if *errors > 0 {
            write!(out, ", +{errors} errors")?;
        }
        let span = match (self.progress.first, self.progress.last) {
            (Some(first), Some(last)) => last - first,
            _ => Duration::ZERO,
        };
        writeln!(out, ", {}% packet loss, time {}ms", loss(*sent, *received), span.as_millis())?;
        if !times.is_empty() {
            write!(out, "rtt min/avg/max/mdev = {} ms", times.summary())?;
            if *pipe > 1 {
                write!(out, ", pipe {pipe}")?;
            }
            if *sent > 1 && (self.o.flood || self.schedule.on_reply) {
                let gap = Millis((span.as_micros() / u128::from(sent - 1)) as u64);
                write!(out, ", ipg/ewma {gap}/{} ms", times.smooth())?;
            }
        }
        writeln!(out)?;
        out.flush()
    }

    fn exit(&self) -> ExitCode {
        let short = self.schedule.deadline && self.o.count.is_some_and(|count| self.progress.received < count);
        ExitCode::from(if self.progress.received == 0 || short { bu_diag::FAILURE } else { bu_diag::SUCCESS })
    }
}

/// The interface of `-I`.
struct Device<'a> {
    name: &'a OsStr,
    index: u32,
}

/// Set what the options ask of the socket.
fn configure(socket: &Socket, o: &Options, name: &str, err: &mut dyn Write) -> Result<(), Stop> {
    let set = |setting, value: Option<i32>, what: &str| match value.map(|value| socket.set(setting, value)) {
        Some(Err(error)) => Err(Stop::call(what, &error)),
        _ => Ok(()),
    };
    if o.debug {
        // Linux lets only an administrator set it, and then nothing reads it.
        let _ = socket.set(Setting::Debug, 1);
    }
    set(Setting::DontRoute, o.direct.then_some(1), "SO_DONTROUTE")?;
    set(Setting::MulticastLoop, o.no_loop.then_some(0), "IPV6_MULTICAST_LOOP")?;
    set(Setting::UnicastHops, o.hops, "IPV6_UNICAST_HOPS")?;
    set(Setting::MulticastHops, o.hops, "IPV6_MULTICAST_HOPS")?;
    set(Setting::TrafficClass, o.class, "IPV6_TCLASS")?;
    set(Setting::Discovery, o.discovery, "IPV6_MTU_DISCOVER")?;
    // The BSDs' buffers hold 8 KiB, and a request to this host comes back
    // together with its reply.
    let larger = cfg!(any(target_os = "macos", target_os = "freebsd")).then_some(4 * o.size as i32 + 16384);
    set(Setting::SendBuffer, o.send_buffer.or(larger), "SO_SNDBUF")?;
    set(Setting::ReceiveBuffer, larger, "SO_RCVBUF")?;
    if let Some(mark) = o.mark {
        if let Err(error) = socket.set(Setting::Mark, mark as i32) {
            writeln!(err, "{name}: WARNING: failed to set mark: {mark}: {}", reason(&error))?;
            if error.kind() == io::ErrorKind::PermissionDenied {
                let need = "cap_net_admin+p or cap_net_raw+p (since Linux 5.17)";
                writeln!(err, "{name}: => missing {need} capability?")?;
            }
        }
    }
    socket.request_details();
    Ok(())
}

fn open(o: &Options, name: &str, err: &mut dyn Write) -> Result<Socket, Stop> {
    Socket::open(o.identifier == Some(0)).or_else(|(error, raw)| {
        let kind = if raw { "SOCK_RAW" } else { "SOCK_DGRAM" };
        writeln!(err, "{name}: socktype: {kind}")?;
        let stop = Stop::call("socket", &error);
        if error.kind() != io::ErrorKind::PermissionDenied {
            return Err(stop);
        }
        writeln!(err, "{name}: {}", stop.reason.display())?;
        Err(Stop::new(stop.status, "=> missing cap_net_raw+p capability or setuid?"))
    })
}

/// Whether to print names. Those of a numeric host or a flood take an option.
fn wants_names(o: &Options, numeric: bool, name: &str, err: &mut dyn Write) -> io::Result<bool> {
    if let Some(names) = o.names {
        return Ok(names);
    }
    if numeric || o.flood {
        return Ok(false);
    }
    let off = std::env::var_os("IPUTILS_PING_PTR_LOOKUP").is_some_and(|value| value == "0");
    if off {
        writeln!(err, "{name}: WARNING: reverse DNS resolution (PTR lookup) disabled, enforce with -H")?;
    }
    Ok(!off)
}

fn start(name: &str, o: &Options, root: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<ExitCode, Stop> {
    for warning in &o.warnings {
        writeln!(err, "{name}: {warning}")?;
    }
    let socket = open(o, name, err)?;
    let mut target = resolve(&o.host)?;
    let shown = scoped(target.address);
    let names = wants_names(o, target.numeric, name, err)?;
    let device = match &o.device {
        None => None,
        Some(name) => {
            let unknown = |_| Stop::new(bu_diag::TROUBLE, format!("unknown iface: {}", bu_diag::option_value(name)));
            Some(Device { name, index: interface_index(name.as_encoded_bytes()).map_err(unknown)? })
        }
    };
    if let Some(pattern) = o.pattern.as_ref().filter(|_| !o.quiet) {
        write!(out, "PATTERN: 0x")?;
        pattern.iter().try_for_each(|byte| write!(out, "{byte:02x}"))?;
        writeln!(out)?;
    }
    configure(&socket, o, name, err)?;

    let ip = *target.address.ip();
    let schedule = Schedule::new(o, root);
    if ip.is_multicast() && !root && schedule.interval < USER_MULTICAST {
        let reason = "minimal interval for multicast ping for user must be >= 1000 ms, use -i 1 (or higher)";
        return Err(Stop::new(bu_diag::TROUBLE, reason));
    }
    let ambiguous = link_local(ip) && target.address.scope_id() == 0;
    if ambiguous && !socket.raw {
        let hint = "use: address%<ifname|scope-id>";
        writeln!(
            err,
            "{name}: Warning: IPv6 link-local address on ICMP datagram socket may require ifname or scope-id => {hint}"
        )?;
    }
    let local = match &device {
        Some(device) if ambiguous => {
            let device_name = bu_diag::option_value(device.name);
            writeln!(
                err,
                "{name}: Warning: source address might be selected on device other than: {device_name}"
            )?;
            target.address.set_scope_id(device.index);
            Ipv6Addr::UNSPECIFIED
        }
        _ => {
            let device = device.as_ref().map(|device| (device.name.as_encoded_bytes(), device.index));
            match source(target.address, device) {
                Ok(local) => *local.ip(),
                Err(_) if ambiguous => Ipv6Addr::UNSPECIFIED,
                Err(error) => return Err(Stop::call("connect", &error)),
            }
        }
    };
    let local = o.source.unwrap_or(local);
    if let Some(device) = &device {
        let bound = socket.bind_device(device.name.as_encoded_bytes(), device.index);
        if ip.is_multicast() {
            socket
                .set(Setting::MulticastInterface, device.index as i32)
                .map_err(|error| Stop::call("IPV6_MULTICAST_IF", &error))?;
        } else if let Err(error) = bound {
            // The scope alone picks a link-local address's interface.
            if o.sticky || !link_local(ip) {
                return Err(Stop::call(&format!("SO_BINDTODEVICE {}", bu_diag::option_value(device.name)), &error));
            }
        }
    }
    let wanted = o.identifier.filter(|identifier| *identifier != 0);
    let port = wanted.filter(|_| !socket.raw && cfg!(any(target_os = "linux", target_os = "breenix")));
    if o.sticky || port.is_some() {
        let address = if o.sticky { local } else { Ipv6Addr::UNSPECIFIED };
        let scope = if link_local(address) { target.address.scope_id() } else { 0 };
        socket
            .bind(SocketAddrV6::new(address, port.unwrap_or(0), 0, scope))
            .map_err(|error| Stop::call("bind icmp socket", &error))?;
    }
    if o.connect {
        socket.connect(target.address).map_err(|error| Stop::call("connect", &error))?;
    }

    write!(out, "PING ")?;
    out.write_all(o.host.as_encoded_bytes())?;
    write!(out, " ({shown})")?;
    if o.sticky || device.is_some() {
        write!(out, " from {local} ")?;
        out.write_all(device.as_ref().map_or(&[], |device| device.name.as_encoded_bytes()))?;
        write!(out, ":")?;
    }
    writeln!(out, " {} data bytes", o.size)?;
    if !root && !o.adaptive && schedule.interval < USER_INTERVAL {
        let reason = "cannot flood, minimal interval for user must be >= 2 ms, use -i 0.002 (or higher)";
        return Err(Stop::new(bu_diag::TROUBLE, reason));
    }
    let mut run = Run {
        name,
        o,
        socket,
        target,
        identifier: wanted.unwrap_or(std::process::id() as u16),
        schedule,
        progress: Progress::default(),
        requests: Vec::new(),
        buffer: vec![0; 65535 + 48],
        names: names.then(HashMap::new),
        out,
        err,
    };
    run.run()?;
    run.summary()?;
    Ok(run.exit())
}

/// Run the IPv6 form under a command's name.
pub fn main(name: &str, version: &str, args: &[OsString]) -> ExitCode {
    let diagnostics = bu_diag::Diagnostics(name);
    let root = bu_sys::user_ids().0 == 0;
    let mut out = io::stdout().lock();
    let mut err = io::LineWriter::new(io::stderr().lock());
    let stop = match options::parse(args, root) {
        Ok(Parsed::Help) => {
            let result = write!(out, "Usage: {name} [options] HOST\n{}", options::HELP);
            return diagnostics.finish(result, bu_diag::SUCCESS);
        }
        Ok(Parsed::Version) => {
            let result = writeln!(out, "{}", bu_diag::version_line(name, version));
            return diagnostics.finish(result, bu_diag::SUCCESS);
        }
        Ok(Parsed::Run(o)) => match start(name, &o, root, &mut out, &mut err) {
            Ok(status) => return status,
            Err(stop) => stop,
        },
        Err(stop) => stop,
    };
    let _ = out.flush();
    let mut line = OsString::from(format!("{name}: "));
    line.push(&stop.reason);
    line.push("\n");
    if stop.usage {
        line.push(format!("Try '{name} --help' for more information.\n"));
    }
    let _ = err.write_all(line.as_encoded_bytes()).and_then(|()| err.flush());
    ExitCode::from(stop.status)
}
