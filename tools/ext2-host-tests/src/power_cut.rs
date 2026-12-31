//! What a loss of power leaves of a mount that holds its writes back: nothing
//! that a mount without that would not leave too, and every file that was
//! synced. The disk is cut off after each block that reached it, and the checker
//! of e2fsprogs says what is wrong with it.
use crate::attrs::posix_acl::Acl;
use crate::block::{BlockDevice, BlockError};
use crate::ext2::{Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock, EXT2_ROOT_INO};
use crate::indexed::{check, e2fsprogs, folder};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};

#[derive(Clone, Default)]
struct Disk {
    bytes: Arc<Mutex<Vec<u8>>>,
    /// Each block that was written, and the size of one.
    log: Arc<Mutex<Vec<(usize, Vec<u8>)>>>,
    block: usize,
}

impl BlockDevice for Disk {
    fn read_block(&self, at: u64, buf: &mut [u8]) -> Result<(), BlockError> { self.read_blocks(at, 1, buf) }
    fn read_blocks(&self, at: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let (at, len) = (at as usize * 512, count * 512);
        buf[..len].copy_from_slice(self.bytes.lock().unwrap().get(at..at + len).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, at: u64, buf: &[u8]) -> Result<(), BlockError> { self.write_blocks(at, 1, buf) }
    fn write_blocks(&self, at: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let mut at = at as usize * 512;
        let mut buf = &buf[..count * 512];
        self.bytes.lock().unwrap().get_mut(at..at + buf.len()).ok_or(BlockError::OutOfBounds)?.copy_from_slice(buf);
        while !buf.is_empty() {
            let len = (self.block - at % self.block).min(buf.len());
            self.log.lock().unwrap().push((at, buf[..len].to_vec()));
            (at, buf) = (at + len, &buf[len..]);
        }
        Ok(())
    }
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.bytes.lock().unwrap().len() as u64 / 512 }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn mount(bytes: Vec<u8>, block: usize) -> (Ext2Fs, Disk) {
    let disk = Disk { bytes: Arc::new(Mutex::new(bytes)), block, ..Disk::default() };
    let superblock = Ext2Superblock::read_from(&disk).unwrap();
    let groups = Ext2BlockGroupDesc::read_table(&disk, &superblock).unwrap();
    (Ext2Fs::host_new(Box::new(disk.clone()), superblock, groups), disk)
}

/// A file that was synced and not changed since: from which block of the log on
/// it is there, and what is in it.
pub struct Kept {
    pub from: usize,
    pub path: String,
    pub bytes: Vec<u8>,
}

fn pattern(seed: usize, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i / 7 + seed * 31 + i % 251) as u8).collect()
}

fn file(fs: &mut Ext2Fs, dir: u32, name: &str, bytes: &[u8]) -> u32 {
    let ino = fs.create_node(dir, name, 0o100644, 0, 0, 0).unwrap();
    fs.write_file_range(ino, 0, bytes).unwrap();
    ino
}

fn remove(fs: &mut Ext2Fs, dir: u32, name: &str) {
    let ino = fs.lookup_in_dir(&fs.read_inode(dir).unwrap(), name).unwrap().unwrap();
    fs.unlink_in_dir(dir, name).unwrap();
    if fs.read_inode(ino).unwrap().i_links_count == 0 { fs.host_reclaim(ino); }
}

fn resize(fs: &mut Ext2Fs, ino: u32, size: u64) {
    if let Some(ticket) = fs.begin_resize_file_as(ino, size, false).unwrap() {
        fs.finish_host_shrink(ticket).unwrap();
    }
}

fn rename(fs: &mut Ext2Fs, from: u32, old: &str, to: u32, new: &str) {
    let over = fs.lookup_in_dir(&fs.read_inode(to).unwrap(), new).unwrap();
    let [from, to] = [from, to].map(|dir| fs.pin_inode(dir).unwrap());
    fs.rename(&from, old, &to, new, false).unwrap();
    if let Some(ino) = over { fs.host_reclaim(ino); }
}

