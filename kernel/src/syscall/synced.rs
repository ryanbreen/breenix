//! O_DSYNC and O_SYNC (open(2)): a write through such a description returns
//! when its bytes are on the disk, "as though each write(2) was followed by a
//! call to fsync(2)", or to fdatasync(2) for O_DSYNC. The flags are given at
//! open, and F_SETFL does not change them (fcntl(2)).
use crate::fs::vfs::{FileSystem, VNode};
use crate::ipc::fd_flags::{O_DSYNC, O_SYNC};

/// End a write of `bytes` to a file on a disk, by a description with the status
/// flags `status`: how many it wrote, or the error that kept them off the disk.
#[inline]
pub(crate) fn file(status: u32, fs: &dyn FileSystem, node: &VNode, bytes: u64) -> Result<u64, u64> {
    if status & O_DSYNC == 0 || bytes == 0 {
        return Ok(bytes);
    }
    fs.fsync(node, status & O_SYNC != O_SYNC).map_err(u64::from)?;
    Ok(bytes)
}

/// The same for the node of a disk, and for a file that a process serves. What
/// is only in memory has nothing to wait for.
#[cfg(not(test))]
pub(crate) fn object(status: u32, object: &dyn crate::ipc::object::IpcFile, bytes: u64) -> Result<u64, u64> {
    if status & O_DSYNC == 0 || bytes == 0 {
        return Ok(bytes);
    }
    if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
        file.sync()?;
    } else if object.as_any().is::<crate::fs::devfs::disk_file::DiskFile>() {
        object.sync()?;
    }
    Ok(bytes)
}
