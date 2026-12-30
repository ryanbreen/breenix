//! A damaged disk is an error to whoever reads it. Each case here once
//! stopped the kernel.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{
    add_directory_entry, file, reclaim_checks::directory_fixture, Ext2BlockGroupDesc, Ext2Inode, Ext2Superblock, EXT2_ROOT_INO,
};

#[test]
fn a_superblock_that_describes_no_filesystem_is_refused() {
    let (fs, _, _) = directory_fixture();
    let device = fs.device.as_ref();
    // What a mount reads before anything else.
    let mount = || {
        let superblock = Ext2Superblock::read_from(device)?;
        Ext2BlockGroupDesc::read_table(device, &superblock).map(drop)
    };
    let mut good = fs.superblock;
    good.s_magic = 0xEF53;
    good.write_to(device).unwrap();
    assert_eq!(mount(), Ok(()));
    let damage: [fn(&mut Ext2Superblock); 9] = [
        |sb| sb.s_blocks_per_group = 0,
        |sb| sb.s_inodes_per_group = 0,
        // More than the group's one bitmap block has bits.
        |sb| sb.s_blocks_per_group = 8 * 4096 + 1,
        |sb| sb.s_inodes_per_group = 8 * 4096 + 1,
        // Blocks of 8 KiB, and a shift past the width of the size.
        |sb| sb.s_log_block_size = 3,
        |sb| sb.s_log_block_size = 22,
        // Inodes smaller than the format's, larger than a block, and across two.
        |sb| (sb.s_rev_level, sb.s_inode_size) = (1, 0),
        |sb| (sb.s_rev_level, sb.s_inode_size) = (1, 8192),
        |sb| (sb.s_rev_level, sb.s_inode_size) = (1, 200),
    ];
    for (case, damage) in damage.iter().enumerate() {
        let mut bad = good;
        damage(&mut bad);
        bad.write_to(device).unwrap();
        assert_eq!(mount(), Err(BlockError::IoError), "case {case}");
    }
}

#[test]
fn a_name_for_an_inode_the_disk_does_not_have_is_an_error() {
    let (mut fs, data, _) = directory_fixture();
    let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
    let inode = fs.read_inode(ino).unwrap();
    // The last eight numbers of the one group are more than the disk declares.
    fs.superblock.s_inodes_count = 120;
    assert!(fs.read_inode(120).is_ok());
    for outside in [121, 129, u32::MAX] {
        {
            let mut bytes = data.lock().unwrap();
            let record = &mut bytes[21 * 4096..22 * 4096];
            let name = record.windows(4).position(|name| name == b"file").unwrap();
            record[name - 8..name - 4].copy_from_slice(&outside.to_le_bytes());
        }
        assert!(fs.resolve_path("/file").is_err());
        assert!(fs.write_inode(outside, &inode).is_err());
    }
    assert!(fs.read_inode(0).is_err());
}

#[test]
fn a_record_that_runs_past_its_directory_has_no_room_for_a_name() {
    // An entry that fills 1000 bytes, then a deleted one of 4096 in the last 24.
    let mut records = vec![0; 1024];
    records[0] = 2;
    records[4..6].copy_from_slice(&1000u16.to_le_bytes());
    records[1004..1006].copy_from_slice(&4096u16.to_le_bytes());
    let name = [b'n'; 255];
    records[6] = 255;
    records[8..263].copy_from_slice(&name);
    assert!(add_directory_entry(&mut records, 3, [b'm'; 255], 1).is_ok(), "the first has room");
    assert_eq!(add_directory_entry(&mut records, 4, [b'o'; 255], 1), Ok(528));
    assert_eq!(add_directory_entry(&mut records, 5, [b'p'; 255], 1), Err("Corrupt directory entry"));
}

#[test]
fn a_symlink_longer_than_its_block_is_an_error() {
    let (mut fs, _, _) = directory_fixture();
    let ino = fs.create_node(EXT2_ROOT_INO, "link", 0o120777, 0, 0, 0).unwrap();
    let mut link = fs.read_inode(ino).unwrap();
    link.i_block[0] = 30;
    link.i_blocks = 8;
    for (size, whole) in [(4096, true), (4097, false), (u32::MAX, false)] {
        link.i_size = size;
        fs.write_inode(ino, &link).unwrap();
        assert_eq!(fs.read_symlink_bytes(ino).is_ok(), whole, "{size}");
    }
}

