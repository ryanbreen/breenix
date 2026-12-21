//! Relay between two addresses. See socat(1), OPTIONS and ADDRESS TYPES.
#![forbid(unsafe_code)]
mod address;
use address::{Cleanup, Endpoint, Family};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

const HELP: &str = "Usage: socat [OPTIONS] ADDRESS ADDRESS
Relay bytes both ways. Use -u for left to right or -U for right to left.
-b N limits block size. -t SEC bounds the final reply. -T SEC bounds idle time.
-r FILE and -R FILE record each direction. -v and -x trace text and hex.
Select a default network family with -4, -6, or -0.
Addresses: STDIO (-), STDIN, STDOUT, STDERR, OPEN:path, CREATE:path,
TCP:host:port, TCP-LISTEN:port, UDP:host:port, UDP-LISTEN:port,
UNIX-CONNECT:path, UNIX-LISTEN:path, and PTY. List modifiers with -hh.";

fn usage() -> io::Error {
    io::Error::other(HELP)
}
fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}
fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(io::Error::other)
}
fn number(bytes: &[u8]) -> io::Result<usize> {
    text(bytes)?.parse().map_err(io::Error::other)
}
fn seconds(bytes: &[u8]) -> io::Result<Duration> {
    Duration::try_from_secs_f64(text(bytes)?.parse().map_err(io::Error::other)?)
        .map_err(io::Error::other)
}

struct Settings {
    active: [bool; 2],
    dumps: [Option<File>; 2],
    block: usize,
    idle: Option<Duration>,
    grace: Duration,
    verbose: bool,
    hex: bool,
    stats: bool,
    debug: u8,
}

impl Settings {
    fn report(&self, log: &mut dyn Write, dir: usize, chunk: &[u8]) -> io::Result<()> {
        if self.verbose || self.hex {
            log.write_all(if dir == 0 { b"> " } else { b"< " })?;
            if self.hex {
                for b in chunk {
                    write!(log, "{b:02x} ")?
                }
            }
            if self.verbose {
                for b in chunk {
                    if b.is_ascii_graphic() || b.is_ascii_whitespace() {
                        log.write_all(&[*b])?
                    } else {
                        write!(log, "\\x{b:02x}")?
                    }
                }
            }
            if !self.verbose || !chunk.ends_with(b"\n") {
                writeln!(log)?
            }
        }
        Ok(())
    }

    fn relay(&mut self, mut ends: [Endpoint; 2], log: &mut dyn Write) -> io::Result<()> {
        let mut buf = vec![0; self.block];
        let mut end: Option<Instant> = None;
        let mut counts = [(0u64, 0u64); 2];
        loop {
            let mut fds = Vec::with_capacity(2);
            for (i, side) in ends.iter().enumerate() {
                if self.active[i] {
                    fds.push(side.input.as_fd())
                }
            }
            if fds.is_empty() {
                break;
            }
            // A reply may arrive after sending EOF. Bound the whole reply
            // interval independently of the inactivity timer.
            let wait = match end {
                Some(t) => Some(
                    self.grace
                        .saturating_sub(t.elapsed())
                        .min(self.idle.unwrap_or(Duration::MAX)),
                ),
                None => self.idle,
            };
            if end.is_some() && wait == Some(Duration::ZERO) {
                break;
            }
            let timeout = wait.map_or(-1, |d| {
                d.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
            });
            let ready = bu_sys::terminal::poll_inputs(&fds, timeout)?;
            if !ready.iter().any(|b| *b) {
                break;
            }
            let mut events = ready.into_iter();
            for (i, (blocks, bytes)) in counts.iter_mut().enumerate() {
                if !self.active[i] || !events.next().unwrap_or(false) {
                    continue;
                }
                let source = &mut ends[i];
                let max = source.remaining.unwrap_or(self.block).min(self.block);
                let n = source.input.read(&mut buf[..max])?;
                if let Some(left) = &mut source.remaining {
                    *left -= n
                }
                let eof = n == 0 || source.remaining == Some(0);
                let target = &mut ends[1 - i];
                if n > 0 {
                    *blocks += 1;
                    *bytes += n as u64;
                    let chunk = &buf[..n];
                    self.report(log, i, chunk)?;
                    if let Some(f) = &mut self.dumps[i] {
                        f.write_all(chunk)?
                    }
                    target.output.write_all(chunk)?;
                    if self.debug >= 4 {
                        writeln!(log, "transferred {n} bytes")?
                    }
                }
                if eof {
                    self.active[i] = false;
                    target.shutdown()?;
                    end = Some(Instant::now());
                }
            }
        }
        if self.stats || self.debug >= 3 {
            for (dir, (blocks, bytes)) in [">", "<"].into_iter().zip(counts) {
                writeln!(log, "{dir} {blocks} blocks, {bytes} bytes")?;
            }
        }
        Ok(())
    }
}

