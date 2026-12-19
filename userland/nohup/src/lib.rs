//! nohup(1). A terminal input becomes a write-only descriptor.
#![forbid(unsafe_code)]
use bu_run::*;
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
};
fn redirect() -> io::Result<Option<OwnedFd>> {
    let input = io::stdin().is_terminal();
    let output = io::stdout().is_terminal();
    let error = io::stderr().is_terminal();
    if input {
        bu_sys::launch::redirect(&File::options().write(true).open("/dev/null")?, 0)?;
    }
    let mut message = std::ffi::OsString::new();
    if input {
        message.push("ignoring input");
    }
    if output {
        let open = |p: &Path| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(p)
        };
        let mut path = PathBuf::from("nohup.out");
        let file = open(&path).or_else(|e| {
            path = PathBuf::from(std::env::var_os("HOME").ok_or(e)?).join("nohup.out");
            open(&path)
        })?;
        bu_sys::launch::redirect(&file, 1)?;
        if input {
            message.push(" and ");
        }
        message.push("appending output to ‘");
        message.push(path);
        message.push("’");
    } else if error {
        if input {
            message.push(" and ");
        }
        message.push("redirecting stderr to stdout");
    }
    if !message.is_empty() {
        io::stderr()
            .lock()
            .write_all(&[b"nohup: ", message.as_encoded_bytes(), b"\n"].concat())?;
    }
    bu_sys::launch::ignore_hangup()?;
    if error {
        // This duplicate closes on successful exec.
        let saved = io::stderr().as_fd().try_clone_to_owned()?;
        bu_sys::launch::redirect(&io::stdout(), 2)?;
        return Ok(Some(saved));
    }
    Ok(None)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = options(
        "nohup",
        env!("CARGO_PKG_VERSION"),
        &args,
        [],
        "COMMAND [ARG]...\nIgnore hangups and append terminal output to nohup.out here or in HOME.",
    );
    let mut cmd = command("nohup", &p.operands);
    let saved = redirect().unwrap_or_else(|e| fail("nohup", file_error(&e), 125));
    let error = bu_sys::preserve_sigpipe(&mut cmd).exec();
    if let Some(saved) = saved {
        let _ = bu_sys::launch::redirect(&saved, 2);
    }
    launch_error("nohup", &cmd, error)
}
