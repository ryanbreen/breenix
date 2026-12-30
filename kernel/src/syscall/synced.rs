//! O_DSYNC and O_SYNC (open(2)): a write through such a description returns
//! when its bytes are on the disk, "as though each write(2) was followed by a
//! call to fsync(2)", or to fdatasync(2) for O_DSYNC. The flags are given at
//! open, and F_SETFL does not change them (fcntl(2)).
//!
//! The rule for write, writev, pwrite, pwritev, and sendfile, whatever number
//! of pieces the call is written in, and on every kind of file:
//!
//! - All the bytes of the call are written first. Then the disk is asked to
//!   flush once, for all of them.
//! - If that fails, the call fails with the flush's error, and never returns a
//!   count: a count says that those bytes are on the disk.
//! - A call moves a file offset by the count that it returns (write(2),
//!   sendfile(2)), so one that fails moves none: neither the file's, nor that
//!   of sendfile's input, nor the variable that sendfile's `offset` points to.
//! - The bytes may be in the file all the same. The caller's next try writes
//!   them again in the same place. With O_APPEND it writes them after the
//!   first ones, as open(2) puts each write at the end; the caller then knows,
//!   by the error, that the first ones can be there.
//! - O_DIRECT (`direct_io`) promises the disk as well. What it writes back and
//!   drops is the end of the call in the same way: once, for all the bytes, and
//!   an error there is the call's.
//! - The same holds for a flush that found no memory: the kernel makes none of
//!   these calls again by itself (`again`), since the bytes are in the file.
//! - A signal never has bytes put twice. Only a call that has put none is made
//!   again after the handler (signal(7), SA_RESTART). Once some went, the signal
//!   ends the writing, and the call returns their count, as write(2) says; the
//!   flush for them is not cut short, since the count promises it. Only a
//!   server's file has waits that a signal can end (`OnSignal`).
//! - The attribute S of a file (chattr(1)) and the option sync of its filesystem
//!   (mount(8)) make each of its descriptions one with O_SYNC. A change of its size is then on
//!   the disk as well when it returns, and with S or D of a directory, or sync or
//!   dirsync of its filesystem, a change to its names is (`fs::settle_names`).
use crate::fs::attrs::inode_flags::{self, DIRSYNC, SYNC};
use crate::fs::vfs::{FileSystem, VNode};
use crate::ipc::{fd::status_flags::O_DIRECT, fd_flags::{O_DSYNC, O_SYNC}};

/// What a signal that a handler catches does to the wait for one request to the
/// process that serves a file. SIGKILL ends every wait, and a server that does
/// not answer has `REQUEST_TIMEOUT_MS`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnSignal {
    /// It ends the wait, whether or not the server has the request: that can be
    /// made again.
    Ends,
    /// The request has bytes to put, or changes something else. It ends the wait
    /// until the server has taken the request. From then on nobody but the
    /// server knows whether it was done, so its answer is waited for.
    EndsUntilTaken,
    /// Bytes of this call are in the file, and this is the flush for them.
    Waits,
}

impl OnSignal {
    /// Whether the signal ends the wait for a request that the server has, or
    /// has not, `taken`.
    pub(crate) fn ends(self, taken: bool) -> bool {
        match self {
            Self::Ends => true,
            Self::EndsUntilTaken => !taken,
            Self::Waits => false,
        }
    }
}

/// End a call that wrote `bytes`, by a description with the status flags
/// `status`: that count, or the error of `flush`, which is told whether the
/// data alone will do.
#[inline]
pub(crate) fn flushed(status: u32, bytes: u64, flush: impl FnOnce(bool) -> Result<(), u64>) -> Result<u64, u64> {
    if status & O_DSYNC != 0 && bytes != 0 {
        flush(status & O_SYNC != O_SYNC)?;
    }
    Ok(bytes)
}

/// What a file or a directory and its filesystem ask to be on the disk at once. One
/// whose attributes cannot be read may ask for all of it.
#[cold]
pub(crate) fn at_once(fs: &dyn FileSystem, node: &VNode) -> u32 {
    fs.sync_flags() | fs.getattr(node.ino).map_or(SYNC | DIRSYNC, |attrs| attrs.flags)
}

/// `flushed` for a file on a disk, with the bytes at `at`.
#[inline]
pub(crate) fn file(status: u32, fs: &dyn FileSystem, node: &VNode, at: u64, bytes: u64) -> Result<u64, u64> {
    if status & O_DIRECT != 0 {
        super::direct_io::settle_written(node, at, bytes)?;
    }
    let status = if inode_flags::any_at_once() && at_once(fs, node) & SYNC != 0 { status | O_SYNC } else { status };
    flushed(status, bytes, |data_only| fs.fsync(node, data_only).map_err(u64::from))
}

/// One whole call at a file's position: `write` puts all its pieces and moves
/// the position past them, and `flush`, which gets where they are and how many,
/// ends it. A flush that fails puts the position back.
#[inline]
pub(crate) fn whole(
    position: &mut u64,
    write: impl FnOnce(&mut u64) -> Result<u64, u64>,
    flush: impl FnOnce(u64, u64) -> Result<u64, u64>,
) -> Result<u64, u64> {
    let start = *position;
    let bytes = write(position)?;
    flush(*position - bytes, bytes).inspect_err(|_| *position = start)
}
