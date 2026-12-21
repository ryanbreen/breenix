//! The programs that begin a session: agetty asks for a name, login and su
//! authenticate, and sulogin and vlock guard a console. They share the
//! accounts library's one session path, the timed prompt, and the records of
//! utmp(5). Interfaces follow the util-linux and vlock manuals.
#![forbid(unsafe_code)]
mod config;
pub mod getty;
pub mod input;
mod issue;
pub mod launch;
pub mod session;
pub mod login;
mod proxy;
pub mod su;
pub mod sulogin;
pub mod vlock;

/// termios(3) flags that bu_sys::terminal does not name, in the Linux layout
/// that Breenix shares and the BSD layout of macOS and FreeBSD.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod tflag {
    pub const IXOFF: u32 = 0x1000;
    pub const ECHOKE: u32 = 0x800;
    pub const HUPCL: u32 = 0x400;
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
mod tflag {
    pub const IXOFF: u32 = 0x400;
    pub const ECHOKE: u32 = 1;
    pub const HUPCL: u32 = 0x4000;
}

use bu_opt::{Parsed, Spec};
use bu_accounts as accounts;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const ROOT: &str = "/";
fn root() -> &'static Path {
    Path::new(ROOT)
}

/// One diagnostic line. Operands keep their bytes.
fn complain(name: &str, parts: &[&[u8]]) {
    let mut line = [name.as_bytes(), b": "].concat();
    line.extend(parts.concat());
    line.push(b'\n');
    let _ = io::stderr().lock().write_all(&line);
}

/// A file read whole for a lookup. Like the accounts library, refuse one over
/// 1 MiB, so that no answer comes from a part of it.
fn database(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Vec::new();
    let file = std::fs::File::open(path)?;
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(data)
}

/// `WHAT: 'OPERAND'`, with the operand's own bytes.
fn quoted(what: &str, operand: &[u8]) -> Vec<u8> {
    [what.as_bytes(), b": '", operand, b"'"].concat()
}
/// `OPERAND: REASON`, with the operand's own bytes.
fn failed(operand: &[u8], error: &io::Error) -> Vec<u8> {
    [operand, b": ", bu_diag::file_error(error).as_bytes()].concat()
}

fn parse<'a>(
    name: &str,
    version: &str,
    help: &str,
    specs: &[Spec],
    args: &'a [OsString],
) -> Result<Parsed<'a>, ExitCode> {
    let diag = bu_diag::Diagnostics(name);
    let parsed = bu_opt::getopt_native(specs, args).map_err(|e| diag.usage_os(&e, 1))?;
    for option in &parsed.options {
        match option.name {
            "help" => return Err(diag.report_help(help, 0)),
            "version" => return Err(diag.report_version(version, 0)),
            _ => {}
        }
    }
    Ok(parsed)
}
fn has(parsed: &Parsed, name: &str) -> bool {
    parsed.options.iter().any(|o| o.name == name)
}
fn value<'a>(parsed: &Parsed<'a>, name: &str) -> Option<&'a OsStr> {
    parsed.options.iter().rev().find(|o| o.name == name)?.value
}
fn decimal(text: &OsStr) -> Option<u64> {
    let text = text.to_str()?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// One line in the authentication log.
fn log(
    program: &str,
    user: &str,
    target: &str,
    tty: &str,
    refused: Option<&str>,
    cmd: &str,
) -> accounts::Result<()> {
    accounts::log(
        root(),
        &accounts::session::Record {
            program,
            user,
            target,
            tty,
            refused,
            cmd,
        },
    )
}

/// Spend the time of a password check for an account that has no password to
/// check, so the answer's timing does not tell which names exist.
fn decoy(password: &[u8]) {
    let setting = format!("$6$rounds={}$wonderlanddecoy.", bu_crypt::DEFAULT_ROUNDS);
    let _ = bu_crypt::crypt(password, &setting);
}

/// Ask for a new password twice and store it. `old` has authenticated the
/// account. On an error the old password stays.
fn renew(
    input: &input::Input<'_>,
    account: &accounts::Account,
    old: &session::Secret,
) -> Result<(), input::Stop> {
    let first = input.secret(b"New password: ")?;
    if first.0 != input.secret(b"Retype new password: ")?.0 {
        return Err(input::Stop::Failed("the passwords do not match".into()));
    }
    bu_shadow::renew(&account.name, old, &first).map_err(input::Stop::Failed)
}

fn bytes(text: &OsStr) -> &[u8] {
    text.as_bytes()
}
