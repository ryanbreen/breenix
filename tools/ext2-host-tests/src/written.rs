//! Disks of ext4 that are written: a tree is changed on the disk and on the host
//! alike, e2fsck finds nothing wrong with the disk, and both are equal then.
use crate::attrs::posix_acl::Acl;
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use crate::damage::{damage, Random};
use crate::ext2::{mapped_io::{DataFile, PinnedDevice, MOUNT}, Access, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock, HostDevice, EXT2_ROOT_INO};
use crate::ext4_images::{compare, open_disk, run};
use crate::images::{disk, image_of, mix, use_all, write};
use crate::indexed::{e2fsprogs, folder, Disk};
use std::path::{Path, PathBuf};

/// Options of mke2fs for each format that is written, and the size of the disk.
pub const KINDS: [(&str, &[&str], &str); 23] = [
    ("inodes", &["-t", "ext2", "-b", "1024", "-I", "256", "-N", "128", "-O", "huge_file,dir_nlink,extra_isize"], "3M"),
    ("groups", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg"], "3M"),
    // Many small groups, whose bitmaps are not all in the first.
    ("small groups", &["-t", "ext4", "-b", "1024", "-g", "512", "-G", "4", "-N", "256", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg,^resize_inode"], "3M"),
    ("scattered groups", &["-t", "ext4", "-b", "1024", "-g", "1024", "-N", "256", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg,^flex_bg"], "4M"),
    ("64 bits", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal,^metadata_csum,uninit_bg"], "3M"),
    ("64 bits, small groups", &["-t", "ext4", "-b", "1024", "-g", "256", "-N", "256", "-O", "^has_journal,^metadata_csum,uninit_bg,meta_bg,^resize_inode"], "3M"),
    ("64 bits, large blocks", &["-t", "ext4", "-b", "4096", "-N", "128", "-O", "^has_journal,^metadata_csum,^uninit_bg"], "4M"),
    // What mkfs.ext4 makes but for the journal, the extents, and, in the first, 64 bits.
    ("checksums", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal,^extent,^64bit"], "3M"),
    ("checksums, small inodes", &["-t", "ext4", "-b", "2048", "-I", "128", "-N", "128", "-O", "^has_journal,^extent,^64bit,^metadata_csum_seed,^extra_isize"], "3M"),
    ("checksums, 64 bits", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal"], "3M"),
    ("checksums, 64 bits, large blocks", &["-t", "ext4", "-b", "4096", "-N", "128", "-O", "^has_journal"], "3M"),
    ("checksums, 64 bits, small groups", &["-t", "ext4", "-b", "1024", "-g", "256", "-N", "256", "-O", "^has_journal,meta_bg,^resize_inode"], "3M"),
    ("large inodes", &["-t", "ext2", "-b", "4096", "-I", "512", "-N", "128", "-O", "huge_file,dir_nlink,extra_isize"], "3M"),
    ("extents", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "extent,^has_journal,^64bit,^metadata_csum,uninit_bg"], "3M"),
    ("extents, checksums", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "extent,^has_journal"], "3M"),
    ("extents, large blocks", &["-t", "ext4", "-b", "4096", "-N", "128", "-O", "extent,^has_journal"], "4M"),
    ("extents, small groups", &["-t", "ext4", "-b", "1024", "-g", "256", "-N", "256", "-O", "extent,^has_journal,meta_bg,^resize_inode"], "3M"),
    // All that mkfs.ext4 makes.
    ("journal", &["-t", "ext4", "-b", "1024", "-N", "128", "-J", "size=1"], "4M"),
    ("journal, large blocks", &["-t", "ext4", "-b", "4096", "-N", "128", "-J", "size=4"], "9M"),
    ("journal, no checksums", &["-t", "ext4", "-b", "1024", "-N", "128", "-J", "size=1", "-O", "^metadata_csum,uninit_bg,^orphan_file"], "4M"),
    ("journal, 32 bits", &["-t", "ext4", "-b", "2048", "-N", "128", "-J", "size=2", "-O", "^64bit,^metadata_csum,uninit_bg"], "5M"),
    ("journal, pointers", &["-t", "ext4", "-b", "1024", "-N", "128", "-J", "size=1", "-O", "^extent,^64bit"], "4M"),
    ("journal, small groups", &["-t", "ext4", "-b", "1024", "-g", "1024", "-N", "256", "-J", "size=1", "-O", "^flex_bg,^resize_inode"], "5M"),
];

pub fn bytes(disk: &Disk) -> Vec<u8> {
    disk.bytes.lock().unwrap().clone()
}

/// What e2fsck finds of the disk. It does not like 64 bits without extents, so it
/// gets such a disk with that feature, which allows files without them. A disk whose
/// journal has something is replayed first, by it and by us.
pub fn assert_clean(folder: &Path, disk: &Disk, what: &str) {
    let now = folder.join("now");
    if Ext2Superblock::read_from(disk).unwrap().needs_replay() {
        assert_recovers(&now, &bytes(disk), what);
        return;
    }
    std::fs::write(&now, bytes(disk)).unwrap();
    if { Ext2Superblock::read_from(disk).unwrap().s_feature_incompat } & 0x80 != 0 {
        e2fsprogs("debugfs", &["-w", "-R", "feature extent", now.to_str().unwrap()]);
    }
    let (status, said) = e2fsprogs("e2fsck", &["-fn", now.to_str().unwrap()]);
    assert_eq!(status, 0, "{what}: {said}");
}

/// What a loss of power left is whole after a replay, e2fsck's and ours.
pub fn assert_recovers(image: &Path, bytes_of: &[u8], what: &str) -> Disk {
    let path = image.to_str().unwrap();
    std::fs::write(image, bytes_of).unwrap();
    // Without -f it replays, ends the files without a name, and looks at no more.
    let (status, said) = e2fsprogs("e2fsck", &["-p", path]);
    assert!(status <= 1, "{what}, replayed by e2fsck: {said}");
    let (status, said) = e2fsprogs("e2fsck", &["-fn", path]);
    assert_eq!(status, 0, "{what}, replayed by e2fsck: {said}");
    let ours = disk(bytes_of.to_vec());
    let mut fs = open_disk(&ours, false).unwrap();
    assert!(!fs.is_read_only(), "{what}");
    fs.host_unmount().unwrap();
    drop(fs);
    assert!(!Ext2Superblock::read_from(&ours).unwrap().needs_replay(), "{what}");
    std::fs::write(image, bytes(&ours)).unwrap();
    let (status, said) = e2fsprogs("e2fsck", &["-fn", path]);
    assert_eq!(status, 0, "{what}, replayed by us: {said}");
    ours
}

/// An empty filesystem. mke2fs makes none of 64 bits without extents, so both
/// folders of one that has them get blocks in the older form, and the feature goes.
pub fn empty(folder: &Path, options: &[&str], size: &str) -> Vec<u8> {
    let image = folder.join("empty");
    let path = image.to_str().unwrap();
    let _ = std::fs::remove_file(&image);
    run("mke2fs", &[&["-q", "-F"], options, &[path, size]].concat());
    if !has_extents(options) {
        return std::fs::read(&image).unwrap();
    }
    let mut commands = Vec::new();
    for ino in [2, 11] {
        let block = |index| {
            let said = e2fsprogs("debugfs", &["-R", &format!("bmap <{ino}> {index}"), path]).1;
            said.lines().find_map(|line| line.parse::<u32>().ok()).unwrap()
        };
        commands.extend((0..15).map(|index| format!("sif <{ino}> block[{index}] {}", if index < 12 { block(index) } else { 0 })));
        commands.push(format!("sif <{ino}> flags 0"));
    }
    commands.push("feature -extent".into());
    std::fs::write(folder.join("commands"), commands.join("\n") + "\n").unwrap();
    run("debugfs", &["-w", "-f", folder.join("commands").to_str().unwrap(), path]);
    std::fs::read(&image).unwrap()
}

/// Whether mke2fs makes its folders with extents, though the disk is to have none.
fn has_extents(options: &[&str]) -> bool {
    options.contains(&"ext4") && !options.contains(&"-J") && !options.iter().any(|option| option.contains("^extent") || option.starts_with("extent,"))
}

/// A tree on the disk and its equal on the host.
pub struct Both {
    pub fs: Ext2Fs,
    pub tree: PathBuf,
    random: Random,
    folders: Vec<String>,
    files: Vec<String>,
    next: usize,
}

impl Both {
    pub fn new(disk: &Disk, tree: PathBuf, seed: u64) -> Self {
        let fs = open_disk(disk, false).unwrap();
        assert_eq!(fs.superblock.access(), Access::Write);
        Self { fs, tree, random: Random::new(seed), folders: vec![String::new()], files: Vec::new(), next: 0 }
    }

    /// With what is in the tree already.
    pub fn with_all(mut self) -> Self {
        let mut at = 0;
        while at < self.folders.len() {
            let folder = self.folders[at].clone();
            for entry in std::fs::read_dir(format!("{}{folder}", self.tree.display())).unwrap().map(Result::unwrap) {
                let path = format!("{folder}/{}", entry.file_name().into_string().unwrap());
                let kind = entry.file_type().unwrap();
                if kind.is_dir() { self.folders.push(path) } else if kind.is_file() { self.files.push(path) }
            }
            at += 1;
        }
        self.files.sort();
        self.folders.sort();
        self.next = 1 << 20;
        self
    }

    fn ino(&self, path: &str) -> u32 {
        // Not `resolve_path`, which follows a link.
        path.split('/').filter(|name| !name.is_empty()).fold(EXT2_ROOT_INO, |ino, name| {
            self.fs.lookup_in_dir(&self.fs.read_inode(ino).unwrap(), name).unwrap().unwrap_or_else(|| panic!("no {name} of {path}"))
        })
    }

    fn pick(random: &mut Random, list: &[String]) -> Option<usize> {
        (!list.is_empty()).then(|| random.below(list.len()))
    }

    fn name(&mut self) -> String {
        self.next += 1;
        format!("{} {}", ["n", "a longer name", "the longest name of all that are given to a file in this test"][self.random.below(3)], self.next)
    }

    fn unlink(&mut self, dir: u32, path: &str) {
        let ino = self.ino(path);
        self.fs.unlink_in_dir(dir, path.rsplit('/').next().unwrap()).unwrap();
        if self.fs.read_inode(ino).unwrap().i_links_count == 0 {
            self.fs.host_reclaim(ino);
        }
    }

    pub fn step(&mut self) {
        let into = self.folders[self.random.below(self.folders.len())].clone();
        let (dir, name) = (self.ino(&into), self.name());
        let new = format!("{into}/{name}");
        // The host has no longer paths.
        let longest = self.folders.iter().chain(&self.files).map(String::len).max().unwrap();
        if new.len() + longest > 800 { return }
        let host = |path: &str| PathBuf::from(format!("{}{path}", self.tree.display()));
        let above = |path: &str| path.rsplit_once('/').unwrap().0.to_string();
        match self.random.below(13) {
            0 | 1 if self.next > 1 << 20 || self.folders.len() < 60 => {
                let ino = self.fs.create_directory_in(dir, &name, 0o755, 0, 0).unwrap();
                if self.random.below(3) == 0 {
                    self.fs.inherit(ino, &list(), 0o755).unwrap();
                }
                std::fs::create_dir(host(&new)).unwrap();
                self.folders.push(new);
            }
            2..=5 => {
                let ino = self.fs.create_node(dir, &name, 0o100644, 0, 0, 0).unwrap();
                let (at, length) = (self.random.below(3) * 17_000, self.random.below(40_000));
                let content = [vec![0; at], self.random.bytes(length)].concat();
                assert_eq!(write(&mut self.fs, ino, at, &content[at..]), length);
                std::fs::write(host(&new), if length == 0 { &[] } else { &content[..] }).unwrap();
                self.files.push(new);
            }
            6 => {
                // The mode that the host gives one.
                let mode = if cfg!(target_os = "macos") { 0o755 } else { 0o777 };
                let target = "to/".repeat(1 + self.random.below(60));
                let ino = self.fs.create_symlink_node_in(target.as_bytes(), dir, name.as_bytes(), mode, 0, 0).unwrap();
                assert_eq!(self.fs.read_symlink_bytes(ino).unwrap(), target.as_bytes());
                std::os::unix::fs::symlink(&target, host(&new)).unwrap();
            }
            7 => {
                let Some(at) = Self::pick(&mut self.random, &self.files) else { return };
                self.fs.link_in_dir(self.ino(&self.files[at]), dir, &name).unwrap();
                std::fs::hard_link(host(&self.files[at]), host(&new)).unwrap();
                self.files.push(new);
            }
            12 => {
                let Some(at) = Self::pick(&mut self.random, &self.files) else { return };
                let ino = self.ino(&self.files[at]);
                let mut inode = self.fs.read_inode(ino).unwrap();
                let (was, mode) = (u32::from(inode.i_mode) & 0o777, [0o644, 0o600, 0o664, 0o755][self.random.below(4)]);
                self.fs.change_access(ino, mode, was).unwrap();
                // Its attributes can be in another block now.
                inode = self.fs.read_inode(ino).unwrap();
                inode.i_mode = 0o100000 | mode as u16;
                self.fs.write_inode(ino, &inode).unwrap();
                std::fs::set_permissions(host(&self.files[at]), std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
            }
            8 | 9 => {
                let Some(at) = Self::pick(&mut self.random, &self.files) else { return };
                let path = self.files.swap_remove(at);
                let from = self.ino(&above(&path));
                if self.random.below(2) == 0 {
                    std::fs::remove_file(host(&path)).unwrap();
                    self.unlink(from, &path);
                } else {
                    std::fs::rename(host(&path), host(&new)).unwrap();
                    self.rename(&path, &into, &name);
                    self.files.push(new);
                }
            }
            10 => {
                // A folder with all in it goes to another place, unless that is below it.
                let at = self.random.below(self.folders.len());
                let old = self.folders[at].clone();
                if old.is_empty() || format!("{into}/").starts_with(&format!("{old}/")) { return }
                std::fs::rename(host(&old), host(&new)).unwrap();
                self.rename(&old, &into, &name);
                for path in self.folders.iter_mut().chain(&mut self.files) {
                    if path == &old || path.starts_with(&format!("{old}/")) {
                        *path = format!("{new}{}", &path[old.len()..]);
                    }
                }
            }
            _ => {
                let at = self.random.below(self.folders.len());
                let path = self.folders[at].clone();
                if path.is_empty() || std::fs::remove_dir(host(&path)).is_err() { return }
                let (ino, dir) = (self.ino(&path), self.ino(&above(&path)));
                self.fs.remove_directory_in(dir, path.rsplit('/').next().unwrap()).unwrap();
                self.fs.host_reclaim(ino);
                self.folders.swap_remove(at);
            }
        }
    }

    fn rename(&mut self, path: &str, into: &str, name: &str) {
        let (above, old) = path.rsplit_once('/').unwrap();
        let (from, to) = (self.fs.pin_inode(self.ino(above)).unwrap(), self.fs.pin_inode(self.ino(into)).unwrap());
        self.fs.rename(&from, old, &to, name, false).unwrap_or_else(|_| panic!("{path} to {into}/{name}"));
    }
}

/// Rights for one more user.
fn list() -> Acl {
    let entries = [(1u16, 7u16, u32::MAX), (2, 5, 1000), (4, 5, u32::MAX), (16, 7, u32::MAX), (32, 5, u32::MAX)];
    let bytes = entries.iter().flat_map(|(tag, rights, id)| [&tag.to_le_bytes()[..], &rights.to_le_bytes(), &id.to_le_bytes()].concat());
    Acl::parse(&2u32.to_le_bytes().into_iter().chain(bytes).collect::<Vec<_>>()).unwrap().unwrap()
}

fn keep(folder: &Path, name: &str, disk: &Disk, tree: &Path) {
    std::fs::write(folder.join(format!("{name}.img")), bytes(disk)).unwrap();
    let archive = folder.join(format!("{name}.tar"));
    run("tar", &["--no-mac-metadata", "-cf", archive.to_str().unwrap(), "-C", tree.to_str().unwrap(), "."]);
}

/// `EXT4_SEED=NUMBER` makes other trees.
fn seed_of(kind: usize) -> u64 {
    kind as u64 + 1000 * std::env::var("EXT4_SEED").map_or(0, |seed| seed.parse::<u64>().unwrap())
}

/// The disks of ../linux/turns.py, after a Linux changed them: they are read, and
/// changed once more. `EXT4_WRITTEN=FOLDER cargo test linux_turns -- --ignored`.
#[test]
#[ignore = "reads disks that a Linux wrote"]
fn linux_turns() {
    crate::time::UNIX_TIME.set(1_798_100_000);
    let from = PathBuf::from(std::env::var("EXT4_WRITTEN").expect("the folder with the disks"));
    let folder = folder("turns");
    for (seed, (name, ..)) in KINDS.into_iter().enumerate() {
        let tree = folder.join(name);
        std::fs::create_dir(&tree).unwrap();
        run("tar", &["-xpf", from.join(format!("{name}.tar")).to_str().unwrap(), "-C", tree.to_str().unwrap()]);
        let disk = disk(std::fs::read(from.join(format!("{name}.img"))).unwrap());
        let count = compare(&open_disk(&disk, false).unwrap(), EXT2_ROOT_INO, &tree, true);
        let mut both = Both::new(&disk, tree.clone(), 100 + seed_of(seed)).with_all();
        for _ in 0..500 {
            both.step();
        }
        both.fs.host_unmount().unwrap();
        assert_clean(&folder, &disk, name);
        compare(&both.fs, EXT2_ROOT_INO, &tree, true);
        println!("{name}: {count} equal");
        keep(&from, name, &disk, &tree);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// `EXT4_WRITTEN` is a folder that gets each disk and its tree, for a Linux.
#[test]
fn what_is_written_is_clean_and_equal() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written");
    let kept = std::env::var_os("EXT4_WRITTEN").map(PathBuf::from);
    for (seed, (name, options, size)) in KINDS.into_iter().enumerate() {
        let full = disk(if has_extents(options) { empty(&folder, options, size) } else { image_of(&folder, options, size) });
        assert_eq!(open_disk(&full, false).unwrap().superblock.access(), Access::Write, "{name}");
        mix(&folder, &full, seed, false, name);

        let mut large = options.to_vec();
        let inodes = large.iter().position(|option| *option == "-N").unwrap();
        large[inodes + 1] = "2000";
        let disk = disk(empty(&folder, &large, "24M"));
        let tree = folder.join(name);
        std::fs::create_dir(&tree).unwrap();
        let mut both = Both::new(&disk, tree.clone(), seed_of(seed));
        for step in 0..900 {
            both.step();
            if step % 300 == 299 {
                both.fs.sync().unwrap();
                assert_clean(&folder, &disk, &format!("{name}, step {step}"));
            }
        }
        // Half of those with a journal are left in the middle, for the next one to replay.
        if seed % 2 == 0 || !both.fs.device.has_log() { both.fs.host_unmount().unwrap(); }
        drop(both);
        if let Some(kept) = &kept {
            keep(kept, name, &disk, &tree);
        }
        let fs = open_disk(&disk, false).unwrap();
        assert!(compare(&fs, EXT2_ROOT_INO, &tree, true) > 100, "{name}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The superblock, the descriptors, and what they name: the bitmaps, the inodes,
/// and the first block of each folder.
fn places(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let fs = open_disk(&disk(bytes.to_vec()), true).unwrap();
    let block = fs.superblock.block_size();
    let table = if block == 1024 { 2048 } else { block };
    let mut places = vec![1024..1024 + 0x180, 1024..1024 + 0x180, table..table + 128, table..table + 128];
    for group in fs.block_groups.iter().take(2) {
        for at in [group.bg_block_bitmap, group.bg_inode_bitmap] {
            places.push(at as usize * block..at as usize * block + 32);
        }
        places.extend([(); 3].map(|()| group.bg_inode_table as usize * block..group.bg_inode_table as usize * block + 30 * 256));
    }
    for inode in (2..64).filter_map(|ino| fs.read_inode(ino).ok()).filter(|inode| inode.is_dir()) {
        let at = { inode.i_block }[0] as usize * block;
        places.push(at..at + 128);
    }
    places
}

/// Damage leads to no panic, to no write past the end of the filesystem, and to
/// little more memory than the mount of the whole disk asks for.
#[test]
fn ten_thousand_damaged_disks_that_are_written_stop_nothing() {
    /// Behind the filesystem.
    const BEHIND: usize = 64 << 10;
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written-damaged");
    let images = [1, 2, 4, 5, 6, 7, 9, 11, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22].map(|kind| {
        let (name, options, size) = KINDS[kind];
        let disk = disk(empty(&folder, options, size));
        let tree = folder.join(name);
        std::fs::create_dir(&tree).unwrap();
        let mut both = Both::new(&disk, tree, kind as u64);
        for _ in 0..60 {
            both.step();
        }
        both.fs.sync().unwrap();
        let bytes = bytes(&disk);
        let (fs, asked) = crate::fail_alloc::bytes_asked(|| open_disk(&self::disk(bytes.clone()), false));
        fs.unwrap();
        (places(&bytes), bytes, asked)
    });
    let (mut mounted, mut written, mut most, mut longest) = (0, 0, 0, std::time::Duration::ZERO);
    for case in 0..10_000 {
        let mut random = Random::new(case);
        let (places, bytes, whole) = &images[case as usize % images.len()];
        let mut bytes = bytes.clone();
        let end = bytes.len();
        damage(&mut bytes, places, &mut random);
        bytes.resize(end + BEHIND, 0xee);
        let disk = disk(bytes);
        let start = std::time::Instant::now();
        let (fs, asked) = crate::fail_alloc::bytes_asked(|| open_disk(&disk, false));
        most = most.max(asked.saturating_sub(*whole));
        if let Ok(mut fs) = fs {
            mounted += 1;
            use_all(&mut fs);
            let _ = fs.sync();
        }
        longest = longest.max(start.elapsed());
        written += usize::from(disk.writes.lock().unwrap().len() > 10);
        assert!(disk.bytes.lock().unwrap()[end..].iter().all(|byte| *byte == 0xee), "case {case}");
    }
    println!("{mounted} mounted, {written} written, at most {most} bytes more for a mount, and {longest:?} for a disk");
    assert!(most < 2 << 20 && longest.as_secs() < 5);
    assert!(mounted > 5000 && written > 3000, "only {mounted} of the damaged disks were mounted, and {written} written");
    std::fs::remove_dir_all(folder).unwrap();
}

/// A new file says when it was made, and has the room for all times that the
/// superblock asks for. One whose blocks are counted in blocks of the filesystem
/// stays so.
#[test]
fn an_inode_has_the_fields_of_ext4() {
    let folder = folder("written-inode");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    let (_, options, size) = KINDS.into_iter().find(|(name, ..)| *name == "large inodes").unwrap();
    run("mke2fs", &[&["-q", "-F"], options, &[path, size]].concat());
    crate::time::UNIX_TIME.set((1 << 32) - 5);
    let disk = disk(std::fs::read(&image).unwrap());
    let mut fs = open_disk(&disk, false).unwrap();
    let ino = fs.create_node(EXT2_ROOT_INO, "new", 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(ino, 0, &[1; 9000]).unwrap();
    fs.sync().unwrap();
    assert_clean(&folder, &disk, "a new file");
    let stat = || e2fsprogs("debugfs", &["-R", "stat new", folder.join("now").to_str().unwrap()]).1;
    let said = stat();
    assert!(said.contains("Size of extra inode fields: 32"), "{said}");
    for time in ["ctime", "atime", "mtime", "crtime"] {
        assert!(said.contains(&format!("{time}: 0xfffffffb:00000001")), "{time}: {said}");
    }
    // 24 sectors are 3 blocks.
    std::fs::write(&image, bytes(&disk)).unwrap();
    for field in ["flags 0x40000", "blocks 3"] {
        run("debugfs", &["-w", "-R", &format!("sif new {field}"), path]);
    }
    let disk = crate::images::disk(std::fs::read(&image).unwrap());
    let mut fs = open_disk(&disk, false).unwrap();
    assert_eq!({ fs.read_inode(ino).unwrap().i_blocks }, 24);
    fs.write_file_range(ino, 12_288, &[2; 9000]).unwrap();
    fs.sync().unwrap();
    assert_clean(&folder, &disk, "a huge file");
    assert!(stat().contains("Blockcount: 6"), "{}", stat());
    std::fs::remove_dir_all(folder).unwrap();
}

/// A mount from which the service takes all that is held back after each write, in
/// the middle of an operation too.
struct Hurried(HostDevice);

impl BlockDevice for Hurried {
    fn identity(&self) -> usize { self.0.identity() }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, bytes) }
    fn read_blocks(&self, start: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_blocks(start, count, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> { self.write_as(Role::Alone, block, 1, bytes) }
    fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> { self.write_as(Role::Alone, start, count, bytes) }
    fn write_as(&self, role: Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.0.write_as(role, start, count, bytes)?;
        self.0.write_back()
    }
    fn holds_back(&self) -> bool { true }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// What a group has is named by nothing on the disk before the descriptor of the
/// group says that it is in use, wherever the writes are cut off, and however many
/// of them go to the disk at once.
#[test]
fn a_group_is_in_use_before_anything_names_what_it_has() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written-first");
    for (number, room) in [2, 3, 5, 8, 9, 11].into_iter().flat_map(|number| [0, 1, 1 << 20].map(|room| (number, room))) {
        let (name, options, size) = KINDS[number];
        let made = empty(&folder, options, size);
        let disk = disk(made.clone());
        let tree = folder.join(format!("{number} {room}"));
        std::fs::create_dir(&tree).unwrap();
        let mut both = Both::new(&disk, tree, 77);
        if room != 0 {
            both.fs = both.fs.host_hold_back(1 << 20);
        }
        if room == 1 {
            let other = HostDevice::bare(Box::new(disk.clone()));
            both.fs.device = HostDevice::bare(Box::new(Hurried(std::mem::replace(&mut both.fs.device, other))));
        }
        // A file in more than one group, whose blocks of pointers are named early.
        let ino = both.fs.create_node(EXT2_ROOT_INO, "large", 0o100644, 0, 0, 0).unwrap();
        for part in 0..100 {
            assert_eq!(write(&mut both.fs, ino, part * 9000, &[1; 9000]), 9000);
        }
        for _ in 0..150 {
            both.step();
        }
        both.fs.sync().unwrap();
        let mut cut = made;
        let mut checked = 0;
        for (index, (at, sector)) in disk.writes.lock().unwrap().iter().enumerate() {
            cut[*at..at + 512].copy_from_slice(sector);
            // The superblock and a descriptor are each in one sector for this.
            if index % 5 == 0 {
                checked += usize::from(all_are_in_use(&cut, &format!("{name}, {room}, after write {index}")) > 40);
            }
        }
        assert!(checked > 20, "{name}: {checked}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// How many inodes are in use, each in a group whose descriptor says that its
/// inodes and blocks can be.
fn all_are_in_use(bytes: &[u8], what: &str) -> usize {
    let superblock = Ext2Superblock::from_bytes(&bytes[1024..]).unwrap();
    let (size, each) = (superblock.block_size(), superblock.s_inodes_per_group as usize);
    let disk = disk(bytes.to_vec());
    let groups = Ext2BlockGroupDesc::read_table(&disk, &superblock).unwrap();
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let mut used = 0;
    for (index, group) in groups.iter().enumerate() {
        for number in 0..each {
            let at = group.bg_inode_table as usize * size + number * superblock.inode_size();
            // Its mode, and its links.
            if index * each + number < 10 || word(at) & 0xffff == 0 || word(at + 24) >> 16 == 0 {
                continue;
            }
            used += 1;
            let (flags, reserved) = (group.bg_pad, group._reserved);
            let unused = u16::from_le_bytes([reserved[8], reserved[9]]) as usize;
            assert!(flags & 1 == 0 && number < each - unused, "{what}: inode {}", index * each + number + 1);
            let is_link = word(at) & 0xf000 == 0xa000;
            // Each with how many levels of pointers are below it.
            let mut named: Vec<_> = (0..15).filter(|_| !is_link).map(|slot| (word(at + 40 + slot * 4), slot.saturating_sub(11))).chain([(word(at + 104), 0)]).collect();
            while let Some((block, below)) = named.pop() {
                if block == 0 { continue }
                let home = (block - superblock.s_first_data_block) / superblock.s_blocks_per_group;
                assert!({ groups[home as usize].bg_pad } & 2 == 0, "{what}: block {block} of inode {}", index * each + number + 1);
                if below > 0 {
                    named.extend((0..size / 4).map(|slot| (word(block as usize * size + slot * 4), below - 1)));
                }
            }
        }
    }
    used
}

/// Groups that lie on each other, on the superblock, or outside of the disk are
/// not written.
#[test]
fn groups_that_lie_on_each_other_are_not_written() {
    let folder = folder("written-groups");
    let made = empty(&folder, &["-t", "ext2", "-b", "1024", "-g", "1024", "-N", "128"], "3M");
    let word = |at: usize| u32::from_le_bytes(made[at..at + 4].try_into().unwrap());
    let blocks = word(1024 + 4);
    assert!(!open_disk(&disk(made.clone()), false).unwrap().is_read_only());
    // The bitmaps and the inodes of the second group, which has the first copy of the
    // superblock and of the descriptors.
    for (field, value) in [
        (0, 1), (0, 2), (0, 1025), (4, 1026), (0, word(2048 + 8) + 1), (0, blocks), (0, u32::MAX), (4, word(2048 + 32)), (4, 0), (8, word(2048 + 8)), (8, word(2048 + 4)), (8, blocks - 1),
    ] {
        let mut bytes_of = made.clone();
        bytes_of[2048 + 32 + field..][..4].copy_from_slice(&value.to_le_bytes());
        let disk = disk(bytes_of.clone());
        let mut fs = open_disk(&disk, false).unwrap();
        fs.device.set_read_only(false);
        assert!(fs.is_read_only(), "{field}: {value}");
        use_all(&mut fs);
        assert!(bytes(&disk) == bytes_of, "{field}: {value}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Attributes that are damaged can be those of others too: they are not given back.
#[test]
fn damaged_attributes_are_not_given_back() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written-attributes");
    let (_, options, size) = KINDS[8];
    let disk = disk(empty(&folder, options, size));
    let mut fs = open_disk(&disk, false).unwrap();
    let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100600, 0, 0, 0).unwrap();
    fs.inherit(ino, &list(), 0o644).unwrap();
    fs.sync().unwrap();
    let block = fs.read_inode(ino).unwrap().i_file_acl as usize;
    assert_ne!(block, 0);
    drop(fs);
    let is_taken = |bytes: &[u8]| {
        let map = u32::from_le_bytes(bytes[2048..2052].try_into().unwrap()) as usize * 2048;
        bytes[map + block / 8] & 1 << (block % 8) != 0
    };
    for damage in [false, true] {
        let mut bytes_of = bytes(&disk);
        // The count of those who have it.
        bytes_of[block * 2048 + 5] ^= u8::from(damage);
        let disk = crate::images::disk(bytes_of.clone());
        let mut fs = open_disk(&disk, false).unwrap();
        fs.unlink_in_dir(EXT2_ROOT_INO, "file").unwrap();
        fs.host_reclaim(ino);
        fs.sync().unwrap();
        let now = bytes(&disk);
        assert_eq!(is_taken(&now), damage);
        assert!(!damage || now[block * 2048..][..2048] == bytes_of[block * 2048..][..2048]);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A file with more blocks than we can count keeps their count, and its blocks,
/// whoever wants to write it.
#[test]
fn a_count_of_48_bits_is_kept_and_an_impossible_one_not_changed() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written-many");
    let (_, options, size) = KINDS[12];
    let disk = disk(empty(&folder, options, size));
    let mut fs = open_disk(&disk, false).unwrap();
    let ino = fs.create_node(EXT2_ROOT_INO, "file", 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(ino, 20_000, &[1; 9000]).unwrap();
    fs.sync().unwrap();
    let place = fs.block_groups[0].bg_inode_table as usize * 4096 + (ino as usize - 1) * 512;
    drop(fs);
    // The high half of the count.
    disk.bytes.lock().unwrap()[place + 116] = 1;
    let mut fs = open_disk(&disk, false).unwrap();
    fs.write_file_range(ino, 0, &[2; 100]).unwrap();
    assert_eq!(fs.read_inode(ino).unwrap().sectors(), (1 << 32) + 40);
    fs.sync().unwrap();
    drop(fs);
    assert_eq!(bytes(&disk)[place + 116..place + 118], [1, 0]);
    disk.bytes.lock().unwrap()[place + 116..place + 118].fill(0xff);
    disk.bytes.lock().unwrap()[place + 28..place + 32].fill(0xff);
    let blocks = || [bytes(&disk)[place + 28..place + 32].to_vec(), bytes(&disk)[place + 40..place + 118].to_vec()].concat();
    let before = blocks();
    let mut fs = open_disk(&disk, false).unwrap();
    let inode = fs.read_inode(ino).unwrap();
    assert_eq!(fs.write_file_range(ino, 0, &[2; 100]), Err("File too large"));
    assert!(fs.begin_resize_file_as(ino, 100, false).is_err());
    let device = std::sync::Arc::new(PinnedDevice(Box::new(disk.clone())));
    let _serial = crate::mapped_transfer_tests::SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mapped = DataFile::new(0, ino, device, inode, fs.superblock);
    *MOUNT.lock().unwrap() = Some(fs);
    assert_eq!(mapped.write(0, &[2; 4096]), Err("File too large"));
    let mut fs = MOUNT.lock().unwrap().take().unwrap();
    let mut inode = inode;
    inode.i_mode = 0o100600;
    fs.write_inode(ino, &inode).unwrap();
    fs.sync().unwrap();
    assert!(blocks() == before);
    assert_eq!({ fs.read_inode(ino).unwrap().i_mode }, 0o100600);
    std::fs::remove_dir_all(folder).unwrap();
}

/// The count of a folder's links is 1 as long as it has more than 65,000.
#[test]
fn a_folder_has_any_number_of_folders() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written-links");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext2", "-b", "1024", "-N", "70000", "-O", "dir_nlink", path, "100M"]);
    run("debugfs", &["-w", "-R", "mkdir full", path]);
    let disk = disk(std::fs::read(&image).unwrap());
    let mut fs = open_disk(&disk, false).unwrap();
    let dir = fs.resolve_path("/full").unwrap();
    let count = |fs: &Ext2Fs| fs.read_inode(dir).unwrap().i_links_count;
    let clean = |fs: &Ext2Fs| {
        fs.sync().unwrap();
        assert_clean(&folder, &disk, &format!("a folder with a count of {}", count(fs)));
    };
    for links in 3..=65_002 {
        fs.create_directory_in(dir, format!("{links}"), 0o755, 0, 0).unwrap();
        assert_eq!(count(&fs), if links > 65_000 { 1 } else { links as u16 });
    }
    clean(&fs);
    let removed = fs.resolve_path("/full/7").unwrap();
    fs.remove_directory_in(dir, "7").unwrap();
    fs.host_reclaim(removed);
    assert_eq!(count(&fs), 1);
    let (from, to) = (fs.pin_inode(dir).unwrap(), fs.pin_inode(EXT2_ROOT_INO).unwrap());
    fs.rename(&from, "8", &to, "8", false).unwrap();
    assert_eq!(count(&fs), 65_000);
    clean(&fs);
    fs.rename(&to, "8", &from, "8", false).unwrap();
    assert_eq!((count(&fs), fs.read_inode(EXT2_ROOT_INO).unwrap().i_links_count), (1, 4));
    clean(&fs);
    std::fs::remove_dir_all(folder).unwrap();
}
