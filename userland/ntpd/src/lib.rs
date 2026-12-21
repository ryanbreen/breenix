//! NTPv4 unicast client (RFC 5905, sections 7, 8, 11, and 13).
#![forbid(unsafe_code)]

mod config;
mod rtc;
#[cfg(test)]
mod tests;
mod wire;
use bu_opt::{Arg, Spec};
use config::{Association, Config};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::fd::AsFd,
    os::unix::process::CommandExt,
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};
use wire::{now, Query, Sample, NS};

const HELP: &str = "Usage: ntpd [-qgn] [-c FILE]
Set the system clock from configured unicast NTPv4 servers.
  -q, --quit          synchronize once and exit
  -g, --panicgate     permit an offset over 1000 seconds on the first update
  -n, --nofork        run in the foreground
  -c, --configfile    read FILE instead of /etc/ntp.conf
      --help          show this usage
Use server ADDRESS or pool NAME, optionally followed by iburst or port NUMBER.
Other ntp.conf words that have no effect here give a warning.
Use trusted sources only. Replies are unauthenticated.";

// Collect independent samples under one deadline. No packet from one
// association may stand in for an absent reply on another.
fn collect(peers: &mut [Association], first: bool) -> io::Result<Vec<Sample>> {
    let mut best: Vec<Option<Sample>> = peers.iter().map(|_| None).collect();
    let mut attempted = false;
    let mut last = io::Error::other("no time server replied");
    let burst = first && peers.iter().any(|p| p.iburst);
    let count = if burst { 6 } else { 1 };
    for round in 0..count {
        let mut pending = Vec::new();
        let start = Instant::now();
        for (index, peer) in peers.iter_mut().enumerate() {
            if peer.disabled || round != 0 && (!peer.iburst || best[index].is_none()) {
                continue;
            }
            if round == 0 {
                if peer.skip > 0 {
                    peer.skip -= 1;
                    continue;
                }
                peer.skip = (1 << (peer.poll - 6)) - 1;
            }
            attempted = true;
            match Query::send(peer.address) {
                Ok(query) => pending.push((index, query)),
                Err(e) => last = e,
            }
        }
        let end = start + Duration::from_secs(if burst { 2 } else { 3 });
        while !pending.is_empty() && Instant::now() < end {
            let fds = pending
                .iter()
                .map(|(_, q)| q.socket.as_fd())
                .collect::<Vec<_>>();
            let timeout = end.saturating_duration_since(Instant::now());
            let ready = bu_sys::terminal::poll_inputs(&fds, timeout.as_millis() as i32)?;
            if !ready.contains(&true) {
                break;
            }
            for (i, active) in ready.into_iter().enumerate().rev() {
                if !active {
                    continue;
                }
                let (index, query) = pending.swap_remove(i);
                match query.receive() {
                    Ok(sample) => {
                        if best[index]
                            .as_ref()
                            .is_none_or(|s| s.distance > sample.distance)
                        {
                            best[index] = Some(sample);
                        }
                    }
                    Err(e) => {
                        if e.kind() == io::ErrorKind::ConnectionRefused {
                            peers[index].disabled = true;
                            best[index] = None;
                        } else if e.kind() == io::ErrorKind::WouldBlock {
                            // Increase the peer's interval up to 1024 s without delaying other servers.
                            let peer = &mut peers[index];
                            peer.poll = (peer.poll + 1).min(10);
                            peer.skip = (1 << (peer.poll - 6)) - 1;
                            best[index] = None;
                        }
                        last = e;
                    }
                }
            }
        }
        if round + 1 < count
            && peers
                .iter()
                .zip(&best)
                .any(|(p, s)| p.iburst && s.is_some())
        {
            bu_sys::screen::poll_input(None, end.saturating_duration_since(Instant::now()))?;
        } else {
            break;
        }
    }
    let samples: Vec<_> = best.into_iter().flatten().collect();
    if attempted && samples.is_empty() {
        Err(last)
    } else {
        Ok(samples)
    }
}

