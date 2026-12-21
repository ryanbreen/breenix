#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: ts [OPTION]... [FORMAT]
Prefix each input line with a timestamp.
  -s, --since               Measure time from startup.
  -i, --increment           Measure time since the preceding line.
  -m, --monotonic           Use the monotonic clock.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("since", Some('s'), Arg::Flag),
    Spec::new("increment", Some('i'), Arg::Flag),
    Spec::new("monotonic", Some('m'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("ts");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        // The reference names the stream without the program (case closed-stdout).
        Err(e) if e.get_ref().is_some_and(|x| x.is::<Flush>()) => {
            let _ = writeln!(io::stderr(), "{e}");
            ExitCode::FAILURE
        }
        Err(e) => diag.error(e, 1),
    }
}

/// A failed write or flush of standard output.
#[derive(Debug)]
struct Flush(io::Error);
impl std::fmt::Display for Flush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Unable to flush stdout: {}",
            bu_diag::file_error(&self.0)
        )
    }
}
impl std::error::Error for Flush {}

/// Standard output that reports EBADF, which std's handle hides. Its write
/// and flush errors are tagged so they are not reported as input errors.
struct Output(io::BufWriter<bu_sys::Stdout>);
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .write(bytes)
            .map_err(|e| io::Error::new(e.kind(), Flush(e)))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0
            .flush()
            .map_err(|e| io::Error::new(e.kind(), Flush(e)))
    }
}

use bu_time::{Timestamp, Zone};
use std::{
    io::BufRead,
    os::unix::ffi::OsStrExt,
    time::{Instant, SystemTime},
};

// Format UTF-8 spans independently. A malformed byte is a literal.

fn stamp(out: &mut impl Write, zone: &Zone, t: Timestamp, format: &[u8]) -> io::Result<()> {
    for chunk in format.utf8_chunks() {
        let mut text = String::new();
        let mut chars = chunk.valid().chars().peekable();
        while let Some(c) = chars.next() {
            text.push(c);
            if c == '%' {
                if chars.next_if_eq(&'%').is_some() {
                    text.push('%')
                } else if chars.next_if_eq(&'.').is_some() {
                    if let Some(code) = chars.next_if(|c| matches!(c, 'S' | 'T' | 's')) {
                        text.push(code);
                        text.push_str(".%6N")
                    } else {
                        text.push('.')
                    }
                }
            }
        }
        out.write_all(
            zone.format(t, &text)
                .map_err(|_| io::Error::other("invalid time format"))?
                .as_bytes(),
        )?;
        out.write_all(chunk.invalid())?;
    }
    Ok(())
}

fn run(p: Parsed) -> io::Result<u8> {
    let start = Instant::now();
    let epoch = SystemTime::now();
    let monotonic = p.options.iter().any(|o| o.name == "monotonic");
    let out = Output(io::BufWriter::new(bu_sys::Stdout));
    timestamp_lines(p, bu_sys::stdin()?, out, epoch, || {
        if monotonic {
            epoch + start.elapsed()
        } else {
            SystemTime::now()
        }
    })
}

fn timestamp_lines(
    p: Parsed,
    mut input: impl BufRead,
    mut out: impl Write,
    epoch: SystemTime,
    mut clock: impl FnMut() -> SystemTime,
) -> io::Result<u8> {
    let has = |name| p.options.iter().any(|o| o.name == name);
    let incremental = has("increment");
    let relative = incremental || has("since");
    if p.operands.len() > 1 || incremental && has("since") {
        return Err(io::Error::other("expected [-i | -s] [FORMAT]"));
    }
    let fmt = p
        .operands
        .first()
        .map(|v| v.as_bytes())
        .unwrap_or(if relative {
            b"%H:%M:%S"
        } else {
            b"%b %d %H:%M:%S"
        });
    let zone = if relative {
        Zone::utc()
    } else {
        Zone::load(std::env::var_os("TZ").as_deref().and_then(|s| s.to_str()))
            .map_err(|_| io::Error::other("invalid time zone"))?
    };
    let mut prior = epoch;
    let mut buf = Vec::new();
    while input.read_until(b'\n', &mut buf)? > 0 {
        let now = clock();
        let origin = if relative {
            prior
        } else {
            SystemTime::UNIX_EPOCH
        };
        let delta = now.duration_since(origin).unwrap_or_default();
        if incremental {
            prior = now
        }
        let t = Timestamp::new(delta.as_secs() as i64, delta.subsec_nanos())
            .map_err(|_| io::Error::other("time out of range"))?;
        stamp(&mut out, &zone, t, fmt)?;
        out.write_all(b" ")?;
        out.write_all(&buf)?;
        out.flush()?;
        buf.clear();
    }
    Ok(0)
}

#[test]
fn increment_uses_the_previous_line_as_origin() {
    let epoch = SystemTime::UNIX_EPOCH;
    for (flag, second) in [("-i", "03"), ("-s", "05")] {
        let args = [OsString::from(flag), OsString::from("%S")];
        let parsed = bu_opt::getopt_native(OPTIONS, &args).unwrap();
        let mut times = [2, 5].into_iter();
        let mut out = Vec::new();
        timestamp_lines(parsed, &b"a\nb\n"[..], &mut out, epoch, || {
            epoch + std::time::Duration::from_secs(times.next().unwrap())
        })
        .unwrap();
        assert_eq!(out, format!("02 a\n{second} b\n").as_bytes());
    }
}
