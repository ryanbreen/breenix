//! O_DIRECT (open(2)) on a regular file. A write has reached the disk when it
//! returns, and a read comes from there: what the page cache has of the range
//! is written and dropped around each transfer. An open disk or partition has
//! no copies to drop, so the flag changes nothing there, and a transfer that
//! does not begin and end at a sector is made all the same.
use super::errno::{EINTR, EINVAL, ENOMEM, RESTART_CALL};
use crate::fs::vfs::{FileSystem, VNode};
use crate::ipc::fd::status_flags::O_DIRECT;
use crate::memory::file_map;

/// open(2): "alignment to the logical block size of the underlying storage
/// (typically 512 bytes) suffices". Memory needs none here.
pub(crate) const UNIT: u64 = 512;
const PAGE: u64 = 4096;

/// Whether a write by the open description with these status flags passes the
/// cache by. EINVAL when it does and does not begin and end at a block. The call
/// ends with `synced::file`, which settles all its bytes.
#[inline]
pub(crate) fn asked(status: u32, at: u64, length: u64) -> Result<bool, u64> {
    if status & O_DIRECT == 0 {
        return Ok(false);
    }
    if (at | length) % UNIT == 0 { Ok(true) } else { Err(EINVAL as u64) }
}

/// Begin a read of `length` bytes at `at` by the open description with these
/// status flags: how many of them to read. With O_DIRECT it is EINVAL when it
/// does not begin and end at a block, as far as the file has pages. At and past
/// the end of the file there is nothing to read from the disk, so that a read
/// there gives 0 at any place: a program that reads block by block ends at the
/// file's last byte, which need not be the end of a block. (Debian's kernel,
/// asked at every kind of place.)
///
/// One size of the file decides all of this, and the read goes no further than
/// that size: what another process adds meanwhile was not judged here, and is
/// for the next read.
#[inline]
pub(crate) fn begin_read(status: u32, fs: &dyn FileSystem, node: &VNode, at: u64, length: u64) -> Result<u64, u64> {
    if status & O_DIRECT == 0 {
        return Ok(length);
    }
    let size = fs.getattr(node.ino).map_err(u64::from)?.size;
    if at >= size {
        return Ok(0);
    }
    let end = at.saturating_add(length).min(size.next_multiple_of(PAGE));
    if (at | end) % UNIT != 0 {
        return Err(EINVAL as u64);
    }
    let length = length.min(size - at);
    settle(node, at, length)?;
    Ok(length)
}

/// Before a read and after a write: the disk has these bytes, and memory has no
/// copy but what a program has mapped. It waits for memory: written once more, the
/// pages are as they were.
pub(crate) fn settle(node: &VNode, at: u64, length: u64) -> Result<(), u64> {
    if length == 0 {
        return Ok(());
    }
    let (first, last) = (at / PAGE, at.saturating_add(length).div_ceil(PAGE));
    crate::memory::oom::with_memory(|| file_map::sync_range(node, first, last).map_err(u64::from))?;
    file_map::advise_dontneed(node, first, last);
    node.filesystem.advise_dontneed(node, at, length);
    Ok(())
}

/// `settle` at the end of a call that wrote these bytes (`synced`). A signal that ends
/// the wait for memory leaves ENOMEM, the reason for that wait: the file has the bytes,
/// so the call must not be made again after the handler.
pub(crate) fn settle_written(node: &VNode, at: u64, length: u64) -> Result<(), u64> {
    settle(node, at, length)
        .map_err(|error| if error == EINTR as u64 || error == RESTART_CALL as u64 { ENOMEM as u64 } else { error })
}