// RFC 5905 section 11.1. Seek the largest set of intersecting correctness
// intervals. The input bound of 16 allows checking every left endpoint.
fn select(samples: &[Sample]) -> io::Result<i128> {
    let mut survivors = Vec::new();
    for sample in samples {
        let x = sample.offset - sample.distance;
        let cluster: Vec<_> = samples
            .iter()
            .filter(|s| (s.offset - x).abs() <= s.distance)
            .collect();
        if cluster.len() > survivors.len() {
            survivors = cluster;
        }
    }
    if survivors.len() * 2 <= samples.len() {
        return Err(io::Error::other("time servers disagree"));
    }
    // Weight by reciprocal synchronization distance in fixed point.
    let mut weighted = 0;
    let mut weights = 0;
    for s in survivors {
        let w = (NS * NS) / s.distance;
        weighted += w * s.offset;
        weights += w;
    }
    Ok(weighted / weights)
}

/// How long offsets over the step threshold have lasted (SPIK in RFC 5905
/// Figure 28), and when the last one arrived.
struct Spike {
    last: Instant,
    agreed: Duration,
}
/// The stepout threshold, WATCH.
const STEPOUT: Duration = Duration::from_secs(900);
/// The most that one interval between replies adds to the wait. Lost polls
/// only lengthen it, and one reply after a long silence does not end it.
const INTERVAL: Duration = Duration::from_secs(256);

/// The step threshold, STEPT: after the first update, smaller offsets slew.
const STEPT: i128 = 128_000_000;

/// How one update moves the clock.
#[derive(Debug, PartialEq)]
enum Correction {
    /// Set the clock to this time.
    Step(bu_sys::Timespec),
    /// Gradually move the clock by this many nanoseconds.
    Slew(i64),
}

fn adjust(
    now: i128,
    offset: i128,
    gate: &mut bool,
    first: bool,
    spike: &mut Option<Spike>,
    at: Instant,
    set: impl FnOnce(Correction) -> io::Result<()>,
) -> io::Result<()> {
    if offset.abs() > 1000 * NS && !*gate {
        let message = "clock offset exceeds 1000 seconds";
        let _ = bu_syslog::local(99, b"ntpd", message.as_bytes());
        return Err(io::Error::other(message));
    }
    // RFC 5905 Figure 28. The first update steps; later ones within the step
    // threshold slew, which keeps the time scale monotonic.
    if !first && offset.abs() <= STEPT {
        *spike = None;
        set(Correction::Slew(offset as i64))?;
        *gate = false;
        return Ok(());
    }
    // After synchronization, suppress a large correction until it persists
    // for WATCH on the monotonic clock.
    if !first {
        let wait = spike.get_or_insert(Spike {
            last: at,
            agreed: Duration::ZERO,
        });
        wait.agreed += at.duration_since(wait.last).min(INTERVAL);
        wait.last = at;
        if wait.agreed < STEPOUT {
            return Ok(());
        }
    }
    *spike = None;
    let target = now + offset;
    set(Correction::Step(bu_sys::Timespec {
        tv_sec: i64::try_from(target.div_euclid(NS)).map_err(io::Error::other)?,
        tv_nsec: target.rem_euclid(NS) as i64,
    }))?;
    *gate = false;
    Ok(())
}

struct Clock {
    /// Permit one correction over the panic threshold.
    gate: bool,
    synchronized: bool,
    spike: Option<Spike>,
}
impl Clock {
    /// Act on one poll. Only an offset within the step threshold or the end
    /// of the wait leaves the SPIK state (RFC 5905 appendix A.5.5.6). A poll
    /// without a usable reply is neither, so the state stays.
    fn poll(
        &mut self,
        result: &io::Result<Option<i128>>,
        now: i128,
        at: Instant,
        set: impl FnOnce(Correction) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Ok(Some(offset)) = *result {
            adjust(
                now,
                offset,
                &mut self.gate,
                !self.synchronized,
                &mut self.spike,
                at,
                set,
            )?;
            self.synchronized = true;
        }
        Ok(())
    }
}

fn combine(samples: &[Sample], minsane: usize) -> io::Result<Option<i128>> {
    match samples.len() {
        // The live peers are backing off, so this was not a poll.
        0 => Ok(None),
        n if n < minsane => Err(io::Error::other("fewer time servers replied than minsane")),
        _ => select(samples).map(Some),
    }
}

/// The battery clock that each step updates.
const RTC: &str = "/dev/rtc0";
/// Linux's eleven-minute interval for copying a disciplined clock to the RTC.
const RTC_INTERVAL: Duration = Duration::from_secs(660);

