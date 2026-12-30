//! The map of the filesystem's own blocks has just what e2fsprogs names, on each form
//! of a disk, and also on one that Linux made larger while it was mounted. Linux puts
//! the new descriptors of such a disk where META_BG has them, and those that were there
//! stay behind the superblock and its copies.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{Ext2Fs, EXT2_ROOT_INO};
use crate::ext4_images::run;
use crate::images::{disk, resize, write};
use crate::indexed::{e2fsprogs, folder};
use crate::own_blocks::orphans_of;
use crate::written::{bytes, empty, Both, KINDS};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// A disk in a file, of which most can be holes.
struct Image(File);

impl BlockDevice for Image {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> { self.read_blocks(block, 1, buf) }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> { self.write_blocks(block, 1, buf) }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_exact_at(&mut buf[..count * 512], start * 512).map_err(|_| BlockError::OutOfBounds)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.0.write_all_at(&buf[..count * 512], start * 512).map_err(|_| BlockError::IoError)
    }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.0.metadata().unwrap().len() / 512 }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn open(path: &Path) -> Ext2Fs {
    let file = File::options().read(true).write(true).open(path).unwrap();
    let fs = Ext2Fs::host_open(Box::new(Image(file)), false).unwrap();
    assert!(!fs.is_read_only(), "{path:?}");
    fs
}

fn debugfs(path: &Path, command: &str) -> String {
    e2fsprogs("debugfs", &["-R", command, path.to_str().unwrap()]).1
}

fn is_clean(path: &Path, what: &str) {
    let (status, said) = e2fsprogs("e2fsck", &["-fn", path.to_str().unwrap()]);
    assert_eq!(status, 0, "{what}: {said}");
}

/// `4-6` or `4`.
fn range(text: &str) -> std::ops::RangeInclusive<u32> {
    let (from, end) = text.split_once('-').unwrap_or((text, text));
    from.parse().unwrap()..=end.parse().unwrap()
}

/// What dumpe2fs names in the groups, the copies of the superblock among them, and the
/// free blocks.
fn named(path: &Path) -> [BTreeSet<u32>; 3] {
    let (status, said) = e2fsprogs("dumpe2fs", &[path.to_str().unwrap()]);
    assert_eq!(status, 0, "{said}");
    let [mut own, mut copies, mut free] = [const { BTreeSet::new() }; 3];
    for line in said.lines().skip_while(|line| !line.starts_with("Group 0:")) {
        if let Some(line) = line.strip_prefix("  Free blocks: ") {
            free.extend(line.split(", ").filter(|part| !part.is_empty()).flat_map(range));
            continue;
        }
        for (what, place) in line.split(", ").filter_map(|part| part.split_once(" at ")) {
            let blocks = range(place.split(' ').next().unwrap());
            if what.ends_with("superblock") { copies.extend(blocks.clone()); }
            own.extend(blocks);
        }
    }
    [own, copies, free]
}

/// The map of a mount is what dumpe2fs names, with the blocks of the journal and of the
/// file for orphans. No other file has one of these blocks, and none is free.
fn has_the_right_map(path: &Path, what: &str) {
    let [mut own, _, free] = named(path);
    let list = own.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
    for line in debugfs(path, &format!("icheck {list}")).lines() {
        if let Some((block, ino)) = line.split_once('\t').filter(|(block, _)| *block != "Block") {
            // The inode with the room for more descriptors.
            assert!(["<block not found>", "7"].contains(&ino), "{what}: inode {ino} has block {block}");
        }
    }
    let mut first = [0; 2048];
    File::open(path).unwrap().read_exact_at(&mut first, 0).unwrap();
    for ino in [Some(8), orphans_of(&first)].into_iter().flatten() {
        own.extend(debugfs(path, &format!("blocks <{ino}>")).split_whitespace().filter_map(|block| block.parse::<u32>().ok()));
    }
    // Each block of the map that is asked for stops the mount, so it is that of a copy.
    let copy = path.with_extension("copy");
    std::fs::copy(path, &copy).unwrap();
    let fs = open(&copy);
    let each = fs.superblock.block_size() / 512;
    own.extend(0..fs.superblock.s_first_data_block);
    let map: BTreeSet<u32> = (0..fs.superblock.s_blocks_count).filter(|block| fs.device.check_place(u64::from(*block) * each as u64, each).is_err()).collect();
    let (more, less) = (map.difference(&own).collect::<Vec<_>>(), own.difference(&map).collect::<Vec<_>>());
    assert!(more.is_empty() && less.is_empty(), "{what}: the map has {more:?} more, and lacks {less:?}");
    let free: Vec<_> = map.intersection(&free).collect();
    assert!(free.is_empty(), "{what}: {free:?} are free");
    println!("{what}: {} blocks", map.len());
    drop(fs);
    std::fs::remove_file(copy).unwrap();
}

