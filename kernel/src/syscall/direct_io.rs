//! O_DIRECT (open(2)) on a regular file. A write has reached the disk when it
//! returns, and a read comes from there: what the page cache has of the range
//! is written and dropped around each transfer. An open disk or partition has
//! no copies to drop, so the flag changes nothing there, and a transfer that
//! does not begin and end at a sector is made all the same.
use super::errno::{EINTR, EINVAL, RESTART_CALL};
use crate::fs::vfs::VNode;
use crate::ipc::fd::status_flags::O_DIRECT;
use crate::memory::file_map;

/// open(2): "alignment to the logical block size of the underlying storage
/// (typically 512 bytes) suffices". Memory needs none here.
pub(crate) const UNIT: u64 = 512;
const PAGE: u64 = 4096;

/// Whether the open description with these status flags passes the cache by.
/// EINVAL when it does and the transfer does not begin and end at a block.
#[inline]
pub(crate) fn asked(status: u32, at: u64, length: u64) -> Result<bool, u64> {
    if status & O_DIRECT == 0 {
        return Ok(false);
    }
    if (at | length) % UNIT == 0 { Ok(true) } else { Err(EINVAL as u64) }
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

/// `settle` after a write. The file has the bytes, and the position is behind them:
/// without the memory to send them on now, or when a signal ended the wait for it,
/// the call answers with their count, and write-back sends them. An error of the disk
/// is the call's error.
pub(crate) fn settle_written(node: &VNode, at: u64, length: u64) -> Result<(), u64> {
    settle(node, at, length).or_else(|error| if is_no_answer(error) { Ok(()) } else { Err(error) })
}

/// Whether a call that has written cannot fail with `error`, which does not speak of
/// what it wrote.
fn is_no_answer(error: u64) -> bool {
    super::again::no_memory(error) || error == EINTR as u64 || error == RESTART_CALL as u64
}
