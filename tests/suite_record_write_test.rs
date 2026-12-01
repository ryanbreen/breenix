//! DEV-138: a suite record the runner cannot write is an error, not a
//! silent drop. With PID 1 started on an empty descriptor table, the writes
//! of a record to fd 1 failed with EBADF and the runner went on, so a boot
//! reached serial with 0 SUITE lines and looked like a stall.
use super::{
    emit_through, exit_status_message, record_failure_line, write_record_through, write_record_with, RecordIo, Sink,
};
use crate::types::Fd;
use crate::errno::Errno;
use crate::error::Error;

/// Writes `bytes` through a fake descriptor that answers with `answers` in
/// turn, then accepts everything; returns the result, the calls made and the
/// bytes written.
fn drive(bytes: &[u8], answers: &[Result<usize, Errno>]) -> (Result<(), Error>, usize, Vec<u8>) {
    let (mut calls, mut written) = (0, Vec::new());
    let result = write_record_with(
        |chunk| {
            let answer = answers.get(calls).copied().unwrap_or(Ok(chunk.len()));
            calls += 1;
            match answer {
                Ok(n) => {
                    let n = n.min(chunk.len());
                    written.extend_from_slice(&chunk[..n]);
                    Ok(n)
                }
                Err(errno) => Err(Error::Os(errno)),
            }
        },
        bytes,
    );
    (result, calls, written)
}

#[test]
fn a_refused_record_write_is_an_error() {
    let (result, calls, written) = drive(b"\nSUITE console START cases=3\n", &[Err(Errno::EBADF)]);
    assert!(matches!(result, Err(Error::Os(Errno::EBADF))), "an EBADF write gave {result:?}");
    assert_eq!((calls, written.len()), (1, 0));
    // A write that takes 0 bytes would loop for ever or drop the rest.
    let (result, calls, _) = drive(b"\nSUITE console DONE\n", &[Ok(5), Ok(0)]);
    assert!(result.is_err(), "a zero-length write was taken as success");
    assert_eq!(calls, 2);
}

#[test]
fn a_record_is_written_whole_past_short_and_interrupted_writes() {
    let line = b"\nSUITE console CASE a/b PASS ms=1\n";
    let (result, calls, written) = drive(line, &[Err(Errno::EINTR), Ok(7), Err(Errno::EINTR), Ok(3)]);
    assert!(result.is_ok(), "the record write gave {result:?}");
    assert_eq!(written, line, "the record was not written whole and in order");
    assert_eq!(calls, 5);
}

#[test]
fn the_failure_line_names_the_descriptor_and_errno() {
    let mut buf = [0u8; 128];
    let line = record_failure_line(&mut buf, 1, Errno::EBADF as i64);
    assert_eq!(line, &b"\nSUITE_RECORD_WRITE_FAILED fd=1 errno=9: the suite runner stops\n"[..]);
}

/// #3420 review, Majors 3 and 4: the runner's own record path, driven with a
/// descriptor that fails. `Fake` stands for the process's system calls: writes
/// to `failing` (and to stderr, when `stderr_fails`) are refused with `errno`;
/// the console and the controlling terminal open only when allowed; stderr is
/// the null device when `null_stderr`; and `exit` unwinds with its status.
struct Fake {
    failing: Fd,
    errno: Errno,
    console: bool,
    terminal: bool,
    null_stderr: bool,
    stderr_fails: bool,
    written: std::collections::HashMap<u64, Vec<u8>>,
    closed: Vec<u64>,
}

const CONSOLE: Fd = Fd::from_raw(40);
const TERMINAL: Fd = Fd::from_raw(41);
const FAILURE: &[u8] = b"\nSUITE_RECORD_WRITE_FAILED fd=1 errno=28: the suite runner stops\n";

/// `Fake::exit`'s unwind payload.
struct Exited(i32);

impl Fake {
    fn new(errno: Errno) -> Self {
        Self {
            failing: Fd::STDOUT,
            errno,
            console: false,
            terminal: false,
            null_stderr: false,
            stderr_fails: false,
            written: Default::default(),
            closed: Vec::new(),
        }
    }

    fn on(&self, fd: Fd) -> &[u8] {
        self.written.get(&fd.raw()).map_or(&[], |bytes| &bytes[..])
    }

    /// Run `record` through this fake: no status when it returns, or the status
    /// it exited with.
    fn run(&mut self, record: impl FnOnce(&mut Self)) -> Option<i32> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| record(self))) {
            Ok(()) => None,
            Err(payload) => Some(payload.downcast::<Exited>().unwrap_or_else(|_| panic!("a panic other than exit")).0),
        }
    }
}

