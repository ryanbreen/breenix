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

/// File command diagnostics use short errno descriptions. Breenix libc's
/// sentences and std's numeric suffix are intended for a different audience.
pub fn file_error(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(1) => "Operation not permitted",
        Some(2) => "No such file or directory",
        Some(5) => "Input/output error",
        Some(13) => "Permission denied",
        Some(17) => "File exists",
        Some(18) => "Invalid cross-device link",
        Some(20) => "Not a directory",
        Some(21) => "Is a directory",
        Some(22) => "Invalid argument",
        Some(28) => "No space left on device",
        Some(30) => "Read-only file system",
        Some(31) => "Too many links",
        Some(36) => "File name too long",
        Some(40) => "Too many levels of symbolic links",
        _ => return error.to_string(),
    }
    .to_owned()
}

pub struct Diagnostics<'a>(pub &'a str);
impl Diagnostics<'_> {
    pub fn error(&self, reason: impl Display, status: u8) -> ExitCode {
        let _ = writeln!(io::stderr().lock(), "{}: {reason}", self.0);
        status.into()
    }
    /// Report an operand failure without ending a multi-file command.
    pub fn input_result<T>(
        &self,
        file: &std::ffi::OsStr,
        result: io::Result<T>,
        failed: &mut bool,
    ) -> Option<T> {
        result
            .map_err(|e| {
                *failed = true;
                self.error(
                    format_args!("{}: {}", file.to_string_lossy(), file_error(&e)),
                    FAILURE,
                )
            })
            .ok()
    }
    pub fn operand(&self, operand: &str, reason: impl Display) -> ExitCode {
        self.error(format_args!("'{operand}': {reason}"), FAILURE)
    }
    /// Treat a failed operand as EOF so buffered output can still be flushed.
    /// The caller returns the recorded status after processing the other files.
    pub fn input<'a>(
        &'a self,
        path: &'a std::ffi::OsStr,
        status: &'a std::cell::Cell<u8>,
    ) -> impl io::Read + 'a {
        struct Input<'a> {
            file: Option<std::fs::File>,
            diag: &'a Diagnostics<'a>,
            path: &'a std::ffi::OsStr,
            status: &'a std::cell::Cell<u8>,
        }
        impl io::Read for Input<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let Some(file) = &mut self.file else {
                    return Ok(0);
                };
                match file.read(buf) {
                    Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                        self.diag
                            .operand(&self.path.to_string_lossy(), file_error(&e));
                        self.status.set(FAILURE);
                        self.file = None;
                        Ok(0)
                    }
                    result => result,
                }
            }
        }
        let file = std::fs::File::open(path)
            .map_err(|e| {
                self.operand(&path.to_string_lossy(), file_error(&e));
                status.set(FAILURE);
            })
            .ok();
        Input {
            file,
            diag: self,
            path,
            status,
        }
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
