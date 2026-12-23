//! GNU command diagnostics. Commands choose their documented failure status.
#![forbid(unsafe_code)]
use std::{
    ffi::OsStr,
    fmt::Display,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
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

/// Shown by the options that print license terms.
pub const LICENSE: &str = "\
Licensed under the MIT License or the Apache License, Version 2.0, at your option.
SPDX-License-Identifier: MIT OR Apache-2.0
See https://spdx.org/licenses/MIT.html and https://spdx.org/licenses/Apache-2.0.html
";

/// File command diagnostics use short errno descriptions. Breenix libc's
/// sentences and std's numeric suffix are intended for a different audience.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
pub fn file_error(error: &io::Error) -> String {
    use bu_sys::errno::*;
    use io::ErrorKind::*;
    if error.get_ref().is_some() {
        return error.to_string();
    }
    match error.raw_os_error() {
        Some(EPERM) => "Operation not permitted",
        Some(ESRCH) => "No such process",
        // ENOSYS: 38 on Linux, 78 on macOS and FreeBSD (the libc crate).
        #[cfg(target_os = "linux")]
        Some(38) => "Function not implemented",
        #[cfg(not(target_os = "linux"))]
        Some(78) => "Function not implemented",
        Some(EIO) => "Input/output error",
        Some(ENXIO) => "No such device or address",
        // ERANGE is 34 on every system.
        Some(34) => "Numerical result out of range",
        Some(EBADF) => "Bad file descriptor",
        Some(ENODEV) => "No such device",
        Some(ENOTTY) => "Inappropriate ioctl for device",
        Some(ELOOP) => "Too many levels of symbolic links",
        #[cfg(target_os = "macos")]
        Some(ENOTSUP) => "Operation not supported",
        _ => match error.kind() {
            NotFound => "No such file or directory",
            PermissionDenied => "Permission denied",
            OutOfMemory => "Cannot allocate memory",
            ResourceBusy => "Device or resource busy",
            AlreadyExists => "File exists",
            CrossesDevices => "Invalid cross-device link",
            NotADirectory => "Not a directory",
            NotSeekable => "Illegal seek",
            IsADirectory => "Is a directory",
            InvalidInput => "Invalid argument",
            FileTooLarge => "File too large",
            StorageFull => "No space left on device",
            ReadOnlyFilesystem => "Read-only file system",
            TooManyLinks => "Too many links",
            InvalidFilename => "File name too long",
            DirectoryNotEmpty => "Directory not empty",
            Unsupported => "Operation not supported",
            _ => return error.to_string(),
        },
    }
    .to_owned()
}

// Keep the guest's exact messages, including its fallback for non-OS errors.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
pub fn file_error(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(1) => "Operation not permitted",
        Some(2) => "No such file or directory",
        Some(3) => "No such process",
        Some(5) => "Input/output error",
        Some(6) => "No such device or address",
        Some(9) => "Bad file descriptor",
        Some(12) => "Cannot allocate memory",
        Some(13) => "Permission denied",
        Some(16) => "Device or resource busy",
        Some(17) => "File exists",
        Some(18) => "Invalid cross-device link",
        Some(19) => "No such device",
        Some(20) => "Not a directory",
        Some(21) => "Is a directory",
        Some(22) => "Invalid argument",
        Some(25) => "Inappropriate ioctl for device",
        Some(27) => "File too large",
        Some(28) => "No space left on device",
        Some(29) => "Illegal seek",
        Some(30) => "Read-only file system",
        Some(31) => "Too many links",
        Some(34) => "Numerical result out of range",
        Some(36) => "File name too long",
        Some(38) => "Function not implemented",
        Some(39) => "Directory not empty",
        Some(40) => "Too many levels of symbolic links",
        Some(95) => "Operation not supported",
        _ => return error.to_string(),
    }
    .to_owned()
}

fn operand_message(name: &OsStr, reason: impl Display) -> String {
    format!("{}: {reason}", bu_quote::diagnostic(name))
}

pub fn input_name(file: &OsStr) -> String {
    if file.as_bytes().contains(&b':') {
        return bu_quote::diagnostic(file);
    }
    String::from_utf8(bu_quote::Style::ShellEscape.quote_bytes(file.as_bytes()))
        .expect("shell-escape encodes every malformed byte")
}

/// Render an option value in an error without losing malformed bytes.
pub fn option_value(value: &OsStr) -> bu_bytes::DisplayBytes<'_> {
    use bu_bytes::ByteSlice;
    value.as_bytes().diagnostic()
}

