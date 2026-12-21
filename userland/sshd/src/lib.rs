//! sshd(8), the SSH server.
//!
//! The command line and sshd_config(5) are read on macOS, Linux, and
//! Breenix, and `-t` checks them and the host keys there. Serving
//! connections needs Breenix,
//! whose SSH transport, accounts, and terminals the server uses
//! (`server.rs`); elsewhere sshd stops after the check with a diagnostic.
#![forbid(unsafe_code)]

mod config;
mod keys;
#[cfg(any(target_os = "breenix", test))]
mod peer;
#[cfg(target_os = "breenix")]
mod server;
mod sftp;

use config::Settings;
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "\
Usage: sshd [-DetV] [-f CONFIG] [-h HOST_KEY] [-p PORT]
Serve SSH logins, commands, and SFTP for the accounts on this system.
Logins use public keys only, from each account's ~/.ssh/authorized_keys.

  -D           stay in the foreground instead of detaching
  -e           write the log to standard error (it always goes there)
  -f CONFIG    read CONFIG instead of /etc/ssh/sshd_config
  -h HOST_KEY  read the host key from HOST_KEY (an Ed25519 key)
  -p PORT      listen on PORT instead of the configured port (22)
  -t           check the configuration and host keys, then exit
  -V           show the version and exit
      --help     show this help and exit
      --version  show the version and exit
";

/// How a run ends: the status, after any diagnostic went to standard error.
pub(crate) struct Exit(pub u8);

pub(crate) fn report(lines: &[&[u8]], status: u8) -> Exit {
    write_lines(lines, b"\n");
    Exit(status)
}

/// Log lines, which end in CR LF on standard error as the reference's do
/// (its log keeps a terminal in raw mode readable). Other diagnostics end
/// in LF.
pub(crate) fn log(lines: &[&[u8]], status: u8) -> Exit {
    write_lines(lines, b"\r\n");
    Exit(status)
}

fn write_lines(lines: &[&[u8]], end: &[u8]) {
    let mut err = io::stderr().lock();
    for line in lines {
        let _ = err.write_all(line).and_then(|()| err.write_all(end));
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let settings = match config::command_line(argv.skip(1)) {
        Ok(config::Request::Serve(settings)) => settings,
        Ok(config::Request::Help) => return print(HELP.as_bytes()),
        Ok(config::Request::Version) => {
            let line = bu_diag::version_line("sshd", env!("CARGO_PKG_VERSION"));
            return print(format!("{line}\n").as_bytes());
        }
        Ok(config::Request::Sftp { target_first }) => return sftp_worker(target_first),
        Err(Exit(status)) => return ExitCode::from(status),
    };
    match run(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Exit(status)) => ExitCode::from(status),
    }
}

fn print(text: &[u8]) -> ExitCode {
    let mut out = io::stdout().lock();
    match out.write_all(text).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&[format!("sshd: write error: {error}").as_bytes()], 1);
            ExitCode::FAILURE
        }
    }
}

fn run(mut settings: Settings) -> Result<(), Exit> {
    config::read_file(&mut settings)?;
    let keys = keys::load_all(&settings)?;
    if settings.test {
        return Ok(());
    }
    serve(settings, keys)
}

#[cfg(target_os = "breenix")]
fn serve(settings: Settings, keys: keys::Loaded) -> Result<(), Exit> {
    server::run(settings, keys)
}

#[cfg(not(target_os = "breenix"))]
fn serve(_: Settings, _: keys::Loaded) -> Result<(), Exit> {
    Err(report(
        &[b"sshd: serving SSH connections needs Breenix; only -t runs on this system"],
        1,
    ))
}

/// The SFTP worker, which the server runs as the account for each "sftp"
/// subsystem request. It refuses to run with root's identity.
fn sftp_worker(target_first: bool) -> ExitCode {
    let (real, effective) = bu_sys::user_ids();
    if real == 0 || effective == 0 {
        return ExitCode::FAILURE;
    }
    // SFTP writes each binary frame at once. A file on a duplicate of
    // standard output keeps a frame from being split at a newline.
    use std::os::fd::AsFd;
    let Ok(output) = io::stdout().as_fd().try_clone_to_owned() else {
        return ExitCode::FAILURE;
    };
    let mut stream = sftp::Stdio {
        input: io::stdin().lock(),
        output: std::fs::File::from(output),
    };
    match sftp::serve(&mut stream, target_first) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
