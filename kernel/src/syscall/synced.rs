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
use crate::fs::vfs::{FileSystem, VNode};
use crate::ipc::fd_flags::{O_DSYNC, O_SYNC};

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

/// `flushed` for a file on a disk.
#[inline]
pub(crate) fn file(status: u32, fs: &dyn FileSystem, node: &VNode, bytes: u64) -> Result<u64, u64> {
    flushed(status, bytes, |data_only| fs.fsync(node, data_only).map_err(u64::from))
}

/// One whole call at a file's position: `write` puts all its pieces and moves
/// the position past them, and `flush` ends it. A flush that fails puts the
/// position back.
#[inline]
pub(crate) fn whole(
    position: &mut u64,
    write: impl FnOnce(&mut u64) -> Result<u64, u64>,
    flush: impl FnOnce(u64) -> Result<u64, u64>,
) -> Result<u64, u64> {
    let start = *position;
    let bytes = write(position)?;
    flush(bytes).inspect_err(|_| *position = start)
}
