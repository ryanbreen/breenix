//! Directories with an index, which Linux and `e2fsck -D` make and this
//! driver neither reads nor keeps. The images are e2fsprogs' own, and its
//! checker judges what each change leaves, whole and cut short.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{dir::raw_entries, Access, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock, EXT2_INDEX_FL};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};

/// The disk's bytes, each write that reached it, and how many had when each
/// flush did.
#[derive(Clone, Default)]
pub struct Disk {
    pub bytes: Arc<Mutex<Vec<u8>>>,
    pub writes: Arc<Mutex<Vec<(usize, Vec<u8>)>>>,
    pub flushes: Arc<Mutex<Vec<usize>>>,
    flush_fails: Arc<AtomicBool>,
    /// How many writes come before the next one that lands and says it did not.
    pub write_fails: Arc<Mutex<Option<usize>>>,
    /// That one does not land.
    pub write_is_lost: bool,
    /// How many writes come before those that are refused, and whether that is one.
    pub refuses: Arc<Mutex<Option<(usize, bool)>>>,
}

impl BlockDevice for Disk {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        buf[..512].copy_from_slice(self.bytes.lock().unwrap().get(at..at + 512).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        if self.write_is_lost && self.write_fails.lock().unwrap().take_if(|left| *left == 0).is_some() {
            return Err(BlockError::IoError);
        }
        let refuses = &mut *self.refuses.lock().unwrap();
        match refuses {
            Some((0, is_one)) => {
                if *is_one { *refuses = None; }
                return Err(BlockError::IoError);
            }
            Some((left, _)) => *left -= 1,
            None => {}
        }
        self.bytes.lock().unwrap().get_mut(at..at + 512).ok_or(BlockError::OutOfBounds)?.copy_from_slice(&buf[..512]);
        self.writes.lock().unwrap().push((at, buf[..512].to_vec()));
        let mut fails = self.write_fails.lock().unwrap();
        match *fails {
            Some(0) => {
                *fails = None;
                Err(BlockError::IoError)
            }
            before => {
                *fails = before.map(|left| left - 1);
                Ok(())
            }
        }
    }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.bytes.lock().unwrap().len() as u64 / 512 }
    fn flush(&self) -> Result<(), BlockError> {
        if self.flush_fails.load(Ordering::Relaxed) {
            return Err(BlockError::IoError);
        }
        self.flushes.lock().unwrap().push(self.writes.lock().unwrap().len());
        Ok(())
    }
}

fn mount(image: &[u8]) -> (Ext2Fs, Disk) {
    let disk = Disk { bytes: Arc::new(Mutex::new(image.to_vec())), ..Disk::default() };
    let superblock = Ext2Superblock::read_from(&disk).unwrap();
    let groups = Ext2BlockGroupDesc::read_table(&disk, &superblock).unwrap();
    (Ext2Fs::host_new(Box::new(disk.clone()), superblock, groups), disk)
}

/// The exit status and the output of a program of e2fsprogs.
pub fn e2fsprogs(program: &str, args: &[&str]) -> (i32, String) {
    // Homebrew does not link them.
    let path = format!("{}:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin:/usr/sbin", std::env::var("PATH").unwrap());
    let done = Command::new(program).args(args).env("PATH", path).output().unwrap_or_else(|error| panic!("{program}: {error}"));
    (done.status.code().unwrap(), String::from_utf8_lossy(&[done.stdout, done.stderr].concat()).into_owned())
}

/// e2fsck's exit status for these bytes, and what it says of them.
pub fn check(file: &Path, bytes: &[u8]) -> (i32, String) {
    std::fs::write(file, bytes).unwrap();
    e2fsprogs("e2fsck", &["-fn", file.to_str().unwrap()])
}

/// Whether e2fsck could read every directory and every index.
fn sound(said: &str) -> bool {
    !["HTREE", "corrupted", "Salvage"].iter().any(|damage| said.contains(damage))
}

/// Whether every name is there after e2fsck repaired the disk. Between the end of
/// an index and the checksums of the blocks that it had, e2fsck misses these.
fn keeps_names(file: &Path, bytes: &[u8]) -> bool {
    std::fs::write(file, bytes).unwrap();
    let (status, _) = e2fsprogs("e2fsck", &["-fy", file.to_str().unwrap()]);
    let (fs, _) = mount(&std::fs::read(file).unwrap());
    let below = if fs.resolve_path("/b/below").is_ok() { "/b/below" } else { "/a/new" };
    let count: usize = ["/a", "/b", below].iter().map(|dir| names(&fs, dir).len()).sum();
    // `.` and `..` of each, `below`, `empty`, and `file-link`, of which a change takes one.
    status <= 1 && count >= 600 + 6 + 2
}

