//! Shared argument and byte diagnostic handling for login database readers.
use bu_opt::{Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    fmt,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

/// A complete diagnostic kept as bytes, so operands and file names reach
/// standard error unchanged. `hint` adds the line that points at --help.
#[derive(Debug)]
pub struct Diagnostic {
    pub(crate) text: Vec<u8>,
    hint: bool,
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(
            &self
                .text
                .utf8_chunks()
                .map(|c| c.valid())
                .collect::<String>(),
            f,
        )
    }
}
impl std::error::Error for Diagnostic {}

/// Fail with exactly these bytes after the command name.
pub fn fail(text: impl Into<Vec<u8>>) -> io::Error {
    io::Error::other(Diagnostic {
        text: text.into(),
        hint: false,
    })
}
/// Fail as a usage error: the message, then the pointer to --help.
pub fn usage(text: impl Into<Vec<u8>>) -> io::Error {
    io::Error::other(Diagnostic {
        text: text.into(),
        hint: true,
    })
}
/// The coreutils form for a surplus operand, quoted for the locale.
pub fn extra_operand(operand: &OsStr) -> io::Error {
    usage(format!("extra operand {}", bu_quote::locale(operand)))
}
/// The util-linux form for a log file that cannot be opened.
pub fn cannot_open(path: &OsStr, error: &io::Error) -> io::Error {
    fail(
        [
            b"cannot open ".as_slice(),
            path.as_bytes(),
            b": ",
            bu_diag::file_error(error).as_bytes(),
        ]
        .concat(),
    )
}

/// Parse and dispatch. Option errors print only the parser's message.
pub fn command(
    name: &str,
    version: &str,
    args: &[OsString],
    specs: &[Spec],
    help: &str,
    run: impl FnOnce(Parsed<'_>) -> io::Result<()>,
) -> ExitCode {
    dispatch(name, version, args, specs, help, false, run)
}

/// As `command`, but option errors also point at --help, as the coreutils and
/// util-linux readers do.
pub fn command_with_hint(
    name: &str,
    version: &str,
    args: &[OsString],
    specs: &[Spec],
    help: &str,
    run: impl FnOnce(Parsed<'_>) -> io::Result<()>,
) -> ExitCode {
    dispatch(name, version, args, specs, help, true, run)
}

fn dispatch(
    name: &str,
    version: &str,
    args: &[OsString],
    specs: &[Spec],
    help: &str,
    hint: bool,
    run: impl FnOnce(Parsed<'_>) -> io::Result<()>,
) -> ExitCode {
    let diag = bu_diag::Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let parsed = match bu_opt::getopt_native(specs, args) {
        Ok(p) => p,
        Err(e) => {
            return report(
                name,
                &Diagnostic {
                    text: e.as_bytes().to_vec(),
                    hint,
                },
            );
        }
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                let info = "      --help      Show usage\n      --version   Show the release";
                return diag.report_help(&format!("Usage: {name} {help}\n{info}\n"), 0);
            }
            "version" => return diag.report_version(version, 0),
            _ => {}
        }
    }
    match run(parsed) {
        Err(e) if e.get_ref().is_some_and(|inner| inner.is::<Diagnostic>()) => {
            let inner = e.into_inner().expect("checked above");
            report(name, inner.downcast_ref().expect("checked above"))
        }
        result => diag.finish(result, 0),
    }
}
fn report(name: &str, diagnostic: &Diagnostic) -> ExitCode {
    let mut text = [name.as_bytes(), b": ", &diagnostic.text, b"\n"].concat();
    if diagnostic.hint {
        text.extend_from_slice(format!("Try '{name} --help' for more information.\n").as_bytes());
    }
    let _ = io::stderr().lock().write_all(&text);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_keep_operand_bytes() {
        let e = cannot_open(OsStr::from_bytes(b"a\xff"), &io::ErrorKind::NotFound.into());
        let d = e
            .get_ref()
            .and_then(|i| i.downcast_ref::<Diagnostic>())
            .unwrap();
        assert_eq!(d.text, b"cannot open a\xff: No such file or directory");
        assert!(!d.hint);
        let e = extra_operand(OsStr::from_bytes(b"c\xff"));
        let d = e
            .get_ref()
            .and_then(|i| i.downcast_ref::<Diagnostic>())
            .unwrap();
        // The quote marks follow the test's locale; the byte is escaped either way.
        assert!(d.text.starts_with(b"extra operand "));
        assert!(d.text.windows(5).any(|w| w == b"c\\377"));
        assert!(d.hint);
    }
}
