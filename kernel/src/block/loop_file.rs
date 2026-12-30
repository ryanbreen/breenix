//! The open file behind a loop device, as its worker uses it.
//!
//! The descriptor is a copy of the caller's, so it keeps the open description,
//! the file, and the mount it is on until the device is detached: that mount
//! cannot be unmounted, and the file is not freed. While the device can be
//! written, other writes to the file are refused (`MapState::back_disk`).

use super::loop_channel::Backing;
use super::loops::{number_of, FileId};
use super::BlockError;
use crate::fs::errno::Errno;
use crate::fs::vfs::held_names::HeldName;
use crate::fs::vfs::{device_number, FileSystem, VNode, WriteAt, WriteReq};
use crate::ipc::fd::{FdKind, FileDescriptor, RegularFile};
use crate::memory::file_map::{DiskFile, MapState};
use crate::syscall::errno::{EBADF, EINVAL, ENOMEM, ENOSPC};
use crate::task::park::Braked;
use alloc::sync::Arc;
use core::sync::atomic::AtomicU64;

pub struct File {
    entry: FileDescriptor,
    /// The writeback errors the device has seen. The caller's description has
    /// its own count, and its fsync would take the report from the device.
    seen: AtomicU64,
    /// Held for a device that can be written.
    exclusive: Option<DiskFile>,
}

fn error(error: Errno) -> BlockError {
    match error {
        Errno(ENOMEM) => BlockError::OutOfMemory,
        Errno(ENOSPC) => BlockError::BackingFull,
        _ => BlockError::IoError,
    }
}

impl File {
    /// A regular file, open for reading; EINVAL for anything else, a disk's
    /// node included.
    pub fn new(entry: FileDescriptor) -> Result<(Self, FileId), i32> {
        let FdKind::RegularFile(file) = &entry.kind else { return Err(EINVAL) };
        let id = FileId {
            mount: file.open.node.mount,
            device: device_number(file.mount_id, file.open.node.ino),
            inode: file.open.node.ino,
            on: file.open.fs.disk().and_then(number_of),
        };
        if !entry.readable() {
            return Err(EBADF);
        }
        let seen = AtomicU64::new(file.open.node.map.wb_err_seq());
        Ok((Self { entry, seen, exclusive: None }, id))
    }

    /// For a device that can be written: refuse other changes to the file's
    /// bytes. EBUSY while a shared mapping can make them, and while the file's
    /// filesystem is frozen.
    pub fn exclude_writers(&mut self) -> Result<(), i32> {
        let FdKind::RegularFile(file) = &self.entry.kind else { return Err(EINVAL) };
        self.exclusive = Some(MapState::back_disk(&file.open.node).map_err(|error| error.0)?);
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
        let _braked = Braked::new();
        call(file.open.fs.as_ref(), &file.open.node).map_err(error)
    }
}

impl Backing for File {
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let file = self.regular()?;
        let mut done = 0;
        while done < buf.len() {
            let braked = Braked::new();
            let (at, atime) = (offset + done as u64, self.entry.updates_atime());
            let read = file.open.fs.read_atime(&file.open.node, at, &mut buf[done..], atime);
            drop(braked);
            match read.map_err(error)? {
                // The file is shorter than it was when its size was read.
                0 => return Err(BlockError::IoError),
                read => done += read,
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

    fn private(&self) -> Result<bool, BlockError> {
        self.call(|fs, node| fs.getattr(node.ino).map(|node| node.attrs.uid == crate::fs::attrs::Kuid::ROOT && node.attrs.mode & 0o077 == 0))
    }

    /// The caller's descriptor, or a copy of it, has the same description, and
    /// any other that can write has one that the file counts.
    fn name(&self) -> Option<Arc<HeldName>> {
        self.regular().ok()?.name.clone()
    }

    fn written_elsewhere(&self) -> Result<bool, BlockError> {
        let own = usize::from(self.entry.writable());
        Ok(self.entry.shares_description() || self.regular()?.open.node.map.write_opens() > own)
    }
}
