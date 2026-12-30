//! Pinned per-inode transfers. Namespace guards protect allocation and pointer
//! publication. File bytes use the pinned device outside those guards. A reserved bitmap bit is
//! visible to other allocators before the namespace is released; no pointer to
//! a new block is published until its complete initialized image was written.

use super::{
    file, live_inode::FileHandle, mount_device::MountDevice, Ext2Fs, Ext2Inode, Ext2Superblock,
};
use crate::block::BlockDevice;
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::Ordering;

/// A file whose content nobody else changes meanwhile, also without the mount's
/// guard (`Ext2WriteGuard::wait_for_inode`).
pub(super) struct Lease {
    handle: FileHandle,
    _custody: crate::task::thread::KillCustody,
}

impl Lease {
    /// The caller has the guard, and no other has the file.
    pub(super) fn take(handle: &FileHandle) -> Self {
        let custody = crate::task::thread::KillCustody::try_enter()
            .expect("data transfer under mount custody");
        assert!(!handle.object.data_io.swap(true, Ordering::AcqRel));
        Self { handle: handle.clone(), _custody: custody }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.handle.object.data_io.store(false, Ordering::Release);
        if let Ok(slot) = super::slot_for(self.handle.object.mount) {
            slot.waiters.notify_all_deferred();
        }
    }
}

pub(crate) struct DataFile {
    pub(super) handle: FileHandle,
    pub(super) device: Arc<MountDevice>,
    pub(super) inode: Ext2Inode,
    pub(super) superblock: Ext2Superblock,
    _lease: Lease,
}

impl DataFile {
    pub(crate) fn open(handle: &FileHandle) -> Result<Self, &'static str> {
        let mut guard = super::fs_sync_guard(super::slot_for(handle.object.mount)?)?
            .wait_for_inode(handle.object.key.inode)?;
        let fs = guard.as_mut().ok_or("Missing mount")?;
        let ino = handle.verify(fs)?;
        fs.check_shrink(ino)?;
        let inode = fs.read_inode(ino)?;
        if !inode.is_file() { return Err("Not a regular file"); }
        Ok(Self {
            handle: handle.clone(),
            device: fs.device.clone(),
            inode,
            superblock: fs.superblock,
            _lease: Lease::take(handle),
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.inode.size()
    }

    pub(crate) fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, &'static str> {
        file::read_file_range(
            self.device.as_ref(),
            &self.inode,
            &self.superblock,
            offset,
            length,
        )
        .map_err(super::block_group::device_error("Failed to populate mapped file"))
    }

    pub(crate) fn needs_flush(&self) -> bool {
        let guard = super::data_commit_guard(self.handle.object.mount);
        let fs = guard.as_ref().expect("pinned mount");
        !fs.is_durable(self.handle.object.map.disk_epoch())
    }

}

/// Sync's staged handles are in inode order, so concurrent global syncs acquire
/// their leases in the same order. The device barrier holds no namespace guard.
pub(crate) fn sync_mount(mount: super::live_inode::MountPin, handles: &[FileHandle]) -> Result<(), &'static str> {
    // Each lease, and the file's write sequence before the barrier.
    super::durability::sync_leased(handles, |handle| Ok((DataFile::open(handle)?, 0)), |files| {
        let (device, pin) = {
            let guard = super::sync_mount_guard(mount)?;
            let Some(fs) = guard.as_ref() else {
                return Ok(());
            };
            for (file, sequence) in files.iter_mut() {
                *sequence = file.handle.object.map.disk_write_seq();
            }
            fs.device.close();
            (fs.device.clone(), fs.mount_pin)
        };
        device.flush().map_err(super::block_group::device_error("Failed to sync mapped files"))?;
        // A handle keeps the filesystem in its slot, and nothing else here does.
        if files.is_empty() {
            return Ok(());
        }
        let _guard = super::data_commit_guard(pin);
        for (file, sequence) in files.iter() {
            file.handle.object.map.record_data_durable(*sequence);
            file.handle.object.map.complete_writeback(0, u64::MAX);
        }
        Ok(())
    })
}

/// Transfer a VFS batch through the lease that protects its snapshot frames.
/// Opening another transfer here would wait for the caller's own lease.
pub(crate) fn writeback_pages(
    node: &crate::fs::vfs::VNode,
    page: u64,
    bytes: &[u8],
    file: &DataFile,
) -> Result<(), &'static str> {
    if node.mount != file.handle.object.mount.mount_id
        || node.ino != u64::from(file.handle.object.key.inode)
        || node.incarnation != file.handle.object.key.incarnation
    {
        return Err("Stale mapped transfer identity");
    }
    let offset = page.checked_mul(4096).ok_or("File too large")?;
    if file.write(offset, bytes)? != bytes.len() {
        return Err("Short mapped writeback");
    }
    Ok(())
}

impl crate::fs::vfs::MappingRead for Ext2Fs {
    fn read_mapping_page(
        &self,
        ino: u64,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, crate::fs::errno::Errno> {
        let inode = self
            .read_inode(super::ino32(ino)?)
            .map_err(super::errno::errno)?;
        self.read_file_range(&inode, offset, length)
            .map_err(super::errno::errno)
    }
}

impl crate::fs::vfs::MappingIo for DataFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn size(&self) -> u64 {
        self.size()
    }
    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, crate::fs::errno::Errno> {
        self.read(offset, length).map_err(super::errno::errno)
    }
    fn needs_flush(&self) -> bool {
        self.needs_flush()
    }
    fn sync(&self, first: u64, last: u64) -> Result<(), crate::fs::errno::Errno> {
        self.sync(first, last).map_err(super::errno::errno)
    }
    fn publish(
        &self,
        bind: &mut dyn FnMut(bool) -> Result<(), crate::fs::errno::Errno>,
    ) -> Result<(), crate::fs::errno::Errno> {
        let guard = super::read_mount(self.handle.object.mount).map_err(super::errno::errno)?;
        let fs = guard
            .as_ref()
            .ok_or(crate::fs::errno::Errno(crate::syscall::errno::EIO))?;
        let ino = self.handle.verify(fs).map_err(super::errno::errno)?;
        let append_only = fs.read_inode(ino).map_err(super::errno::errno)?.i_flags & 0x20 != 0;
        bind(append_only)
    }
}
