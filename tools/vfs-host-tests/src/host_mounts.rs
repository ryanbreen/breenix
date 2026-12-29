//! Host-only mount guards. The disk shim has no detached transfers to wait for.
use crate::{
    block,
    storage::{self, Ext2BlockGroupDesc, Ext2Fs, Ext2Inode, Ext2Superblock},
};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountPin {
    pub mount_id: usize,
    pub instance: u64,
}
static MOUNTS: Mutex<BTreeMap<usize, Option<Ext2Fs>>> = Mutex::new(BTreeMap::new());
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

pub struct Guard {
    mounts: MutexGuard<'static, BTreeMap<usize, Option<Ext2Fs>>>,
    id: usize,
}
impl Deref for Guard {
    type Target = Option<Ext2Fs>;
    fn deref(&self) -> &Self::Target {
        &self.mounts[&self.id]
    }
}
impl DerefMut for Guard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.mounts.get_mut(&self.id).unwrap()
    }
}
impl Guard {
    pub fn finish_shrink(mut self, ticket: storage::ShrinkTicket) -> Result<Self, &'static str> {
        self.as_mut()
            .ok_or("Missing mount")?
            .finish_host_shrink(ticket)?;
        Ok(self)
    }
    pub fn wait_for_inode(self, _ino: u32) -> Result<Self, &'static str> {
        Ok(self)
    }
    pub fn wait_for_entry_data(
        self,
        _parent: &storage::live_inode::FileHandle,
        _name: &[u8],
    ) -> Result<Self, &'static str> {
        Ok(self)
    }
}
pub fn read_mount(pin: MountPin) -> Result<Guard, &'static str> {
    let mounts = MOUNTS.lock().unwrap();
    if !mounts.contains_key(&pin.mount_id) {
        return Err("Unknown ext2 mount");
    }
    Ok(Guard {
        mounts,
        id: pin.mount_id,
    })
}
pub fn write_mount(pin: MountPin) -> Result<Guard, &'static str> {
    read_mount(pin)
}

struct Disk(Mutex<Vec<u8>>, Arc<AtomicBool>, Arc<AtomicBool>);
impl block::BlockDevice for Disk {
    fn is_read_only(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }
    fn read_block(&self, sector: u64, out: &mut [u8]) -> Result<(), block::BlockError> {
        let start = sector as usize * 512;
        let bytes = self.0.lock().unwrap();
        let data = bytes
            .get(start..start + out.len())
            .ok_or(block::BlockError::OutOfBounds)?;
        out.copy_from_slice(data);
        Ok(())
    }
    fn write_block(&self, sector: u64, input: &[u8]) -> Result<(), block::BlockError> {
        if self.is_read_only() || self.2.swap(false, Ordering::AcqRel) {
            return Err(block::BlockError::IoError);
        }
        let start = sector as usize * 512;
        let mut bytes = self.0.lock().unwrap();
        let data = bytes
            .get_mut(start..start + input.len())
            .ok_or(block::BlockError::OutOfBounds)?;
        data.copy_from_slice(input);
        Ok(())
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        4096
    }
    fn flush(&self) -> Result<(), block::BlockError> {
        Ok(())
    }
}

pub struct Fixture(MountPin, Arc<AtomicBool>, Arc<AtomicBool>);
impl Fixture {
    pub fn new() -> Self {
        Self::with_layout(512, 21)
    }
    /// A 15-block (60 KiB) volume: smaller than one 64 KiB mmap population
    /// run. Its root directory is block 12, right after the inode table.
    pub fn small() -> Self {
        Self::with_layout(15, 12)
    }
    /// One group of `blocks` 4 KiB blocks: bitmaps in blocks 3 and 4, the
    /// 128-inode table in blocks 8 to 11, and the root directory in block
    /// `root`. Blocks 0 to `root` are in use.
    fn with_layout(blocks: u32, root: usize) -> Self {
        let root_block = root as u32;
        let mut bytes = vec![0; 512 * 4096];
        for block in 0..=root {
            bytes[3 * 4096 + block / 8] |= 1 << (block % 8);
        }
        bytes[4 * 4096] = 3;
        bytes[root * 4096 + 4..root * 4096 + 6].copy_from_slice(&4096u16.to_le_bytes());
        let free = blocks - root as u32 - 1;
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = blocks;
        sb.s_free_blocks_count = free;
        sb.s_inodes_count = 128;
        sb.s_free_inodes_count = 126;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = blocks;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        group.bg_block_bitmap = 3;
        group.bg_inode_bitmap = 4;
        group.bg_free_blocks_count = free as u16;
        group.bg_free_inodes_count = 126;
        let read_only = Arc::new(AtomicBool::new(false));
        let fail_write = Arc::new(AtomicBool::new(false));
        let mut fs = Ext2Fs::host_new(
            Box::new(Disk(
                Mutex::new(bytes),
                read_only.clone(),
                fail_write.clone(),
            )),
            sb,
            vec![group],
        );
        let mut root = Ext2Inode::new_directory(0o755);
        root.i_size = 4096;
        root.i_blocks = 8;
        root.i_block[0] = root_block;
        fs.write_inode(2, &root).unwrap();
        fs.superblock.write_to(fs.device.as_ref()).unwrap();
        Ext2BlockGroupDesc::write_table(fs.device.as_ref(), &fs.superblock, &fs.block_groups)
            .unwrap();
        let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        MOUNTS.lock().unwrap().insert(id, Some(fs));
        Self(
            MountPin {
                mount_id: id,
                instance: id as u64,
            },
            read_only,
            fail_write,
        )
    }
    pub fn device_image(&self) -> Box<dyn block::BlockDevice> {
        let guard = read_mount(self.0).unwrap();
        let fs = guard.as_ref().unwrap();
        let mut bytes = vec![0; 512 * 4096];
        fs.device.read_blocks(0, 4096, &mut bytes).unwrap();
        bytes[1024 + 56..1024 + 58].copy_from_slice(&0xef53u16.to_le_bytes());
        Box::new(Disk(Mutex::new(bytes), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))))
    }
    pub fn fail_next_write(&self) {
        self.2.store(true, Ordering::Release);
    }
    pub fn remount_read_only(&self) {
        self.1.store(true, Ordering::Release);
    }
    pub fn pin(&self) -> MountPin {
        self.0
    }
}
impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        MOUNTS.lock().unwrap().remove(&self.0.mount_id);
    }
}

pub fn zeroed_device() -> Box<dyn block::BlockDevice> {
    Box::new(Disk(Mutex::new(vec![0; 512 * 4096]), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))))
}

pub fn mount_root_device(device: Box<dyn block::BlockDevice>) -> Result<Arc<dyn crate::vfs::FileSystem>, &'static str> {
    Ok(mount_adapter(device)?)
}

pub fn mount_adapter(device: Box<dyn block::BlockDevice>) -> Result<Arc<crate::adapter::Ext2Adapter>, &'static str> {
    let sb = Ext2Superblock::read_from(device.as_ref()).map_err(|_| "superblock")?;
    let groups = Ext2BlockGroupDesc::read_table(device.as_ref(), &sb).map_err(|_| "groups")?;
    let fs = Ext2Fs::host_new(device, sb, groups);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    MOUNTS.lock().unwrap().insert(id, Some(fs));
    Ok(Arc::new(crate::adapter::Ext2Adapter::new(MountPin { mount_id: id, instance: id as u64 })))
}
pub use mount_root_device as mount_home_device;
