//! Sequential IPv4 probes. Each owns its reply socket until its deadline.
#![forbid(unsafe_code)]
use bu_inet::echo::{destination, Answer, Probe};
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    process::ExitCode,
    time::{Duration, Instant},
};
#[cfg(test)]
mod tests;

const HELP: &str = "Usage: traceroute [OPTION]... HOST
Trace IPv4 hops using UDP or echo requests.
  -n                  print addresses numerically (the default)
  -m, --max-hop=N     stop at hop N (default 64)
  -w, --wait=SEC      wait up to SEC for each answer (default 3)
  -q, --tries=N       send N probes at each hop (default 3)
  -I, --icmp          send ICMP echo requests instead of UDP";

const MISSING: &str =
    "missing host operand\nTry 'traceroute --help' or 'traceroute --usage' for more information.";

struct Options<'a> {
    host: &'a OsStr,
    tries: u8,
    max: u8,
    wait: Duration,
    icmp: bool,
}
impl<'a> Options<'a> {
    fn parse(args: &'a [OsString]) -> Result<Self, OsString> {
        let parsed = bu_opt::getopt_native(
            &[
                Spec::short_only("numeric", 'n'),
                Spec::new("icmp", Some('I'), Flag),
                Spec::new("max-hop", Some('m'), Required),
                Spec::new("wait", Some('w'), Required),
                Spec::new("tries", Some('q'), Required),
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
            host,
            tries: 3,
            max: 64,
            wait: Duration::from_secs(3),
            icmp: false,
        };
        for opt in parsed.options {
            let value = opt.value.unwrap_or_default();
            let number = || {
                value
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|n| *n > 0)
            };
            let invalid = || {
                let mut e = OsString::from(format!("invalid {}: ", opt.name));
                e.push(value);
                e
            };
            let byte = || {
                number()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(invalid)
            };
            match opt.name {
                "numeric" => {}
                "icmp" => o.icmp = true,
                "max-hop" => o.max = byte()?,
                "tries" => o.tries = byte()?,
                "wait" => o.wait = Duration::from_secs(number().ok_or_else(invalid)?.into()),
                _ => unreachable!(),
            }
        }
        Ok(o)
    }
}

#[derive(Debug, PartialEq)]
enum Hop {
    Next(&'static str),
    Stop(&'static str),
    Reached,
}

// Finish this hop's tries after an unreachable report. A later probe
// at the same TTL can still establish arrival.
fn report(error: Option<(u8, u8)>, icmp: bool, target: bool) -> Hop {
    match error {
        None if icmp && target => Hop::Reached,
        Some((3, 3)) if !icmp && target => Hop::Reached,
        Some((11, 0)) => Hop::Next(""),
        Some((11, 1)) => Hop::Next("!T"),
        Some((3, 0 | 6)) => Hop::Stop("!N"),
        Some((3, 1 | 7)) => Hop::Stop("!H"),
        Some((3, 2)) => Hop::Stop("!P"),
        Some((3, 4)) => Hop::Stop("!F"),
        Some((3, 5)) => Hop::Stop("!S"),
        Some((3, 8)) => Hop::Stop("!U"),
        Some((3, 9 | 10 | 13 | 14 | 15)) => Hop::Stop("!X"),
        Some((3, 11 | 12)) => Hop::Stop("!T"),
        _ => Hop::Stop("!"),
    }
}

fn run(o: Options) -> io::Result<ExitCode> {
    let ip = destination(o.host)?;
    trace(o, ip, io::stdout().lock(), |target, seq, ttl, deadline| {
        let mut probe = Probe::new(target, if target.port() == 0 { 32 } else { 2 })?;
        let sent = probe.send(seq, Some(ttl))?;
        loop {
            match probe.receive(deadline)? {
                Some(a) if a.seq != seq => continue,
                answer => {
                    return Ok(answer.map(|a| {
                        let elapsed = sent.elapsed(a.time);
                        (a, elapsed)
                    }))
                }
            }
        }
    })
}

fn trace(
    o: Options,
    ip: Ipv4Addr,
    mut out: impl Write,
    mut probe: impl FnMut(SocketAddrV4, u16, u8, Instant) -> io::Result<Option<(Answer, Duration)>>,
) -> io::Result<ExitCode> {
    write!(out, "traceroute to ")?;
    out.write_all(o.host.as_encoded_bytes())?;
    writeln!(out, " ({ip}), {} hops max", o.max)?;
    let mut seq = 0u16;
    for ttl in 1..=o.max {
        write!(out, "{ttl:3} ")?;
        let mut last = None;
        let mut done = false;
        let mut reached = false;
        for _ in 0..o.tries {
            let port = if o.icmp { 0 } else { 33434 + seq % 32102 };
            let answer = probe(
                SocketAddrV4::new(ip, port),
                seq,
                ttl,
                Instant::now() + o.wait,
            )?;
            seq += 1;
            if let Some((a, elapsed)) = answer {
                let ms = elapsed.as_secs_f64() * 1000.;
                if last != Some(a.from) {
                    write!(out, "  {}", a.from)?;
                    last = Some(a.from);
                }
                let hint = match report(a.error, o.icmp, a.from == ip) {
                    Hop::Next(s) => s,
                    Hop::Stop(s) => {
                        done = true;
                        s
                    }
                    Hop::Reached => {
                        reached = true;
                        ""
                    }
                };
                write!(out, "  {ms:.3}ms")?;
                if !hint.is_empty() {
                    write!(out, " {hint}")?
                }
            } else {
                write!(out, "  *")?;
            }
            out.flush()?;
        }
        writeln!(out, " ")?;
        if reached {
            return Ok(ExitCode::SUCCESS);
        }
        if done {
            break;
        }
    }
    Ok(ExitCode::FAILURE)
}

/// A lone --help or -? prints the help text.
fn help(args: &[OsString]) -> bool {
    matches!(args, [arg] if arg == "--help" || arg == "-?")
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if matches!(args.as_slice(), [arg] if arg == "--version") {
        return bu_sys::finish(
            "traceroute",
            writeln!(
                io::stdout(),
                "{}",
                bu_diag::version_line("traceroute", env!("CARGO_PKG_VERSION"))
            ),
        );
    }
    if help(&args) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    match Options::parse(&args).and_then(|o| run(o).map_err(|e| e.to_string().into())) {
        Ok(status) => status,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"traceroute: ");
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
