//! procps-ng kill(1), signal(7).
#![forbid(unsafe_code)]
use bu_sys::{process::kill, signal::*};
use std::{
    io::{self, Write},
    process::ExitCode,
};
fn name(n: i32) -> &'static str {
    if !cfg!(any(target_os = "macos", target_os = "freebsd")) && n == SIGIO {
        return "POLL";
    }
    signame(n).strip_prefix("SIG").unwrap_or("UNKNOWN")
}
fn parse(raw: &[u8]) -> Option<i32> {
    if let Ok(n) = std::str::from_utf8(raw).ok()?.parse::<i32>() {
        return (n == 0 || Signal::from_number(n).is_some()).then_some(n);
    }
    let upper = raw.to_ascii_uppercase();
    let s = upper.strip_prefix(b"SIG").unwrap_or(&upper);
    match s {
        b"IOT" => Some(SIGABRT),
        b"IO" | b"POLL" => Some(SIGIO),
        b"CLD" => Some(SIGCHLD),
        _ => (SIGHUP..=LAST_NAMED).find(|&n| name(n).as_bytes() == s),
    }
}
fn diagnostic(msg: &str, value: &[u8]) {
    let _ = io::stderr()
        .lock()
        .write_all(&[b"kill: ", msg.as_bytes(), value, b"\n"].concat());
}
fn list(arg: Option<&[u8]>, table: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if let Some(a) = arg {
        match parse(a) {
            Some(n @ SIGHUP..=LAST_NAMED) if a.first().is_some_and(u8::is_ascii_digit) => {
                writeln!(out, "{}", name(n))?
            }
            Some(n @ SIGHUP..=LAST_NAMED) => writeln!(out, "{n}")?,
            _ => diagnostic("unknown signal name ", a),
        }
    } else {
        for n in SIGHUP..=LAST_NAMED {
            if table {
                if n % 7 == 0 {
                    writeln!(out, "{n:2} {}", name(n))?
                } else {
                    write!(out, "{n:2} {:8}", name(n))?
                }
            } else {
                write!(out, "{}", name(n))?;
                if n != LAST_NAMED {
                    write!(out, "{}", if n % 16 == 0 { "\n" } else { " " })?
                }
            }
        }
        writeln!(out)?;
    }
    Ok(())
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let mut words = args.iter().map(|a| a.as_encoded_bytes());
    let mut signal = None;
    let mut targets = Vec::new();
    // Resolve the signal before sending anything, even for PID -SIGNAL.
    while let Some(a) = words.next() {
        if a == b"--" {
            targets.extend(words);
            break;
        }
        if !a.starts_with(b"-") || (signal.is_some() && a.get(1).is_some_and(u8::is_ascii_digit)) {
            targets.push(a);
            continue;
        }
        let v = match a {
            b"-l" | b"--list" | b"-L" | b"--table" => {
                return if list(words.next(), matches!(a, b"-L" | b"--table")).is_ok() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            b"--help" | b"-h" => {
                let mut out = bu_diag::Reports::default();
                out.line(format_args!("Usage: kill [-SIGNAL | -s SIGNAL | --signal SIGNAL] [--] PID...\nSend TERM by default. Use -l [SIGNAL] to list or translate names and -L for a table."));
                return out.finish(&bu_diag::Diagnostics("kill"), ExitCode::SUCCESS);
            }
            b"--version" | b"-V" => {
                let mut out = bu_diag::Reports::default();
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("kill", env!("CARGO_PKG_VERSION"))
                ));
                return out.finish(&bu_diag::Diagnostics("kill"), ExitCode::SUCCESS);
            }
            b"-s" | b"--signal" => words.next().unwrap_or_default(),
            _ => a
                .strip_prefix(b"--signal=")
                .or_else(|| a.strip_prefix(b"-s").filter(|_| parse(&a[1..]).is_none()))
                .unwrap_or(&a[1..]),
        };
        let Some(n) = parse(v) else {
            diagnostic("unknown signal name ", v);
            return ExitCode::FAILURE;
        };
        signal = Some(n);
    }
    let signal = signal.unwrap_or(SIGTERM);
    if targets.is_empty() {
        let _ = writeln!(io::stderr(), "kill: missing process ID");
        return ExitCode::FAILURE;
    }
    let mut failed = false;
    for arg in targets {
        let Ok(pid) = std::str::from_utf8(arg).unwrap_or("").parse::<i32>() else {
            let _ = io::stderr()
                .lock()
                .write_all(&[b"kill: failed to parse argument: '", arg, b"'\n"].concat());
            failed = true;
            continue;
        };
        if let Err(e) = kill(pid, signal) {
            let _ = writeln!(io::stderr(), "kill: ({pid}): {e}");
            failed = true
        }
    }
    ExitCode::from(u8::from(failed))
}
