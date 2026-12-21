//! SysV shutdown(8). A foreground countdown owns the cancellation socket.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::DirBuilderExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};
#[cfg(test)]
mod tests;

const HELP:&str="Usage: shutdown [-k] [-r | -h [-H | -P]] TIME [MESSAGE...]\n       shutdown -c [MESSAGE...]\nUse now, +minutes, +hours:mm, or local hh:mm. Default to maintenance.\n-r restarts, -h halts, -H keeps power on, and -P turns it off.\n-k only broadcasts warnings. -c cancels a countdown.\n-q reduces notices and -Q leaves only the last one.";
const DIR: &str = "/run/breenix/shutdown";
const SOCKET: &str = "/run/breenix/shutdown/cancel";
const NOLOGIN: &str = "/run/nologin";
/// A refusal that the reference follows with its usage; ours follows it with
/// the help text.
#[derive(Debug)]
struct Usage(&'static str);
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Usage {}
fn usage(message: &'static str) -> io::Error {
    io::Error::other(Usage(message))
}
fn number(s: &[u8]) -> Option<u32> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}
fn minutes(time: &[u8], now: u32) -> Option<u32> {
    if time == b"now" {
        return Some(0);
    }
    let relative = time.starts_with(b"+");
    let rest = time.strip_prefix(b"+").unwrap_or(time);
    if let Some(i) = rest.iter().position(|&b| b == b':') {
        let h = number(&rest[..i])?;
        let m = number(&rest[i + 1..])?;
        if rest.len() != i + 3 || m >= 60 || (!relative && (i > 2 || h >= 24)) {
            return None;
        }
        let when = h.checked_mul(60)?.checked_add(m)?;
        Some(if relative {
            when
        } else {
            (1440 + when - now) % 1440
        })
    } else if relative {
        number(rest)
    } else {
        None
    }
}
#[derive(Default)]
struct Options {
    action: Option<u8>,
    power: Option<u8>,
    warn: bool,
    cancel: bool,
    quiet: u8,
    delay: u32,
    message: Vec<u8>,
}
impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>) -> io::Result<Self> {
        let mut opts = Self::default();
        let mut words = args.by_ref().peekable();
        while words.peek().is_some_and(|a| a.as_bytes().starts_with(b"-")) {
            let arg = words.next().unwrap();
            if arg == "--" {
                break;
            }
            if arg == "-" {
                return Err(io::Error::other("invalid option"));
            }
            for &f in &arg.as_bytes()[1..] {
                match f {
                    b'h' | b'r' if opts.action.is_none_or(|a| a == f) => opts.action = Some(f),
                    b'P' | b'H' if opts.power.is_none_or(|p| p == f) => opts.power = Some(f),
                    b'k' => opts.warn = true,
                    b'c' => opts.cancel = true,
                    b'q' | b'Q' => opts.quiet = f,
                    _ => return Err(io::Error::other("invalid or conflicting option")),
                }
            }
        }
        if opts.power.is_some() && opts.action != Some(b'h') {
            return Err(usage(
                "-H and -P flags can only be used along with -h flag.",
            ));
        }
        if !opts.cancel {
            let time = words.next().ok_or(io::Error::other("time required"))?;
            let now = bu_utmp::date(&bu_utmp::zone(), bu_utmp::now(), "%H:%M");
            let clock = minutes(now.as_bytes(), 0).ok_or(io::Error::other("cannot read clock"))?;
            opts.delay = minutes(time.as_bytes(), clock).ok_or(io::Error::other("invalid time"))?;
        }
        for arg in words {
            if !opts.message.is_empty() {
                opts.message.push(b' ')
            }
            opts.message.extend_from_slice(arg.as_bytes());
        }
        Ok(opts)
    }
    fn request(&self) -> Option<&'static str> {
        if self.warn || self.cancel {
            return None;
        }
        Some(match self.action {
            Some(b'r') => "shutdown reboot",
            Some(b'h') if self.power == Some(b'P') => "shutdown poweroff",
            Some(b'h') => "shutdown halt",
            _ => "runlevel S",
        })
    }
    fn broadcast(&self, left: u32) {
        let when = if self.cancel {
            "cancelled".to_owned()
        } else if left == 0 {
            "now".to_owned()
        } else {
            format!("in {left} minutes")
        };
        // Separate operands keep wall from treating a message as a file. wall
        // runs in this process, so the broadcast is the same on Breenix, Linux, and macOS
        // and does not depend on another system's wall(1) or its options.
        let argv = ["wall", "-t", "1", "--", "System shutdown", when.as_str()]
            .into_iter()
            .map(OsString::from)
            .chain([OsStr::from_bytes(&self.message).to_owned()]);
        if wall::main(argv) != ExitCode::SUCCESS {
            eprintln!("shutdown: could not broadcast warning")
        }
    }
    fn run(&self) -> io::Result<()> {
        if self.cancel {
            let mut cancel = UnixStream::connect(SOCKET)
                .map_err(|_| io::Error::other("cannot find pid of running shutdown."))?;
            let mut ack = [0];
            std::io::Read::read_exact(&mut cancel, &mut ack)?;
            self.broadcast(0);
            return Ok(());
        }
        if (!self.warn || self.delay != 0) && bu_sys::user_ids().1 != 0 {
            return Err(usage("you must be root to do that!"));
        }
        if self.delay != 0
            && wait_for_cancel(
                self,
                Path::new(DIR),
                Path::new(SOCKET),
                Path::new(NOLOGIN),
                |left| self.broadcast(left),
            )?
        {
            return Ok(());
        }
        self.broadcast(0);
        match self.request() {
            Some(line) => bu_initctl::send(line),
            None => io::stdout().write_all(b"\r\nShutdown cancelled.\r\n"),
        }
    }
}

