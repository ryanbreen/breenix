//! Trees of extents with many levels, against a model, and as e2fsprogs reads them.
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use crate::damage::Random;
use crate::ext2::{write::Preallocation, Ext2Fs, EXT2_ROOT_INO, HOST_ROOM};
use crate::ext4_images::{open_disk, run};
use crate::images::{disk, resize};
use crate::indexed::{e2fsprogs, folder, Disk};
use crate::written::assert_clean;
use std::path::Path;

const BLOCK: usize = 1024;

fn made(folder: &Path, options: &str, size: &str) -> Disk {
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext4", "-b", "1024", "-N", "64", "-O", options, path, size]);
    disk(std::fs::read(&image).unwrap())
}

/// A mount that holds a megabyte back.
fn mounted(disk: &Disk) -> Ext2Fs {
    HOST_ROOM.set(1 << 20);
    let fs = open_disk(disk, false).unwrap();
    if fs.device.has_log() { fs } else { fs.host_hold_back(1 << 20) }
}

fn preallocate(fs: &mut Ext2Fs, ino: u32, at: usize, length: usize) {
    let mut room = Preallocation::new(fs, ino, at as u64, length as u64).unwrap();
    while !room.advance(fs, ino, 0, false).unwrap() {}
    room.succeeded(fs);
}

/// The levels of the tree of `file`, and how many extents e2fsprogs finds there.
fn shape(folder: &Path, disk: &Disk, file: &str) -> (usize, usize) {
    let now = folder.join("shape");
    std::fs::write(&now, &*disk.bytes.lock().unwrap()).unwrap();
    let said = e2fsprogs("debugfs", &["-R", &format!("ex {file}"), now.to_str().unwrap()]).1;
    let mut levels = 0;
    let mut extents = 0;
    for line in said.lines().filter_map(|line| line.trim_start().split_once('/')) {
        let (Ok(level), Some(deepest)) = (line.0.trim().parse::<usize>(), line.1.split_whitespace().next()) else { continue };
        levels = deepest.parse().unwrap();
        extents += usize::from(level == levels);
    }
    (levels, extents)
}

