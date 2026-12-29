//! read(2) on a regular file through a bounded kernel buffer (#3040).
//!
//! The file's bytes pass through one kernel buffer of at most `cap` bytes,
//! filled from the backend and copied to the caller in a loop, so the kernel
//! allocation a read needs is bounded by `cap` rather than by the request.
//! pread(2), readv(2), and preadv(2) are one read of the file each
//! (`read_whole`), whose bytes wait in several such buffers.
//! Host checks: `tools/regular-read-host-tests`.

use alloc::vec::Vec;

/// The kernel buffer read(2) copies a regular file through.
pub const CHUNK: usize = 64 * 1024;

/// A transfer of at most this many bytes goes through a buffer on the stack.
pub const SMALL: usize = 128;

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
    /// The caller's buffer takes no byte (EFAULT).
    Fault,
}

impl<E: Into<u64>> Failure<E> {
    pub(crate) fn errno(self) -> u64 {
        match self {
            Self::NoMemory => 12, // ENOMEM
            Self::Backend(error) => error.into(),
            Self::Fault => 14, // EFAULT
        }
    }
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
/// caller's buffer `at` bytes from its start, and returns how many reached it;
/// fewer than all of them is memory that cannot be written, and ends the call.
/// It is not called for an empty piece. The backend is asked at least once, also
/// for `length == 0`.
///
/// Returns the bytes delivered. An error or a fault after some bytes were
/// delivered ends the call with that count; the next read reports it at the
/// offset where it occurs.
pub fn read<E>(
    position: u64,
    length: usize,
    cap: usize,
    mut direct: impl FnMut(u64, usize, usize) -> Option<Result<Direct, E>>,
    mut fill: impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    mut deliver: impl FnMut(usize, &[u8]) -> usize,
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
        let taken = if read > 0 { deliver(done, &buffer[..read]) } else { 0 };
        done += taken;
        if taken < read && done == 0 {
            return Err(Failure::Fault);
        }
        if taken < want || done == length {
            return Ok(done);
        }
    }
}

/// `read` as one read of the file: no other opener's write comes between two
/// parts of it. A `direct` step that takes all the bytes is one. When it cannot,
/// `fill` reads them all, in one call, into buffers of at most `CHUNK` bytes,
/// and only then do they go to the caller. The kernel holds at most `most` bytes
/// so, and fewer when memory is short: a longer read ends there.
///
/// What a `direct` step that stopped had read by then is one read of the file,
/// too, and the caller has it: the call reports no less. When there is no memory
/// to read it all again, or the file has fewer bytes now or cannot be read, the
/// call ends with that count, and nothing more is written.
pub fn read_whole<E>(
    position: u64,
    length: usize,
    most: usize,
    mut direct: impl FnMut(u64, usize, usize) -> Option<Result<Direct, E>>,
    fill: impl FnOnce(u64, &mut [Vec<u8>]) -> Result<usize, E>,
    mut deliver: impl FnMut(usize, &[u8]) -> usize,
) -> Result<usize, Failure<E>> {
    let before = match direct(position, 0, length) {
        Some(Ok(Direct::Done(read))) => return Ok(read.min(length)),
        Some(Err(error)) => return Err(Failure::Backend(error)),
        // What reached the caller is read again with the rest.
        Some(Ok(Direct::Blocked(read))) => read.min(length),
        None => 0,
    };
    let ended = |failure| if before > 0 { Ok(before) } else { Err(failure) };
    let most = length.min(most);
    // One, though empty, for a read of no bytes: the file is asked all the same.
    let count = most.div_ceil(CHUNK).max(1);
    let mut pieces: Vec<Vec<u8>> = Vec::new();
    if pieces.try_reserve_exact(count).is_err() {
        return ended(Failure::NoMemory);
    }
    pieces.resize_with(count, Vec::new);
    let mut held = 0;
    for piece in &mut pieces {
        match zeroed((most - held * CHUNK).min(CHUNK)) {
            Ok(buffer) => *piece = buffer,
            Err(_) if held == 0 => return ended(Failure::NoMemory),
            Err(_) => break,
        }
        held += 1;
    }
    pieces.truncate(held);
    let read = match fill(position, &mut pieces) {
        Ok(read) => read,
        Err(error) => return ended(Failure::Backend(error)),
    };
    if read < before {
        return Ok(before);
    }
    let mut done = 0;
    for piece in &pieces {
        let bytes = &piece[..piece.len().min(read - done)];
        if bytes.is_empty() {
            break;
        }
        let taken = deliver(done, bytes);
        done += taken;
        if taken < bytes.len() {
            return if done == 0 { ended(Failure::Fault) } else { Ok(done) };
        }
    }
    Ok(done)
}
