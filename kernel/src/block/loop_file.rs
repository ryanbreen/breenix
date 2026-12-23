//! The open file behind a loop device, as its worker uses it.
//!
//! The descriptor is a copy of the caller's, so it keeps the open description,
//! the file, and the mount it is on until the device is detached: that mount
//! cannot be unmounted, and the file can be neither run (ETXTBSY) nor freed.

use super::loop_channel::Backing;
use super::loops::FileId;
use super::BlockError;
use crate::fs::errno::Errno;
use crate::fs::vfs::{FileSystem, VNode, WriteAt, WriteReq};
use crate::ipc::fd::{FdKind, FileDescriptor, RegularFile};
use crate::syscall::errno::{EBADF, EINVAL, ENOMEM};
use crate::task::park::{retry_pause, Braked};

/// Times a call the heap refused is tried again, a tick or so apart. The inner
/// filesystem fails for good on a write error, and memory comes back.
const RETRIES: usize = 200;

pub struct File(FileDescriptor);

impl File {
    /// A regular file, open for reading; EINVAL for anything else. A disk is
    /// refused too: writes to one through its node take a lock (`disk_file`)
    /// that the loop device's own node holds as it waits for the worker.
    pub fn new(entry: FileDescriptor) -> Result<(Self, FileId), i32> {
        let FdKind::RegularFile(file) = &entry.kind else { return Err(EINVAL) };
        let id = FileId { device: file.mount_id as u64 + 1, inode: file.open.node.ino };
        if !entry.readable() {
            return Err(EBADF);
        }
        Ok((Self(entry), id))
    }

    fn regular(&self) -> Result<&RegularFile, BlockError> {
        match &self.0.kind {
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
            let read = file.open.fs.read(&file.open.node, offset + done as u64, &mut buf[done..]);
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

    fn sync(&self) -> Result<(), BlockError> {
        let file = self.regular()?;
        self.call(|_, _| file.open.fsync(false))
    }

    fn size(&self) -> Result<u64, BlockError> {
        self.call(|fs, node| fs.getattr(node.ino).map(|attrs| attrs.size))
    }
}