pub fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("ext2-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn names(fs: &Ext2Fs, path: &str) -> Vec<Vec<u8>> {
    let inode = fs.read_inode(fs.resolve_path(path).unwrap()).unwrap();
    let data = fs.read_directory(&inode).unwrap();
    let mut names: Vec<_> = raw_entries(&data).map(|entry| entry.unwrap().name.to_vec()).collect();
    names.sort();
    names
}

fn indexed(fs: &Ext2Fs, path: &str) -> bool {
    fs.read_inode(fs.resolve_path(path).unwrap()).unwrap().i_flags & EXT2_INDEX_FL != 0
}

/// What changes a directory: its name, the change, the directories it changes,
/// and those that keep their index.
type Change = (&'static str, fn(&mut Ext2Fs), &'static [&'static str], &'static [&'static str]);

const LONG: &str = "a name so long that no block of a kilobyte with the names of this test in it has the room for it, and so another block has to come: \
    a name so long that no block of a kilobyte with the names of this test in it has the room for it, and so another";

const CHANGES: [Change; 12] = [
    ("create", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        fs.create_node(dir, "new", 0o100644, 0, 0, 0).unwrap();
    }, &["/a"], &["/b"]),
    ("fill", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        for i in 0..60 {
            fs.create_node(dir, format!("{LONG}{i}"), 0o100644, 0, 0, 0).unwrap();
        }
    }, &["/a"], &["/b"]),
    ("mkdir", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        fs.create_directory_in(dir, "new", 0o755, 0, 0).unwrap();
    }, &["/a"], &["/b"]),
    ("symlink", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        fs.create_symlink_in("file-1", dir, "new", 0, 0).unwrap();
    }, &["/a"], &["/b"]),
    ("link", |fs| {
        let (file, dir) = (fs.resolve_path("/a/file-1").unwrap(), fs.resolve_path("/b").unwrap());
        fs.link_in_dir(file, dir, "new").unwrap();
    }, &["/b"], &["/a"]),
    ("unlink", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        fs.unlink_in_dir(dir, "file-link").unwrap();
    }, &["/a"], &["/b"]),
    ("rmdir", |fs| {
        let dir = fs.resolve_path("/a").unwrap();
        fs.remove_directory_in(dir, "empty").unwrap();
    }, &["/a"], &["/b"]),
    ("rename", |fs| rename(fs, "/a", "file-1", "/a", "new"), &["/a"], &["/b"]),
    ("rename to a long name", |fs| rename(fs, "/a", "file-1", "/a", LONG), &["/a"], &["/b"]),
    ("rename over", |fs| rename(fs, "/a", "file-1", "/a", "file-link"), &["/a"], &["/b"]),
    ("move", |fs| rename(fs, "/a", "file-1", "/b", "new"), &["/a", "/b"], &["/b/below"]),
    // Its `..` changes, and no name in it.
    ("move a directory", |fs| rename(fs, "/b", "below", "/a", "new"), &["/a", "/b"], &["/a/new"]),
];

fn rename(fs: &mut Ext2Fs, from: &str, old: &str, to: &str, new: &str) {
    let [from, to] = [from, to].map(|dir| fs.pin_inode(fs.resolve_path(dir).unwrap()).unwrap());
    fs.rename(&from, old, &to, new, false).unwrap();
}

/// An image whose directories `/a`, `/b`, and `/b/below` have an index.
fn indexed_image(folder: &Path) -> Vec<u8> {
    indexed_image_of(folder, "ext2", "none,filetype,dir_index,sparse_super,large_file")
}

fn indexed_image_of(folder: &Path, kind: &str, features: &str) -> Vec<u8> {
    let (tree, image) = (folder.join("tree"), folder.join("image"));
    for dir in ["a", "b", "b/below"] {
        std::fs::create_dir_all(tree.join(dir)).unwrap();
        for i in 0..200 {
            std::fs::write(tree.join(dir).join(format!("file-{i}")), "").unwrap();
        }
    }
    std::fs::create_dir_all(tree.join("a/empty")).unwrap();
    let _ = std::fs::remove_file(tree.join("a/file-link"));
    std::fs::hard_link(tree.join("a/file-0"), tree.join("a/file-link")).unwrap();
    let (tree, path) = (tree.to_str().unwrap(), image.to_str().unwrap());
    let (status, said) = e2fsprogs("mke2fs", &["-q", "-F", "-t", kind, "-O", features, "-b", "1024", "-N", "1024", "-d", tree, path, "2M"]);
    assert_eq!(status, 0, "{said}");
    // -D gives each directory of more than a few blocks an index.
    e2fsprogs("e2fsck", &["-fyD", path]);
    std::fs::read(&image).unwrap()
}