#[test]
fn the_map_is_what_e2fsprogs_names() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("own-map");
    let more: [(&str, &[&str], &str); 7] = [
        ("ext2", &["-t", "ext2", "-b", "1024"], "20M"),
        ("ext3", &["-t", "ext3"], "20M"),
        ("ext3, a file for orphans", &["-t", "ext3", "-b", "1024", "-O", "orphan_file"], "20M"),
        ("ext4", &["-t", "ext4", "-J", "size=4"], "64M"),
        ("copies in two groups", &["-t", "ext4", "-b", "1024", "-g", "1024", "-J", "size=1", "-O", "^resize_inode,sparse_super2"], "20M"),
        ("copies in two groups, spread", &["-t", "ext4", "-b", "1024", "-g", "256", "-J", "size=1", "-O", "meta_bg,^resize_inode,sparse_super2"], "20M"),
        ("a copy in each group", &["-t", "ext4", "-b", "1024", "-g", "1024", "-J", "size=1", "-O", "^sparse_super,^resize_inode"], "20M"),
    ];
    for (name, options, size) in KINDS.into_iter().chain(more) {
        let disk = disk(empty(&folder, options, size));
        let tree = folder.join(name);
        std::fs::create_dir(&tree).unwrap();
        let mut both = Both::new(&disk, tree, 1);
        for _ in 0..60 {
            both.step();
        }
        both.fs.host_unmount().unwrap();
        let image = folder.join("image");
        std::fs::write(&image, bytes(&disk)).unwrap();
        has_the_right_map(&image, name);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Files until the disk is full, as those of ../linux/grown.sh: a large one of zeros,
/// and a small one of its number.
fn fill(fs: &mut Ext2Fs, from: usize) {
    for number in from.. {
        for (name, content) in [("large", vec![0; 100_000]), ("small", vec![(number % 251 + 1) as u8; 9000])] {
            match fs.create_node(EXT2_ROOT_INO, format!("{name} {number}"), 0o100644, 0, 0, 0) {
                Ok(ino) if write(fs, ino, 0, &content) == content.len() => {}
                Ok(_) | Err("No free blocks available") => {
                    assert_eq!(fs.statfs().free_blocks, 0, "a group is passed over");
                    return;
                }
                Err(error) => panic!("{error}"),
            }
        }
    }
}

/// The parts of a file as debugfs tells them: the first block of each in the file and
/// on the disk, and how many.
fn parts(path: &Path, ino: u32) -> Vec<(u32, u32, u32)> {
    let said = debugfs(path, &format!("stat <{ino}>"));
    let list = said.split("EXTENTS:\n").nth(1).and_then(|list| list.lines().next()).unwrap_or("");
    // Blocks of the tree are `(ETB0):7`, and reserved ones `(0-3[u]):8-11`.
    list.split(", ").filter(|part| !part.is_empty() && !part.starts_with("(ETB")).map(|part| {
        let (at, place) = part.strip_prefix('(').unwrap().split_once("):").unwrap();
        let (at, place) = (range(at.trim_end_matches("[u]")), range(place));
        (*at.start(), *place.start(), place.end() - place.start() + 1)
    }).collect()
}

/// All that a disk with descriptors in both places is for: files that lie right behind a
/// copy of the superblock too are read, written again, made shorter, and removed, and
/// their room is used again.
fn is_used(path: &Path, what: &str) {
    let mut fs = open(path);
    if fs.resolve_path("/small 0").is_err() {
        fill(&mut fs, 0);
    }
    fs.host_unmount().unwrap();
    drop(fs);
    is_clean(path, what);
    has_the_right_map(path, what);

    let [own, copies, _] = named(path);
    let behind: Vec<u32> = copies.iter().map(|copy| copy + 1).filter(|block| !own.contains(block)).collect();
    let list = behind.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
    let said = debugfs(path, &format!("icheck {list}"));
    let holders: Vec<u32> = said.lines().filter_map(|line| line.split_once('\t')?.1.parse().ok()).collect();
    assert!(holders.len() == behind.len() && holders.len() >= 2 && holders[0] != holders[1], "{what}: {said}");

    let mut fs = open(path);
    let (block, each, first) = (fs.superblock.block_size(), fs.superblock.s_blocks_per_group, fs.superblock.s_first_data_block);
    let mut files = Vec::new();
    for number in 0.. {
        let found = ["large", "small"].map(|kind| fs.resolve_path(&format!("/{kind} {number}")));
        if found.iter().all(Result::is_err) { break }
        for (kind, ino) in ["large", "small"].into_iter().zip(found) {
            if let Ok(ino) = ino { files.push((format!("{kind} {number}"), ino, if kind == "small" { (number % 251 + 1) as u8 } else { 0 })); }
        }
    }
    let mut taken_behind = 0;
    for (name, ino, byte) in &files {
        let inode = fs.read_inode(*ino).unwrap();
        for at in (0..inode.size()).step_by(1 << 22) {
            let part = fs.read_file_range(&inode, at, 1 << 22).unwrap();
            assert!(part.iter().all(|found| found == byte), "{what}: {name} at {at}");
        }
        // Again at its start, and where it goes on at the start of a group.
        for (at, place, count) in parts(path, *ino) {
            let starts = (0..count).filter(|index| *index == 0 || (place + index - first) % each < 4);
            for index in starts {
                let offset = u64::from(at + index) * block as u64;
                let length = block.min((inode.size() - offset) as usize);
                assert_eq!(write(&mut fs, *ino, offset as usize, &vec![0xa5; length]), length, "{what}: {name} at {offset}");
                assert!(fs.read_file_range(&fs.read_inode(*ino).unwrap(), offset, length).unwrap().iter().all(|byte| *byte == 0xa5));
                taken_behind += usize::from(behind.contains(&(place + index)));
            }
        }
    }
    assert_eq!(taken_behind, behind.len(), "{what}");
    fs.sync().unwrap();
    for (index, (name, ino, _)) in files.iter().enumerate() {
        let is_cut = holders.iter().position(|holder| holder == ino).unwrap_or(index) % 2 == 0;
        if is_cut {
            resize(&mut fs, *ino, 5000).unwrap();
        } else {
            fs.unlink_in_dir(EXT2_ROOT_INO, name).unwrap();
            fs.host_reclaim(*ino);
        }
    }
    assert!(fs.check_written().is_ok(), "{what}");
    fs.host_unmount().unwrap();
    drop(fs);
    is_clean(path, what);
    if std::fs::metadata(path).unwrap().len() < 1 << 30 {
        let mut fs = open(path);
        fill(&mut fs, files.len());
        fs.host_unmount().unwrap();
        drop(fs);
        is_clean(path, what);
    }
    has_the_right_map(path, what);
    println!("{what}: {} files, {} blocks behind a copy", files.len(), behind.len());
}

/// e2fsck makes the same of a disk whose descriptors are all spread, if its superblock
/// says that the first of them are together.
#[test]
fn a_disk_with_descriptors_in_both_places_is_used() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("grown");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext4", "-b", "1024", "-g", "256", "-N", "896", "-O", "meta_bg,^resize_inode", path, "14M"]);
    run("debugfs", &["-w", "-R", "ssv first_meta_bg 1", path]);
    let (status, said) = e2fsprogs("e2fsck", &["-fy", path]);
    assert_eq!(status, 1, "{said}");
    is_used(&image, "descriptors in both places");
    std::fs::remove_dir_all(folder).unwrap();
}

/// The disks of ../linux/grown.sh. `EXT4_GROWN=FOLDER cargo test linux_grown -- --ignored`.
#[test]
#[ignore = "reads disks that a Linux made larger"]
fn linux_grown() {
    crate::time::UNIX_TIME.set(1_798_100_000);
    let from = PathBuf::from(std::env::var("EXT4_GROWN").expect("the folder with the disks"));
    let folder = folder("linux-grown");
    for name in ["small", "empty", "room", "large"] {
        run("tar", &["-xf", from.join(format!("{name}.tar")).to_str().unwrap(), "-C", folder.to_str().unwrap()]);
        let image = folder.join(format!("{name}.img"));
        is_used(&image, name);
        std::fs::remove_file(image).unwrap();
    }
    std::fs::remove_dir_all(folder).unwrap();
}