/// Blocks in any order, room that is given beforehand and written later, ends that
/// go and come back: the file is what the model says, e2fsck finds nothing wrong,
/// and in the end every block is free again.
#[test]
fn a_tree_of_many_levels_is_equal_to_its_model() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("trees");
    for (seed, options) in ["extent,^has_journal", "extent,^has_journal,^metadata_csum,^64bit", "extent"].into_iter().enumerate() {
        let disk = made(&folder, options, "48M");
        let mut fs = mounted(&disk);
        let free = fs.statfs().free_blocks;
        let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
        let mut random = Random::new(seed as u64);
        let mut model: Vec<u8> = Vec::new();
        for step in 0..14_000 {
            match random.below(400) {
                0 if step > 9000 => {
                    let size = model.len() - random.below(model.len() / 3);
                    resize(&mut fs, ino, size as u64).unwrap();
                    model.truncate(size);
                }
                1..=4 => {
                    let (at, length) = (random.below(20_000) * BLOCK + random.below(BLOCK), 1 + random.below(40 * BLOCK));
                    preallocate(&mut fs, ino, at, length);
                    model.resize(model.len().max(at + length), 0);
                }
                _ => {
                    let at = random.below(20_000) * BLOCK + [0, random.below(BLOCK)][random.below(2)];
                    let length = [BLOCK, 1 + random.below(3 * BLOCK)][random.below(2)];
                    let bytes = random.bytes(length);
                    assert_eq!(fs.write_file_range(ino, at as u64, &bytes).unwrap(), length);
                    model.resize(model.len().max(at + length), 0);
                    model[at..at + length].copy_from_slice(&bytes);
                }
            }
            if step % 3500 == 3499 {
                fs.sync().unwrap();
                assert_clean(&folder, &disk, &format!("{options}, step {step}"));
                let inode = fs.read_inode(ino).unwrap();
                assert!(fs.read_file_range(&inode, 0, usize::MAX).unwrap() == model, "{options}, step {step}");
            }
        }
        let (levels, extents) = shape(&folder, &disk, "file");
        assert!(levels >= 2 && extents > 2000, "{levels} levels and {extents} extents");
        // From its middle on, and then all of it.
        resize(&mut fs, ino, model.len() as u64 / 2).unwrap();
        fs.sync().unwrap();
        assert_clean(&folder, &disk, "half of it");
        fs.unlink_in_dir(EXT2_ROOT_INO, "file").unwrap();
        fs.host_reclaim(ino);
        fs.sync().unwrap();
        assert_clean(&folder, &disk, "nothing");
        assert_eq!(fs.statfs().free_blocks, free);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// What is written from its begin to its end lies together, also when two files
/// grow at once.
#[test]
fn a_file_that_grows_has_few_extents() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("trees-grow");
    for options in ["extent,^has_journal", "extent"] {
        let disk = made(&folder, options, "96M");
        let mut fs = mounted(&disk);
        let files = ["one", "two"].map(|name| fs.create_node(EXT2_ROOT_INO, name, 0o100644, 0, 0, 0).unwrap());
        let bytes = [7; 128 << 10];
        for part in 0..240 {
            for ino in files {
                assert_eq!(fs.write_file_range(ino, part * bytes.len() as u64, &bytes).unwrap(), bytes.len());
            }
        }
        fs.sync().unwrap();
        assert_clean(&folder, &disk, "two files");
        for name in ["one", "two"] {
            // 30 MB in groups of 8 MB.
            let (_, extents) = shape(&folder, &disk, name);
            assert!(extents <= 24, "{name}: {extents}");
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A file with holes can be as long as 2^32 blocks. Beyond two terabytes it has its
/// bytes where they were written, and it gives them back.
#[test]
fn a_file_has_bytes_beyond_two_terabytes() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("trees-long");
    for options in ["extent,^has_journal", "extent"] {
        let disk = made(&folder, options, "16M");
        let mut fs = mounted(&disk);
        let free = fs.statfs().free_blocks;
        let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
        let end = BLOCK as u64 * u64::from(u32::MAX);
        let places = [5, 1 << 31, 1 << 32, (2 << 40) - 700, (2 << 40) + 5000, 3 << 40, end - 9000];
        for (index, at) in places.into_iter().enumerate() {
            assert_eq!(fs.write_file_range(ino, at, &[index as u8 + 1; 1500]).unwrap(), 1500);
        }
        assert!(fs.write_file_range(ino, end + BLOCK as u64, &[1]).is_err());
        fs.sync().unwrap();
        assert_clean(&folder, &disk, options);
        drop(fs);
        let mut fs = mounted(&disk);
        let inode = fs.read_inode(ino).unwrap();
        assert_eq!(inode.size(), end - 7500);
        for (index, at) in places.into_iter().enumerate() {
            let around = [vec![0; if at > 9 { 9 } else { 0 }], vec![index as u8 + 1; 1500], vec![0; if at < end - 9000 { 9 } else { 0 }]].concat();
            let from = if at > 9 { at - 9 } else { at };
            assert!(fs.read_file_range(&inode, from, around.len()).unwrap() == around, "{options}: {at}");
        }
        let (_, extents) = shape(&folder, &disk, "file");
        assert!((7..=14).contains(&extents), "{extents}");
        resize(&mut fs, ino, (2 << 40) + 5700).unwrap();
        let inode = fs.read_inode(ino).unwrap();
        assert!(fs.read_file_range(&inode, (2 << 40) + 5000, 5000).unwrap() == [5; 700]);
        fs.sync().unwrap();
        assert_clean(&folder, &disk, options);
        fs.unlink_in_dir(EXT2_ROOT_INO, "file").unwrap();
        fs.host_reclaim(ino);
        fs.sync().unwrap();
        assert_clean(&folder, &disk, options);
        assert_eq!(fs.statfs().free_blocks, free);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A device that refuses the writes of one block.
struct Refuses(Disk, std::sync::Arc<std::sync::atomic::AtomicU64>);

impl BlockDevice for Refuses {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> { self.write_as(Role::Alone, block, 1, bytes) }
    fn write_as(&self, _: Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let refused = self.1.load(std::sync::atomic::Ordering::Relaxed);
        if (start..start + count as u64).contains(&refused) { return Err(BlockError::IoError); }
        (0..count).try_for_each(|index| self.0.write_block(start + index as u64, &bytes[index * 512..][..512]))
    }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

/// A write whose bytes the disk does not take leaves no block with the file, and no
/// block in use without one.
#[test]
fn a_write_that_the_disk_refuses_gives_its_blocks_back() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("trees-refused");
    let disk = made(&folder, "extent,^has_journal", "16M");
    let fs = open_disk(&disk, false).unwrap();
    let (superblock, groups) = (fs.superblock, crate::ext2::Ext2BlockGroupDesc::read_table(&disk, &fs.superblock).unwrap());
    drop(fs);
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let mut fs = Ext2Fs::host_new(Box::new(Refuses(disk.clone(), refused.clone())), superblock, groups);
    let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(ino, 0, &[1; 5 * BLOCK]).unwrap();
    let before = fs.read_inode(ino).unwrap();
    let start = crate::ext2::file::get_block_num(&disk, &before, &superblock, 4).unwrap().unwrap();
    let free = fs.statfs().free_blocks;
    refused.store(u64::from(start + 3) * 2, std::sync::atomic::Ordering::Relaxed);
    assert!(fs.write_file_range(ino, 5 * BLOCK as u64, &[2; 6 * BLOCK]).is_err());
    refused.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(fs.statfs().free_blocks, free);
    assert_eq!(fs.read_inode(ino).unwrap().size(), 5 * BLOCK as u64);
    fs.sync().unwrap();
    assert_clean(&folder, &disk, "a refused write");
    std::fs::remove_dir_all(folder).unwrap();
}

/// The disk takes the bytes of a write and the inode, and not the counts of what is
/// free. The pages of the file in memory have what the disk has then, and each of
/// them can be used.
#[test]
fn pages_after_a_write_that_failed_are_those_of_the_disk() {
    use crate::ext2::{file_map::OPEN, FileKey, FileMap, LiveInode};
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("trees-pages");
    for (before, options) in [(100, "^has_journal"), (4096, "^has_journal"), (100, "^has_journal,^extent,^64bit"), (4096, "^has_journal,^extent,^64bit")] {
        let disk = made(&folder, options, "16M");
        let fs = open_disk(&disk, false).unwrap();
        let (superblock, groups) = (fs.superblock, crate::ext2::Ext2BlockGroupDesc::read_table(&disk, &fs.superblock).unwrap());
        drop(fs);
        let refused = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let mut fs = Ext2Fs::host_new(Box::new(Refuses(disk.clone(), refused.clone())), superblock, groups);
        let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
        fs.write_file_range(ino, 0, &vec![1; before]).unwrap();
        let object = LiveInode { key: FileKey { incarnation: ino.into() }, map: FileMap::default(), orphan: false.into(), size_epoch: 0.into() };
        object.map.transition(before as u64);
        object.map.invalidate(0, before as u64);
        object.map.repair(&fs, ino.into());
        let object = std::sync::Arc::new(object);
        OPEN.set(Some(object.clone()));
        // The superblock has the count.
        refused.store(2, std::sync::atomic::Ordering::Relaxed);
        assert!(fs.write_file_range(ino, before as u64, &[2; 4096]).is_err());
        refused.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
        OPEN.set(None);
        let inode = fs.read_inode(ino).unwrap();
        assert_eq!(inode.size(), before as u64 + 4096, "the inode is on the disk");
        let pages = object.map.0.lock().unwrap();
        assert!(pages.size == inode.size() && pages.poisoned.is_empty(), "{options}: {:?}", pages.poisoned);
        let bytes = fs.read_file_range(&inode, 0, usize::MAX).unwrap();
        assert_eq!(bytes[before..], [2; 4096]);
        for (page, had) in &pages.pages {
            let bytes = bytes.chunks(4096).nth(*page as usize).unwrap();
            assert!(had[..bytes.len()] == *bytes, "{options}, page {page} of a file of {before}");
        }
        assert_eq!(pages.pages.len(), 2);
    }
    std::fs::remove_dir_all(folder).unwrap();
}