#[test]
fn a_change_to_an_indexed_directory_takes_its_index_away_first() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("indexed");
    take_away(&folder, &indexed_image(&folder));
    // With a checksum in each block, which the blocks of an index have elsewhere.
    take_away(&folder, &indexed_image_of(&folder, "ext4", "^has_journal,^extent,^64bit"));
    std::fs::remove_dir_all(folder).unwrap();
}

fn take_away(folder: &Path, made: &[u8]) {
    let (image, has_sums) = (folder.join("image"), made[1024 + 0x65] & 4 != 0);
    for (name, change, changed, kept) in CHANGES {
        let (mut fs, disk) = mount(made);
        assert!(["/a", "/b", "/b/below"].iter().all(|dir| indexed(&fs, dir)), "{name}: no index to lose");
        change(&mut fs);
        let (status, said) = check(&image, &disk.bytes.lock().unwrap());
        // The kernel frees a removed directory later, and nothing here does.
        assert!(status == 0 || name == "rmdir" && sound(&said), "{name}: {said}");
        assert!(changed.iter().all(|dir| !indexed(&fs, dir)), "{name}: an index is left");
        let moved = has_sums && name == "move a directory";
        assert!(kept.iter().all(|dir| indexed(&fs, dir) != moved), "{name}: an index is lost for nothing");
        // Cut after each write, but never inside a block, of two sectors. A
        // check may find counts too high and space that nothing uses, but no
        // directory it cannot read.
        let (writes, flushes) = (disk.writes.lock().unwrap(), disk.flushes.lock().unwrap());
        let mut bytes = made.to_vec();
        let mut flushed = made.to_vec();
        for (done, (at, sector)) in writes.iter().enumerate().take(80) {
            if flushes.contains(&done) {
                flushed.clone_from(&bytes);
            }
            bytes[*at..at + 512].copy_from_slice(sector);
            if at % 1024 == 0 && writes.get(done + 1).is_some_and(|(next, _)| *next == at + 512) {
                continue;
            }
            let (_, said) = check(&image, &bytes);
            assert!(sound(&said) || has_sums && keeps_names(&image, &bytes), "{name}, cut after write {done}: {said}");
            // A disk with a write cache may keep this block alone of all since
            // the last flush. No index may be found that is not one.
            let block = at / 1024 * 1024..at / 1024 * 1024 + 1024;
            let mut alone = flushed.clone();
            alone[block.clone()].copy_from_slice(&bytes[block]);
            let (_, said) = check(&image, &alone);
            assert!(!said.contains("HTREE"), "{name}, write {done} without those before it: {said}");
        }
    }

    // The blocks of an index hold names like any other afterwards, and none of
    // the old names is lost.
    let (mut fs, disk) = mount(made);
    let before = names(&fs, "/a");
    CHANGES[1].1(&mut fs);
    let after = names(&fs, "/a");
    assert!(after.len() == before.len() + 60 && before.iter().all(|name| after.contains(name)));
    drop(fs);
    let (fs, _) = mount(&disk.bytes.lock().unwrap());
    assert_eq!(names(&fs, "/a"), after);
}

