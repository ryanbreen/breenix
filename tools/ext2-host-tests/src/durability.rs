//! What a mount says of its disk when a part of the work fails.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{durability::sync_leased, reclaim_checks::directory_fixture, Ext2Fs, Ext2Superblock};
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

/// #2919: one file that could not be opened kept the disk from being flushed.
#[test]
fn one_file_without_a_lease_does_not_keep_the_others_from_the_disk() {
    let mut flushed = Vec::new();
    let lease = |file: &u32| if *file == 2 { Err("Missing mount") } else { Ok(*file) };
    let result = sync_leased(&[1, 2, 3], lease, |files| { flushed.extend_from_slice(files); Ok(()) });
    assert_eq!((result, flushed), (Err("Missing mount"), vec![1, 3]));
}