struct Countdown<'a> {
    socket: &'a Path,
    nologin: Option<&'a Path>,
}
impl Drop for Countdown<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.nologin {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_file(self.socket);
    }
}
fn wait_for_cancel(
    opts: &Options,
    dir: &Path,
    socket: &Path,
    block: &Path,
    mut broadcast: impl FnMut(u32),
) -> io::Result<bool> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        result => result?,
    }
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))?;
    bu_sys::lock_exclusive(lock.as_fd())?;
    let _ = fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    use bu_sys::signal::{sigaction, Sigaction, SIGHUP, SIGINT, SIGTERM};
    let signals = [SIGHUP, SIGINT, SIGTERM];
    let mut state = Countdown {
        socket,
        nologin: None,
    };
    for sig in signals {
        sigaction(sig, Some(&Sigaction::counted()), None)?;
    }
    let start = Instant::now();
    let total = u64::from(opts.delay) * 60;
    loop {
        if signals
            .iter()
            .any(|&sig| bu_sys::handlers::caught(sig) != 0)
        {
            return Ok(true);
        }
        let left = total.saturating_sub(start.elapsed().as_secs()).div_ceil(60) as u32;
        if left == 0 {
            return Ok(false);
        }
        if left <= 5 && state.nologin.is_none() && !opts.warn {
            match File::create_new(block) {
                Ok(mut f) => {
                    state.nologin = Some(block);
                    writeln!(f, "System shutdown pending")?;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
        }
        let notice = match opts.quiet {
            b'Q' => false,
            b'q' => left.is_multiple_of(60) || matches!(left, 10 | 5),
            _ => left == opts.delay || left <= 10 || left.is_multiple_of(15),
        };
        if notice {
            broadcast(left)
        }
        if signals
            .iter()
            .any(|&sig| bu_sys::handlers::caught(sig) != 0)
        {
            return Ok(true);
        }
        let next = Duration::from_secs(total - u64::from(left - 1) * 60);
        if bu_sys::screen::poll_input(Some(listener.as_fd()), next.saturating_sub(start.elapsed()))?
        {
            let (mut peer, _) = listener.accept()?;
            drop(state);
            peer.write_all(b"1")?;
            return Ok(true);
        }
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = argv.skip(1).peekable();
    if args.peek().is_some_and(|a| a == "--help") {
        return bu_sys::finish("shutdown", writeln!(io::stdout(), "{HELP}"));
    }
    if args.peek().is_some_and(|a| a == "--version") {
        return bu_sys::finish(
            "shutdown",
            bu_diag::print_version("shutdown", env!("CARGO_PKG_VERSION")),
        );
    }
    let result = Options::parse(args).and_then(|o| o.run());
    if let Some(Usage(message)) = result
        .as_ref()
        .err()
        .and_then(|e| e.get_ref())
        .and_then(|e| e.downcast_ref::<Usage>())
    {
        let _ = writeln!(io::stderr(), "shutdown: {message}\n{HELP}");
        return ExitCode::FAILURE;
    }
    bu_sys::finish("shutdown", result)
}
