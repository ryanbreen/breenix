//! renice(1), getpriority(2). Nice is recorded but not yet weighted by the scheduler.
#![forbid(unsafe_code)]
use bu_sys::process::{getpriority, setpriority, Scope};
use std::{ffi::OsStr, io::Write, process::ExitCode};
fn user_id(s: &OsStr) -> Option<u32> {
    std::fs::read("/etc/passwd")
        .ok()?
        .split(|&b| b == b'\n')
        .find_map(|row| {
            let mut f = row.split(|&b| b == b':');
            if f.next()? != s.as_encoded_bytes() {
                return None;
            }
            std::str::from_utf8(f.nth(1)?).ok()?.parse().ok()
        })
}
// Other hosts weight CPU time by nice.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
const CPU_TIME: &str = "";
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
const CPU_TIME: &str = " Breenix does not yet weight CPU time by nice.";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = run(argv, &mut out);
    out.finish(&bu_diag::Diagnostics("renice"), status)
}
fn run(argv: impl Iterator<Item = std::ffi::OsString>, out: &mut bu_diag::Reports) -> ExitCode {
    let mut args = argv.skip(1).peekable();
    let mut relative = false;
    match args.peek().map(|a| a.as_encoded_bytes()) {
        Some(b"-h" | b"--help") => {
            out.line(format_args!("Usage: renice [-n | --priority | --relative] N [-p PID | -g GROUP | -u USER]...\nReport and set nice values.{CPU_TIME}\nWith POSIXLY_CORRECT, -n adds N to the old value."));
            return ExitCode::SUCCESS;
        }
        Some(b"-V" | b"--version") => {
            out.line(format_args!(
                "{}",
                bu_diag::version_line("renice", env!("CARGO_PKG_VERSION"))
            ));
            return ExitCode::SUCCESS;
        }
        Some(b"-n" | b"--relative" | b"--priority") => {
            let opt = args.next().unwrap();
            relative =
                opt == "--relative" || opt == "-n" && std::env::var_os("POSIXLY_CORRECT").is_some()
        }
        _ => (),
    }
    let priority = args.next();
    if args.peek().is_none() {
        eprintln!("renice: not enough arguments\nTry 'renice --help' for more information.");
        return ExitCode::FAILURE;
    }
    let Some(n) = priority
        .as_ref()
        .and_then(|s| s.to_str()?.parse::<i32>().ok())
    else {
        eprintln!("renice: invalid priority");
        return ExitCode::FAILURE;
    };
    let mut scope = Scope::Process;
    let mut failed = false;
    let mut pending = true;
    for arg in args {
        scope = match arg.as_encoded_bytes() {
            b"-g" | b"--pgrp" => Scope::Group,
            b"-p" | b"--pid" => Scope::Process,
            b"-u" | b"--user" => Scope::User,
            _ => {
                pending = false;
                let id = arg
                    .to_str()
                    .and_then(|v| v.parse::<u32>().ok())
                    .or_else(|| {
                        if matches!(scope, Scope::User) {
                            user_id(&arg)
                        } else {
                            None
                        }
                    });
                let Some(id) = id else {
                    let _ = std::io::stderr().lock().write_all(
                        &[
                            b"renice: invalid target: " as &[u8],
                            arg.as_encoded_bytes(),
                            b"\n",
                        ]
                        .concat(),
                    );
                    failed = true;
                    continue;
                };
                let kind = match scope {
                    Scope::Process => "process ID",
                    Scope::Group => "process group ID",
                    Scope::User => "user ID",
                };
                let mut change = || -> std::io::Result<()> {
                    let old = getpriority(scope, id)?;
                    setpriority(scope, id, if relative { old.saturating_add(n) } else { n })?;
                    let new = getpriority(scope, id)?;
                    out.line(format_args!(
                        "{id} ({kind}) old priority {old}, new priority {new}"
                    ));
                    Ok(())
                };
                if let Err(e) = change() {
                    failed = true;
                    eprintln!("renice: {id}: {e}")
                }
                continue;
            }
        };
        pending = true
    }
    if pending {
        eprintln!("renice: missing target")
    }
    ExitCode::from(u8::from(failed || pending))
}