/// Some of everything that changes a filesystem. `write_back` stands for the
/// thread that writes what has waited for long, and `written` counts what reached
/// the disk.
pub fn work(fs: &mut Ext2Fs, size: usize, written: &dyn Fn() -> usize, kept: &mut Vec<Kept>) {
    let long = "x".repeat(180);
    let mut dirs = Vec::new();
    for round in 0..3 {
        let dir = fs.create_directory_in(EXT2_ROOT_INO, format!("dir{round}").as_bytes(), 0o755, 0, 0).unwrap();
        dirs.push(dir);
        let settled = pattern(round, 3 * size + 77);
        file(fs, dir, "settled", &settled);
        let large = file(fs, dir, "large", &pattern(round + 10, 15 * size));
        if round == 1 { fs.device.write_back().unwrap(); }
        for i in 0..12 { file(fs, dir, &format!("{long}{i}"), &pattern(i, 100 + i * size / 5)); }
        fs.create_symlink_in(&"to/".repeat(40), dir, "slow", 0, 0).unwrap();
        fs.create_symlink_in("fast", dir, "fast", 0, 0).unwrap();
        fs.sync().unwrap();
        kept.push(Kept { from: written(), path: format!("/dir{round}/settled"), bytes: settled });

        // Two that append in turn, a hole, and a write in place.
        let (one, two) = (file(fs, dir, "one", b""), file(fs, dir, "two", b""));
        for i in 0..20 {
            for ino in [one, two] {
                let end = fs.read_inode(ino).unwrap().size();
                fs.write_file_range(ino, end, &pattern(i, size / 2 + 9)).unwrap();
            }
        }
        fs.write_file_range(one, 300 * size as u64, &pattern(3, size)).unwrap();
        fs.write_file_range(large, size as u64, &pattern(4, 2 * size)).unwrap();
        if round != 1 { fs.device.write_back().unwrap(); }

        // A directory of a directory, a list of rights, and more names of one file.
        let below = fs.create_directory_in(dir, b"below", 0o755, 0, 0).unwrap();
        let mut list = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [(1u16, 7u16, u32::MAX), (2, 5, 1000), (4, 5, u32::MAX), (16, 7, u32::MAX), (32, 5, u32::MAX)] {
            list.extend_from_slice(&tag.to_le_bytes());
            list.extend_from_slice(&perm.to_le_bytes());
            list.extend_from_slice(&id.to_le_bytes());
        }
        fs.inherit(below, &Acl::parse(&list).unwrap().unwrap(), 0o755).unwrap();
        fs.link_in_dir(one, below, "again").unwrap();
        fs.unlink_in_dir(dir, "one").unwrap();
        rename(fs, dir, "two", below, "moved");
        rename(fs, dir, &format!("{long}1"), dir, &format!("{long}2"));

        resize(fs, large, 2 * size as u64 + 5);
        resize(fs, large, 9 * size as u64);
        for i in [0, 5, 6, 7] { remove(fs, dir, &format!("{long}{i}")); }
        // What was given back is taken again at once.
        file(fs, below, "after", &pattern(9, 14 * size));
        if round == 2 {
            let old = dirs[0];
            for name in ["again", "moved", "after"] {
                let below = fs.lookup_in_dir(&fs.read_inode(old).unwrap(), "below").unwrap().unwrap();
                remove(fs, below, name);
            }
            let gone = fs.lookup_in_dir(&fs.read_inode(old).unwrap(), "below").unwrap().unwrap();
            fs.remove_directory_in(old, "below").unwrap();
            fs.host_reclaim(gone);
        }
    }
    fs.sync().unwrap();
}

/// What the checker complains of, without the numbers.
fn complaints(said: &str) -> BTreeSet<String> {
    let mut kinds = BTreeSet::new();
    for line in said.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Pass ") || line.starts_with("e2fsck ") || line.contains("IGNORED")
            || line.contains("WARNING: Filesystem still has errors") || line.contains("non-contiguous") { continue; }
        let mut kind = String::new();
        if let Some((before, list)) = line.split_once("differences:") {
            // "-" is taken and nobody's. "+" is someone's and free: two can get it.
            kind = before.to_string();
            for sign in ["-", "+"] { if list.contains(sign) { kind.push_str(sign); } }
        } else if let Some((_, counts)) = line.split_once("ref count is ") {
            let numbers: Vec<u32> = counts.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
            kind = format!("ref count {}", if numbers[0] > numbers[1] { "too high" } else { "too low" });
        } else {
            for c in line.chars() {
                if !c.is_ascii_digit() { kind.push(c); } else if !kind.ends_with('N') { kind.push('N'); }
            }
            // Names say nothing about the kind.
            kind = kind.split_whitespace().filter(|word| !word.contains('/') && !word.contains("xxx")).collect::<Vec<_>>().join(" ");
        }
        // The rest of a list, on lines of its own.
        if !kind.chars().any(char::is_alphabetic) || kind.starts_with('-') || kind.starts_with('+') { continue; }
        kinds.insert(kind);
    }
    kinds
}

