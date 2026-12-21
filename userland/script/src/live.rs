//! Live input replay shares the recorder's PTY boundary. Only I records
//! become keystrokes, even if an output record looks like a command.
use crate::platform;
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use bu_sys::{
    launch,
    terminal::{cc, lflag, TCSANOW},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::{Command, ExitCode},
    time::{Duration, Instant},
};
const OPTIONS: &[Spec] = &[
    Spec::new("timing", Some('t'), Required),
    Spec::new("log-timing", Some('T'), Required),
    Spec::new("log-in", Some('I'), Required),
    Spec::new("log-io", Some('B'), Required),
    Spec::new("command", Some('c'), Required),
    Spec::new("echo", Some('E'), Required),
    Spec::new("divisor", Some('d'), Required),
    Spec::new("maxdelay", Some('m'), Required),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];
const HELP: &str = "Usage: scriptlive [-c command] [-E auto|always|never] [-d factor] [-m seconds] -t times (-I input | -B combined)
Run recorded keystrokes in a new terminal. Inspect the log first. Its commands will execute.";

fn bad() -> io::Error {
    io::Error::other("invalid replay arguments or timing data")
}
fn number(b: &[u8]) -> io::Result<f64> {
    std::str::from_utf8(b)
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.)
        .ok_or_else(bad)
}
struct Replay {
    timing: BufReader<File>,
    log: BufReader<File>,
    combined: bool,
    divisor: f64,
    limit: f64,
}
impl Replay {
    fn pump(self, m: &mut File, eof: u8, out: &mut dyn Write) -> io::Result<()> {
        let mut log = self.log;
        log.skip_until(b'\n')?;
        let mut delay = 0.;
        let mut buf = [0; 8192];
        for line in self.timing.split(b'\n') {
            let line = line?;
            let mut fields = line
                .split(u8::is_ascii_whitespace)
                .filter(|x| !x.is_empty());
            let first = fields.next().ok_or_else(bad)?;
            let (kind, time) = match first {
                [k @ (b'H' | b'S' | b'I' | b'O')] => (*k, fields.next().ok_or_else(bad)?),
                _ => (b'I', first),
            };
            delay += number(time)?;
            if !matches!(kind, b'I' | b'O') || kind == b'O' && !self.combined {
                continue;
            }
            let mut left = std::str::from_utf8(fields.next().ok_or_else(bad)?)
                .ok()
                .and_then(|x| x.parse::<usize>().ok())
                .ok_or_else(bad)?;
            if kind == b'I' {
                let duration = Duration::try_from_secs_f64((delay / self.divisor).min(self.limit))
                    .map_err(|_| bad())?;
                let deadline = Instant::now().checked_add(duration).ok_or_else(bad)?;
                if !transfer(m, out, Some(deadline), &[], false)? {
                    return Ok(());
                }
                delay = 0.;
            }
            while left > 0 {
                let n = left.min(buf.len());
                log.read_exact(&mut buf[..n])?;
                left -= n;
                if kind == b'I' && !transfer(m, out, None, &buf[..n], false)? {
                    return Ok(());
                }
            }
        }
        if transfer(m, out, None, &[eof], true)? {
            transfer(m, out, None, &[], false)?;
        }
        Ok(())
    }
}
// Keep draining child output while the next input is delayed or blocked.
fn transfer(
    m: &mut File,
    out: &mut dyn Write,
    until: Option<Instant>,
    mut bytes: &[u8],
    eof: bool,
) -> io::Result<bool> {
    let mut buf = [0; 8192];
    loop {
        let timeout = if let Some(t) = until {
            let left = t.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(true);
            }
            left.as_millis().clamp(1, i32::MAX as u128) as i32
        } else {
            i32::MAX
        };
        let (read, write, _) = platform::poll_for(m.as_fd(), false, !bytes.is_empty(), timeout)?;
        if read {
            match m.read(&mut buf) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    out.write_all(&buf[..n])?;
                    out.flush()?
                }
                Err(e) if platform::hangup(&e) => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
        }
        if write && !bytes.is_empty() {
            match platform::send(m, bytes, eof) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    bytes = &bytes[n..];
                    if bytes.is_empty() {
                        return Ok(true);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) if platform::hangup(&e) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
    }
}
/// A diagnostic in the reference's words, as bytes so that file names and
/// arguments that are not UTF-8 reach stderr unchanged.
struct Failure(Vec<u8>);
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self(e.to_string().into_bytes())
    }
}
fn quoted(what: &[u8], v: &OsStr) -> Failure {
    Failure([what, b": '", v.as_bytes(), b"'"].concat())
}
fn open(name: &OsStr) -> Result<BufReader<File>, Failure> {
    File::open(name).map(BufReader::new).map_err(|e| {
        Failure(
            [
                b"cannot open ",
                name.as_bytes(),
                b": ",
                bu_diag::file_error(&e).as_bytes(),
            ]
            .concat(),
        )
    })
}
/// Arguments are checked as they are read; the files are opened only after
/// every operand, the divisor included, has been accounted for.
fn run(args: &[OsString], version: &str) -> Result<(), Failure> {
    let p = bu_opt::getopt_native(OPTIONS, args).map_err(|e| {
        Failure(
            [
                e.as_bytes(),
                b"\nTry 'scriptlive --help' for more information.",
            ]
            .concat(),
        )
    })?;
    let (mut time, mut log, mut command, mut div) = (None, None, None, None);
    let (mut echo, mut combined, mut limit) = (true, false, f64::INFINITY);
    for option in p.options {
        let v = option.value.unwrap_or(OsStr::new(""));
        match option.name {
            "timing" | "log-timing" => time = Some(v),
            "log-in" | "log-io" => {
                if log.is_some() {
                    return Err(bad().into());
                }
                log = Some(v);
                combined = option.name == "log-io";
            }
            "command" => command = Some(v),
            "divisor" => {
                number(v.as_bytes()).map_err(|_| quoted(b"failed to parse number", v))?;
                div = Some(v)
            }
            "maxdelay" => {
                let n = number(v.as_bytes())
                    .map_err(|_| quoted(b"failed to parse maximal delay argument", v))?;
                if n > 0. {
                    limit = n
                }
            }
            "echo" => {
                echo = match v.as_bytes() {
                    b"auto" | b"always" => true,
                    b"never" => false,
                    _ => return Err(quoted(b"unsupported echo mode", v)),
                }
            }
            "help" => return Ok(writeln!(io::stdout(), "{HELP}")?),
            "version" => {
                return Ok(writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("scriptlive", version)
                )?)
            }
            _ => unreachable!(),
        }
    }
    let mut words = p.operands.into_iter();
    let time = time
        .or_else(|| words.next())
        .ok_or_else(|| Failure(b"timing file not specified".to_vec()))?;
    let log = log
        .or_else(|| words.next())
        .ok_or_else(|| Failure(b"stdin typescript file not specified".to_vec()))?;
    let divisor = match div.or_else(|| words.next()) {
        Some(v) => number(v.as_bytes()).map_err(|_| quoted(b"failed to parse number", v))?,
        None => 1.,
    };
    if divisor == 0. || words.next().is_some() {
        return Err(bad().into());
    }
    let timing = open(time)?;
    let log = open(log)?;
    let replay = Replay {
        timing,
        log,
        combined,
        divisor,
        limit,
    };
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    bu_sys::nonblocking(master.as_fd())?;
    let mut attrs = bu_sys::terminal_attributes(slave.as_fd())?;
    if echo {
        attrs.c_lflag |= lflag::ECHO
    } else {
        attrs.c_lflag &= !lflag::ECHO
    }
    bu_sys::set_terminal_attributes(slave.as_fd(), TCSANOW, &attrs)?;
    let shell = env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let mut cmd = Command::new(&shell);
    if let Some(c) = command {
        cmd.arg("-c").arg(c);
    } else {
        cmd.arg("-i");
    }
    cmd.stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    launch::new_session(&mut cmd, false);
    launch::controlling_stdout(&mut cmd);
    let mut out = io::stdout().lock();
    out.write_all(b">>> scriptlive: Starting your typescript execution by ")?;
    out.write_all(command.unwrap_or(&shell).as_bytes())?;
    writeln!(out, ".")?;
    out.flush()?;
    let mut child = cmd.spawn()?;
    drop(cmd);
    let result = replay.pump(&mut master, attrs.c_cc[cc::VEOF], &mut out);
    drop(master);
    if result.is_err() && child.try_wait()?.is_none() {
        let _ = child.kill();
    }
    child.wait()?;
    result?;
    Ok(writeln!(out, "\n>>> scriptlive: done.")?)
}
/// scriptlive; `version` is the command's own.
pub fn main(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(Failure(message)) = run(&argv.skip(1).collect::<Vec<_>>(), version) {
        let _ = io::stderr()
            .lock()
            .write_all(&[&b"scriptlive: "[..], &message, b"\n"].concat());
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
