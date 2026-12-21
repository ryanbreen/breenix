//! GNU time(1), wait4(2) and getrusage(2). Formats and argv stay bytes.
#![forbid(unsafe_code)]
use bu_sys::process::{reap, Usage};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    os::unix::{ffi::OsStringExt, process::ExitStatusExt},
    process::Command,
    time::{Duration, Instant},
};

struct Report<'a> {
    args: &'a [OsString],
    usage: Usage,
    elapsed: Duration,
    code: i32,
}
const DEFAULT:&[u8]=b"%Uuser %Ssystem %Eelapsed %PCPU (%Xavgtext+%Davgdata %Mmaxresident)k\n%Iinputs+%Ooutputs (%Fmajor+%Rminor)pagefaults %Wswaps";
const VERBOSE: &[u8] = b"\tCommand being timed: \"%C\"
\tUser time (seconds): %U
\tSystem time (seconds): %S
\tPercent of CPU this job got: %P
\tElapsed (wall clock) time (h:mm:ss or m:ss): %E
\tAverage shared text size (kbytes): %X
\tAverage unshared data size (kbytes): %D
\tAverage stack size (kbytes): %p
\tAverage total size (kbytes): %K
\tMaximum resident set size (kbytes): %M
\tAverage resident set size (kbytes): %t
\tMajor (requiring I/O) page faults: %F
\tMinor (reclaiming a frame) page faults: %R
\tVoluntary context switches: %w
\tInvoluntary context switches: %c
\tSwaps: %W
\tFile system inputs: %I
\tFile system outputs: %O
\tSocket messages sent: %s
\tSocket messages received: %r
\tSignals delivered: %k
\tPage size (bytes): %Z
\tExit status: %x";

