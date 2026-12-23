//! IPv4 echo requests with separate send and final-reply deadlines, and the
//! IPv6 form of ping -6 and ping6.
#![forbid(unsafe_code)]
use bu_inet::echo::{destination, Probe};
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use bu_sys::{
    handlers::caught,
    signal::{sigaction, Sigaction, SIGINT},
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};
mod six;
#[cfg(test)]
mod tests;

const HELP: &str = "Usage: ping [OPTION]... HOST
Measure IPv4 echo delivery and round-trip times.
  -4                    use IPv4 only
  -6                    use IPv6 only, with the options of 'ping -6 --help'
  -c, --count=N         send N requests
  -i, --interval=SEC    seconds between requests (default 1)
  -W, --linger=SEC      wait this long after the last send (default 10)
  -s, --size=N          data bytes per request (default 56)
  -q, --quiet           omit individual replies
A host with an IPv6 address and no IPv4 address gets the IPv6 form.
Interrupt to print the totals and stop.";

const MISSING: &str =
    "missing host operand\nTry 'ping --help' or 'ping --usage' for more information.";

struct Options<'a> {
    ipv4: bool,
    host: &'a OsStr,
    count: Option<u64>,
    interval: Duration,
    linger: Duration,
    size: usize,
    quiet: bool,
}
impl<'a> Options<'a> {
    fn parse(args: &'a [OsString]) -> Result<Self, OsString> {
        let parsed = bu_opt::getopt_native(
            &[
                Spec::short_only("ipv4", '4'),
                Spec::new("quiet", Some('q'), Flag),
                Spec::new("count", Some('c'), Required),
                Spec::new("interval", Some('i'), Required),
                Spec::new("linger", Some('W'), Required),
                Spec::new("size", Some('s'), Required),
            ],
            args,
        )?;
        let [host] = parsed.operands.as_slice() else {
            return Err(if parsed.operands.is_empty() {
                MISSING
            } else {
                "expected one destination"
            }
            .into());
        };
        let mut o = Self {
            ipv4: false,
            host,
            count: None,
            interval: Duration::from_secs(1),
            linger: Duration::from_secs(10),
            size: 56,
            quiet: false,
        };
        for opt in parsed.options {
            let value = opt.value.unwrap_or_default();
            let invalid = || {
                let mut e = OsString::from(format!("invalid {}: ", opt.name));
                e.push(value);
                e
            };
            let v = value.to_str().ok_or_else(invalid)?;
            match opt.name {
                "quiet" => o.quiet = true,
                "ipv4" => o.ipv4 = true,
                "count" => o.count = Some(v.parse().ok().filter(|n| *n > 0).ok_or_else(invalid)?),
                "interval" => {
                    let sec = v
                        .parse::<f64>()
                        .ok()
                        .filter(|n| (0.001..=f64::from(i32::MAX)).contains(n))
                        .ok_or_else(invalid)?;
                    o.interval = Duration::from_secs_f64(sec);
                }
                "linger" => {
                    o.linger = Duration::from_secs(v.parse::<u32>().map_err(|_| invalid())?.into())
                }
                "size" => o.size = v.parse().ok().filter(|n| *n <= 65507).ok_or_else(invalid)?,
                _ => unreachable!(),
            }
        }
        Ok(o)
    }
    fn deadline(&self, at: Instant, sent: u64) -> Instant {
        at + if self.count == Some(sent) {
            self.linger
        } else {
            self.interval
        }
    }
}

// Keep the last 4096 sends, even for an indefinite run. Removing a slot
// on the first valid reply prevents duplicates from inflating delivery.
const WINDOW: usize = 4096;
struct Pending<T>(Vec<Option<(u16, T)>>);
impl<T: Copy> Default for Pending<T> {
    fn default() -> Self {
        Self(vec![None; WINDOW])
    }
}
impl<T> Pending<T> {
    fn insert(&mut self, seq: u16, value: T) {
        self.0[seq as usize % WINDOW] = Some((seq, value))
    }
    fn take(&mut self, seq: u16) -> Option<T> {
        let slot = &mut self.0[seq as usize % WINDOW];
        if slot.as_ref()?.0 != seq {
            return None;
        }
        slot.take().map(|(_, t)| t)
    }
}

#[derive(Default)]
struct Stats {
    n: u64,
    min: f64,
    mean: f64,
    max: f64,
    m2: f64,
}
impl Stats {
    fn add(&mut self, ms: f64) {
        if self.n == 0 {
            self.min = ms
        }
        self.n += 1;
        self.min = self.min.min(ms);
        self.max = self.max.max(ms);
        let delta = ms - self.mean;
        self.mean += delta / self.n as f64;
        self.m2 += delta * (ms - self.mean);
    }
}

