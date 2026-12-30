//! Disks of ext4 that are written: a tree is changed on the disk and on the host
//! alike, e2fsck finds nothing wrong with the disk, and both are equal then.
use crate::damage::Random;
use crate::ext2::{Access, Ext2Fs, Ext2Superblock, EXT2_ROOT_INO};
use crate::ext4_images::{compare, open_disk, run};
use crate::images::{disk, image_of, mix, write};
use crate::indexed::{e2fsprogs, folder, Disk};
use std::path::{Path, PathBuf};

/// Options of mke2fs for each format that is written, and the size of the disk.
const KINDS: [(&str, &[&str], &str); 8] = [
    ("inodes", &["-t", "ext2", "-b", "1024", "-I", "256", "-N", "128", "-O", "huge_file,dir_nlink,extra_isize"], "3M"),
    ("groups", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg"], "3M"),
    // Many small groups, whose bitmaps are not all in the first.
    ("small groups", &["-t", "ext4", "-b", "1024", "-g", "512", "-G", "4", "-N", "256", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg,^resize_inode"], "3M"),
    ("scattered groups", &["-t", "ext4", "-b", "1024", "-g", "1024", "-N", "256", "-O", "^has_journal,^extent,^64bit,^metadata_csum,uninit_bg,^flex_bg"], "4M"),
    ("64 bits", &["-t", "ext4", "-b", "1024", "-N", "128", "-O", "^has_journal,^metadata_csum,uninit_bg"], "3M"),
    ("64 bits, small groups", &["-t", "ext4", "-b", "1024", "-g", "256", "-N", "256", "-O", "^has_journal,^metadata_csum,uninit_bg,meta_bg,^resize_inode"], "3M"),
    ("64 bits, large blocks", &["-t", "ext4", "-b", "4096", "-N", "128", "-O", "^has_journal,^metadata_csum,^uninit_bg"], "4M"),
    ("large inodes", &["-t", "ext2", "-b", "4096", "-I", "512", "-N", "128", "-O", "huge_file,dir_nlink,extra_isize"], "3M"),
];

fn bytes(disk: &Disk) -> Vec<u8> {
    disk.bytes.lock().unwrap().clone()
}

/// What e2fsck finds of the disk. It does not like 64 bits without extents, so it
/// gets such a disk with that feature, which allows files without them.
pub fn assert_clean(folder: &Path, disk: &Disk, what: &str) {
    let now = folder.join("now");
    std::fs::write(&now, bytes(disk)).unwrap();
    if { Ext2Superblock::read_from(disk).unwrap().s_feature_incompat } & 0x80 != 0 {
        e2fsprogs("debugfs", &["-w", "-R", "feature extent", now.to_str().unwrap()]);
    }
    let (status, said) = e2fsprogs("e2fsck", &["-fn", now.to_str().unwrap()]);
    assert_eq!(status, 0, "{what}: {said}");
}

/// An empty filesystem. mke2fs makes none of 64 bits without extents, so both
/// folders of one that has them get blocks in the older form, and the feature goes.
fn empty(folder: &Path, options: &[&str], size: &str) -> Vec<u8> {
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

fn has_extents(options: &[&str]) -> bool {
    options.contains(&"ext4") && !options.iter().any(|option| option.contains("^extent"))
}

/// A tree on the disk and its equal on the host.
struct Both {
    fs: Ext2Fs,
    tree: PathBuf,
    random: Random,
    folders: Vec<String>,
    files: Vec<String>,
    next: usize,
}

impl Both {
    fn new(disk: &Disk, tree: PathBuf, seed: u64) -> Self {
        let fs = open_disk(disk, false).unwrap();
        assert_eq!(fs.superblock.access(), Access::Write);
        Self { fs, tree, random: Random::new(seed), folders: vec![String::new()], files: Vec::new(), next: 0 }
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

    fn step(&mut self) {
        let into = self.folders[self.random.below(self.folders.len())].clone();
        let (dir, name) = (self.ino(&into), self.name());
        let new = format!("{into}/{name}");
        // The host has no longer paths.
        let longest = self.folders.iter().chain(&self.files).map(String::len).max().unwrap();
        if new.len() + longest > 800 { return }
        let host = |path: &str| PathBuf::from(format!("{}{path}", self.tree.display()));
        let above = |path: &str| path.rsplit_once('/').unwrap().0.to_string();
        match self.random.below(12) {
            0 | 1 if self.folders.len() < 60 => {
                self.fs.create_directory_in(dir, &name, 0o755, 0, 0).unwrap();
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

/// `EXT4_WRITTEN` is a folder that gets each disk and its tree, for a Linux.
#[test]
fn what_is_written_is_clean_and_equal() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("written");
    let keep = std::env::var_os("EXT4_WRITTEN").map(PathBuf::from);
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
        let mut both = Both::new(&disk, tree.clone(), seed as u64);
        for step in 0..900 {
            both.step();
            if step % 300 == 299 {
                both.fs.sync().unwrap();
                assert_clean(&folder, &disk, &format!("{name}, step {step}"));
            }
        }
        drop(both);
        let fs = open_disk(&disk, false).unwrap();
        assert!(compare(&fs, EXT2_ROOT_INO, &tree, true) > 100, "{name}");
        if let Some(keep) = &keep {
            std::fs::write(keep.join(format!("{name}.img")), bytes(&disk)).unwrap();
            let archive = keep.join(format!("{name}.tar"));
            run("tar", &["--no-mac-metadata", "-cf", archive.to_str().unwrap(), "-C", tree.to_str().unwrap(), "."]);
        }
    }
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
