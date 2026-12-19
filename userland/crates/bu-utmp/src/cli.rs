//! Shared argument and byte diagnostic handling for login database readers.
use bu_opt::{Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
pub fn command(
    name: &str,
    version: &str,
    args: &[OsString],
    specs: &[Spec],
    help: &str,
    run: impl FnOnce(Parsed<'_>) -> io::Result<()>,
) -> ExitCode {
    let diag = bu_diag::Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let parsed = match bu_opt::getopt_native(specs, args) {
        Ok(p) => p,
        Err(e) => {
            return error(name, &e);
        }
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                let info = "      --help      Show usage\n      --version   Show the release";
                return diag.report_help(&format!("Usage: {name} {help}\n{info}\n"), 0);
            }
            "version" => return diag.report_help(&format!("{name} {version}\n"), 0),
            _ => {}
        }
    }
    diag.finish(run(parsed), 0)
}
fn error(name: &str, message: &OsStr) -> ExitCode {
    let _ = io::stderr()
        .lock()
        .write_all(&[name.as_bytes(), b": ", message.as_bytes(), b"\n"].concat());
    ExitCode::FAILURE
}
pub fn extra() -> io::Error {
    io::Error::other("too many arguments")
}
pub fn number<T: std::str::FromStr>(value: &OsStr) -> io::Result<T> {
    value
        .to_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("invalid number"))
}