impl RecordIo for Fake {
    fn write(&mut self, fd: Fd, bytes: &[u8]) -> Result<usize, Error> {
        if fd == self.failing || (fd == Fd::STDERR && self.stderr_fails) {
            return Err(Error::Os(self.errno));
        }
        self.written.entry(fd.raw()).or_default().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn open(&mut self, sink: Sink) -> Option<Fd> {
        match sink {
            Sink::Console => self.console.then_some(CONSOLE),
            Sink::Terminal => self.terminal.then_some(TERMINAL),
        }
    }
    fn close(&mut self, fd: Fd) {
        self.closed.push(fd.raw());
    }
    fn discards(&mut self, fd: Fd) -> bool {
        fd == Fd::STDERR && self.null_stderr
    }
    fn exit(&mut self, status: i32) -> ! {
        std::panic::panic_any(Exited(status))
    }
}

/// The exit status says what happened, so whoever waits for the process can
/// name it even when no line got out: not 0, not a failing suite's 1, and the
/// runner fails a case that exits with it saying the record was lost.
fn assert_record_write_status(status: Option<i32>) {
    let status = status.expect("the process went on after a record write failed");
    assert!(status != 0 && status != 1, "a lost record exits with {status}, which a suite's own verdict also uses");
    let message = exit_status_message(status);
    assert!(message.contains("SUITE_RECORD_WRITE_FAILED"), "a case that exits with {status} is failed with: {message}");
}

#[test]
fn a_record_the_runner_cannot_write_stops_it_with_the_line_on_the_console() {
    // A root runner (PID 1): the console reaches serial.
    let mut fake = Fake { console: true, ..Fake::new(Errno::ENOSPC) };
    let status = fake.run(|fake| emit_through(fake, Fd::STDOUT, "SUITE console START cases=3"));
    assert_record_write_status(status);
    assert_eq!(fake.on(CONSOLE), FAILURE, "the console did not get the failure line");
    assert_eq!(fake.closed, [CONSOLE.raw()], "the console was not closed");
    // The suite sequence's records take the same path.
    let mut fake = Fake { console: true, ..Fake::new(Errno::ENOSPC) };
    let status = fake.run(|fake| write_record_through(fake, Fd::STDOUT, b"\nSUITE_SEQUENCE READY console\n"));
    assert_record_write_status(status);
    assert_eq!(fake.on(CONSOLE), FAILURE);
}

#[test]
fn a_runner_without_the_console_reports_on_its_terminal_when_stderr_fails_too() {
    // Not root, so no console; stdout and stderr on one full filesystem.
    let mut fake = Fake { terminal: true, stderr_fails: true, ..Fake::new(Errno::ENOSPC) };
    let status = fake.run(|fake| emit_through(fake, Fd::STDOUT, "SUITE console DONE passed=3 failed=0 skipped=0 total=3"));
    assert_record_write_status(status);
    assert_eq!(fake.on(TERMINAL), FAILURE, "the controlling terminal did not get the failure line");
    assert_eq!(fake.closed, [TERMINAL.raw()], "the terminal was not closed");
}

#[test]
fn a_null_stderr_is_not_where_a_lost_record_is_reported() {
    // A case process: no console, no terminal, stderr on /dev/null. The line
    // reaches no sink, so the exit status carries the cause to the runner.
    let mut fake = Fake { null_stderr: true, ..Fake::new(Errno::ENOSPC) };
    let status = fake.run(|fake| emit_through(fake, Fd::STDOUT, "SUITE console VALUE a/b n=1"));
    assert_record_write_status(status);
    assert!(fake.on(Fd::STDERR).is_empty(), "the failure line was thrown away on the null device");
    // With a working stderr of its own, the line goes there.
    let mut fake = Fake::new(Errno::ENOSPC);
    let status = fake.run(|fake| emit_through(fake, Fd::STDOUT, "SUITE console VALUE a/b n=1"));
    assert_record_write_status(status);
    assert_eq!(fake.on(Fd::STDERR), FAILURE, "stderr did not get the failure line");
}

#[test]
fn a_record_that_is_written_does_not_stop_the_runner() {
    let mut fake = Fake { failing: Fd::from_raw(99), ..Fake::new(Errno::ENOSPC) };
    let status = fake.run(|fake| emit_through(fake, Fd::STDOUT, "SUITE console START cases=3"));
    assert_eq!(status, None, "a written record stopped the runner");
    assert_eq!(fake.on(Fd::STDOUT), b"\nSUITE console START cases=3\n");
}
