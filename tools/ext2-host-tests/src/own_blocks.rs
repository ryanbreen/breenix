//! Damage with the right checksums that would have a file use a block of the filesystem
//! itself: a bitmap that calls one free, and an inode that names one. The mount stops at
//! the first use, which is EIO, and the block stays as it is.
use crate::ext2::{errno::errno, file::get_block_num, Ext2Fs, EXT2_ROOT_INO};
use crate::ext4_images::{open_disk, run};
use crate::images::{disk, resize};
use crate::indexed::{e2fsprogs, folder, Disk};
use crate::syscall::errno::EIO;
use crate::written::{bytes, empty, KINDS};
use std::path::Path;

/// A disk whose blocks are all in use, with a file, a folder, and blocks of each kind
/// that are the filesystem's own.
fn full(folder: &Path, options: &[&str], size: &str) -> (Vec<u8>, usize, Vec<(&'static str, u32)>) {
    let disk = disk(empty(folder, options, size));
    let mut fs = open_disk(&disk, false).unwrap();
    let block = fs.superblock.block_size();
    let file = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(file, 0, &vec![1; 20 * block]).unwrap();
    let small = fs.create_node(EXT2_ROOT_INO, "small", 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(small, 0, &vec![1; block]).unwrap();
    fs.create_directory_in(EXT2_ROOT_INO, "folder", 0o755, 0, 0).unwrap();
    for number in 0.. {
        let ino = fs.create_node(EXT2_ROOT_INO, &format!("filler {number}"), 0o100644, 0, 0, 0).unwrap();
        if crate::images::write(&mut fs, ino, 0, &vec![2; 1 << 23]) == 0 { break }
    }
    assert_eq!(fs.statfs().free_blocks, 0);
    let (sb, last) = (fs.superblock, fs.block_groups[fs.block_groups.len() - 1]);
    let mut own = vec![
        ("inodes", last.bg_inode_table + 1), ("bitmap of blocks", last.bg_block_bitmap), ("bitmap of inodes", last.bg_inode_bitmap),
        ("descriptors", sb.s_first_data_block + 1),
    ];
    if fs.block_groups.len() > 1 { own.push(("copy of the superblock", sb.s_first_data_block + sb.s_blocks_per_group)); }
    if fs.device.has_log() {
        let journal = fs.read_inode(8).unwrap();
        own.push(("journal", get_block_num(fs.device.as_ref(), &journal, &sb, 70).unwrap().unwrap()));
    }
    if let Some(ino) = orphans_of(&bytes(&disk)) {
        let orphans = fs.read_inode(ino).unwrap();
        own.push(("file for orphans", get_block_num(fs.device.as_ref(), &orphans, &sb, 1).unwrap().unwrap()));
    }
    fs.host_unmount().unwrap();
    (bytes(&disk), block, own)
}

/// The inode of the file for orphans, if the disk with this superblock has one.
pub fn orphans_of(disk: &[u8]) -> Option<u32> {
    let word = |at: usize| u32::from_le_bytes(disk[1024 + at..][..4].try_into().unwrap());
    (word(0x5c) & 0x1000 != 0).then(|| word(0x280))
}

fn debugfs(folder: &Path, image: &[u8], commands: &[String]) -> Disk {
    let (path, list) = (folder.join("damaged"), folder.join("damage"));
    std::fs::write(&path, image).unwrap();
    std::fs::write(&list, commands.join("\n") + "\n").unwrap();
    run("debugfs", &["-w", "-f", list.to_str().unwrap(), path.to_str().unwrap()]);
    disk(std::fs::read(&path).unwrap())
}

fn kinds() -> impl Iterator<Item = (&'static str, &'static [&'static str], &'static str)> {
    KINDS.into_iter().filter(|(name, ..)| ["groups", "extents, checksums", "journal", "journal, large blocks", "journal, pointers", "journal, small groups"].contains(name))
}

/// `change` is EIO, stops the mount, and leaves `own` as it is, and in use. Damage that
/// is found before that by another check, as `is_found` allows, needs no more.
fn refuses(disk: &Disk, block: usize, own: u32, in_use: bool, is_found: bool, what: &str, change: impl FnOnce(&mut Ext2Fs) -> Result<(), &'static str>) {
    let place = own as usize * block..(own as usize + 1) * block;
    let mut fs = open_disk(disk, false).unwrap();
    assert!(!fs.is_read_only(), "{what}");
    let before = bytes(disk);
    let changed = change(&mut fs);
    if !is_found || changed.is_err() {
        let error = changed.expect_err(what);
        assert_eq!(errno(error).0, EIO, "{what}: {error}");
    }
    if !is_found {
        assert!(fs.check_written().is_err(), "{what}: the mount goes on");
        assert_eq!(fs.ensure_writable(), Err("Read-only filesystem"), "{what}");
    }
    let _ = fs.sync();
    let _ = fs.host_unmount();
    // The journal and the counts change with each mount.
    if in_use {
        let path = std::env::temp_dir().join(format!("ext2-own-{}", std::process::id()));
        std::fs::write(&path, bytes(disk)).unwrap();
        let said = e2fsprogs("debugfs", &["-R", &format!("testb {own}"), path.to_str().unwrap()]).1;
        std::fs::remove_file(&path).unwrap();
        assert!(said.contains("marked in use"), "{what}: {said}");
    }
    let now = bytes(disk);
    let differs = place.clone().filter(|at| before[*at] != now[*at]).count();
    assert!(differs <= 64, "{what}: {differs} bytes of the block are others");
}

#[test]
fn a_block_of_the_filesystem_is_never_given_out() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("own-given-out");
    for (name, options, size) in kinds() {
        let (made, block, all) = full(&folder, options, size);
        for (kind, own) in all {
            let each = u32::from_le_bytes(made[1024 + 32..][..4].try_into().unwrap());
            let group = (own - u32::from(block == 1024)) / each;
            let damaged = debugfs(&folder, &made, &[
                format!("freeb {own}"), format!("set_bg {group} free_blocks_count 1"), format!("set_bg {group} checksum calc"),
            ]);
            let start = bytes(&damaged);
            type Change = fn(&mut Ext2Fs, usize) -> Result<(), &'static str>;
            let changes: [(&str, Change); 4] = [
                ("write", |fs, block| {
                    let ino = fs.resolve_path("/small").unwrap();
                    fs.write_file_range(ino, block as u64, &vec![9; block]).map(|_| ())
                }),
                ("pointers", |fs, block| {
                    let ino = fs.resolve_path("/small").unwrap();
                    fs.write_file_range(ino, 40 * block as u64, &[9]).map(|_| ())
                }),
                ("mkdir", |fs, _| fs.create_directory_in(EXT2_ROOT_INO, "new", 0o755, 0, 0).map(|_| ())),
                ("symlink", |fs, _| fs.create_symlink_in(&"x".repeat(300), EXT2_ROOT_INO, "link", 0, 0)),
            ];
            for (change, act) in changes {
                let disk = disk(start.clone());
                refuses(&disk, block, own, false, false, &format!("{name}, {kind}, {change}"), |fs| act(fs, block));
            }
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_file_never_writes_or_frees_a_block_of_the_filesystem() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("own-named");
    for (name, options, size) in kinds() {
        let (made, block, all) = full(&folder, options, size);
        for (kind, own) in all {
            // The one block of the file, and in the older form also the one with pointers.
            let extents = !options.iter().any(|option| option.contains("^extent"));
            let mut names = vec![("a block", if extents { "small> block[5]" } else { "small> block[0]" })];
            if !extents { names.push(("pointers", "small> block[12]")); }
            for (what, place) in names {
                let damaged = debugfs(&folder, &made, &[format!("sif {} {own}", place.replace("small>", "small"))]);
                let start = bytes(&damaged);
                type Change = fn(&mut Ext2Fs, u32, usize) -> Result<(), &'static str>;
                let mut changes: Vec<(&str, Change)> = vec![
                    ("remove", |fs, ino, _| {
                        fs.unlink_in_dir(EXT2_ROOT_INO, "small").unwrap();
                        fs.host_reclaim(ino);
                        fs.check_written()
                    }),
                    ("truncate", |fs, ino, _| resize(fs, ino, 0)),
                ];
                if what == "a block" {
                    changes.push(("write", |fs, ino, block| fs.write_file_range(ino, 0, &vec![9; block]).map(|_| ())));
                    changes.push(("a byte", |fs, ino, _| fs.write_file_range(ino, 5, &[9]).map(|_| ())));
                    changes.push(("shorten", |fs, ino, _| resize(fs, ino, 100)));
                }
                for (change, act) in changes {
                    let disk = disk(start.clone());
                    refuses(&disk, block, own, true, what == "pointers", &format!("{name}, {kind} as {what}, {change}"), |fs| {
                        let ino = fs.resolve_path("/small").unwrap();
                        act(fs, ino, block)
                    });
                }
            }
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}