fn run(o: Options, ip: Ipv4Addr) -> io::Result<ExitCode> {
    let mut probe = Probe::new(SocketAddrV4::new(ip, 0), o.size)?;
    let mut out = io::stdout().lock();
    let start = caught(SIGINT);
    sigaction(SIGINT, Some(&Sigaction::counted()), None)?;
    write!(out, "PING ")?;
    out.write_all(o.host.as_encoded_bytes())?;
    writeln!(out, " ({ip}): {} data bytes", o.size)?;
    let mut pending = Pending::default();
    let mut stats = Stats::default();
    let mut sent = 0;
    let mut deadline = Instant::now();
    let timed = o.size >= 16;
    while caught(SIGINT) == start {
        let now = Instant::now();
        if now >= deadline {
            if o.count == Some(sent) {
                break;
            }
            let seq = sent as u16;
            pending.insert(seq, probe.send(seq, None)?);
            sent += 1;
            deadline = o.deadline(now, sent);
        }
        let answer = match probe.receive(deadline) {
            Ok(Some(a)) => a,
            Ok(None) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let Some(stamp) = pending.take(answer.seq) else {
            continue;
        };
        if let Some((kind, code)) = answer.error {
            if !o.quiet {
                writeln!(
                    out,
                    "From {}: icmp_seq={} ICMP type {kind} code {code}",
                    answer.from, answer.seq
                )?
            }
            continue;
        }
        let ms = stamp.elapsed(answer.time).as_secs_f64() * 1000.;
        stats.add(ms);
        if !o.quiet {
            write!(
                out,
                "{} bytes from {ip}: icmp_seq={}",
                o.size + 8,
                answer.seq
            )?;
            if let Some(ttl) = answer.ttl {
                write!(out, " ttl={ttl}")?
            }
            if timed {
                write!(out, " time={ms:.3} ms")?
            }
            writeln!(out)?;
        }
        if o.count == Some(stats.n) {
            break;
        }
    }
    write!(out, "--- ")?;
    out.write_all(o.host.as_encoded_bytes())?;
    writeln!(out, " ping statistics ---")?;
    let loss = (u128::from(sent - stats.n) * 100) / u128::from(sent.max(1));
    writeln!(
        out,
        "{sent} packets transmitted, {} packets received, {loss}% packet loss",
        stats.n
    )?;
    if timed && stats.n > 0 {
        writeln!(
            out,
            "round-trip min/avg/max/stddev = {:.3}/{:.3}/{:.3}/{:.3} ms",
            stats.min,
            stats.mean,
            stats.max,
            (stats.m2 / stats.n as f64).sqrt()
        )?
    }
    Ok(if stats.n > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The form of a command line that does not ask for IPv6.
enum Form<'a> {
    Four(Options<'a>, Ipv4Addr),
    Six,
}
impl<'a> Form<'a> {
    /// A destination with only an IPv6 address takes the options of that form,
    /// so arguments that are wrong for IPv4 are an error only for another one.
    fn choose(args: &'a [OsString]) -> Result<Self, OsString> {
        let o = match Options::parse(args) {
            Ok(o) => o,
            Err(e) => {
                let only_six = |host: &&OsStr| destination(host).is_err() && six::has_address(host);
                return six::operand(args).filter(only_six).map(|_| Self::Six).ok_or(e);
            }
        };
        match destination(o.host) {
            Ok(ip) => Ok(Self::Four(o, ip)),
            Err(_) if !o.ipv4 && six::has_address(o.host) => Ok(Self::Six),
            Err(e) => Err(e.to_string().into()),
        }
    }
}

/// A lone --help or -? prints the help text.
fn help(args: &[OsString]) -> bool {
    matches!(args, [arg] if arg == "--help" || arg == "-?")
}

/// ping6, which is ping with IPv6 as its default.
pub fn main6(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    six::main("ping6", version, &argv.skip(1).collect::<Vec<_>>())
}

pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let program = argv.next().unwrap_or_default();
    let args: Vec<_> = argv.collect();
    let version = env!("CARGO_PKG_VERSION");
    if Path::new(&program).file_name().is_some_and(|name| name == "ping6") {
        return six::main("ping6", version, &args);
    }
    if six::selected(&args) {
        return six::main("ping", version, &args);
    }
    if matches!(args.as_slice(), [arg] if arg == "--version") {
        return bu_sys::finish(
            "ping",
            writeln!(
                io::stdout(),
                "{}",
                bu_diag::version_line("ping", version)
            ),
        );
    }
    if help(&args) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let result = Form::choose(&args).and_then(|form| match form {
        Form::Four(o, ip) => run(o, ip).map_err(|e| e.to_string().into()),
        Form::Six => Ok(six::main("ping", version, &args)),
    });
    match result {
        Ok(status) => status,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"ping: ");
            let _ = err.write_all(e.as_encoded_bytes());
            let _ = writeln!(err);
            // A missing operand is a usage error.
            if e == MISSING {
                ExitCode::from(64)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
