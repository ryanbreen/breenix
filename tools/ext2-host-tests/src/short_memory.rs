//! A write that finds no memory says so, and the disk stays as it should be.
//! swapd's writes come here when memory is full, through a loop device on a
//! sparse file: an I/O error closes the swap area for good (#4552).
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{errno::errno, file, reclaim_checks::directory_fixture, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock};
use crate::fail_alloc::fail_nth;
use crate::fs::errno::Errno;
use crate::syscall::errno::ENOMEM;
use std::sync::{Arc, Mutex};

/// Refuses the write of one sector once, for want of memory.
struct Refusing(Box<dyn BlockDevice>, Arc<Mutex<Option<u64>>>);
impl BlockDevice for Refusing {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if self.1.lock().unwrap().take_if(|refused| *refused == block).is_some() {
            return Err(BlockError::OutOfMemory);
        }
        self.0.write_block(block, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// A mount as the kernel makes it, and an empty file on it.
fn mounted() -> (Ext2Fs, u32, Arc<Mutex<Option<u64>>>) {
    let (fs, _, _) = directory_fixture();
    let refused = Arc::new(Mutex::new(None));
    let device = Box::new(Refusing(fs.device.into_inner(), refused.clone()));
    let mut superblock = fs.superblock;
    superblock.s_magic = 0xef53;
    let mut fs = Ext2Fs::host_new(device, superblock, fs.block_groups);
    let ino = fs.create_node(2, "area", 0o100600, 0, 0, 0).unwrap();
    (fs, ino, refused)
}

/// The file has `bytes` at `offset`, no block is lost, and the disk has the
/// counts that the mount has.
fn check(fs: &Ext2Fs, ino: u32, offset: u64, bytes: &[u8], free: u32) {
    let inode = fs.read_inode(ino).unwrap();
    let device = fs.device.as_ref();
    assert_eq!(file::read_file_range(device, &inode, &fs.superblock, offset, bytes.len()).unwrap(), bytes);
    let left = u32::from(fs.block_groups[0].bg_free_blocks_count);
    let blocks = inode.i_blocks;
    assert_eq!(free - left, blocks / 8, "a block in use belongs to no file");
    let superblock = Ext2Superblock::read_from(device).unwrap();
    let groups = Ext2BlockGroupDesc::read_table(device, &superblock).unwrap();
    let on_disk = (superblock.s_free_blocks_count, u32::from(groups[0].bg_free_blocks_count));
    assert_eq!(on_disk, (left, left), "the counts on the disk are old");
}

#[test]
fn a_write_without_memory_is_not_a_disk_error() {
    // In the inode, behind one block of pointers, and behind two.
    for logical in [0u64, 12, 12 + 1024] {
        for nth in 0.. {
            let (mut fs, ino, _) = mounted();
            let free = u32::from(fs.block_groups[0].bg_free_blocks_count);
            let (offset, bytes) = (logical * 4096, [7; 4096]);
            let (result, refused) = fail_nth(nth, || fs.write_file_range(ino, offset, &bytes));
            if let Err(error) = result {
                assert_eq!(errno(error), Errno(ENOMEM), "block {logical}, allocation {nth}: {error}");
                fs.write_file_range(ino, offset, &bytes).unwrap();
            }
            check(&fs, ino, offset, &bytes, free);
            if !refused {
                break;
            }
        }
    }
}

#[test]
fn a_device_without_memory_for_the_counts_or_the_inode_is_not_a_disk_error() {
    // The superblock, the group table, and the file's inode.
    for sector in [2, 8, 8 * 8 + 2] {
        let (mut fs, ino, refused) = mounted();
        let free = u32::from(fs.block_groups[0].bg_free_blocks_count);
        *refused.lock().unwrap() = Some(sector);
        let error = fs.write_file_range(ino, 0, &[7; 4096]).unwrap_err();
        assert_eq!(errno(error), Errno(ENOMEM), "sector {sector}: {error}");
        assert!(refused.lock().unwrap().is_none(), "sector {sector} was not written");
        if sector < 64 {
            // The same write again repairs the counts that it left old.
            fs.write_file_range(ino, 0, &[7; 4096]).unwrap();
            check(&fs, ino, 0, &[7; 4096], free);
        }
    }
}