/// Power can be lost when the index is gone and its blocks have no place for a
/// checksum yet. They are read then, and get it before a name goes in.
#[test]
fn a_block_of_an_index_gets_a_checksum_before_a_name() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("indexed-cut");
    let mut made = indexed_image_of(&folder, "ext4", "^has_journal,^extent,^64bit");
    let (mut fs, disk) = mount(&made);
    let dir = fs.resolve_path("/a").unwrap();
    // Where Linux made the index, its root ends as a block of names does.
    let root = (fs.read_inode(dir).unwrap().i_block[0] as usize + 1) * 1024;
    made[root - 12..root - 4].copy_from_slice(b"\0\0\0\0\x0c\0\0\xde");
    disk.bytes.lock().unwrap().copy_from_slice(&made);
    drop(fs);
    (fs, _) = mount(&made);
    let before = names(&fs, "/a");
    let (mut fs, disk) = mount(&made);
    fs.create_node(dir, "new", 0o100644, 0, 0, 0).unwrap();
    fs.sync().unwrap();
    let writes = disk.writes.lock().unwrap().clone();
    let (mut cut, mut open) = (made.clone(), 0);
    for (done, (at, sector)) in writes.iter().enumerate() {
        cut[*at..at + 512].copy_from_slice(sector);
        if at % 1024 == 0 && writes.get(done + 1).is_some_and(|(next, _)| *next == at + 512) {
            continue;
        }
        let (mut fs, _) = mount(&cut);
        assert!(before.iter().all(|name| names(&fs, "/a").contains(name)), "cut after {done}");
        open += usize::from(!indexed(&fs, "/a") && !ends(&fs, "/a"));
        let file = fs.resolve_path("/a/file-0").unwrap();
        for number in 0..40 {
            fs.link_in_dir(file, dir, format!("later {number}")).unwrap();
        }
        assert!(ends(&fs, "/a"), "cut after {done}");
        assert_eq!(names(&fs, "/a").len(), 40 + before.len() + usize::from(names(&fs, "/a").contains(&b"new".to_vec())));
    }
    assert!(open > 0, "no cut left a block without its end");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Whether the last record of each block of folder `path` is the place of a checksum.
fn ends(fs: &Ext2Fs, path: &str) -> bool {
    let data = fs.read_directory(&fs.read_inode(fs.resolve_path(path).unwrap()).unwrap()).unwrap();
    data.chunks(1024).all(|block| {
        let mut at = 0;
        while at < 1024 - 12 {
            at += u16::from_le_bytes([block[at + 4], block[at + 5]]) as usize;
        }
        at == 1024 - 12 && block[at..].starts_with(b"\0\0\0\0\x0c\0\0\xde")
    })
}

/// The next change must not take a flag that never reached the disk for gone.
#[test]
fn an_index_stays_until_its_end_is_flushed() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("unflushed");
    let (made, image) = (indexed_image(&folder), folder.join("image"));
    let (mut fs, disk) = mount(&made);
    let dir = fs.resolve_path("/a").unwrap();
    disk.flush_fails.store(true, Ordering::Relaxed);
    fs.create_node(dir, "new", 0o100644, 0, 0, 0).unwrap_err();
    assert!(indexed(&fs, "/a") && !names(&fs, "/a").contains(&b"new".to_vec()));
    let (status, said) = check(&image, &disk.bytes.lock().unwrap());
    assert_eq!(status, 0, "{said}");
    disk.flush_fails.store(false, Ordering::Relaxed);
    fs.create_node(dir, "new", 0o100644, 0, 0, 0).unwrap();
    assert!(!indexed(&fs, "/a") && !disk.flushes.lock().unwrap().is_empty());
    let (status, said) = check(&image, &disk.bytes.lock().unwrap());
    assert_eq!(status, 0, "{said}");
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_disk_is_written_only_read_or_not_mounted() {
    use Access::{None, Read, Write};
    let folder = folder("features");
    let image = folder.join("image");
    for (kind, features, access) in [
        ("ext2", "none,filetype,dir_index,sparse_super,large_file", Write),
        ("ext3", "has_journal", Write),
        // Every record we write has a type.
        ("ext2", "none", Read),
        ("ext2", "metadata_csum", Write),
        ("ext3", "metadata_csum", Write),
        ("ext2", "dir_nlink", Write),
        ("ext2", "extra_isize,huge_file,uninit_bg,flex_bg", Write),
        ("ext3", "dir_nlink", Write),
        ("ext3", "flex_bg", Write),
        ("ext2", "large_dir", Read),
        ("ext2", "encrypt", None),
        ("ext2", "casefold", None),
        ("ext2", "meta_bg,^resize_inode", Write),
        ("ext4", "extent", Write),
        ("ext4", "fast_commit", Read),
        ("ext4", "inline_data", Read),
        ("ext4", "mmp", Read),
        ("ext4", "ea_inode", Read),
    ] {
        let (status, said) = e2fsprogs("mke2fs", &["-q", "-F", "-t", kind, "-O", features, image.to_str().unwrap(), "8M"]);
        assert_eq!(status, 0, "{features}: {said}");
        let bytes = std::fs::read(&image).unwrap();
        assert_eq!(Ext2Superblock::from_bytes(&bytes[1024..]).unwrap().access(), access, "{kind} {features}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}
