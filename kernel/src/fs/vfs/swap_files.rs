//! The files that are swap areas. Each keeps its names while it is one, so
//! that swapoff(2) finds it by its path: unlink(2) and a rename(2) over it give
//! EPERM.
//!
//! A filesystem asks `may_unlink` under the lock that it removes the name with.
//! swapon(2) calls `keep` and then asks for the file's link count, which takes
//! the same lock. So a removal either is refused or has ended by then, and its
//! file has no name.
use crate::fs::errno::Errno;
use crate::sync::SpinLock;
use crate::syscall::errno::{EBUSY, ENOMEM, EPERM};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

static FILES: SpinLock<Vec<(usize, u64)>> = SpinLock::new(Vec::new());
/// How many there are, for every removal to see without the lock.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// A swap file, by its mount and inode, until this drops.
#[derive(Debug)]
pub struct Kept(usize, u64);

/// EBUSY if it is one already.
pub fn keep(mount: usize, ino: u64) -> Result<Kept, Errno> {
    let mut files = FILES.lock();
    if files.contains(&(mount, ino)) {
        return Err(Errno(EBUSY));
    }
    files.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
    files.push((mount, ino));
    COUNT.store(files.len(), Ordering::Release);
    Ok(Kept(mount, ino))
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut files = FILES.lock();
        files.retain(|file| *file != (self.0, self.1));
        COUNT.store(files.len(), Ordering::Release);
    }
}

pub fn may_unlink(mount: usize, ino: u64) -> Result<(), Errno> {
    if COUNT.load(Ordering::Acquire) != 0 && FILES.lock().contains(&(mount, ino)) {
        return Err(Errno(EPERM));
    }
    Ok(())
}
