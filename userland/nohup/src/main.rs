//! nohup(1). A terminal input becomes a write-only descriptor.
use bu_run::*;
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
fn redirect() -> io::Result<()> {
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
    if error {
        bu_sys::launch::redirect(&io::stdout(), 2)?;
    }
    bu_sys::launch::ignore_hangup()
}
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let p = options(
        "nohup",
        &args,
        [],
        "COMMAND [ARG]...\nIgnore hangups and append terminal output to nohup.out here or in HOME.",
    );
    let cmd = command("nohup", &p.operands);
    redirect().unwrap_or_else(|e| fail("nohup", file_error(&e), 125));
    exec("nohup", cmd)
}
