//! What a mount says of its disk when a part of the work fails.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{durability::sync_leased, reclaim_checks::directory_fixture, Ext2Fs, Ext2Superblock};
use crate::images::{disk, mount};
use crate::indexed::{e2fsprogs, folder};
use std::sync::{Arc, Mutex};

/// Fails the flushes that the list says, one entry for each flush.
struct Barrier(Box<dyn BlockDevice>, Arc<Mutex<Vec<bool>>>);
impl BlockDevice for Barrier {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> { self.0.write_block(block, bytes) }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> {
        let mut fails = self.1.lock().unwrap();
        if !fails.is_empty() && fails.remove(0) { Err(BlockError::IoError) } else { Ok(()) }
    }
}

/// #2401: the flush after the clean mark failed, and the mark stayed.
#[test]
fn a_disk_keeps_the_clean_mark_only_when_all_of_it_is_there() {
    for (fails, clean) in [(vec![], true), (vec![true], false), (vec![false, true], false), (vec![false, true, true], false)] {
        let (fs, _, _) = directory_fixture();
        let mut superblock = fs.superblock;
        superblock.s_magic = 0xef53;
        superblock.s_state = 0;
        let device = Box::new(Barrier(fs.device.into_inner(), Arc::new(Mutex::new(fails.clone()))));
        let mut fs = Ext2Fs::host_new(device, superblock, fs.block_groups);
        fs.superblock.write_to(fs.device.as_ref()).unwrap();
        assert_eq!(fs.mark_clean().is_ok(), clean, "{fails:?}");
        let state = Ext2Superblock::read_from(fs.device.uncached()).unwrap().s_state;
        assert_eq!(state & 1 == 1, clean, "flushes that fail {fails:?}: the disk says {state}");
    }
}

/// Refuses writes of one block of 1024 bytes, once it is known.
struct Refusing(Box<dyn BlockDevice>, Arc<Mutex<Option<u64>>>);
impl BlockDevice for Refusing {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if *self.1.lock().unwrap() == Some(block / 2) { return Err(BlockError::IoError); }
        self.0.write_block(block, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// A write that a program was told is done, and that the disk refuses later:
/// no unmount calls the disk clean, no file there has the block, whose bytes
/// are another's, and the mount still reads what was written.
#[test]
fn a_disk_that_refuses_a_held_write_is_not_clean_and_shows_nothing_of_others() {
    let folder = folder("refused-write");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    assert_eq!(e2fsprogs("mke2fs", &["-q", "-F", "-t", "ext2", "-b", "1024", path, "2M"]).0, 0);
    // A block of the file, its block of pointers, and a block of a directory.
    for which in ["data", "pointers", "directory"] {
        let disk = disk(std::fs::read(&image).unwrap());
        let refused = Arc::new(Mutex::new(None));
        let mut superblock = Ext2Superblock::read_from(&disk).unwrap();
        superblock.s_state = 0;
        superblock.write_to(&disk).unwrap();
        let groups = mount(&disk).unwrap().block_groups;
        assert_eq!(groups.len(), 1);
        {
            // Each free block has what a removed file left. Bit 0 is block 1.
            let mut bytes = disk.bytes.lock().unwrap();
            let bitmap = bytes[groups[0].bg_block_bitmap as usize * 1024..][..1024].to_vec();
            for block in (1..2048).filter(|block| bitmap[(block - 1) / 8] & 1 << ((block - 1) % 8) == 0) {
                bytes[block * 1024..][..1024].fill(0xee);
            }
        }
        let mut fs = Ext2Fs::host_new(Box::new(Refusing(Box::new(disk.clone()), refused.clone())), superblock, groups)
            .host_hold_back(1 << 20);
        let dir = fs.create_directory_in(2, "dir", 0o755, 0, 0).unwrap();
        let ino = fs.create_node(dir, "file", 0o100644, 0, 0, 0).unwrap();
        let written = vec![7; 20 * 1024];
        fs.write_file_range(ino, 0, &written).unwrap();
        let inode = fs.read_inode(ino).unwrap();
        *refused.lock().unwrap() = Some(u64::from(match which {
            "data" => ({ inode.i_block })[3],
            "pointers" => ({ inode.i_block })[12],
            _ => ({ fs.read_inode(dir).unwrap().i_block })[0],
        }));
        for _ in 0..2 { assert!(fs.mark_clean().is_err(), "{which}"); }
        assert!(fs.read_file_range(&inode, 0, written.len()).unwrap() == written, "{which}");

        let after = mount(&disk).unwrap();
        assert_ne!({ after.superblock.s_state }, 1, "{which}");
        let there = after.read_inode(ino).unwrap();
        let shown = if there.i_links_count == 0 { Vec::new() } else { after.read_file_range(&there, 0, usize::MAX).unwrap() };
        assert!(!shown.contains(&0xee), "{which}: the file has the bytes of another");
        if let Some(dir) = after.lookup_in_dir(&after.read_inode(2).unwrap(), "dir").unwrap() {
            after.lookup_in_dir(&after.read_inode(dir).unwrap(), "file").unwrap();
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// #2919: one file that could not be opened kept the disk from being flushed.
#[test]
fn one_file_without_a_lease_does_not_keep_the_others_from_the_disk() {
    let mut flushed = Vec::new();
    let lease = |file: &u32| if *file == 2 { Err("Missing mount") } else { Ok(*file) };
    let result = sync_leased(&[1, 2, 3], lease, |files| { flushed.extend_from_slice(files); Ok(()) });
    assert_eq!((result, flushed), (Err("Missing mount"), vec![1, 3]));
}
