//! A write that finds no memory says so, and the disk stays as it should be.
//! swapd's writes come here when memory is full, through a loop device on a
//! sparse file: an I/O error closes the swap area for good (#4552).
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use crate::ext2::{errno::errno, file, reclaim_checks::directory_fixture, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock};
use crate::fail_alloc::{bytes_asked, fail_nth};
use crate::fs::errno::Errno;
use crate::syscall::errno::ENOMEM;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

/// Refuses the next writes of one sector, for want of memory.
pub type Refused = Arc<Mutex<(u64, u32)>>;
thread_local! {
    /// The reads of a disk below that this thread made.
    static READS: Cell<usize> = const { Cell::new(0) };
}
struct Refusing(Box<dyn BlockDevice>, Refused);
impl BlockDevice for Refusing {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        READS.set(READS.get() + 1);
        self.0.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let mut refused = self.1.lock().unwrap();
        if refused.0 == block && refused.1 > 0 {
            refused.1 -= 1;
            return Err(BlockError::OutOfMemory);
        }
        self.0.write_block(block, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// A mount as the kernel makes it, and an empty file on it.
pub fn mounted() -> (Ext2Fs, u32, Refused) {
    let (fs, _, _) = directory_fixture();
    let refused = Arc::new(Mutex::new((0, 0)));
    let device = Box::new(Refusing(fs.device.into_inner(), refused.clone()));
    let mut superblock = fs.superblock;
    superblock.s_magic = 0xef53;
    let mut fs = Ext2Fs::host_new(device, superblock, fs.block_groups);
    let ino = fs.create_node(2, "area", 0o100600, 0, 0, 0).unwrap();
    (fs, ino, refused)
}

/// No block is lost, and the disk has the counts that the mount has.
pub fn check_blocks(fs: &Ext2Fs, ino: u32, free: u32) {
    let inode = fs.read_inode(ino).unwrap();
    let device = fs.device.as_ref();
    let left = u32::from(fs.block_groups[0].bg_free_blocks_count);
    assert_eq!(free - left, inode.i_blocks / 8, "a block in use belongs to no file");
    let superblock = Ext2Superblock::read_from(device).unwrap();
    let groups = Ext2BlockGroupDesc::read_table(device, &superblock).unwrap();
    let mut bitmap = [0; 4096];
    file::read_ext2_block(device, groups[0].bg_block_bitmap, 4096, &mut bitmap).unwrap();
    let in_use: u32 = bitmap[..64].iter().map(|byte| byte.count_ones()).sum();
    let on_disk = (superblock.s_free_blocks_count, u32::from(groups[0].bg_free_blocks_count), 512 - in_use);
    assert_eq!(on_disk, (left, left, left), "the counts on the disk are old");
}

/// The file has `bytes` at `offset` besides.
fn check(fs: &Ext2Fs, ino: u32, offset: u64, bytes: &[u8], free: u32) {
    let inode = fs.read_inode(ino).unwrap();
    let device = fs.device.as_ref();
    assert_eq!(file::read_file_range(device, &inode, &fs.superblock, offset, bytes.len()).unwrap(), bytes);
    check_blocks(fs, ino, free);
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
fn a_device_without_memory_for_the_metadata_is_not_a_disk_error() {
    // The bitmap, the superblock, the group table, and the file's inode; the
    // block in the inode, and behind a block of pointers.
    for (sector, logical) in [24, 2, 8, 8 * 8 + 2].into_iter().flat_map(|sector| [(sector, 0), (sector, 12u64)]) {
        // The write comes again, or the volume is unmounted without one.
        for again in [true, false] {
            let (mut fs, ino, refused) = mounted();
            let free = u32::from(fs.block_groups[0].bg_free_blocks_count);
            let (offset, bytes) = (logical * 4096, [7; 4096]);
            *refused.lock().unwrap() = (sector, 1);
            let error = fs.write_file_range(ino, offset, &bytes).unwrap_err();
            assert_eq!(errno(error), Errno(ENOMEM), "sector {sector}: {error}");
            assert_eq!(refused.lock().unwrap().1, 0, "sector {sector} was not written");
            if again {
                fs.write_file_range(ino, offset, &bytes).unwrap();
                check(&fs, ino, offset, &bytes, free);
            } else {
                fs.mark_clean().unwrap();
                check_blocks(&fs, ino, free);
            }
        }
    }
}

#[test]
fn a_volume_with_a_block_that_no_inode_has_is_not_clean() {
    let (mut fs, ino, refused) = mounted();
    let free = u32::from(fs.block_groups[0].bg_free_blocks_count);
    *refused.lock().unwrap() = (8 * 8 + 2, 2);
    fs.write_file_range(ino, 0, &[7; 4096]).unwrap_err();
    assert!(fs.mark_clean().is_err());
    let state = Ext2Superblock::read_from(fs.device.as_ref()).unwrap().s_state;
    assert_ne!(state, 1);
    fs.mark_clean().unwrap();
    check_blocks(&fs, ino, free);
}

/// The bytes of a write that failed are no part of the file, also when it is
/// made longer later: by a truncation, or by a write behind them.
#[test]
fn a_file_that_grows_after_a_failed_write_has_zeros_there() {
    for (full, before, grow) in [false, true].into_iter()
        .flat_map(|full| [(full, 0), (full, 100)])
        .flat_map(|(full, before)| [(full, before, true), (full, before, false)])
    {
        let (mut fs, ino, refused) = mounted();
        fs.write_file_range(ino, 0, &[1; 100][..before]).unwrap();
        if full {
            // The disk has room for the first block of the write alone.
            fs.block_groups[0].bg_free_blocks_count = 1;
        } else {
            *refused.lock().unwrap() = (8 * 8 + 2, 1);
        }
        let stored = fs.write_file_range(ino, before as u64, &[7; 3 * 4096]).unwrap_or(0);
        // The block that was there, if one was, and the free one.
        assert_eq!(stored, if full { if before == 0 { 4096 } else { 2 * 4096 - before } } else { 0 });
        assert_eq!(fs.read_inode(ino).unwrap().size(), (before + stored) as u64);
        fs.block_groups[0].bg_free_blocks_count = 100;
        if grow {
            assert!(fs.begin_resize_file_as(ino, 4 * 4096, false).unwrap().is_none());
        } else {
            fs.write_file_range(ino, 4 * 4096 - 1, &[0]).unwrap();
        }
        let mut expected = [0; 4 * 4096];
        expected[..before].fill(1);
        expected[before..before + stored].fill(7);
        let inode = fs.read_inode(ino).unwrap();
        let bytes = file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, 0, 4 * 4096).unwrap();
        assert!(bytes == expected, "full {full}, {before} bytes before, truncated {grow}");
    }
}

/// Whatever memory a reclaim is refused, by the heap or by the device under the
/// bitmap, the superblock, the group table, the inode, and the block of
/// pointers, that is no I/O error, and no more work, for which every writer
/// would wait. The next try goes on from there.
#[test]
fn a_reclaim_that_is_refused_memory_says_so_at_every_step() {
    let shrunk = || {
        let (mut fs, ino, refused) = mounted();
        let free = u32::from(fs.block_groups[0].bg_free_blocks_count);
        for block in [0, 1, 12, 13, 14] {
            fs.write_file_range(ino, block * 4096, &[7; 4096]).unwrap();
        }
        let pointers = fs.read_inode(ino).unwrap().i_block[12];
        let ticket = fs.begin_resize_file_as(ino, 13 * 4096, false).unwrap().unwrap();
        (fs, ino, refused, free, pointers, ticket)
    };
    for sector in [Some(24), Some(2), Some(8), Some(8 * 8 + 2), None] {
        let (mut fs, ino, refused, free, pointers, mut ticket) = shrunk();
        *refused.lock().unwrap() = (sector.unwrap_or(u64::from(pointers) * 8), 3);
        for _ in 0..3 {
            let (error, rest) = fs.advance_host_shrink(ticket).err().unwrap();
            assert_eq!(errno(error), Errno(ENOMEM), "sector {sector:?}: {error}");
            ticket = rest;
        }
        assert_eq!(refused.lock().unwrap().1, 0);
        // Others go on meanwhile, and what they change stays.
        let mut inode = fs.read_inode(ino).unwrap();
        inode.i_mode ^= 0o111;
        fs.write_inode(ino, &inode).unwrap();
        assert!(fs.advance_host_shrink(ticket).ok().unwrap());
        let (mode, kept) = (inode.i_mode, fs.read_inode(ino).unwrap().i_mode);
        assert_eq!(kept, mode, "sector {sector:?}");
        check_blocks(&fs, ino, free);
    }
    for nth in 0.. {
        let (mut fs, ino, _, free, _, ticket) = shrunk();
        let (result, refused) = fail_nth(nth, || fs.advance_host_shrink(ticket));
        match result {
            Ok(done) => assert!(done),
            Err((error, rest)) => {
                assert_eq!(errno(error), Errno(ENOMEM), "allocation {nth}: {error}");
                assert!(fs.advance_host_shrink(rest).ok().unwrap());
            }
        }
        check_blocks(&fs, ino, free);
        if !refused {
            break;
        }
    }
}

/// swapd reads a page back through here while memory is full: a buffer larger
/// than the page is refused then, however near the page is. A test beside this
/// one can push the blocks out of the cache that all share, and to take them in
/// again asks for the cache's memory: the read that counts found them there.
#[test]
fn a_read_of_a_block_asks_for_no_more_than_the_block() {
    // In the inode, behind one block of pointers, and behind two.
    for logical in [0u64, 12, 12 + 1024 + 5] {
        let (mut fs, ino, _) = mounted();
        fs.write_file_range(ino, logical * 4096, &[7; 4096]).unwrap();
        let inode = fs.read_inode(ino).unwrap();
        let read = || file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, logical * 4096, 4096);
        let near = (0..1000).find_map(|_| {
            let before = READS.get();
            let (bytes, asked) = bytes_asked(read);
            assert_eq!(bytes.unwrap(), [7; 4096]);
            (READS.get() == before).then_some(asked)
        });
        let asked = near.expect("no read found its blocks in the cache");
        assert!(asked <= 4096, "block {logical} asked for {asked} bytes");
    }
}

/// Runs, holes, and ends inside a block, against a plain copy of the file.
#[test]
fn a_read_of_any_range_is_the_file_s_bytes() {
    let (mut fs, ino, _) = mounted();
    let mut model = vec![0u8; 40 * 4096 + 77];
    for (first, blocks) in [(0usize, 3), (5, 10), (17, 20), (40, 1)] {
        let end = ((first + blocks) * 4096).min(model.len());
        for (at, byte) in model[first * 4096..end].iter_mut().enumerate() {
            *byte = (first + at * 7 + at / 4096) as u8 | 1;
        }
        fs.write_file_range(ino, first as u64 * 4096, &model[first * 4096..end]).unwrap();
    }
    let inode = fs.read_inode(ino).unwrap();
    for start in [0, 1, 4095, 4096, 3 * 4096 - 1, 4 * 4096 + 9, 12 * 4096 - 1, 16 * 4096, 40 * 4096 + 5, model.len()] {
        for length in [0, 1, 4096, 4097, 5 * 4096, 17 * 4096 + 3, 41 * 4096] {
            let bytes =
                file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, start as u64, length).unwrap();
            assert!(bytes == model[start..(start + length).min(model.len())], "{length} bytes at {start}");
        }
    }
}

/// What frees memory can wait for a step of the mount, so that has its memory
/// beforehand, and does not go to the disk with the mount's guard.
#[test]
fn a_step_without_memory_is_held_back_too() {
    let fs = mounted().0.host_hold_back(1 << 20);
    let read = |block: u32| {
        let mut bytes = [0; 4096];
        file::read_ext2_block(fs.device.uncached(), block, 4096, &mut bytes).unwrap();
        bytes
    };
    fs.device.write_as(Role::Inode, 400 * 8, 8, &[1; 4096]).unwrap();
    let (result, failed) = fail_nth(0, || fs.device.write_as(Role::Data, 401 * 8, 8, &[2; 4096]));
    assert!(failed);
    assert_eq!(result, Ok(()));
    assert!(read(400) != [1; 4096] && read(401) != [2; 4096], "the disk got it");
    fs.sync().unwrap();
    assert_eq!((read(400), read(401)), ([1; 4096], [2; 4096]));
}
