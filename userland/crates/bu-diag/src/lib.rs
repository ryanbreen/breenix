//! GNU command diagnostics. Commands choose their documented failure status.
use std::{
    fmt::Display,
    io::{self, Write},
    process::ExitCode,
};

pub const SUCCESS: u8 = 0;
pub const FAILURE: u8 = 1;
/// grep, diff and cmp reserve 1 for a negative result.
pub const TROUBLE: u8 = 2;
pub const TIMED_OUT: u8 = 124;
pub const INTERNAL_ERROR: u8 = 125;
pub const CANNOT_EXECUTE: u8 = 126;
pub const NOT_FOUND: u8 = 127;

pub struct Diagnostics<'a>(pub &'a str);
impl Diagnostics<'_> {
    pub fn error(&self, reason: impl Display, status: u8) -> ExitCode {
        let _ = writeln!(io::stderr().lock(), "{}: {reason}", self.0);
        status.into()
    }
    pub fn operand(&self, operand: &str, reason: impl Display) -> ExitCode {
        self.error(format_args!("'{operand}': {reason}"), FAILURE)
    }
    pub fn usage(&self, reason: impl Display, status: u8) -> ExitCode {
        self.error(
            format_args!("{reason}\nTry '{} --help' for more information.", self.0),
            status,
        )
    }
    /// SIGPIPE normally ends the process. If blocked, fail silently on EPIPE.
    pub fn finish(&self, result: io::Result<()>, status: u8) -> ExitCode {
        match result {
            Ok(()) => status.into(),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
            Err(e) => self.error(e, FAILURE),
        }
    }
    pub fn help(&self, text: &str, status: u8) -> ExitCode {
        self.finish(bu_io::stdout(|out| out.write_all(text.as_bytes())), status)
    }
    pub fn version(&self, version: &str, status: u8) -> ExitCode {
        self.finish(
            bu_io::stdout(|out| writeln!(out, "{} (Breenix userland) {version}", self.0)),
            status,
        )
    }
}