impl Report<'_> {
    fn format(&self, fmt: &[u8]) -> Vec<u8> {
        let u = &self.usage;
        let duration =
            |[s, us]: [i64; 2]| Duration::from_secs(s as u64) + Duration::from_micros(us as u64);
        let user = duration(u.user);
        let sys = duration(u.system);
        let decimal = |v: Duration| format!("{}.{:02}", v.as_secs(), v.subsec_millis() / 10);
        let s = self.elapsed.as_secs();
        let mut out = Vec::new();
        let mut bytes = fmt.iter().copied();
        while let Some(ch) = bytes.next() {
            if !matches!(ch, b'%' | b'\\') {
                out.push(ch);
                continue;
            }
            let Some(k) = bytes.next() else {
                out.push(ch);
                break;
            };
            if ch == b'\\' {
                match k {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'\\' => out.push(k),
                    _ => out.extend([ch, k]),
                }
                continue;
            }
            let value = match k {
                b'%' => {
                    out.push(k);
                    continue;
                }
                b'C' => {
                    for (i, arg) in self.args.iter().enumerate() {
                        if i > 0 {
                            out.push(b' ')
                        }
                        out.extend(arg.as_bytes())
                    }
                    continue;
                }
                b'x' => self.code.to_string(),
                b'e' => decimal(self.elapsed),
                b'U' => decimal(user),
                b'S' => decimal(sys),
                b'E' if s >= 3600 => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
                b'E' => format!(
                    "{}:{:02}.{:02}",
                    s / 60,
                    s % 60,
                    self.elapsed.subsec_millis() / 10
                ),
                b'P' => {
                    match ((user + sys).as_millis() * 100).checked_div(self.elapsed.as_millis()) {
                        Some(v) => format!("{v}%"),
                        None => "?%".into(),
                    }
                }
                b'M' => u.maxrss.to_string(),
                b'F' => u.majflt.to_string(),
                b'R' => u.minflt.to_string(),
                b'w' => u.nvcsw.to_string(),
                b'c' => u.nivcsw.to_string(),
                b'W' => u.nswap.to_string(),
                b'I' => u.inblock.to_string(),
                b'O' => u.oublock.to_string(),
                b's' => u.msgsnd.to_string(),
                b'r' => u.msgrcv.to_string(),
                b'k' => u.nsignals.to_string(),
                // getrusage(2) integral memory fields are unmaintained on the target.
                b'X' | b'D' | b'p' | b'K' | b't' => "0".into(),
                // Stable PAGESIZE key from bu-sys's os/config.rs.
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
                b'Z' => match bu_sys::configuration::system(30) {
                    Ok(Some(n @ 1..)) => n.to_string(),
                    _ => "?".into(),
                },
                // Breenix user page size on both architectures (kernel memory layout).
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
                b'Z' => "4096".into(),
                _ => {
                    out.extend([b'?', k]);
                    continue;
                }
            };
            out.extend(value.as_bytes())
        }
        out.push(b'\n');
        out
    }
}
fn run(parsed: bu_opt::Parsed<'_>) -> io::Result<u8> {
    let args = parsed
        .operands
        .into_iter()
        .map(OsString::from)
        .collect::<Vec<_>>();
    let Some(program) = args.first() else {
        return Err(io::Error::other("missing command"));
    };
    let mut fmt = std::env::var_os("TIME")
        .map(OsString::into_vec)
        .unwrap_or_else(|| DEFAULT.to_vec());
    let (mut path, mut append, mut quiet) = (None, false, false);
    for opt in parsed.options {
        match opt.name {
            "format" => fmt = opt.value.unwrap().as_bytes().to_vec(),
            "portability" => {
                quiet = true;
                fmt = b"real %e\nuser %U\nsys %S".to_vec();
            }
            "verbose" => fmt = VERBOSE.to_vec(),
            "quiet" => quiet = true,
            "output" => path = opt.value,
            "append" => append = true,
            _ => unreachable!(),
        }
    }
    let mut out: Box<dyn Write> = if let Some(p) = path {
        Box::new(
            OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(p)?,
        )
    } else {
        Box::new(io::stderr())
    };
    let start = Instant::now();
    let child = match bu_sys::launch::spawn_shielded(
        bu_sys::preserve_sigpipe(&mut Command::new(program)).args(&args[1..]),
    ) {
        Ok(c) => c,
        Err(e) => {
            io::stderr().write_all(
                &[
                    b"time: cannot run ".as_slice(),
                    program.as_bytes(),
                    b": ",
                    e.to_string().as_bytes(),
                    b"\n",
                ]
                .concat(),
            )?;
            // time(1) command not found vs found but cannot invoke.
            return Ok(if e.kind() == io::ErrorKind::NotFound {
                127
            } else {
                126
            });
        }
    };
    let (status, usage) = reap(child)?;
    let elapsed = start.elapsed();
    bu_sys::default_sigpipe()?;
    let signal = status.signal();
    let code = status.code().unwrap_or(0);
    if !quiet {
        if let Some(sig) = signal {
            writeln!(out, "Command terminated by signal {sig}")?
        } else if code != 0 {
            writeln!(out, "Command exited with non-zero status {code}")?
        }
    }
    out.write_all(
        &Report {
            args: &args,
            usage,
            elapsed,
            code,
        }
        .format(&fmt),
    )?;
    out.flush()?;
    // Shell convention for deaths by signal.
    Ok(signal.map_or(code, |sig| 128 + sig) as u8)
}

use bu_opt::{Arg, Spec};
use std::{
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args = argv.skip(1).collect::<Vec<_>>();
    let specs = &[
        Spec::new("verbose", Some('v'), Arg::Flag),
        Spec::new("format", Some('f'), Arg::Required),
        Spec::new("output", Some('o'), Arg::Required),
        Spec::new("append", Some('a'), Arg::Flag),
        Spec::new("portability", Some('p'), Arg::Flag),
        Spec::new("quiet", Some('q'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let parsed = match bu_opt::parse_native(specs, &args, true, |_| false) {
        Ok(p) => p,
        Err(e) => {
            let _ = io::stderr().write_all(&[b"time: ".as_slice(), e.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    // Keep inherited SIGPIPE through spawn. Help and version never spawn.
    for o in &parsed.options {
        if !matches!(o.name, "help" | "version") {
            continue;
        }
        if let Err(e) = bu_sys::default_sigpipe() {
            eprintln!("time: {e}");
            return ExitCode::FAILURE;
        }
        let mut reports = bu_diag::Reports::default();
        if o.name == "help" {
            reports.line(format_args!("Usage: time [options] COMMAND [ARG...]\n-v detailed resources, -p portable summary, -f FORMAT custom fields\n-o FILE write report, -a append, -q omit exit diagnostic"));
        } else {
            reports.line(format_args!(
                "{}",
                bu_diag::version_line("time", env!("CARGO_PKG_VERSION"))
            ));
        }
        return reports.finish(&bu_diag::Diagnostics("time"), ExitCode::SUCCESS);
    }
    match run(parsed) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("time: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
