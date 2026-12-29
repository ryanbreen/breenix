//! A disk that refuses each block from a chosen one on, and may take them again:
//! the mount has stopped. It takes no change after that, and shows its files as
//! they were written.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{errno::errno, reclaim_checks::directory_fixture, Ext2Fs};
use crate::fs::errno::Errno;
use crate::syscall::errno::{EIO, EROFS};
use std::sync::{atomic::{AtomicU64, Ordering}, Arc};

const BLOCK: usize = 4096;

struct Refusing(Box<dyn BlockDevice>, Arc<AtomicU64>);
impl BlockDevice for Refusing {
    fn read_block(&self, sector: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(sector, bytes) }
    fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if sector >= self.1.load(Ordering::SeqCst) { return Err(BlockError::IoError); }
        self.0.write_block(sector, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// A mount that holds its writes back, with a file of five blocks that are on
/// the disk, and the first sector that this refuses.
fn mounted() -> (Ext2Fs, u32, Arc<AtomicU64>) {
    let (fs, _, _) = directory_fixture();
    let from = Arc::new(AtomicU64::new(u64::MAX));
    let mut superblock = fs.superblock;
    superblock.s_magic = 0xef53;
    let disk = Refusing(fs.device.into_inner(), from.clone());
    let mut fs = Ext2Fs::host_new(Box::new(disk), superblock, fs.block_groups).host_hold_back(1 << 20);
    let ino = fs.create_node(2, "file", 0o100600, 0, 0, 0).unwrap();
    fs.write_file_range(ino, 0, &[1; 5 * BLOCK]).unwrap();
    fs.sync().unwrap();
    (fs, ino, from)
}

fn read(fs: &Ext2Fs, ino: u32) -> Vec<u8> {
    let inode = fs.read_inode(ino).unwrap();
    fs.read_file_range(&inode, 0, inode.size() as usize).unwrap()
}

/// Each change is refused, and none of them is seen.
fn takes_nothing(fs: &mut Ext2Fs, ino: u32) {
    let before = read(fs, ino);
    let parent = fs.read_inode(2).unwrap();
    let names = fs.read_directory(&parent).unwrap();
    // `fs_write` asks this before it gives the guard that a new file needs.
    let created = fs.ensure_writable().and_then(|()| fs.create_node(2, "later", 0o100600, 0, 0, 0));
    let refused = [
        created.map(|_| ()),
        fs.write_file_range(ino, 0, b"later").map(|_| ()),
        fs.write_file_range(ino, 9 * BLOCK as u64, b"later").map(|_| ()),

        fs.begin_resize_file_as(ino, 1, false).map(|_| ()),
        fs.begin_resize_file_as(ino, 1 << 20, false).map(|_| ()),
        fs.unlink_in_dir(2, b"file").map(|_| ()),
        fs.link_in_dir(ino, 2, b"later").map(|_| ()),
    ];
    for (at, result) in refused.into_iter().enumerate() {
        assert_eq!(result.map_err(errno), Err(Errno(EROFS)), "change {at}");
    }
    assert!(read(fs, ino) == before && fs.read_directory(&parent).unwrap() == names);
}

#[test]
fn a_mount_that_has_stopped_takes_no_change_and_shows_the_last_ones() {
    // All blocks, those after the bitmaps, those after the inodes, and the new
    // ones of the file alone.
    for from in [0, 5, 21, 27] {
        let (mut fs, ino, refuses) = mounted();
        refuses.store(from * 8, Ordering::SeqCst);
        fs.write_file_range(ino, 100, &[2; 2 * BLOCK]).unwrap();
        fs.write_file_range(ino, 5 * BLOCK as u64, &[3; 2 * BLOCK]).unwrap();
        let mut written = vec![1; 7 * BLOCK];
        written[100..100 + 2 * BLOCK].fill(2);
        written[5 * BLOCK..].fill(3);
        assert!(fs.check_written().is_ok(), "nothing was refused yet");
        // For whoever asks, each time.
        for _ in 0..2 { assert_eq!(fs.sync().map_err(errno), Err(Errno(EIO)), "from {from}"); }
        assert!(fs.check_written().is_err(), "an unmount would find it clean");
        takes_nothing(&mut fs, ino);
        assert!(read(&fs, ino) == written, "from {from}: not what was written");
        // Nor is a disk that takes blocks again trusted: this mount had errors.
        refuses.store(u64::MAX, Ordering::SeqCst);
        assert_eq!(fs.sync().map_err(errno), Err(Errno(EIO)));
        takes_nothing(&mut fs, ino);
        assert!(read(&fs, ino) == written);
    }
}

#[test]
fn a_cut_that_did_not_reach_the_disk_is_shown() {
    let (mut fs, ino, refuses) = mounted();
    refuses.store(0, Ordering::SeqCst);
    let shrink = fs.begin_resize_file_as(ino, BLOCK as u64 + 10, false).unwrap();
    assert!(fs.finish_host_shrink(shrink.expect("blocks to free")).is_err());
    assert!(fs.check_written().is_err());
    assert_eq!(read(&fs, ino), [1; BLOCK + 10]);
    takes_nothing(&mut fs, ino);
}

/// The writer of a mapped page waits for room itself, without the mount.
#[test]
fn a_block_that_goes_straight_to_the_disk_stops_the_mount_too() {
    let (mut fs, ino, refuses) = mounted();
    refuses.store(0, Ordering::SeqCst);
    // More of the free blocks than there is room for.
    let mut free = 256..512;
    assert!(free.any(|block| fs.device.write_unlocked(block * 8, 8, &[4; BLOCK]) == Err(BlockError::IoError)));
    assert!(fs.check_written().is_err());
    takes_nothing(&mut fs, ino);
}