fn run(
    argv: impl Iterator<Item = OsString>,
    log: &mut Box<dyn Write>,
    prefix: &mut OsString,
) -> io::Result<()> {
    let mut s = Settings {
        active: [true; 2],
        dumps: [None, None],
        block: 8192,
        idle: None,
        grace: Duration::from_millis(500),
        verbose: false,
        hex: false,
        stats: false,
        debug: 0,
    };
    let mut addresses = Vec::new();
    let mut family = Family::V4;
    let mut fds = false;
    let mut lock = None;
    let mut args = argv.skip(1);
    while let Some(arg) = args.next() {
        let a = arg.as_bytes();
        if a == b"--" {
            addresses.extend(args);
            break;
        }
        if !a.starts_with(b"-") || a == b"-" || a.starts_with(b"-,") {
            addresses.push(arg);
            addresses.extend(args);
            break;
        }
        match a {
            b"-V" | b"--version" => {
                return writeln!(
                    io::stdout(),
                    "{}\nTCP UDP UNIX PTY FILE",
                    bu_diag::version_line("socat", env!("CARGO_PKG_VERSION"))
                )
            }
            b"-h" | b"-?" | b"-hh" | b"-??" | b"-hhh" | b"-???" | b"--help" => {
                writeln!(io::stdout(), "{HELP}")?;
                if (3..=4).contains(&a.len()) {
                    writeln!(io::stdout(),"Address modifiers: append, bind, connect-timeout, creat, echo, link, mode, nodelay, raw, rawer, readbytes, reuseaddr, trunc, and unlink-close.")?
                }
                return Ok(());
            }
            b"-u" if s.active[0] => s.active[1] = false,
            b"-U" if s.active[1] => s.active[0] = false,
            b"-4" => family = Family::V4,
            b"-6" => family = Family::V6,
            b"-0" => family = Family::Any,
            b"-d" => s.debug = (s.debug + 1).min(4),
            b"-d0" => s.debug = 0,
            b"-d1" => s.debug = 1,
            b"-dd" | b"-d2" => s.debug = 2,
            b"-ddd" | b"-d3" => s.debug = 3,
            b"-dddd" | b"-d4" => s.debug = 4,
            b"-D" => fds = true,
            b"-ls" => *log = Box::new(io::stderr()),
            b"-v" => s.verbose = true,
            b"-x" => s.hex = true,
            b"-S" | b"--statistics" => s.stats = true,
            _ => {
                let n = if a.starts_with(b"-l") { 3 } else { 2 };
                let flag = a.get(..n).ok_or_else(usage)?;
                let value = if a.len() > n {
                    OsStr::from_bytes(&a[n..]).to_owned()
                } else {
                    args.next().ok_or_else(usage)?
                };
                let bytes = value.as_bytes();
                match flag {
                    b"-b" => {
                        s.block = number(bytes)?;
                        if !(1..=16 * 1024 * 1024).contains(&s.block) {
                            return Err(io::Error::other("invalid block size"));
                        }
                    }
                    b"-t" => s.grace = seconds(bytes)?,
                    b"-T" => {
                        s.idle = if text(bytes)?.parse::<f64>().map_err(io::Error::other)? < 0.0 {
                            None
                        } else {
                            Some(seconds(bytes)?)
                        }
                    }
                    b"-r" | b"-R" => {
                        s.dumps[usize::from(flag == b"-R")] =
                            Some(address::output(path(bytes), true, true, false, None)?)
                    }
                    b"-lf" => {
                        *log = Box::new(address::output(path(bytes), true, false, true, None)?)
                    }
                    b"-lp" => *prefix = value,
                    b"-L" => {
                        File::create_new(path(bytes))?;
                        lock = Some(Cleanup::new(path(bytes))?);
                    }
                    _ => return Err(usage()),
                }
            }
        }
    }
    if addresses.len() != 2 {
        return Err(usage());
    }
    let mut silent = io::sink();
    let notice: &mut dyn Write = if s.debug > 0 { log } else { &mut silent };
    let left = address::open(
        addresses[0].as_bytes(),
        family,
        s.active[0],
        s.active[1],
        notice,
    )?;
    let right = address::open(
        addresses[1].as_bytes(),
        family,
        s.active[1],
        s.active[0],
        notice,
    )?;
    if fds || s.debug > 0 {
        writeln!(
            log,
            "starting transfer between descriptors {} and {}",
            left.input.as_raw_fd(),
            right.input.as_raw_fd()
        )?
    }
    let result = s.relay([left, right], log);
    drop(lock);
    result
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut log: Box<dyn Write> = Box::new(io::stderr());
    let mut prefix = OsString::from("socat");
    match run(argv, &mut log, &mut prefix) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = log
                .write_all(prefix.as_bytes())
                .and_then(|_| writeln!(log, ": {e}"));
            ExitCode::FAILURE
        }
    }
}
