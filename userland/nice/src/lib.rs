//! nice(1), getpriority(2). Breenix stores niceness but does not yet weight CPU time.
#![forbid(unsafe_code)]
use bu_sys::process::{getpriority, setpriority, Scope::Process};
use std::{
    io::{self, Write},
    os::unix::process::CommandExt,
    process::{Command, ExitCode},
};

fn error(what: &str, operand: &[u8], suffix: &str) {
    let _ = io::stderr().lock().write_all(
        &[
            b"nice: ",
            what.as_bytes(),
            "‘".as_bytes(),
            operand,
            "’".as_bytes(),
            suffix.as_bytes(),
            b"\n",
        ]
        .concat(),
    );
}
// Other hosts weight CPU time by nice.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
const CPU_TIME: &str = "";
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
const CPU_TIME: &str = "\nBreenix records the value without weighting CPU time yet.";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let mut args = argv.skip(1).peekable();
    let mut adjustment = None;
    while let Some(arg) = args.peek() {
        let a = arg.as_encoded_bytes();
        match a {
            b"--" => {
                args.next();
                break;
            }
            b"--help" => {
                let mut out = bu_diag::Reports::default();
                out.line(format_args!("Usage: nice [-n N | --adjustment=N] [COMMAND [ARG]...]\nPrint niceness or add N (default 10) before running COMMAND.{CPU_TIME}"));
                return out.finish(&bu_diag::Diagnostics("nice"), ExitCode::SUCCESS);
            }
            b"--version" => {
                let mut out = bu_diag::Reports::default();
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("nice", env!("CARGO_PKG_VERSION"))
                ));
                return out.finish(&bu_diag::Diagnostics("nice"), ExitCode::SUCCESS);
            }
            b"-" => break,
            _ if !a.starts_with(b"-") => break,
            _ => (),
        }
        let opt = args.next().unwrap();
        let bytes = opt.as_encoded_bytes();
        let next;
        let value = if matches!(bytes, b"-n" | b"--adjustment") {
            let Some(v) = args.next() else {
                eprintln!("nice: missing adjustment");
                return 125.into();
            };
            next = v;
            next.as_encoded_bytes()
        } else if let Some(v) = bytes
            .strip_prefix(b"--adjustment=")
            .or_else(|| bytes.strip_prefix(b"-n"))
        {
            v
        } else {
            &bytes[1..]
        };
        let Ok(n) = std::str::from_utf8(value).unwrap_or("").parse::<i64>() else {
            error("invalid adjustment ", value, "");
            return 125.into();
        };
        adjustment = Some(n.clamp(-40, 40) as i32);
    }
    let Some(cmd) = args.next() else {
        if adjustment.is_some() {
            eprintln!("nice: a command must be given with an adjustment\nTry 'nice --help' for more information.");
            return 125.into();
        }
        return match getpriority(Process, 0) {
            Ok(n) => {
                let mut out = bu_diag::Reports::default();
                out.line(format_args!("{n}"));
                out.finish(&bu_diag::Diagnostics("nice"), ExitCode::SUCCESS)
            }
            Err(e) => {
                eprintln!("nice: {e}");
                125.into()
            }
        };
    };
    let old = match getpriority(Process, 0) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nice: {e}");
            return 125.into();
        }
    };
    if let Err(e) = setpriority(Process, 0, old + adjustment.unwrap_or(10)) {
        eprintln!("nice: cannot set niceness: {e}");
        if e.kind() != io::ErrorKind::PermissionDenied {
            return 125.into();
        }
    }
    let e = bu_sys::preserve_sigpipe(&mut Command::new(&cmd))
        .args(args)
        .exec();
    error("cannot run ", cmd.as_encoded_bytes(), &format!(": {e}"));
    if e.kind() == io::ErrorKind::NotFound {
        127.into()
    } else {
        126.into()
    }
}
