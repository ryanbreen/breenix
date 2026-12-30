//! What `kernel/src/fs/ext2/mapped_transfer.rs` takes from mapped_io.rs and
//! the mount: a `DataFile` with its pinned handle, device, inode snapshot and
//! superblock, and the data-commit guard over one mount. The kernel's handle
//! pins a live inode; this one names inode `key.inode` on `MOUNT`.
use super::{Ext2Fs, Ext2Inode, Ext2Superblock};
use crate::block::{BlockDevice, BlockError};
// Declared here, not at the crate root, so the two other crates that include
// ext2.rs (vfs-host-tests, ipc-host-tests) build the same stand-in.
#[path = "file_map_host.rs"]
pub mod file_map_host;
use file_map_host::MapState;
use alloc::sync::Arc;
use std::sync::{Mutex, MutexGuard};

/// The one mount the transfer checks run on.
pub static MOUNT: Mutex<Option<Ext2Fs>> = Mutex::new(None);

/// `ext2::data_commit_guard`: the mount's namespace exclusion.
pub fn data_commit_guard(_mount: usize) -> MutexGuard<'static, Option<Ext2Fs>> {
    MOUNT.lock().unwrap()
}

pub struct Key {
    pub inode: u32,
}
pub struct Object {
    pub mount: usize,
    pub map: Arc<MapState>,
    pub key: Key,
}
pub struct Handle {
    pub object: Object,
}
impl Handle {
    pub fn verify(&self, fs: &Ext2Fs) -> Result<u32, &'static str> {
        fs.read_inode(self.object.key.inode)?;
        Ok(self.object.key.inode)
    }
}

/// The pinned device, a concrete type as the kernel's `Arc<MountDevice>` is:
/// the transfer reaches its `flush` through the `BlockDevice` trait.
pub struct PinnedDevice(pub Box<dyn BlockDevice>);
impl PinnedDevice {
    /// None of these has a journal.
    pub fn close(&self) {}

    pub fn write_unlocked(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.0.write_blocks(start, count, bytes)
    }
}
impl BlockDevice for PinnedDevice {
    fn read_block(&self, start: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(start, out)
    }
    fn read_blocks(&self, start: u64, count: usize, out: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_blocks(start, count, out)
    }
    fn write_block(&self, start: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.0.write_block(start, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

pub struct DataFile {
    pub(super) handle: Handle,
    pub(super) device: Arc<PinnedDevice>,
    pub(super) inode: Ext2Inode,
    pub(super) superblock: Ext2Superblock,
}
impl DataFile {
    pub fn new(mount: usize, inode_number: u32, device: Arc<PinnedDevice>, inode: Ext2Inode,
               superblock: Ext2Superblock) -> Self {
        let object = Object { mount, map: MapState::new(), key: Key { inode: inode_number } };
        Self { handle: Handle { object }, device, inode, superblock }
    }

    pub fn map(&self) -> &Arc<MapState> {
        &self.handle.object.map
    }

    pub(crate) fn size(&self) -> u64 {
        self.inode.size()
    }
}
