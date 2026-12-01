//! DEV-138: a suite record the runner cannot write is an error, not a
//! silent drop. With PID 1 started on an empty descriptor table, the writes
//! of a record to fd 1 failed with EBADF and the runner went on, so a boot
//! reached serial with 0 SUITE lines and looked like a stall.
use super::{record_failure_line, write_record_with};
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
