//! The operations, run through the existing account commands with an argument
//! vector in place of a shell, as root with PATH as the whole environment.
use super::request::Request;
use super::wire::Op;
use bu_login::session::Secret;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

pub const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const USERADD: &str = "/usr/sbin/useradd";
const USERDEL: &str = "/usr/sbin/userdel";
const USERMOD: &str = "/usr/sbin/usermod";
const CHPASSWD: &str = "/usr/sbin/chpasswd";
const GPASSWD: &str = "/usr/bin/gpasswd";

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear().env("PATH", PATH).current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    command
}

/// What a command said when it failed: its last line on standard error, or
/// its status.
fn failure(program: &str, status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    match text.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(line) => line.to_string(),
        None => format!("{program}: {status}"),
    }
}

fn run(program: &str, args: &[&[u8]]) -> Result<(), String> {
    let out = command(program)
        .args(args.iter().map(|a| OsStr::from_bytes(a)))
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(failure(program, out.status, &out.stderr))
    }
}

/// Set `login`'s password through chpasswd, which hashes it at the default
/// cost. The `login:password` line is built in one buffer of its exact size
/// and wiped when it has been written.
fn chpasswd(login: &[u8], password: &[u8]) -> Result<(), String> {
    let mut child = command(CHPASSWD).stdin(Stdio::piped()).spawn().map_err(|e| format!("{CHPASSWD}: {e}"))?;
    let mut line = Vec::with_capacity(login.len() + password.len() + 2);
    line.extend_from_slice(login);
    line.push(b':');
    line.extend_from_slice(password);
    line.push(b'\n');
    let line = Secret(line);
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(&line.0));
    drop(line);
    let out = child.wait_with_output().map_err(|e| format!("{CHPASSWD}: {e}"))?;
    match written {
        Some(Ok(())) if out.status.success() => Ok(()),
        Some(Err(e)) if out.status.success() => Err(format!("{CHPASSWD}: {e}")),
        _ => Err(failure(CHPASSWD, out.status, &out.stderr)),
    }
}

/// Carry out `request` for the caller `caller`. The caller has been
/// authenticated and authorized, and the target rules hold.
pub fn perform(request: &Request<'_>, caller_uid: u32, caller: &[u8]) -> Result<(), String> {
    let login = request.login;
    match request.op {
        // Root needs no old password; anyone else's was checked as the
        // caller's password and is checked again by the update.
        Op::Password if caller_uid == 0 => chpasswd(caller, request.new_password),
        Op::Password => {
            let name = std::str::from_utf8(caller).map_err(|_| "account name is not UTF-8".to_string())?;
            let old = Secret(request.password.to_vec());
            let new = Secret(request.new_password.to_vec());
            bu_shadow::renew(name, &old, &new)
        }
        Op::SetPassword => chpasswd(login, request.new_password),
        Op::AddUser => {
            run(USERADD, &[b"-m", b"-s", b"/bin/bsh", b"-c", request.full_name, login])?;
            // A half-made account is removed again, so a failed add leaves no account.
            let rest = chpasswd(login, request.new_password).and_then(|()| {
                if request.admin { run(USERMOD, &[b"-aG", b"wheel", login]) } else { Ok(()) }
            });
            if rest.is_err() {
                let _ = run(USERDEL, &[b"-r", login]);
            }
            rest
        }
        Op::RemoveUser => run(USERDEL, &[b"-r", login]),
        Op::SetAdmin if request.admin => run(USERMOD, &[b"-aG", b"wheel", login]),
        Op::SetAdmin => run(GPASSWD, &[b"-d", login, b"wheel"]),
    }
}
