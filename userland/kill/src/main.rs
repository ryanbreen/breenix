//! procps-ng kill(1), signal(7).
use bu_sys::{process::kill, signals::*};
use std::{
    io::{self, Write},
    process::ExitCode,
};
fn name(n: i32) -> &'static str {
    if n == SIGIO {
        "POLL"
    } else {
        signame(n).strip_prefix("SIG").unwrap_or("UNKNOWN")
    }
}
fn parse(raw: &[u8]) -> Option<i32> {
    if let Ok(n) = std::str::from_utf8(raw).ok()?.parse::<i32>() {
        return (0..=64).contains(&n).then_some(n);
    }
    let upper = raw.to_ascii_uppercase();
    let s = upper.strip_prefix(b"SIG").unwrap_or(&upper);
    match s {
        b"IOT" => Some(SIGABRT),
        b"IO" => Some(SIGIO),
        b"CLD" => Some(SIGCHLD),
        _ => (SIGHUP..=SIGSYS).find(|&n| name(n).as_bytes() == s),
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
            Some(n @ SIGHUP..=SIGSYS) if a.first().is_some_and(u8::is_ascii_digit) => {
                writeln!(out, "{}", name(n))?
            }
            Some(n @ SIGHUP..=SIGSYS) => writeln!(out, "{n}")?,
            _ => diagnostic("unknown signal name ", a),
        }
    } else {
        for n in SIGHUP..=SIGSYS {
            if table {
                if n % 7 == 0 {
                    writeln!(out, "{n:2} {}", name(n))?
                } else {
                    write!(out, "{n:2} {:8}", name(n))?
                }
            } else {
                write!(out, "{}", name(n))?;
                if n != SIGSYS {
                    write!(out, "{}", if n == SIGSTKFLT { "\n" } else { " " })?
                }
            }
        }
        writeln!(out)?;
    }
    Ok(())
}
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut words = args.iter().map(|a| a.as_encoded_bytes()).peekable();
    let mut signal = SIGTERM;
    if let Some(a) = words.peek().copied() {
        if a.starts_with(b"-") {
            words.next();
            let s = match a {
                b"-l" | b"--list" | b"-L" | b"--table" => {
                    return if list(words.next(), matches!(a, b"-L" | b"--table")).is_ok() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                b"--help" | b"-h" => {
                    println!("Usage: kill [-SIGNAL | -s SIGNAL | --signal SIGNAL] [--] PID...\nSend TERM by default. Use -l [SIGNAL] to list or translate names and -L for a table.");
                    return ExitCode::SUCCESS;
                }
                b"--version" | b"-V" => {
                    println!("kill {}", env!("CARGO_PKG_VERSION"));
                    return ExitCode::SUCCESS;
                }
                b"--" => None,
                b"-s" | b"--signal" => Some(words.next().unwrap_or_default()),
                _ => Some(
                    a.strip_prefix(b"--signal=")
                        .or_else(|| {
                            a.strip_prefix(b"-s")
                                .filter(|s| s.first().is_some_and(u8::is_ascii_digit))
                        })
                        .unwrap_or(&a[1..]),
                ),
            };
            if let Some(v) = s {
                let Some(n) = parse(v) else {
                    diagnostic("unknown signal name ", v);
                    return ExitCode::FAILURE;
                };
                signal = n;
                if words.peek() == Some(&b"--".as_slice()) {
                    words.next();
                }
            }
        }
    }
    if words.peek().is_none() {
        eprintln!("kill: missing process ID");
        return ExitCode::FAILURE;
    }
    let mut failed = false;
    for arg in words {
        let Ok(pid) = std::str::from_utf8(arg).unwrap_or("").parse::<i32>() else {
            diagnostic("invalid process ID ", arg);
            failed = true;
            continue;
        };
        if let Err(e) = kill(pid, signal) {
            eprintln!("kill: ({pid}): {e}");
            failed = true
        }
    }
    ExitCode::from(u8::from(failed))
}