/// Cut the disk off after each block of its log: every kind of complaint, and
/// after which block the first of it came.
fn cuts(folder: &Path, made: &[u8], disk: &Disk, kept: &[Kept]) -> Vec<(String, usize)> {
    let log = disk.log.lock().unwrap();
    let kinds = Mutex::new(Vec::<(String, usize)>::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|threads| for worker in 0..8 {
        let (kinds, next, log) = (&kinds, &next, &log);
        threads.spawn(move || {
            let image = folder.join(format!("cut{worker}"));
            let mut bytes = made.to_vec();
            let mut done = 0;
            loop {
                let cut = next.fetch_add(1, Ordering::Relaxed);
                if cut > log.len() { break; }
                for (at, block) in &log[done..cut] { bytes[*at..at + block.len()].copy_from_slice(block); }
                done = cut;
                let (_, said) = check(&image, &bytes);
                for kind in complaints(&said) {
                    let mut kinds = kinds.lock().unwrap();
                    match kinds.iter_mut().find(|(known, _)| *known == kind) {
                        Some((_, first)) => *first = cut.min(*first),
                        None => kinds.push((kind, cut)),
                    }
                }
                if cut % 16 == 0 {
                    let (fs, _) = mount(bytes.clone(), disk.block);
                    for file in kept.iter().filter(|file| file.from <= cut) {
                        let inode = fs.resolve_path(&file.path).and_then(|ino| fs.read_inode(ino)).expect(&file.path);
                        assert_eq!(inode.size(), file.bytes.len() as u64, "{} after {cut}", file.path);
                        assert!(fs.read_file_range(&inode, 0, file.bytes.len()).unwrap() == file.bytes, "{} after {cut}", file.path);
                    }
                }
            }
        });
    });
    let mut kinds = kinds.into_inner().unwrap();
    kinds.sort();
    kinds
}

#[test]
fn a_cut_leaves_nothing_worse_when_writes_are_held_back() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("power-cut");
    for (block, size) in [(1024, "2M"), (2048, "4M"), (4096, "8M")] {
        let image = folder.join("image");
        let (status, said) = e2fsprogs("mke2fs", &["-q", "-F", "-t", "ext2", "-b", &block.to_string(), "-g", "512", "-N", "256",
            image.to_str().unwrap(), size]);
        assert_eq!(status, 0, "{said}");
        let made = std::fs::read(&image).unwrap();
        let (mut fs, disk) = mount(made.clone(), block);
        let mut kept = Vec::new();
        work(&mut fs, block, &|| disk.log.lock().unwrap().len(), &mut kept);
        let end = disk.bytes.lock().unwrap().clone();
        let known = cuts(&folder, &made, &disk, &kept);
        let (status, said) = check(&image, &end);
        assert_eq!(status, 0, "{said}");
        // Little room makes the disk get what there is in the middle of a change.
        for (room, step) in [(32, 16), (256, 64)] {
            let (fs, disk) = mount(made.clone(), block);
            let mut fs = fs.host_hold_back_in(room * block, step);
            let mut kept = Vec::new();
            work(&mut fs, block, &|| disk.log.lock().unwrap().len(), &mut kept);
            let now = cuts(&folder, &made, &disk, &kept);
            for (kind, first) in &now {
                assert!(known.iter().any(|(old, _)| old == kind), "{block}, room {room}: {kind:?} after block {first}");
            }
            let (status, said) = check(&image, &disk.bytes.lock().unwrap());
            assert_eq!(status, 0, "{said}");
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}
