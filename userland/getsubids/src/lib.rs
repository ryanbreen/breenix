//! getsubids(1): list the subordinate user or group ID ranges that
//! /etc/subuid or /etc/subgid (subuid(5), subgid(5)) give a user.
//!
//! Each line of those files is `OWNER:START:COUNT`, where the owner is a
//! login name or a numeric user ID. A line names the user when its owner is
//! the argument itself, or the user ID of the account the argument names.
//! Lines that do not parse are skipped.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const NAME: &str = "getsubids";
const HELP: &str = "Usage: getsubids [-g] user
List the subordinate user ID ranges of a user, from /etc/subuid.

  -g             list the subordinate group ID ranges, from /etc/subgid
  -h             show this usage on standard error and fail
      --help     show this help and exit
      --version  show the version and exit

Each range prints as its number, the user, its first ID, and its count.
";
/// The reference's one diagnostic, which has no `getsubids:` prefix. It is
/// kept byte for byte, as the suite records it: the exception to the
/// `cmd: message` convention that CONTRIBUTING.md allows.
const FAILED: &str = "Error fetching ranges";

/// Where the ranges and the accounts come from.
pub trait Source {
    /// The contents of /etc/subuid, or /etc/subgid for `groups`.
    fn ranges(&mut self, groups: bool) -> io::Result<Vec<u8>>;
    /// The user ID of the account with this login name.
    fn uid(&mut self, name: &[u8]) -> Option<u32>;
}

struct System;
impl Source for System {
    fn ranges(&mut self, groups: bool) -> io::Result<Vec<u8>> {
        std::fs::read(if groups { "/etc/subgid" } else { "/etc/subuid" })
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    fn uid(&mut self, name: &[u8]) -> Option<u32> {
        bu_sys::identity::user_by_name(name).map(|account| account.uid)
    }
    // Breenix keeps its accounts in /etc/passwd alone.
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    fn uid(&mut self, name: &[u8]) -> Option<u32> {
        passwd_uid(&std::fs::read("/etc/passwd").ok()?, name)
    }
}

/// The user ID on the passwd(5) line for `name`.
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))))]
fn passwd_uid(passwd: &[u8], name: &[u8]) -> Option<u32> {
    let line = passwd.split(|&b| b == b'\n').find(|line| line.split(|&b| b == b':').next() == Some(name))?;
    let field = line.split(|&b| b == b':').nth(2)?;
    std::str::from_utf8(field).ok()?.parse().ok()
}

pub fn run(args: &[OsString], source: &mut dyn Source, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    // The reference reads its arguments by place, not with getopt(3): only
    // a first argument of -g or -h is an option.
    let first = args.first().map(|a| a.as_bytes());
    match first {
        None | Some(b"-h") => {
            let _ = err.write_all(HELP.as_bytes());
            return 1;
        }
        Some(b"--help") => {
            let _ = out.write_all(HELP.as_bytes());
            return 0;
        }
        Some(b"--version") => {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
        _ => {}
    }
    let groups = first == Some(b"-g");
    let Some(user) = args.get(usize::from(groups)).map(|a| a.as_bytes()) else {
        let _ = writeln!(err, "{FAILED}");
        return 1;
    };
    let found = match source.ranges(groups) {
        Ok(text) => {
            let uid = source.uid(user).map(|uid| uid.to_string());
            let uid = uid.as_ref().map_or(user, |uid| uid.as_bytes());
            bu_subid::ranges(&text, &[user, uid])
        }
        Err(_) => Vec::new(),
    };
    if found.is_empty() {
        let _ = writeln!(err, "{FAILED}");
        return 1;
    }
    for (i, (start, count)) in found.iter().enumerate() {
        let _ = write!(out, "{i}: ");
        let _ = out.write_all(user);
        let _ = writeln!(out, " {start} {count}");
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut System, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