fn denied(call: &str, e: io::Error) -> io::Error {
    if e.raw_os_error() == Some(bu_sys::errno::EPERM) {
        io::Error::other(format!("{call}: operation not permitted"))
    } else {
        io::Error::other(format!("{call}: {e}"))
    }
}

fn correct(c: Correction, saved: &mut Option<Instant>) -> io::Result<()> {
    let step = matches!(c, Correction::Step(_));
    match c {
        Correction::Step(t) => {
            bu_sys::set_clock_time(0, &t).map_err(|e| denied("clock_settime", e))?
        }
        Correction::Slew(ns) => bu_sys::klog::slew(ns).map_err(|e| denied("adjtimex", e))?,
    }
    // Each step reaches the RTC; while slewing, it is written once in eleven minutes.
    if step || saved.is_none_or(|at| at.elapsed() >= RTC_INTERVAL) {
        if let Err(e) = rtc::write(std::path::Path::new(RTC)) {
            let _ = writeln!(io::stderr(), "ntpd: {RTC}: {e}");
        }
        *saved = Some(Instant::now());
    }
    Ok(())
}

fn synchronize(config: Config, quit: bool, gate: bool) -> io::Result<()> {
    let Config {
        mut peers,
        minsane,
        dhcp,
    } = config;
    let mut first = true;
    let mut clock = Clock {
        gate,
        synchronized: false,
        spike: None,
    };
    let mut saved = None;
    loop {
        let next = Instant::now() + Duration::from_secs(64);
        if dhcp && peers.is_empty() {
            peers = config::dhcp(std::path::Path::new(config::PNP));
        }
        // Until DHCP offers a server, the daemon waits for one.
        let result = if peers.is_empty() {
            Err(io::Error::other("no time servers configured"))
        } else {
            collect(&mut peers, first).and_then(|samples| combine(&samples, minsane))
        };
        clock.poll(&result, now()?, Instant::now(), |c| correct(c, &mut saved))?;
        match result {
            Ok(Some(_)) if quit => return Ok(()),
            Ok(_) => {}
            Err(e) if quit || !dhcp && peers.iter().all(|p| p.disabled) => return Err(e),
            Err(e) => {
                // Servers that refused service give way to DHCP's next offer.
                if dhcp && peers.iter().all(|p| p.disabled) {
                    peers.clear();
                }
                let _ = bu_syslog::local(100, b"ntpd", e.to_string().as_bytes());
            }
        }
        // An iburst goes to the first servers polled.
        first = first && peers.is_empty();
        bu_sys::screen::poll_input(None, next.saturating_duration_since(Instant::now()))?;
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args = argv.skip(1).collect::<Vec<_>>();
    let options = bu_opt::getopt_native(
        &[
            Spec::new("configfile", Some('c'), Arg::Required),
            Spec::new("quit", Some('q'), Arg::Flag),
            Spec::new("panicgate", Some('g'), Arg::Flag),
            Spec::new("nofork", Some('n'), Arg::Flag),
            Spec::new("help", None, Arg::Flag),
            Spec::new("version", None, Arg::Flag),
        ],
        &args,
    );
    match options {
        Ok(options) => bu_sys::finish("ntpd", run(&args, options)),
        Err(message) => {
            let _ =
                io::stderr().write_all(&[b"ntpd: ", message.as_encoded_bytes(), b"\n"].concat());
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[OsString], options: bu_opt::Parsed<'_>) -> io::Result<()> {
    let mut path = OsStr::new("/etc/ntp.conf");
    let mut gate = false;
    let mut quit = false;
    let mut foreground = false;
    for opt in options.options {
        match opt.name {
            "help" => return writeln!(io::stdout(), "{HELP}"),
            "version" => return bu_diag::print_version("ntpd", env!("CARGO_PKG_VERSION")),
            "configfile" => path = opt.value.unwrap(),
            "quit" => quit = true,
            "panicgate" => gate = true,
            "nofork" => foreground = true,
            _ => unreachable!(),
        }
    }
    if !options.operands.is_empty() {
        return Err(io::Error::other("unexpected operand"));
    }
    let config = config::load(path, &mut |warning| {
        let _ = writeln!(io::stderr(), "ntpd: {warning}");
    })?;
    if quit || foreground {
        return synchronize(config, quit, gate);
    }
    let mut child = Command::new(std::env::current_exe()?);
    child
        .arg0("ntpd")
        .arg("-n")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut child, false);
    child.spawn().map(|_| ())
}