/// Every way that gives blocks of a file back: a cut, the removal of its last
/// name, a rename over it, a preallocation that failed, and the end of a file
/// without a name. A map that names a block twice gives none back, and the call is
/// EIO: once the block that a cut kept went to another file, and once the rest of
/// the map stayed in use with no owner, and the call was a success. The last map
/// has three levels in which every pointer of a level names the same block: a
/// thousand million names on a disk of 512 blocks.
#[test]
fn a_map_that_names_a_block_twice_gives_no_block_back() {
    let damage: [fn(&mut Ext2Inode, &mut [u8]); 4] = [
        |inode, _| inode.i_block[1] = inode.i_block[0],
        // The last pointer of the block of pointers names the first block.
        |inode, disk| {
            let (at, first) = (inode.i_block[12] as usize * 4096, inode.i_block[0]);
            disk[at + 4..at + 8].copy_from_slice(&first.to_le_bytes());
        },
        |inode, _| inode.i_file_acl = inode.i_block[11],
        |inode, disk| {
            inode.i_block[14] = 100;
            for block in 100..103u32 {
                let at = block as usize * 4096;
                disk[at..at + 4096].chunks_exact_mut(4).for_each(|pointer| pointer.copy_from_slice(&(block + 1).to_le_bytes()));
            }
        },
    ];
    for (case, damage) in damage.iter().enumerate() {
        let (mut fs, data, _) = directory_fixture();
        let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
        fs.write_file_range(ino, 0, &[7; 14 * 4096]).unwrap();
        fs.create_node(EXT2_ROOT_INO, "other", 0o100644, 0, 0, 0).unwrap();
        let mut inode = fs.read_inode(ino).unwrap();
        damage(&mut inode, &mut data.lock().unwrap());
        fs.write_inode(ino, &inode).unwrap();
        fs.sync().unwrap();
        let was = data.lock().unwrap().clone();
        let refused = |result: Result<(), &'static str>, way: &str| {
            assert_eq!(result.map_err(|error| crate::ext2::errno::errno(error).0), Err(crate::syscall::errno::EIO), "{case}: {way}");
        };
        for keep in [0, 4096, 13 * 4096] {
            refused(fs.begin_resize_file_as(ino, keep, false).map(drop), "a cut");
        }
        refused(fs.unlink_in_dir(EXT2_ROOT_INO, "file"), "a removal");
        let root = fs.pin_inode(EXT2_ROOT_INO).unwrap();
        assert!(fs.rename(&root, "other", &root, "file", false).is_err(), "{case}: a rename");
        fs.sync().unwrap();
        assert!(*data.lock().unwrap() == was, "{case}: something changed");
        // A file that lost its name before the damage, as a mount finds it.
        inode.i_links_count = 0;
        fs.write_inode(ino, &inode).unwrap();
        assert!(fs.host_leaves(ino), "{case}: a file without a name");
        fs.sync().unwrap();
        assert_eq!(data.lock().unwrap()[3 * 4096..4 * 4096], was[3 * 4096..4 * 4096], "{case}: the bitmap");
        // The disk goes on.
        fs.unlink_in_dir(EXT2_ROOT_INO, "other").unwrap();
    }
}

/// 1 KiB blocks, each of them pointers to block 5.
struct Pointers;

impl BlockDevice for Pointers {
    fn read_block(&self, _: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        buf.chunks_exact_mut(4).for_each(|pointer| pointer.copy_from_slice(&5u32.to_le_bytes()));
        Ok(())
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { 2048 }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

#[test]
fn a_read_past_the_last_block_the_pointers_reach_is_an_error() {
    let (fs, _, _) = directory_fixture();
    let mut superblock = fs.superblock;
    superblock.s_log_block_size = 0;
    let mut inode = Ext2Inode::new_regular_file(0o644, 0, 0);
    // 2^43 bytes, so that the last read's block number needs 33 bits.
    inode.i_dir_acl = 1 << 11;
    let reached = (12 + 256 + 256 * 256 + 256 * 256 * 256) * 1024;
    // Pointers everywhere, and a file that is all hole.
    for pointer in [5, 0] {
        inode.i_block = [pointer; 15];
        let read = |offset| file::read_file_range(&Pointers, &inode, &superblock, offset, 1).map(|bytes| bytes.len());
        assert_eq!(read(reached - 1), Ok(1), "{pointer}");
        assert_eq!(read(reached), Err(BlockError::OutOfBounds), "{pointer}");
        assert_eq!(read(1 << 42), Err(BlockError::OutOfBounds), "{pointer}");
    }
}
