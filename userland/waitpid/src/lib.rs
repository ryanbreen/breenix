//! waitpid(1): wait for processes that are not the caller's children to
//! exit, through pidfd_open(2) and poll(2) (Breenix K47). Hosts without
//! process descriptors probe each process with kill(2) instead (bu-sys).
#![forbid(unsafe_code)]
use bu_intarg::Bad;
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

const NAME: &str = "waitpid";
const HELP: &str = "Usage: waitpid [OPTION]... PID...
Wait for processes to exit; they need not be children of this one.

  -v, --verbose          say when each process finishes, or that time ran out
  -t, --timeout SECONDS  wait at most this long (0 waits without a limit)
  -e, --exited           skip a PID that has already exited, without an error
  -c, --count COUNT      stop after this many of the processes have exited
  -h, --help             show this help and exit
  -V, --version          show the version and exit

Exit status: 0 when the processes exited, 1 on an error, 2 when the system
cannot watch processes, and 3 when the time ran out.
";

/// The exit statuses waitpid(1) documents.
pub const FAILURE: u8 = 1;
pub const UNSUPPORTED: u8 = 2;
pub const TIMEOUT: u8 = 3;

/// The kernel's process watches.
pub trait Watcher {
    type Watch;
    fn open(&mut self, pid: i32) -> io::Result<Self::Watch>;
    /// The indexes of the watches whose processes have exited; empty when the
    /// timeout passed first.
    fn wait(&mut self, watches: &[&Self::Watch], timeout: Option<Duration>) -> io::Result<Vec<usize>>;
}

struct Kernel;
impl Watcher for Kernel {
    type Watch = bu_sys::procctl::Watch;
    fn open(&mut self, pid: i32) -> io::Result<Self::Watch> {
        bu_sys::procctl::Watch::open(pid)
    }
    fn wait(&mut self, watches: &[&Self::Watch], timeout: Option<Duration>) -> io::Result<Vec<usize>> {
        bu_sys::procctl::wait_exits(watches, timeout)
    }
}

/// A timeout as strtod(3) reads it: leading white space, then a decimal
/// number with no text after it. A NaN is no timeout to keep.
fn seconds(arg: &OsStr) -> Option<f64> {
    let text = arg.to_str()?;
    let trimmed = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    trimmed.parse::<f64>().ok().filter(|n| !n.is_nan())
}

struct Options {
    verbose: bool,
    timeout: Option<f64>,
    exited: bool,
    count: Option<u32>,
    pids: Vec<i32>,
}

/// Read the arguments, or say why not and with which status.
fn options(args: &[OsString], out: &mut dyn Write) -> Result<Options, (String, u8)> {
    let table = [
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("timeout", Some('t'), Required),
        Spec::new("exited", Some('e'), Flag),
        Spec::new("count", Some('c'), Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let mut found = Options {
        verbose: false,
        timeout: None,
        exited: false,
        count: None,
        pids: Vec::new(),
    };
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return Err((String::new(), 0));
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return Err((String::new(), 0));
            }
            "verbose" => found.verbose = true,
            "exited" => found.exited = true,
            "timeout" => {
                let n = seconds(value).ok_or_else(|| {
                    (format!("Could not parse timeout: '{}'", value.to_string_lossy()), FAILURE)
                })?;
                found.timeout = Some(n);
            }
            _ => {
                let n = bu_intarg::decimal(value, 1, u32::MAX.into())
                    .map_err(|bad| (bu_intarg::message("Invalid count", value, bad), FAILURE))?;
                found.count = Some(n as u32);
            }
        }
    }
    if let Err(reason) = result {
        return Err((
            format!(
                "{}\nTry '{NAME} --help' for more information.",
                reason.to_string_lossy()
            ),
            FAILURE,
        ));
    }
    if found.exited && found.count.is_some() {
        return Err(("mutually exclusive arguments: --count --exited".into(), FAILURE));
    }
    for arg in &parsed.operands {
        let pid = bu_intarg::decimal(arg, 1, i32::MAX.into())
            .map_err(|bad: Bad| (bu_intarg::message("failed to parse pid", arg, bad), FAILURE))?;
        found.pids.push(pid as i32);
    }
    if found.pids.is_empty() {
        return Err(("no PIDs specified".into(), FAILURE));
    }
    if let Some(count) = found.count {
        if count as usize > found.pids.len() {
            return Err((
                format!("can't wait for {count} of {} PIDs", found.pids.len()),
                FAILURE,
            ));
        }
    }
    Ok(found)
}

fn fail(err: &mut dyn Write, message: &str, status: u8) -> u8 {
    if !message.is_empty() {
        let _ = writeln!(err, "{NAME}: {message}");
    }
    status
}

pub fn run<W: Watcher>(args: &[OsString], kernel: &mut W, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let options = match options(args, out) {
        Ok(found) => found,
        Err((message, status)) => return fail(err, &message, status),
    };
    let mut watched = Vec::new();
    for &pid in &options.pids {
        match kernel.open(pid) {
            Ok(watch) => watched.push((pid, watch)),
            Err(e) if options.exited && e.raw_os_error() == Some(bu_sys::errno::ESRCH) => {
                if options.verbose {
                    let _ = writeln!(err, "{NAME}: PID {pid} has exited, skipping");
                }
            }
            Err(e) => {
                let status = if e.raw_os_error() == Some(78) || e.raw_os_error() == Some(38) {
                    // ENOSYS (macOS and FreeBSD 78, Linux and Breenix 38).
                    UNSUPPORTED
                } else {
                    FAILURE
                };
                return fail(err, &format!("could not open pid {pid}: {}", bu_diag::file_error(&e)), status);
            }
        }
    }
    let timeout = match options.timeout {
        None => None,
        Some(n) if n < 0.0 => return fail(err, "could not set timer: Invalid argument", FAILURE),
        Some(0.0) => None,
        Some(n) => Some(Duration::try_from_secs_f64(n).unwrap_or(Duration::MAX)),
    };
    let deadline = timeout.and_then(|t| std::time::Instant::now().checked_add(t));
    let mut remaining = options.count.map_or(watched.len(), |c| c as usize);
    while remaining > 0 && !watched.is_empty() {
        let left = deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()));
        let watches: Vec<_> = watched.iter().map(|(_, w)| w).collect();
        let done = match kernel.wait(&watches, left) {
            Ok(done) => done,
            Err(e) => return fail(err, &format!("failed to wait: {}", bu_diag::file_error(&e)), FAILURE),
        };
        if done.is_empty() {
            if options.verbose {
                let _ = writeln!(out, "Timeout expired");
            }
            return TIMEOUT;
        }
        // Report in argument order, then drop the finished watches.
        for &i in &done {
            if remaining == 0 {
                break;
            }
            if options.verbose {
                let _ = writeln!(out, "PID {} finished", watched[i].0);
            }
            remaining -= 1;
        }
        let mut index = 0;
        watched.retain(|_| {
            index += 1;
            !done.contains(&(index - 1))
        });
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = io::stdout().lock();
    let status = run(&args, &mut Kernel, &mut out, &mut io::stderr().lock());
    if out.flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