/// Tag descriptor failures so a filter can continue on input errors only.
#[derive(Debug)]
struct WriteError(io::Error);
impl Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "write error: {}", file_error(&self.0))
    }
}
impl std::error::Error for WriteError {}
pub fn is_write_error(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<WriteError>())
}
pub struct FilterOutput;
impl Write for FilterOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        bu_sys::Stdout
            .write(bytes)
            .map_err(|e| io::Error::new(e.kind(), WriteError(e)))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn stdout(
    f: impl FnOnce(&mut bu_io::Output<FilterOutput>) -> io::Result<()>,
) -> io::Result<()> {
    bu_io::standard_output(FilterOutput, f)
}

pub use bu_bytes::version_line;

/// Write the version line and its newline to standard output.
pub fn print_version(name: &str, version: &str) -> io::Result<()> {
    bu_io::stdout(|out| writeln!(out, "{}", version_line(name, version)))
}

pub struct Diagnostics<'a>(pub &'a str);
impl Diagnostics<'_> {
    pub fn error(&self, reason: impl Display, status: u8) -> ExitCode {
        if let Ok(mut err) = bu_io::stderr() {
            let _ = writeln!(err, "{}: {reason}", self.0);
        }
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
                    format_args!("{}: {}", input_name(file), file_error(&e)),
                    FAILURE,
                );
            })
            .ok()
    }
    pub fn operand(&self, operand: impl AsRef<OsStr>, reason: impl Display) -> ExitCode {
        self.error(operand_message(operand.as_ref(), reason), FAILURE)
    }
    /// `cmd: NAME: reason` with the name's bytes as given, unquoted, as the
    /// util-linux and e2fsprogs tools print device and file names.
    pub fn plain_operand(&self, operand: impl AsRef<OsStr>, reason: impl Display) -> ExitCode {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "{}: ", self.0)
            .and_then(|_| stderr.write_all(operand.as_ref().as_bytes()))
            .and_then(|_| writeln!(stderr, ": {reason}"));
        FAILURE.into()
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
                        self.diag.operand(self.path, file_error(&e));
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
                self.operand(path, file_error(&e));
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

    pub fn usage_os(&self, reason: &OsStr, status: u8) -> ExitCode {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "{}: ", self.0)
            .and_then(|_| stderr.write_all(reason.as_bytes()))
            .and_then(|_| writeln!(stderr, "\nTry '{} --help' for more information.", self.0));
        status.into()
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
            Err(e) if e.raw_os_error() == Some(bu_sys::errno::EBADF) => {
                self.error(format_args!("write error: {}", file_error(&e)), FAILURE)
            }
            Err(e) => self.error(e, FAILURE),
        }
    }
    /// Report failed information writes with the same diagnostic as other reports.
    pub fn report_help(&self, text: &str, status: u8) -> ExitCode {
        let mut out = Reports::default();
        out.bytes(&[text.as_bytes()]);
        out.finish(self, status.into())
    }
    pub fn report_version(&self, version: &str, status: u8) -> ExitCode {
        let mut out = Reports::default();
        out.line(format_args!("{}", version_line(self.0, version)));
        out.finish(self, status.into())
    }
    pub fn help(&self, text: &str, status: u8) -> ExitCode {
        self.finish(bu_io::stdout(|out| out.write_all(text.as_bytes())), status)
    }
    pub fn version(&self, version: &str, status: u8) -> ExitCode {
        self.finish(print_version(self.0, version), status)
    }
}

// bcapture, GNU rm and stat -c %N, C.UTF-8, the pinned coreutils release.
#[test]
fn operand_diagnostic_quotes_bad_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"a\xff\xfeb");
    assert_eq!(
        operand_message(name, "missing"),
        r"'a'$'\377\376''b': missing"
    );
}

/// Verbose file operations must still finish after a failed report.
#[derive(Default)]
pub struct Reports(Option<io::Error>);
impl Reports {
    pub fn line(&mut self, message: std::fmt::Arguments<'_>) {
        if self.0.is_none() {
            self.0 = bu_io::stdout(|out| writeln!(out, "{message}")).err();
        }
    }
    pub fn bytes(&mut self, pieces: &[&[u8]]) {
        if self.0.is_none() {
            self.0 =
                bu_io::stdout(|out| pieces.iter().try_for_each(|bytes| out.write_all(bytes))).err();
        }
    }
    pub fn finish(self, diag: &Diagnostics<'_>, status: ExitCode) -> ExitCode {
        match self.0 {
            None => status,
            Some(e) => diag.error(format_args!("write error: {}", file_error(&e)), FAILURE),
        }
    }
}
