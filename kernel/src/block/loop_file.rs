//! The open file behind a loop device, as its worker uses it.
//!
//! The descriptor is a copy of the caller's, so it keeps the open description,
//! the file, and the mount it is on until the device is detached: that mount
//! cannot be unmounted, and the file is not freed. While the device can be
//! written, other writes to the file are refused (`MapState::back_disk`).

use super::loop_channel::Backing;
use super::loops::FileId;
use super::BlockError;
use crate::fs::errno::Errno;
use crate::fs::vfs::{FileSystem, VNode, WriteAt, WriteReq};
use crate::ipc::fd::{FdKind, FileDescriptor, RegularFile};
use crate::memory::file_map::DiskFile;
use crate::syscall::errno::{EBADF, EINVAL, ENOMEM};
use crate::task::park::{retry_pause, Braked};
use alloc::sync::Arc;
use core::sync::atomic::AtomicU64;

/// Times a call the heap refused is tried again, a tick or so apart. The inner
/// filesystem fails for good on a write error, and memory comes back.
const RETRIES: usize = 200;

pub struct File {
    entry: FileDescriptor,
    /// The writeback errors the device has seen. The caller's description has
    /// its own count, and its fsync would take the report from the device.
    seen: AtomicU64,
    /// Held for a device that can be written.
    exclusive: Option<DiskFile>,
}

/// `FileId::filesystem`.
pub fn filesystem(fs: &Arc<dyn FileSystem>) -> usize {
    Arc::as_ptr(fs).cast::<()>() as usize
}

impl File {
    /// A regular file, open for reading; EINVAL for anything else. A disk is
    /// refused too: writes to one through its node take a lock (`disk_file`)
    /// that the loop device's own node holds as it waits for the worker.
    pub fn new(entry: FileDescriptor) -> Result<(Self, FileId), i32> {
        let FdKind::RegularFile(file) = &entry.kind else { return Err(EINVAL) };
        let id = FileId {
            filesystem: filesystem(&file.open.fs),
            device: file.mount_id as u64 + 1,
            inode: file.open.node.ino,
        };
        if !entry.readable() {
            return Err(EBADF);
        }
        let seen = AtomicU64::new(file.open.node.map.wb_err_seq());
        Ok((Self { entry, seen, exclusive: None }, id))
    }

    /// For a device that can be written: refuse other changes to the file's
    /// bytes. EBUSY while a shared mapping can make them.
    pub fn exclude_writers(&mut self) -> Result<(), i32> {
        let FdKind::RegularFile(file) = &self.entry.kind else { return Err(EINVAL) };
        self.exclusive = Some(file.open.node.map.back_disk().map_err(|error| error.0)?);
        Ok(())
    }

    fn regular(&self) -> Result<&RegularFile, BlockError> {
        match &self.entry.kind {
            FdKind::RegularFile(file) => Ok(file),
            _ => Err(BlockError::IoError),
        }
    }

    /// One call to the file's filesystem, as a syscall makes it.
    fn call<T>(&self, call: impl Fn(&dyn FileSystem, &VNode) -> Result<T, Errno>) -> Result<T, BlockError> {
        let file = self.regular()?;
        for _ in 0..RETRIES {
            let braked = Braked::new();
            let result = call(file.open.fs.as_ref(), &file.open.node);
            drop(braked);
            match result {
                Ok(value) => return Ok(value),
                Err(Errno(ENOMEM)) => retry_pause(),
                Err(_) => return Err(BlockError::IoError),
            }
        }
        Err(BlockError::OutOfMemory)
    }
}

impl Backing for File {
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let file = self.regular()?;
        let mut done = 0;
        let mut refused = 0;
        while done < buf.len() {
            let braked = Braked::new();
            let (at, atime) = (offset + done as u64, self.entry.updates_atime());
            let read = file.open.fs.read_atime(&file.open.node, at, &mut buf[done..], atime);
            drop(braked);
            match read {
                // The file is shorter than it was when its size was read.
                Ok(0) => return Err(BlockError::IoError),
                Ok(read) => done += read,
                Err(Errno(ENOMEM)) if refused < RETRIES => {
                    refused += 1;
                    retry_pause();
                }
                Err(Errno(ENOMEM)) => return Err(BlockError::OutOfMemory),
                Err(_) => return Err(BlockError::IoError),
            }
        }
        Ok(())
    }

    /// At the offset, whatever the description's O_APPEND says, and refused
    /// once the file is made immutable or append-only (ioctl_iflags(2)).
    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BlockError> {
        let mut done = 0;
        while done < data.len() {
            let written = self.call(|fs, node| {
                crate::syscall::handlers::may_write_contents(fs, node.ino, false).map_err(|errno| Errno(errno as i32))?;
                let at = WriteAt::Offset(offset + done as u64);
                fs.write(node, WriteReq { at, limit: u64::MAX, clear_setid: false }, &data[done..])
                    .map(|written| written.bytes)
                    .map_err(|error| error.errno())
            })?;
            if written == 0 {
                return Err(BlockError::IoError);
            }
            done += written;
        }
        Ok(())
    }

    /// fsync(2) reports a lost write once to each description, so a failed
    /// filesystem is asked for too: a flush must not succeed after one failed.
    fn sync(&self) -> Result<(), BlockError> {
        self.call(|fs, node| {
            fs.fsync_description(node, false, &self.seen)?;
            fs.failure().map_or(Ok(()), |(_, errno)| Err(Errno(errno)))
        })
    }

    fn size(&self) -> Result<u64, BlockError> {
        self.call(|fs, node| fs.getattr(node.ino).map(|attrs| attrs.size))
    }
}
