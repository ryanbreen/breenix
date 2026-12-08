//! read(2) on a regular file through a bounded kernel buffer (#3040).
//!
//! The file's bytes pass through one kernel buffer of at most `cap` bytes,
//! filled from the backend and copied to the caller in a loop, so the kernel
//! allocation a read needs is bounded by `cap` rather than by the request.
//! Host checks: `tools/regular-read-host-tests`.

use alloc::vec::Vec;

/// The kernel buffer read(2) copies a regular file through.
pub const CHUNK: usize = 64 * 1024;

/// Prepare a kernel buffer for an I/O producer that takes a mutable slice.
pub(crate) fn zeroed(size: usize) -> Result<Vec<u8>, alloc::collections::TryReserveError> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(size)?;
    for byte in &mut buffer.spare_capacity_mut()[..size] {
        byte.write(0);
    }
    // SAFETY: the first `size` bytes were initialized above.
    unsafe { buffer.set_len(size) };
    Ok(buffer)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure<E> {
    /// The bounded buffer itself could not be allocated (ENOMEM).
    NoMemory,
    /// The backend failed before any byte reached the caller.
    Backend(E),
    /// The caller's buffer could not be written (EFAULT). The caller leaves
    /// the file offset unchanged, as for a single failed copy.
    Fault,
}

/// What `read`'s direct step did with the bytes it was asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum Direct {
    /// This many reached the caller; fewer than asked is end of file or a
    /// failed page, and ends the call.
    Done(usize),
    /// This many reached the caller, then the caller's next page could not
    /// be written directly (docs/plans/seq-read-zero-copy-20261207.md).
    Blocked(usize),
}

/// Reads up to `length` bytes of a file starting at `position`.
///
/// `direct(offset, at, len)` copies file bytes at `offset` straight into the
/// caller's buffer `at` bytes from its start, at most `len` of them, or
/// declines when the file cannot be read that way. When it stops at a page it
/// cannot write (`Direct::Blocked`), one piece of at most `cap` bytes goes
/// through the kernel buffer, whose `deliver` faults the page in or fails,
/// and the direct copies resume after it.
///
/// `fill(offset, buf)` reads file bytes at `offset` into `buf` and returns how
/// many it read; fewer than `buf.len()` is end of file (or the backend's own
/// short read) and ends the call. `deliver(at, bytes)` copies `bytes` to the
/// caller's buffer `at` bytes from its start; it is not called for an empty
/// piece. The backend is asked at least once, also for `length == 0`.
///
/// Returns the bytes delivered. A backend error after some bytes were
/// delivered ends the call with that count; the next read reports the error
/// at the offset where it occurs.
pub fn read<E>(
    position: u64,
    length: usize,
    cap: usize,
    mut direct: impl FnMut(u64, usize, usize) -> Option<Result<Direct, E>>,
    mut fill: impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    mut deliver: impl FnMut(usize, &[u8]) -> Result<(), ()>,
) -> Result<usize, Failure<E>> {
    let mut done = 0usize;
    let mut through_buffer = false;
    let mut buffer = Vec::new();
    loop {
        if !through_buffer {
            match direct(position + done as u64, done, length - done) {
                None => through_buffer = true,
                Some(Ok(Direct::Done(read))) => return Ok(done + read.min(length - done)),
                Some(Ok(Direct::Blocked(read))) => done += read.min(length - done),
                Some(Err(error)) if done == 0 => return Err(Failure::Backend(error)),
                Some(Err(_)) => return Ok(done),
            }
        }
        let want = (length - done).min(cap);
        if buffer.len() < want {
            buffer = match zeroed(want) {
                Ok(buffer) => buffer,
                Err(_) if done == 0 => return Err(Failure::NoMemory),
                Err(_) => return Ok(done),
            };
        }
        let read = match fill(position + done as u64, &mut buffer[..want]) {
            Ok(read) => read.min(want),
            Err(error) if done == 0 => return Err(Failure::Backend(error)),
            Err(_) => return Ok(done),
        };
        if read > 0 {
            deliver(done, &buffer[..read]).map_err(|()| Failure::Fault)?;
        }
        done += read;
        if read < want || done == length {
            return Ok(done);
        }
    }
}
