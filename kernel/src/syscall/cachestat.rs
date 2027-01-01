//! cachestat(2): how many pages of a range of a file are in memory, and how many of those the
//! disk does not have yet.
use super::{errno::{EBADF, EINVAL, EOPNOTSUPP, EPERM}, userptr, SyscallResult};
use crate::fs::{permissions::Credentials, vfs::CachedPages};
use crate::ipc::{fd::FdKind, shmem::ShmFile};

pub fn sys_cachestat(fd: i32, range: u64, out: u64, flags: u32) -> SyscallResult {
    use crate::fs::devfs::DeviceType::{Disk, Loop, LoopPartition, Partition};
    let counted = || -> Result<(), u64> {
        let entry = super::metadata::io_entry(fd).map_err(|_| EBADF as u64)?;
        let [offset, length]: [u64; 2] = userptr::copy_from_user(range as *const [u64; 2])?;
        if flags != 0 {
            return Err(EINVAL as u64);
        }
        let counts = match &entry.kind {
            FdKind::RegularFile(file) => {
                let (fs, node) = (&file.open.fs, &file.open.node);
                // What others read of a file is for those who could write it.
                let cred = Credentials::current(false)?;
                let attrs = fs.getattr(node.ino).map_err(u64::from)?.attrs;
                if !entry.writable() && !cred.owns(attrs) && !cred.may(attrs, 2) {
                    return Err(EPERM as u64);
                }
                let (first, last) = pages(offset, length);
                fs.cached(node, first, last).map_err(u64::from)?
            }
            FdKind::Ipc(object) => match object.as_any().downcast_ref::<ShmFile>() {
                Some(file) if offset == 0 && (length == 0 || length >= file.object().size()) => {
                    CachedPages { cached: file.object().allocated_pages(), ..CachedPages::default() }
                }
                // No count of a part of it is kept, and none of a disk or of what a server has.
                _ => return Err(EOPNOTSUPP as u64),
            },
            FdKind::Device(Disk(_) | Partition(..) | Loop(_) | LoopPartition(..)) => return Err(EOPNOTSUPP as u64),
            // A directory, a pipe, and the like have no pages here.
            _ => CachedPages::default(),
        };
        // struct cachestat has two counts more, of pages that memory had before. Nothing here
        // counts those, so they are 0.
        userptr::copy_to_user(out as *mut [u64; 5], &[counts.cached, counts.dirty, counts.writeback, 0, 0])
    };
    match counted() {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// The first page with a byte of the range, and the one behind the last; length 0 goes to the end.
fn pages(offset: u64, length: u64) -> (u64, u64) {
    const PAGE: u64 = 4096;
    let end = if length == 0 { u64::MAX } else { offset.saturating_add(length) };
    (offset / PAGE, end.div_ceil(PAGE))
}
