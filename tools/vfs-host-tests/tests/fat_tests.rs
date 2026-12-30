//! FAT through the VFS interface that the system calls use, on disks that the
//! tests format, and check, by the Microsoft FAT Specification alone.
//!
//! With `FAT_IMAGES=FOLDER` the long mix leaves its disks there, for the
//! checkers and drivers of other systems.
use crate::fs::attrs::{Kgid, Kuid};
use crate::{
    attrs::InodeAttrs,
    block::{BlockDevice, BlockError},
    damage::{damage, Random},
    errno::Errno,
    fat::Fat,
    memory::file_map::{bind_host, sync_range},
    syscall_errno::*,
    time::with_unix_time,
    vfs::{
        gone, mount_request::FatOptions, FileSystem, NewNode, NodeAttrs, NodeKind, Remove, RenameMode, SetAttr, Timestamp,
        VNode, WriteAt, WriteReq,
    },
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

pub(crate) const ROOT: u64 = 1;
/// December 28, 2026, 12:00:00.
const NOW: u64 = 1_798_459_200;

#[derive(Clone)]
pub(crate) struct Disk(Arc<Mutex<Vec<u8>>>);

impl Disk {
    fn bytes(&self) -> Vec<u8> {
        self.0.lock().unwrap().clone()
    }
}

/// Whatever a disk says, nobody asks for a block that it does not have.
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        bytes[..512].copy_from_slice(&self.0.lock().unwrap()[at..at + 512]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        self.0.lock().unwrap()[at..at + 512].copy_from_slice(&bytes[..512]);
        Ok(())
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        self.0.lock().unwrap().len() as u64 / 512
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct Format {
    bits: usize,
    sector: usize,
    per_cluster: usize,
    clusters: usize,
    root_entries: usize,
}

const FAT12: Format = Format { bits: 12, sector: 512, per_cluster: 1, clusters: 2847, root_entries: 224 };
const FAT16: Format = Format { bits: 16, sector: 512, per_cluster: 4, clusters: 5000, root_entries: 512 };
const FAT32: Format = Format { bits: 32, sector: 512, per_cluster: 1, clusters: 66_000, root_entries: 0 };

impl Format {
    fn reserved(&self) -> usize {
        if self.bits == 32 { 32 } else { 1 }
    }
    /// The sectors of one table.
    fn table(&self) -> usize {
        ((self.clusters + 2) * self.bits).div_ceil(8 * self.sector)
    }
    /// The first byte of the root of FAT12 and FAT16, and of the clusters.
    fn root(&self) -> usize {
        (self.reserved() + 2 * self.table()) * self.sector
    }
    fn data(&self) -> usize {
        self.root() + self.root_entries * 32
    }
    fn cluster(&self) -> usize {
        self.sector * self.per_cluster
    }

    /// An empty filesystem (sections 3 and 5).
    fn make(&self) -> Disk {
        let total = self.data() / self.sector + self.clusters * self.per_cluster;
        let mut disk = vec![0; total * self.sector];
        let mut put = |at: usize, bytes: &[u8]| disk[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, b"\xeb\x58\x90TESTDISK");
        put(11, &(self.sector as u16).to_le_bytes());
        put(13, &[self.per_cluster as u8]);
        put(14, &(self.reserved() as u16).to_le_bytes());
        put(16, &[2]);
        put(17, &(self.root_entries as u16).to_le_bytes());
        put(21, &[0xf8]);
        put(32, &(total as u32).to_le_bytes());
        put(510, b"\x55\xaa");
        let table = self.reserved() * self.sector;
        if self.bits == 32 {
            put(36, &(self.table() as u32).to_le_bytes());
            put(44, &2u32.to_le_bytes());
            put(48, &1u16.to_le_bytes());
            put(66, b"\x29\x78\x56\x34\x12NO NAME    FAT32   ");
            put(self.sector, b"RRaA");
            put(self.sector + 484, b"rrAa\xff\xff\xff\xff\xff\xff\xff\xff");
            put(self.sector + 510, b"\x55\xaa");
        } else {
            put(22, &(self.table() as u16).to_le_bytes());
            put(38, b"\x29\x78\x56\x34\x12NO NAME    FAT1");
        }
        for table in [table, table + self.table() * self.sector] {
            match self.bits {
                12 => put(table, b"\xf8\xff\xff"),
                16 => put(table, b"\xf8\xff\xff\xff"),
                _ => put(table, b"\xf8\xff\xff\x0f\xff\xff\xff\x0f\xff\xff\xff\x0f"),
            }
        }
        Disk(Arc::new(Mutex::new(disk)))
    }
}

/// What a disk holds: the files with their bytes, and the directories, by path.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Reads a whole disk, and says no to everything that fsck.fat would.
struct Checker<'a> {
    format: Format,
    disk: &'a [u8],
    owner: BTreeMap<usize, String>,
    tree: Tree,
}

impl Checker<'_> {
    fn check(format: Format, disk: &[u8]) -> Tree {
        let mut checker = Checker { format, disk, owner: BTreeMap::new(), tree: Tree::new() };
        let table = format.reserved() * format.sector;
        let length = format.table() * format.sector;
        assert_eq!(disk[table..table + length], disk[table + length..table + 2 * length], "the tables differ");
        let root = match format.bits {
            32 => checker.read(2, "the root"),
            _ => disk[format.root()..format.data()].to_vec(),
        };
        checker.directory(&root, "", 0, 0);
        let used = (2..format.clusters + 2).filter(|cluster| checker.link(*cluster) != 0);
        let lost: Vec<_> = used.filter(|cluster| !checker.owner.contains_key(cluster)).collect();
        assert_eq!(lost, [], "clusters without a file");
        if format.bits == 32 {
            let free = u32::from_le_bytes(disk[format.sector + 488..][..4].try_into().unwrap()) as usize;
            assert_eq!(free, format.clusters - checker.owner.len(), "the count of free clusters");
        }
        checker.tree
    }

    fn link(&self, cluster: usize) -> usize {
        let table = &self.disk[self.format.reserved() * self.format.sector..];
        let word = |at: usize| u16::from_le_bytes([table[at], table[at + 1]]) as usize;
        match self.format.bits {
            12 if cluster % 2 == 0 => word(cluster * 3 / 2) & 0xfff,
            12 => word(cluster * 3 / 2) >> 4,
            16 => word(cluster * 2),
            _ => (word(cluster * 4) | word(cluster * 4 + 2) << 16) & 0x0fff_ffff,
        }
    }

    fn read(&mut self, first: usize, name: &str) -> Vec<u8> {
        let end = [0xff8, 0xfff8, 0x0fff_fff8][self.format.bits / 16];
        let mut bytes = Vec::new();
        let mut cluster = first;
        while cluster < end {
            assert!((2..self.format.clusters + 2).contains(&cluster), "{name} leads to cluster {cluster}");
            let other = self.owner.insert(cluster, name.into());
            assert_eq!(other, None, "{name} shares cluster {cluster}");
            let at = self.format.data() + (cluster - 2) * self.format.cluster();
            bytes.extend_from_slice(&self.disk[at..at + self.format.cluster()]);
            cluster = self.link(cluster);
        }
        bytes
    }

    fn directory(&mut self, bytes: &[u8], path: &str, own: usize, above: usize) {
        let mut long: Vec<u16> = Vec::new();
        // The number of the part of a long name that has to come, or 0 for the
        // short entry behind it.
        let (mut next, mut sum) = (None, 0);
        let mut shorts = std::collections::BTreeSet::new();
        for (slot, entry) in bytes.chunks_exact(32).enumerate() {
            if entry[0] == 0 {
                assert!(next.is_none() && bytes[slot * 32..].chunks_exact(32).all(|entry| entry[0] == 0), "{path:?}: its end");
                break;
            }
            if entry[0] == 0xe5 {
                assert_eq!(next, None, "{path:?}: a long name without its file");
                continue;
            }
            if entry[11] == 0x0f {
                let number = entry[0] & 0x3f;
                if entry[0] & 0x40 != 0 {
                    assert!(next.is_none() && (1..21).contains(&number), "{path:?}: the start of a long name");
                    sum = entry[13];
                    long.clear();
                } else {
                    assert_eq!((next, sum), (Some(number), entry[13]), "{path:?}: a long name");
                }
                let part: Vec<u16> = [1..11, 14..26, 28..32]
                    .into_iter()
                    .flat_map(|range| entry[range].chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])))
                    .collect();
                long.splice(0..0, part);
                next = Some(number - 1);
                continue;
            }
            let word = |at: usize| u16::from_le_bytes([entry[at], entry[at + 1]]) as usize;
            let first = word(26) | word(20) << 16;
            if slot < 2 && !path.is_empty() {
                assert_eq!((&entry[..11], first), [(&b".          "[..], own), (b"..         ", above)][slot], "{path:?}");
                assert_eq!(entry[11], 0x10);
                continue;
            }
            assert!(shorts.insert(entry[..11].to_vec()), "{path:?}: a short name twice");
            let name = if let Some(left) = next.take() {
                assert_eq!(left, 0, "{path:?}: part of a long name");
                let expected = entry[..11].iter().fold(0u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte));
                assert_eq!(sum, expected, "{path:?}: a long name of another file");
                let length = long.iter().position(|unit| *unit == 0).unwrap_or(long.len());
                assert!(long[length..].iter().skip(1).all(|unit| *unit == 0xffff), "{path:?}: behind a long name");
                String::from_utf16(&long[..length]).unwrap()
            } else {
                let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap().trim_end().to_string();
                match text(&entry[8..11]) {
                    end if end.is_empty() => text(&entry[..8]),
                    end => format!("{}.{end}", text(&entry[..8])),
                }
            };
            let path = format!("{path}/{name}");
            let size = u32::from_le_bytes(entry[28..32].try_into().unwrap()) as usize;
            let contents = if entry[11] & 0x10 != 0 {
                assert_eq!(size, 0, "{path:?}: a directory has no size");
                let bytes = self.read(first, &path);
                let above = if own == 0 { 0 } else { own };
                self.directory(&bytes, &path, first, above);
                None
            } else {
                let mut bytes = if first == 0 { Vec::new() } else { self.read(first, &path) };
                assert_eq!(bytes.len(), size.next_multiple_of(self.format.cluster()), "{path:?}: its clusters");
                bytes.truncate(size);
                Some(bytes)
            };
            assert!(self.tree.insert(path.clone(), contents).is_none(), "{path:?} twice");
        }
    }
}

fn mounted(disk: &Disk, options: &str) -> Result<Arc<Fat>, Errno> {
    let options = FatOptions::parse(options.as_bytes(), FatOptions::of(3, 4, 0o022))?;
    Fat::new(7, Box::new(disk.clone()), options, false)
}

fn attrs(mode: u32) -> InodeAttrs {
    InodeAttrs::new(mode, 3, 4)
}

fn file(fs: &Fat, dir: u64, name: &str) -> Result<Arc<VNode>, Errno> {
    fs.open(fs.create(dir, name.as_bytes(), NewNode::Regular { attrs: attrs(0o600) })?)
}

fn folder(fs: &Fat, dir: u64, name: &str) -> Result<u64, Errno> {
    fs.create(dir, name.as_bytes(), NewNode::Directory { attrs: attrs(0o700) })
}

fn write(fs: &Fat, node: &VNode, at: u64, bytes: &[u8]) -> Result<usize, Errno> {
    let req = WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false };
    fs.write(node, req, bytes).map(|done| done.bytes).map_err(|error| error.errno())
}

fn read(fs: &Fat, node: &VNode, at: u64, length: usize) -> Result<Vec<u8>, Errno> {
    let mut bytes = vec![0xee; length];
    let read = fs.read(node, at, &mut bytes)?;
    bytes.truncate(read);
    Ok(bytes)
}

fn resize(fs: &Fat, node: &VNode, size: u64) -> Result<(), Errno> {
    fs.resize(node, size, false, &|_| Ok(()))
}

fn remove(fs: &Fat, dir: u64, name: &str) -> Result<(), Errno> {
    let victim = fs.getattr(fs.lookup(dir, name.as_bytes())?)?;
    let request = Remove {
        directory: victim.kind == NodeKind::Directory,
        expected: victim.ino,
        owner: victim.attrs.uid,
        parent: fs.getattr(dir)?.attrs,
    };
    fs.remove(dir, name.as_bytes(), request)
}

fn rename(fs: &Fat, from: (u64, &str), to: (u64, &str), mode: RenameMode) -> Result<(), Errno> {
    fs.rename(from.0, from.1.as_bytes(), to.0, to.1.as_bytes(), mode, &|_, _, _, _| Ok(()))
}

/// The entries of a directory, in their order.
fn names(fs: &Fat, dir: u64) -> Result<Vec<(String, u64, NodeKind)>, Errno> {
    let mut found = Vec::new();
    fs.readdir(dir, 0, &mut |entry, _| {
        found.push((String::from_utf8(entry.name).unwrap(), entry.ino, entry.kind));
        Ok(true)
    })?;
    Ok(found)
}

fn listed(fs: &Fat, dir: u64) -> Vec<String> {
    names(fs, dir).unwrap().into_iter().map(|(name, ..)| name).collect()
}

/// The directory of a path, and its last name.
fn split<'a>(fs: &Fat, path: &'a str) -> (u64, &'a str) {
    let (above, name) = path.rsplit_once('/').unwrap();
    let dir = above.split('/').skip(1).fold(ROOT, |dir, name| fs.lookup(dir, name.as_bytes()).unwrap());
    (dir, name)
}

/// Unmount, and look at what is on the disk.
fn finish(fs: Arc<Fat>, format: Format, disk: &Disk) -> Tree {
    fs.shutdown("", u64::MAX).unwrap();
    assert_eq!(fs.failure(), None);
    let bytes = disk.bytes();
    assert_eq!(bytes[if format.bits == 32 { 65 } else { 37 }] & 1, 0, "not said to be unmounted");
    Checker::check(format, &bytes)
}

fn mix(format: Format, seed: u64) {
    let disk = format.make();
    let mut fs = mounted(&disk, "").unwrap();
    let mut random = Random::new(seed);
    let mut tree = Tree::new();
    let mut full = 0;
    if format.bits == 32 {
        // Little room is left, as on the other two.
        let most = file(&fs, ROOT, "most").unwrap();
        let bytes = vec![1; 60_000 * 512];
        assert_eq!(write(&fs, &most, 0, &bytes), Ok(bytes.len()));
        tree.insert("/most".into(), Some(bytes));
    }
    for step in 0..2500 {
        let folders: Vec<String> =
            tree.iter().filter(|(_, data)| data.is_none()).map(|(path, _)| path.clone()).chain([String::new()]).collect();
        let above = &folders[random.below(folders.len())];
        let number = random.below(40);
        let new = above.clone()
            + "/"
            + &match random.below(5) {
                0 => format!("FILE{number}.TXT"),
                1 => format!("lower{number}.c"),
                2 => format!("Straße mit ñ und 漢字 {number}"),
                3 => format!("a.name.of.{number}.{}", "long".repeat(1 + random.below(50))),
                _ => format!("some longer name {number}.html"),
            };
        let picked = tree.keys().filter(|path| *path != "/most").nth(random.below(tree.len().max(1))).cloned();
        let picked = picked.unwrap_or_default();
        let is_file = tree.get(&picked).is_some_and(Option::is_some);
        let open = |path: &str| {
            let (dir, name) = split(&fs, path);
            fs.open(fs.lookup(dir, name.as_bytes()).unwrap()).unwrap()
        };
        match random.below(10) {
            0 | 1 if !tree.contains_key(&new) => {
                let (dir, name) = split(&fs, &new);
                let directory = random.below(4) == 0;
                let made = if directory { folder(&fs, dir, name).map(|_| ()) } else { file(&fs, dir, name).map(|_| ()) };
                match made {
                    Ok(()) => _ = tree.insert(new, (!directory).then(Vec::new)),
                    Err(error) => assert_eq!(error, Errno(ENOSPC)),
                }
            }
            2..=4 if is_file => {
                let node = open(&picked);
                let data = tree.get_mut(&picked).unwrap().as_mut().unwrap();
                let at = random.below(data.len() + 5000);
                let length = 1 + random.below(300_000);
                let bytes = random.bytes(length);
                let written = write(&fs, &node, at as u64, &bytes).unwrap_or_else(|error| {
                    assert_eq!(error, Errno(ENOSPC));
                    0
                });
                full += u32::from(written < length);
                if written != 0 {
                    data.resize(data.len().max(at + written), 0);
                    data[at..at + written].copy_from_slice(&bytes[..written]);
                }
                assert_eq!(fs.getattr(node.ino).unwrap().size, data.len() as u64);
            }
            5 if is_file => {
                let node = open(&picked);
                let data = tree.get_mut(&picked).unwrap().as_mut().unwrap();
                let size = random.below(2 * data.len() + 2);
                match resize(&fs, &node, size as u64) {
                    Ok(()) => data.resize(size, 0),
                    Err(error) => assert_eq!((error, size > data.len()), (Errno(ENOSPC), true)),
                }
            }
            6 | 7 if !picked.is_empty() => {
                let (dir, name) = split(&fs, &picked);
                let below = tree.keys().any(|path| path.starts_with(&format!("{picked}/")));
                match remove(&fs, dir, name) {
                    Ok(()) => assert!(tree.remove(&picked).is_some() && !below),
                    Err(error) => assert!(error == Errno(ENOTEMPTY) && below, "{picked}: {error:?}"),
                }
            }
            8 if !picked.is_empty() && !new.starts_with(&format!("{picked}/")) => {
                let there = tree.get(&new).map(Option::is_some);
                let result = rename(&fs, split(&fs, &picked), split(&fs, &new), RenameMode::Replace);
                if there.is_some_and(|other| other != is_file) {
                    assert_eq!(result, Err(Errno(if is_file { EISDIR } else { ENOTDIR })));
                } else if result.is_ok() {
                    let moved: Vec<_> =
                        tree.keys().filter(|path| **path == picked || path.starts_with(&format!("{picked}/"))).cloned().collect();
                    for path in moved {
                        let data = tree.remove(&path).unwrap();
                        tree.insert(new.clone() + &path[picked.len()..], data);
                    }
                } else {
                    let below = tree.keys().any(|path| path.starts_with(&format!("{new}/")));
                    assert_eq!(result, Err(Errno(if below { ENOTEMPTY } else { ENOSPC })), "{picked} to {new}");
                }
            }
            _ => {}
        }
        if step % 500 == 499 {
            assert!(finish(fs, format, &disk) == tree, "{format:?}: step {step}");
            fs = mounted(&disk, "").unwrap();
            for (path, data) in &tree {
                let (dir, name) = split(&fs, path);
                let node = fs.open(fs.lookup(dir, name.as_bytes()).unwrap()).unwrap();
                if let Some(data) = data {
                    assert!(read(&fs, &node, 0, data.len() + 1).unwrap() == *data, "{path}");
                }
            }
        }
    }
    assert!(full != 0 && tree.len() > 20, "{format:?}: {full} times full, {} files", tree.len());
    finish(fs, format, &disk);
    if let Some(folder) = std::env::var_os("FAT_IMAGES") {
        let folder = std::path::Path::new(&folder);
        std::fs::write(folder.join(format!("fat{}.img", format.bits)), disk.bytes()).unwrap();
        let sums = tree.iter().map(|(path, data)| match data {
            Some(data) => format!("{} {path}\n", data.iter().fold(0u64, |sum, byte| sum + u64::from(*byte))),
            None => format!("- {path}\n"),
        });
        std::fs::write(folder.join(format!("fat{}.txt", format.bits)), sums.collect::<String>()).unwrap();
    }
}

#[test]
fn a_long_mix_of_changes_leaves_a_whole_fat12() {
    with_unix_time(NOW, || mix(FAT12, 1));
}

#[test]
fn a_long_mix_of_changes_leaves_a_whole_fat16() {
    with_unix_time(NOW, || mix(FAT16, 2));
    with_unix_time(NOW, || mix(Format { sector: 1024, per_cluster: 1, clusters: 4200, ..FAT16 }, 3));
}

#[test]
fn a_long_mix_of_changes_leaves_a_whole_fat32() {
    with_unix_time(NOW, || mix(FAT32, 4));
}

/// Everything that a program can ask of the filesystem, once.
fn use_all(fs: &Fat) {
    let mut folders = vec![ROOT];
    let mut files = Vec::new();
    let mut seen = 0;
    while let Some(dir) = folders.pop() {
        seen += 1;
        if seen > 12 {
            break;
        }
        for (name, ino, kind) in names(fs, dir).unwrap_or_default().into_iter().take(40) {
            let _ = fs.getattr(ino);
            let Ok(ino) = fs.lookup(dir, name.as_bytes()) else { continue };
            if kind == NodeKind::Directory {
                folders.push(ino);
            } else if let (Ok(node), Ok(attrs)) = (fs.open(ino), fs.getattr(ino)) {
                for at in [0, 5000, 40_000, attrs.size.saturating_sub(10)] {
                    let _ = read(fs, &node, at, 1000);
                }
            }
            files.push((dir, name, kind));
        }
    }
    let _ = fs.statfs();
    let _ = folder(fs, ROOT, "a new folder");
    if let Ok(node) = file(fs, ROOT, "a new file") {
        let _ = write(fs, &node, 700, &[9; 9000]);
    }
    for (index, (dir, name, kind)) in files.iter().enumerate().take(14) {
        if let Some(node) = fs.lookup(*dir, name.as_bytes()).ok().filter(|_| *kind == NodeKind::Regular) {
            if let Ok(node) = fs.open(node) {
                let _ = write(fs, &node, 100 + 3000 * index as u64, &[8; 3000]);
                let _ = resize(fs, &node, 2000);
            }
        }
        if index % 3 == 0 {
            let to = if index % 2 == 0 { "moved" } else { "a new folder" };
            let _ = rename(fs, (*dir, name), (ROOT, to), [RenameMode::Replace, RenameMode::Exchange][index % 2]);
        }
        let _ = remove(fs, *dir, name);
    }
    let _ = fs.sync();
}

fn damaged(format: Format) {
    let disk = format.make();
    let fs = mounted(&disk, "").unwrap();
    for (dir, name) in [(ROOT, "one"), (ROOT, "a folder with a longer name")] {
        let dir = folder(&fs, dir, name).unwrap();
        for number in 0..4 {
            let node = file(&fs, dir, &format!("file number {number}")).unwrap();
            write(&fs, &node, 0, &vec![number; 3000 * number as usize]).unwrap();
        }
        folder(&fs, dir, "below").unwrap();
    }
    let node = file(&fs, ROOT, "LARGE").unwrap();
    write(&fs, &node, 0, &[5; 50_000]).unwrap();
    drop(node);
    finish(fs, format, &disk);
    let whole = disk.bytes();
    let table = format.reserved() * format.sector;
    let places = [
        11..90,
        format.sector..format.sector + 512,
        table..table + 400,
        table..table + 400,
        format.root()..format.data() + 16 * format.cluster(),
        format.root()..format.root() + 512,
    ];
    let mut some = 0;
    for case in 0..10_000 {
        let mut random = Random::new(case);
        let mut bytes = whole.clone();
        damage(&mut bytes, &places, &mut random);
        let disk = Disk(Arc::new(Mutex::new(bytes)));
        if let Ok(fs) = mounted(&disk, "") {
            some += 1;
            use_all(&fs);
            let _ = fs.shutdown("", u64::MAX);
        }
    }
    assert!(some > 4000, "only {some} of the damaged disks were mounted");
}

#[test]
fn ten_thousand_damaged_fat12_disks_stop_nothing() {
    with_unix_time(NOW, || damaged(Format { clusters: 300, root_entries: 64, ..FAT12 }));
}

#[test]
fn ten_thousand_damaged_fat16_disks_stop_nothing() {
    with_unix_time(NOW, || damaged(Format { clusters: 4100, per_cluster: 1, root_entries: 64, ..FAT16 }));
}

#[test]
fn ten_thousand_damaged_fat32_disks_stop_nothing() {
    with_unix_time(NOW, || damaged(Format { clusters: 300, ..FAT32 }));
}

#[test]
fn names_are_those_of_linux() {
    let disk = FAT16.make();
    let fs = mounted(&disk, "").unwrap();
    let made = |name: &str| file(&fs, ROOT, name).map(|_| ());
    for (name, error) in [
        ("a:b", EINVAL),
        ("what?", EINVAL),
        ("back\\slash", EINVAL),
        ("new\nline", EINVAL),
        ("space ", EINVAL),
        ("...", ENOENT),
    ] {
        assert_eq!(made(name), Err(Errno(error)), "{name:?}");
    }
    assert_eq!(made(&"n".repeat(256)), Err(Errno(ENAMETOOLONG)));
    let longest = "ñ".repeat(255);
    for name in ["README.TXT", "Mixed.Case", ".hidden", "dots..", "ÀÉ.txt", "漢字", "a+b", &longest] {
        assert_eq!(made(name), Ok(()), "{name:?}");
    }
    let expected = ["README.TXT", "Mixed.Case", ".hidden", "dots", "ÀÉ.txt", "漢字", "a+b", &longest];
    assert_eq!(listed(&fs, ROOT), expected);
    // Case tells no two names apart, and a short name is one too.
    let same = |one: &str, other: &str| {
        assert_eq!(fs.lookup(ROOT, one.as_bytes()), fs.lookup(ROOT, other.as_bytes()), "{one:?} and {other:?}");
        assert!(fs.lookup(ROOT, one.as_bytes()).is_ok(), "{one:?}");
    };
    same("readme.txt", "README.TXT");
    same("àé.TXT", "ÀÉ.txt");
    same("dots...", "dots");
    same("MIXED~1.CAS", "Mixed.Case");
    assert_eq!(made("readme.TXT"), Err(Errno(EEXIST)));
    // A name over another keeps the spelling that is there.
    rename(&fs, (ROOT, "a+b"), (ROOT, "readme.txt"), RenameMode::Replace).unwrap();
    assert_eq!(listed(&fs, ROOT)[0], "README.TXT");
    assert_eq!(rename(&fs, (ROOT, "README.TXT"), (ROOT, "Readme.txt"), RenameMode::Replace), Ok(()));
    assert_eq!(listed(&fs, ROOT)[0], "README.TXT");
    // Many names with one beginning get short names of their own.
    let dir = folder(&fs, ROOT, "many").unwrap();
    for number in 0..300 {
        file(&fs, dir, &format!("the same beginning {number}")).unwrap();
    }
    for name in ["link", "pipe"] {
        let node = match name {
            "link" => NewNode::Symlink { attrs: attrs(0o777), target: b"dots" },
            _ => NewNode::Fifo { attrs: attrs(0o600) },
        };
        assert_eq!(fs.create(ROOT, name.as_bytes(), node), Err(Errno(EPERM)));
    }
    assert_eq!(finish(fs, FAT16, &disk).len(), 308);
}

/// An entry as another system writes it, with NT's marks for lower case.
#[test]
fn short_names_show_as_the_mount_says() {
    let disk = FAT16.make();
    let entry = |name: &[u8; 11], lower: u8| {
        let mut entry = [0; 32];
        entry[..11].copy_from_slice(name);
        (entry[11], entry[12]) = (0x20, lower);
        entry
    };
    let root = FAT16.root();
    disk.0.lock().unwrap()[root..root + 32].copy_from_slice(&entry(b"PROGRAM EXE", 0x18));
    disk.0.lock().unwrap()[root + 32..root + 64].copy_from_slice(&entry(b"\x05\x81      TWO", 0));
    for (options, names) in [
        ("", ["program.exe", "σü.TWO"]),
        ("shortname=lower", ["program.exe", "σü.two"]),
        ("shortname=win95", ["PROGRAM.EXE", "σü.TWO"]),
    ] {
        let fs = mounted(&disk, options).unwrap();
        assert_eq!(listed(&fs, ROOT), names, "{options}");
        for name in names {
            assert!(fs.lookup(ROOT, name.as_bytes()).is_ok(), "{name}");
        }
        fs.shutdown("", u64::MAX).unwrap();
    }
}

#[test]
fn owners_modes_and_times_are_what_the_format_can_keep() {
    let disk = FAT12.make();
    let fs = mounted(&disk, "uid=5,gid=6,fmask=133,dmask=027").unwrap();
    let node = with_unix_time(NOW + 1, || file(&fs, ROOT, "f")).unwrap();
    let seen = |ino: u64| fs.getattr(ino).unwrap();
    let NodeAttrs { attrs, times, nlink, .. } = seen(node.ino);
    assert_eq!((attrs.mode, attrs.uid, attrs.gid, nlink), (0o100644, Kuid::stored(5), Kgid::stored(6), 1));
    // Two seconds for a change, a day for a read.
    assert_eq!((times.mtime.sec, times.ctime.sec), (NOW as i64, NOW as i64));
    assert_eq!((times.atime.sec, times.btime.unwrap().sec), (NOW as i64 / 86_400 * 86_400, NOW as i64 + 1));
    let dir = folder(&fs, ROOT, "d").unwrap();
    folder(&fs, dir, "below").unwrap();
    assert_eq!((seen(dir).attrs.mode, seen(dir).nlink, seen(ROOT).nlink), (0o040750, 3, 3));
    let set = |wanted: SetAttr| fs.setattr(node.ino, wanted);
    let none = SetAttr { expected: None, mode: None, uid: None, gid: None, atime: None, mtime: None };
    assert_eq!(set(SetAttr { uid: Some(Kuid::stored(1)), ..none }), Err(Errno(EPERM)));
    assert_eq!(set(SetAttr { uid: Some(Kuid::stored(5)), gid: Some(Kgid::stored(6)), ..none }), Ok(()));
    assert_eq!(set(SetAttr { mode: Some(0o4644), ..none }), Err(Errno(EPERM)));
    set(SetAttr { mode: Some(0o444), ..none }).unwrap();
    assert_eq!(seen(node.ino).attrs.mode, 0o100444);
    let time = Timestamp { sec: 1_000_000_000, nsec: 0 };
    set(SetAttr { mode: Some(0o644), mtime: Some(time), ..none }).unwrap();
    assert_eq!((seen(node.ino).attrs.mode, seen(node.ino).times.mtime), (0o100644, time));
    // Before 1980 there is nothing.
    set(SetAttr { mtime: Some(Timestamp { sec: 0, nsec: 0 }), ..none }).unwrap();
    assert_eq!(seen(node.ino).times.mtime.sec, 315_532_800);
    let mut shown = String::new();
    fs.super_options(&mut shown).unwrap();
    assert_eq!(shown, ",uid=5,gid=6,fmask=0133,dmask=0027,codepage=437,iocharset=utf8,shortname=mixed,errors=remount-ro");
    // What is shown can be asked for.
    assert!(mounted(&FAT12.make(), &shown).is_ok());
    for wrong in ["uid=x", "umask=1000", "umask=8", "codepage=850", "dots", "iocharset=koi8-r"] {
        assert_eq!(mounted(&FAT12.make(), wrong).err(), Some(Errno(EINVAL)), "{wrong}");
    }
}

#[test]
fn a_removed_file_and_a_moved_one_stay_with_who_has_them_open() {
    let disk = FAT12.make();
    let fs = mounted(&disk, "").unwrap();
    let free = || fs.statfs().unwrap().free_blocks;
    let before = free();
    let gone = file(&fs, ROOT, "gone").unwrap();
    write(&fs, &gone, 0, &[1; 2000]).unwrap();
    let kept = file(&fs, ROOT, "kept").unwrap();
    write(&fs, &kept, 0, b"kept").unwrap();
    remove(&fs, ROOT, "gone").unwrap();
    // A watch of it ends with its last open.
    static ENDED: AtomicU64 = AtomicU64::new(0);
    gone::mark(&gone, |_, ino| ENDED.store(ino, Ordering::Relaxed));
    let (ino, again) = (gone.ino, fs.open(gone.ino).unwrap());
    // A file that takes the place of its entry is another one.
    let other = file(&fs, ROOT, "GONE").unwrap();
    assert_ne!(other.ino, gone.ino);
    write(&fs, &gone, 1000, &[2; 2000]).unwrap();
    assert_eq!(read(&fs, &gone, 999, 2).unwrap(), [1, 2]);
    assert_eq!((fs.getattr(gone.ino).unwrap().nlink, fs.getattr(other.ino).unwrap().size), (0, 0));
    assert_eq!(before - free(), 7);
    let dir = folder(&fs, ROOT, "dir").unwrap();
    rename(&fs, (ROOT, "kept"), (dir, "a longer name"), RenameMode::Replace).unwrap();
    assert_eq!(fs.lookup(dir, b"a longer name"), Ok(kept.ino));
    assert_eq!(names(&fs, dir).unwrap()[0].1, kept.ino);
    write(&fs, &kept, 4, b" it").unwrap();
    assert_eq!(rename(&fs, (ROOT, "dir"), (dir, "x"), RenameMode::Replace), Err(Errno(EINVAL)));
    rename(&fs, (ROOT, "dir"), (ROOT, "GONE"), RenameMode::Exchange).unwrap();
    assert_eq!(fs.lookup(ROOT, b"gone"), Ok(dir));
    drop(gone);
    assert_eq!(ENDED.load(Ordering::Relaxed), 0);
    drop(again);
    assert_eq!(ENDED.load(Ordering::Relaxed), ino);
    let tree = finish(fs, FAT12, &disk);
    let expected = [("/GONE", None), ("/GONE/a longer name", Some(b"kept it".to_vec())), ("/dir", Some(Vec::new()))];
    assert_eq!(tree, expected.map(|(path, data)| (path.to_string(), data)).into());
}

#[test]
fn a_store_through_a_mapping_reaches_the_file() {
    let disk = FAT16.make();
    let fs = mounted(&disk, "").unwrap();
    let node = file(&fs, ROOT, "f").unwrap();
    write(&fs, &node, 0, &[1; 8192]).unwrap();
    let mapping = bind_host(node.clone(), 8192, true, true, true);
    write(&fs, &node, 10, b"write").unwrap();
    assert_eq!((10..15).map(|at| mapping.load(at).unwrap()).collect::<Vec<_>>(), b"write");
    for (at, byte) in b"store".iter().enumerate() {
        mapping.store(5000 + at as u64, *byte).unwrap();
    }
    assert_eq!(read(&fs, &node, 5000, 5).unwrap(), b"store");
    sync_range(&node, 0, u64::MAX).unwrap();
    mapping.store(5005, b'd').unwrap();
    drop(mapping);
    while fs.service().unwrap() {}
    assert_eq!(node.map.resident_indices(), []);
    assert_eq!(read(&fs, &node, 5000, 6).unwrap(), b"stored");
    drop(node);
    let tree = finish(fs, FAT16, &disk);
    assert_eq!(tree["/f"].as_ref().unwrap()[5000..5006], *b"stored");
}

/// A disk that was not unmounted stays marked, so that a checker sees to it.
#[test]
fn only_a_clean_disk_is_marked_clean() {
    for (format, at) in [(FAT12, 37), (FAT16, 37), (FAT32, 65)] {
        let disk = format.make();
        let fs = mounted(&disk, "").unwrap();
        assert_eq!(disk.bytes()[at] & 1, 1);
        // The machine stops here.
        drop(fs);
        let fs = mounted(&disk, "").unwrap();
        fs.shutdown("", u64::MAX).unwrap();
        assert_eq!(disk.bytes()[at] & 1, 1, "{format:?}");
    }
}

/// What a disk was told, in order. One request is one event: a disk writes a
/// sector whole, but may put off what comes before the next flush.
enum Event {
    Write(usize, Vec<u8>),
    Flush,
    /// From here on these files must have a name.
    Named(Vec<u32>),
}

#[derive(Clone)]
struct Recorder {
    disk: Disk,
    events: Arc<Mutex<Vec<Event>>>,
}

impl BlockDevice for Recorder {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }
    fn write_blocks(&self, block: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let (at, bytes) = (block as usize * 512, &bytes[..count * 512]);
        self.disk.0.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        // A power cut can leave any of the sectors of one request.
        let sectors = bytes.chunks(512).enumerate();
        self.events.lock().unwrap().extend(sectors.map(|(sector, bytes)| Event::Write(at + sector * 512, bytes.to_vec())));
        Ok(())
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        self.disk.num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.events.lock().unwrap().push(Event::Flush);
        Ok(())
    }
}

/// Byte `at` of file number `file`, which every write of these tests has.
fn mark(file: u32, at: usize) -> u8 {
    let word = if at % 8 < 4 { file } else { (at / 8) as u32 };
    word.to_le_bytes()[at % 4]
}

/// Reads what a power cut left. Clusters may be without a file, and a file or
/// a directory may have two names. No name may lead to a free cluster, to less
/// than its file has, or to what another file wrote, no file may be without a
/// name, and `..` leads to a directory that has a name of the one it is in.
struct Survivor<'a> {
    checker: Checker<'a>,
    /// The clusters, and the first one of the chain that they are in.
    chains: BTreeMap<usize, usize>,
    files: std::collections::BTreeSet<u32>,
    /// Where the `..` of a directory leads, and which directories name it, by
    /// their first clusters, with 0 for the root.
    above: BTreeMap<usize, usize>,
    named_by: std::collections::BTreeSet<(usize, usize)>,
}

impl Survivor<'_> {
    fn check(format: Format, disk: &[u8], named: &[u32]) -> Result<(), String> {
        let checker = Checker { format, disk, owner: BTreeMap::new(), tree: Tree::new() };
        let mut survivor = Survivor {
            checker, chains: BTreeMap::new(), files: Default::default(), above: BTreeMap::new(), named_by: Default::default(),
        };
        let root = match format.bits {
            32 => survivor.read(2, "the root")?.unwrap(),
            _ => disk[format.root()..format.data()].to_vec(),
        };
        survivor.directory(&root, "", 0)?;
        if let Some((own, above)) = survivor.above.iter().find(|(own, above)| !survivor.named_by.contains(&(**own, **above))) {
            return Err(format!("the .. of directory {own} leads to {above}, and its names are in {:?}", survivor.named_by));
        }
        match named.iter().find(|file| !survivor.files.contains(file)) {
            Some(file) => Err(format!("file {file} has no name")),
            None => Ok(()),
        }
    }

    /// None for a chain that was read under another name.
    fn read(&mut self, first: usize, name: &str) -> Result<Option<Vec<u8>>, String> {
        let format = self.checker.format;
        if self.chains.get(&first) == Some(&first) {
            return Ok(None);
        }
        let end = [0xff8, 0xfff8, 0x0fff_fff8][format.bits / 16];
        let (mut bytes, mut cluster) = (Vec::new(), first);
        while cluster < end {
            if !(2..format.clusters + 2).contains(&cluster) || self.checker.link(cluster) == 0 {
                return Err(format!("{name} leads to cluster {cluster}, which is free or not there"));
            }
            if self.chains.insert(cluster, first).is_some() {
                return Err(format!("{name} has cluster {cluster} of another file"));
            }
            let at = format.data() + (cluster - 2) * format.cluster();
            bytes.extend_from_slice(&self.checker.disk[at..at + format.cluster()]);
            cluster = self.checker.link(cluster);
        }
        Ok(Some(bytes))
    }

    fn directory(&mut self, bytes: &[u8], path: &str, own: usize) -> Result<(), String> {
        for entry in bytes.chunks_exact(32).take_while(|entry| entry[0] != 0) {
            let word = |at: usize| u16::from_le_bytes([entry[at], entry[at + 1]]) as usize;
            let (first, size) = (word(26) | word(20) << 16, word(28) | word(30) << 16);
            if entry[..2] == *b".." {
                self.above.insert(own, first);
            }
            if entry[0] == 0xe5 || entry[11] == 0x0f || entry[0] == b'.' {
                continue;
            }
            let path = format!("{path}/{}", String::from_utf8_lossy(&entry[..11]));
            if entry[11] & 0x10 != 0 {
                self.named_by.insert((first, own));
                let Some(bytes) = self.read(first, &path)? else { continue };
                if bytes[..11] != *b".          " || u16::from_le_bytes([bytes[26], bytes[27]]) as usize != first & 0xffff {
                    return Err(format!("{path} is no directory"));
                }
                self.directory(&bytes, &path, first)?;
            } else if first != 0 {
                let Some(bytes) = self.read(first, &path)? else { continue };
                if bytes.len() < size {
                    return Err(format!("{path} has {} bytes of {size}", bytes.len()));
                }
                let Some(number) = bytes.first_chunk().filter(|_| size >= 4) else { continue };
                let file = u32::from_le_bytes(*number);
                if let Some(at) = (0..size).find(|at| bytes[*at] != mark(file, *at)) {
                    return Err(format!("{path}: byte {at} of {size} is not that of file {file}"));
                }
                self.files.insert(file);
            } else if size != 0 {
                return Err(format!("{path} has no cluster and {size} bytes"));
            }
        }
        Ok(())
    }
}

/// Run `work`, which says what must have a name, and cut the power after every
/// request that it caused, and with any of the last ones lost.
fn cut(format: Format, before: impl FnOnce(&Fat), work: impl FnOnce(&Fat, &mut dyn FnMut(Vec<u32>))) -> usize {
    let disk = format.make();
    let fs = mounted(&disk, "").unwrap();
    before(&fs);
    // The count that FAT32 keeps is unknown on a new disk.
    fs.statfs().unwrap();
    finish(fs, format, &disk);
    cut_on(format, disk, work)
}

/// `cut`, on a disk that has something.
fn cut_on(format: Format, disk: Disk, work: impl FnOnce(&Fat, &mut dyn FnMut(Vec<u32>))) -> usize {
    let mut now = disk.bytes();
    let recorder = Recorder { disk, events: Arc::default() };
    let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
    let fs = Fat::new(7, Box::new(recorder.clone()), options, false).unwrap();
    work(&fs, &mut |files| recorder.events.lock().unwrap().push(Event::Named(files)));
    fs.shutdown("", u64::MAX).unwrap();
    drop(fs);
    Checker::check(format, &recorder.disk.bytes());
    let (mut settled, mut waiting, mut named) = (now.clone(), Vec::new(), Vec::new());
    let mut random = Random::new(9);
    let mut cuts = 0;
    let put = |disk: &mut [u8], (at, bytes): &(usize, Vec<u8>)| disk[*at..*at + bytes.len()].copy_from_slice(bytes);
    for (number, event) in std::mem::take(&mut *recorder.events.lock().unwrap()).into_iter().enumerate() {
        match event {
            Event::Named(files) => named = files,
            Event::Flush => {
                for write in waiting.drain(..) {
                    put(&mut settled, &write);
                }
            }
            Event::Write(at, bytes) => {
                waiting.push((at, bytes));
                put(&mut now, waiting.last().unwrap());
                let cut = Survivor::check(format, &now, &named);
                assert_eq!(cut, Ok(()), "{format:?}: a cut after sector {number}");
                for _ in 0..if waiting.len() > 1 { 2 } else { 0 } {
                    let mut some = settled.clone();
                    waiting.iter().filter(|_| random.below(2) == 0).for_each(|write| put(&mut some, write));
                    let cut = Survivor::check(format, &some, &named);
                    assert_eq!(cut, Ok(()), "{format:?}: a cut after sector {number}, with some lost");
                    cuts += 1;
                }
                cuts += 1;
            }
        }
    }
    cuts
}

fn write_marked(fs: &Fat, node: &VNode, number: u32, from: usize, to: usize) -> usize {
    let bytes: Vec<u8> = (from..to).map(|at| mark(number, at)).collect();
    match write(fs, node, from as u64, &bytes) {
        Ok(written) => from + written,
        Err(error) => {
            assert_eq!(error, Errno(ENOSPC));
            from
        }
    }
}

/// Files that grow, shrink, move, and go, with everything on the disk at times.
fn change_and_cut(format: Format, seed: u64, steps: usize) {
    let mut random = Random::new(seed);
    let scale = format.cluster() / 512;
    // By path: the number and the length, or a directory.
    let mut tree: BTreeMap<String, Option<(u32, usize)>> = BTreeMap::new();
    let mut last = 0;
    let cuts = cut(format, |_| (), |fs, named| {
        // What was on the disk at once with its name, and was not removed since.
        let mut safe: Vec<u32> = Vec::new();
        for _ in 0..steps {
            let folders: Vec<String> =
                tree.iter().filter(|(_, file)| file.is_none()).map(|(path, _)| path.clone()).chain([String::new()]).collect();
            let name = match random.below(3) {
                0 => format!("F{}", random.below(12)),
                1 => format!("a longer name {}", random.below(12)),
                _ => format!("{} of {}", "long ".repeat(12), random.below(12)),
            };
            let new = format!("{}/{name}", folders[random.below(folders.len())]);
            let picked = tree.keys().nth(random.below(tree.len().max(1))).cloned().unwrap_or_default();
            let there = tree.get(&new).copied();
            let mut lose = |file: Option<Option<(u32, usize)>>| {
                if let Some(Some((number, _))) = file {
                    safe.retain(|safe| *safe != number);
                    named(safe.clone());
                }
            };
            match random.below(12) {
                0 | 1 if there.is_none() => {
                    let (dir, name) = split(fs, &new);
                    if random.below(3) == 0 {
                        if folder(fs, dir, name).is_ok() {
                            tree.insert(new, None);
                        }
                    } else if let Ok(node) = file(fs, dir, name) {
                        last += 1;
                        let length = write_marked(fs, &node, last, 0, 8 + random.below(4000 * scale));
                        tree.insert(new, Some((last, length)));
                    }
                }
                2..=4 => {
                    let Some(Some((number, length))) = tree.get_mut(&picked) else { continue };
                    let (dir, name) = split(fs, &picked);
                    let node = fs.open(fs.lookup(dir, name.as_bytes()).unwrap()).unwrap();
                    if random.below(3) != 0 {
                        *length = write_marked(fs, &node, *number, *length, *length + 1 + random.below(5000 * scale));
                    } else {
                        // One that lost its number is known no more.
                        let size = if random.below(4) == 0 { 0 } else { (*length).min(8 + random.below(*length + 1)) };
                        if size < 8 {
                            lose(Some(Some((*number, 0))));
                        }
                        resize(fs, &node, size as u64).unwrap();
                        *length = size;
                    }
                }
                5 if !picked.is_empty() => {
                    let below = tree.keys().any(|path| path.starts_with(&format!("{picked}/")));
                    if !below {
                        lose(tree.remove(&picked));
                        let (dir, name) = split(fs, &picked);
                        remove(fs, dir, name).unwrap();
                    }
                }
                6..=9 if !picked.is_empty() && picked != new && !new.starts_with(&format!("{picked}/")) => {
                    let exchange = there.is_some() && random.below(2) == 0 && !picked.starts_with(&format!("{new}/"));
                    let mode = if exchange { RenameMode::Exchange } else { RenameMode::Replace };
                    let below = tree.keys().any(|path| path.starts_with(&format!("{new}/")));
                    if !exchange && there.is_some_and(|there| there.is_none() != tree[&picked].is_none() || below) {
                        continue;
                    }
                    if !exchange {
                        lose(there);
                    }
                    if let Err(error) = rename(fs, split(fs, &picked), split(fs, &new), mode) {
                        assert_eq!(error, Errno(ENOSPC));
                        continue;
                    }
                    let taken = |tree: &mut BTreeMap<String, _>, from: &str| -> Vec<_> {
                        let inside = format!("{from}/");
                        let keys: Vec<_> = tree.keys().filter(|path| *path == from || path.starts_with(&inside)).cloned().collect();
                        keys.into_iter().map(|path| (path[from.len()..].to_string(), tree.remove(&path).unwrap())).collect()
                    };
                    let (one, other) = (taken(&mut tree, &picked), taken(&mut tree, &new));
                    tree.extend(one.into_iter().map(|(rest, file)| (new.clone() + &rest, file)));
                    if exchange {
                        tree.extend(other.into_iter().map(|(rest, file)| (picked.clone() + &rest, file)));
                    }
                }
                10 => _ = fs.service().unwrap(),
                11 => fs.sync().unwrap(),
                _ => continue,
            }
            if random.below(8) == 0 {
                fs.sync().unwrap();
                safe = tree.values().flatten().filter(|(_, length)| *length >= 8).map(|(number, _)| *number).collect();
                named(safe.clone());
            }
        }
    });
    assert!(cuts > steps, "{cuts} cuts");
}

#[test]
fn no_power_cut_leaves_a_wrong_name_or_a_file_without_one() {
    with_unix_time(NOW, || {
        for seed in 1..5 {
            change_and_cut(Format { clusters: 400, root_entries: 64, ..FAT12 }, seed, 700);
            change_and_cut(Format { clusters: 400, ..FAT32 }, 10 + seed, 700);
        }
        change_and_cut(Format { clusters: 4100, per_cluster: 1, root_entries: 64, ..FAT16 }, 20, 500);
        // Clusters and sectors of other sizes, and table entries in two sectors.
        for (seed, (sector, per_cluster, clusters)) in
            [(512, 1, 1500), (512, 2, 800), (512, 8, 360), (1024, 1, 700), (4096, 1, 350)].into_iter().enumerate()
        {
            change_and_cut(Format { bits: 12, sector, per_cluster, clusters, root_entries: 128 }, 30 + seed as u64, 400);
            let clusters = clusters.min(400);
            change_and_cut(Format { bits: 32, sector, per_cluster, clusters, root_entries: 0 }, 40 + seed as u64, 200);
        }
        change_and_cut(Format { clusters: 4100, root_entries: 64, ..FAT16 }, 50, 100);
    });
}

/// A disk of another system, with these chains of clusters, one for each file:
/// file `n` is `Fn`, and its last cluster is not full.
fn foreign(format: Format, chains: &[&[usize]]) -> Disk {
    let made = format.make();
    let mut disk = made.0.lock().unwrap();
    let ends = [0xfff, 0xffff, 0x0fff_ffff][format.bits / 16];
    for (number, chain) in chains.iter().enumerate() {
        let size = chain.len() * format.cluster() - 5;
        for (index, cluster) in chain.iter().enumerate() {
            let next = chain.get(index + 1).copied().unwrap_or(ends);
            for copy in 0..2 {
                let table = (format.reserved() + copy * format.table()) * format.sector;
                // Bit by bit, as section 4 numbers them.
                for bit in 0..format.bits {
                    let at = cluster * format.bits + bit;
                    disk[table + at / 8] |= ((next >> bit & 1) as u8) << (at % 8);
                }
            }
            let at = format.data() + (cluster - 2) * format.cluster();
            for byte in 0..format.cluster() {
                disk[at + byte] = mark(number as u32 + 1, index * format.cluster() + byte);
            }
        }
        let root = if format.bits == 32 { format.data() } else { format.root() } + number * 32;
        disk[root..root + 12].copy_from_slice(b"F0          ");
        disk[root + 1] += number as u8 + 1;
        disk[root + 26..root + 28].copy_from_slice(&(chain[0] as u16).to_le_bytes());
        disk[root + 28..root + 32].copy_from_slice(&(size as u32).to_le_bytes());
    }
    drop(disk);
    made
}

/// On FAT12 the entries of clusters 341, 682, 1365, and others lie in two
/// sectors, of which a power cut can leave one. Chains that another system
/// made start with them, end with them, and pass over them.
#[test]
fn a_table_entry_in_two_sectors_never_leads_astray() {
    let chains: [&[usize]; 11] = [
        &[10, 341, 0x056],
        &[10, 341, 0x05a],
        &[341, 0x056, 20],
        &[30, 682, 0x100, 31],
        &[30, 682, 0x0f9],
        &[341],
        &[30, 682],
        &[682, 341],
        &[30, 341, 682, 31],
        &[340, 341, 342, 343, 344],
        &[681, 682, 683, 1364, 1365, 1366],
    ];
    with_unix_time(NOW, || {
        for (bits, per_cluster) in [(12, 1), (12, 4), (32, 1)] {
            let format = Format { bits, sector: 512, per_cluster, clusters: 1500, root_entries: if bits == 32 { 0 } else { 64 } };
            let cluster = format.cluster();
            for chain in chains {
                let length = chain.len() * cluster - 5;
                for size in (0..=chain.len()).flat_map(|count| [count * cluster, count * cluster + 100]) {
                    cut_on(format, foreign(format, &[chain]), |fs, named| {
                        named(if size >= 8 { vec![1] } else { vec![] });
                        let node = fs.open(fs.lookup(ROOT, b"F1").unwrap()).unwrap();
                        if size < length {
                            resize(fs, &node, size as u64).unwrap();
                            fs.service().unwrap();
                        }
                        // Once in the group of the change before, and once alone.
                        for more in [cluster, 3 * cluster, 1] {
                            let from = fs.getattr(node.ino).unwrap().size as usize;
                            assert_eq!(write_marked(fs, &node, 1, from, from + more), from + more);
                            if more != cluster {
                                fs.service().unwrap();
                            }
                        }
                        resize(fs, &node, size as u64).unwrap();
                    });
                }
                cut_on(format, foreign(format, &[chain]), |fs, _| remove(fs, ROOT, "F1").unwrap());
            }
        }
    });
}

/// A file is cut at such an entry while no cluster is free, or just one more.
#[test]
fn a_file_is_cut_at_an_entry_in_two_sectors_on_a_full_disk() {
    let format = Format { clusters: 600, root_entries: 64, ..FAT12 };
    with_unix_time(NOW, || {
        for (free, chain) in [(0, &[10, 341, 0x056, 0x057][..]), (0, &[10, 341, 0x056]), (1, &[10, 341, 0x056]), (0, &[341, 0x056])] {
            let others: Vec<usize> = (2..602).filter(|cluster| !chain.contains(cluster)).skip(free).collect();
            let disk = foreign(format, &[chain, &others]);
            let size = 512 * (chain.iter().position(|cluster| *cluster == 341).unwrap() + 1);
            let work = |fs: &Fat, named: &mut dyn FnMut(Vec<u32>)| {
                named(vec![1, 2]);
                let node = fs.open(fs.lookup(ROOT, b"F1").unwrap()).unwrap();
                resize(fs, &node, size as u64).unwrap();
                fs.sync().unwrap();
                // What stays behind the end of the file is used again.
                assert_eq!(write_marked(fs, &node, 1, size, size + 512), size + 512);
                fs.sync().unwrap();
                resize(fs, &node, size as u64 - 1).unwrap();
                drop(node);
                remove(fs, ROOT, "F2").unwrap();
                named(vec![1]);
                fs.sync().unwrap();
                let node = fs.open(fs.lookup(ROOT, b"F1").unwrap()).unwrap();
                resize(fs, &node, size as u64 - 2).unwrap();
            };
            cut_on(format, disk, work);
        }
    });
}

/// The one free cluster has such an entry: a new file gets it, or one that is
/// there already, and both can change later.
#[test]
fn the_last_free_cluster_is_used_also_if_its_entry_lies_in_two_sectors() {
    let format = Format { clusters: 700, root_entries: 64, ..FAT12 };
    with_unix_time(NOW, || {
        for (free, new) in [(341, true), (682, true), (341, false), (682, false)] {
            let others: Vec<usize> = (3..702).filter(|cluster| *cluster != free).collect();
            let disk = foreign(format, &[&[2], &others]);
            cut_on(format, disk, |fs, named| {
                named(vec![1, 2]);
                let (node, number, from) = if new {
                    (file(fs, ROOT, "new").unwrap(), 3, 0)
                } else {
                    (fs.open(fs.lookup(ROOT, b"F1").unwrap()).unwrap(), 1, 507)
                };
                assert_eq!(fs.statfs().unwrap().free_blocks, 1);
                let end = if new { 512 } else { 1024 };
                assert_eq!(write_marked(fs, &node, number, from, 2000), end, "cluster {free}");
                assert_eq!(fs.statfs().unwrap().free_blocks, 0);
                assert!(folder(fs, ROOT, "none").is_err());
                fs.sync().unwrap();
                named(vec![1, 2, number]);
                resize(fs, &fs.open(fs.lookup(ROOT, b"F2").unwrap()).unwrap(), 300 * 512).unwrap();
                fs.sync().unwrap();
                assert_eq!(write_marked(fs, &node, number, end, 9000), 9000);
                fs.sync().unwrap();
                resize(fs, &node, end as u64 - 1).unwrap();
            });
        }
    });
}

/// The two cases of a review: a removal, and a move to another directory, each
/// alone.
#[test]
fn a_power_cut_in_a_removal_or_a_move_loses_nothing_else() {
    let format = Format { clusters: 400, ..FAT32 };
    let before = |fs: &Fat| {
        for (number, name) in ["stays", "goes"].iter().enumerate() {
            let node = file(fs, ROOT, name).unwrap();
            write_marked(fs, &node, number as u32 + 1, 0, 3000);
        }
        folder(fs, ROOT, "folder").unwrap();
    };
    with_unix_time(NOW, || {
        cut(format, before, |fs, named| {
            named(vec![1]);
            remove(fs, ROOT, "goes").unwrap();
        });
        // A folder that moves to one with a higher cluster, which is written
        // later, takes the place of an empty one, and changes places.
        for (format, size) in [(format, 1), (Format { clusters: 400, ..FAT12 }, 1), (Format { clusters: 4100, ..FAT16 }, 4)] {
            let before = |fs: &Fat| {
                for name in ["moves", "one", "two"] {
                    folder(fs, ROOT, name).unwrap();
                }
                let node = file(fs, fs.lookup(ROOT, b"moves").unwrap(), "file").unwrap();
                write_marked(fs, &node, 1, 0, 3000 * size);
                let two = fs.lookup(ROOT, b"two").unwrap();
                folder(fs, two, "empty").unwrap();
                folder(fs, two, "other").unwrap();
            };
            cut(format, before, |fs, named| {
                named(vec![1]);
                let [one, two] = ["one", "two"].map(|name| fs.lookup(ROOT, name.as_bytes()).unwrap());
                rename(fs, (ROOT, "moves"), (one, "moved"), RenameMode::NoReplace).unwrap();
                fs.sync().unwrap();
                rename(fs, (one, "moved"), (two, "empty"), RenameMode::Replace).unwrap();
                fs.sync().unwrap();
                rename(fs, (two, "other"), (one, "other"), RenameMode::Replace).unwrap();
                rename(fs, (two, "empty"), (one, "other"), RenameMode::Exchange).unwrap();
                fs.sync().unwrap();
                // Twice before anything is written, and then without its first one.
                rename(fs, (one, "other"), (two, "again"), RenameMode::Replace).unwrap();
                rename(fs, (two, "again"), (ROOT, "back"), RenameMode::Replace).unwrap();
                remove(fs, ROOT, "one").unwrap();
            });
        }
        cut(format, before, |fs, named| {
            named(vec![1, 2]);
            let folder = fs.lookup(ROOT, b"folder").unwrap();
            // Enough others that the two names are in different sectors.
            for number in 0..20 {
                file(fs, folder, &format!("a longer name {number}")).unwrap();
            }
            fs.sync().unwrap();
            rename(fs, (ROOT, "goes"), (folder, "moved"), RenameMode::Replace).unwrap();
            rename(fs, (ROOT, "stays"), (folder, "moved"), RenameMode::Exchange).unwrap();
        });
    });
}

/// A chain that comes back to itself has no end, and is no file's.
#[test]
fn a_chain_that_comes_back_to_itself_is_an_error() {
    let format = Format { clusters: 400, ..FAT32 };
    let disk = format.make();
    let fs = mounted(&disk, "").unwrap();
    let node = file(&fs, ROOT, "ring").unwrap();
    write(&fs, &node, 0, &[7; 100 * 512]).unwrap();
    drop(node);
    let tree = finish(fs, format, &disk);
    assert_eq!(tree.len(), 1);
    // The root has cluster 2, and the file 3 to 102: 5 leads back to 3.
    let link = format.reserved() * 512 + 5 * 4;
    for table in [link, link + format.table() * 512] {
        disk.0.lock().unwrap()[table..table + 4].copy_from_slice(&3u32.to_le_bytes());
    }
    let fs = mounted(&disk, "").unwrap();
    let node = fs.open(fs.lookup(ROOT, b"ring").unwrap()).unwrap();
    assert_eq!(read(&fs, &node, 0, 4096), Err(Errno(EIO)));
    assert_eq!(write(&fs, &node, 0, &[1; 10]), Err(Errno(EIO)));
    drop(node);
    let free = fs.statfs().unwrap().free_blocks;
    remove(&fs, ROOT, "ring").unwrap();
    fs.sync().unwrap();
    assert_eq!(fs.statfs().unwrap().free_blocks, free + 3);
}

/// Two files whose clusters alternate: every cluster is a run of its own, and
/// more of them than are kept.
#[test]
fn a_file_in_many_pieces_is_read_cut_and_removed_in_line_with_its_length() {
    let format = Format { clusters: 500_000, ..FAT32 };
    let disk = format.make();
    let fs = mounted(&disk, "").unwrap();
    let length = 240_000 * 512;
    let node = file(&fs, ROOT, "ONE").unwrap();
    write(&fs, &node, 0, &(0..2 * length).map(|at| mark(1, at / 1024 * 512 + at % 512)).collect::<Vec<_>>()).unwrap();
    drop(node);
    file(&fs, ROOT, "TWO").unwrap();
    finish(fs, format, &disk);
    {
        // Of the clusters from 3 on, every second one goes to the other file.
        let disk = &mut disk.0.lock().unwrap();
        for table in [0, format.table() * 512] {
            for cluster in 3..480_003 {
                let next = if cluster + 2 < 480_003 { cluster as u32 + 2 } else { 0x0fff_ffff };
                let at = 32 * 512 + table + cluster * 4;
                disk[at..at + 4].copy_from_slice(&next.to_le_bytes());
            }
        }
        for (slot, first) in [(0, 3u16), (1, 4)] {
            let at = format.data() + slot * 32;
            assert!(disk[at..].starts_with([b"ONE", b"TWO"][slot]));
            disk[at + 26..at + 28].copy_from_slice(&first.to_le_bytes());
            disk[at + 28..at + 32].copy_from_slice(&(length as u32).to_le_bytes());
        }
    }
    let fs = mounted(&disk, "").unwrap();
    let open = |name: &str| fs.open(fs.lookup(ROOT, name.as_bytes()).unwrap()).unwrap();
    let (one, two) = (open("one"), open("two"));
    for node in [&one, &two] {
        for at in (0..length).step_by(1 << 20).chain([77_777, length - 5000, 5_000_001]) {
            let bytes = read(&fs, node, at as u64, 5000).unwrap();
            assert!(bytes.iter().enumerate().all(|(more, byte)| *byte == mark(1, at + more)), "at {at}");
        }
    }
    write_marked(&fs, &one, 1, length - 100, length + 5000);
    write_marked(&fs, &two, 1, 1_234_567, 1_300_000);
    // A step for each cluster that goes, and not for each pair of them.
    let start = std::time::Instant::now();
    resize(&fs, &one, 60_000_123).unwrap();
    assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
    resize(&fs, &two, 0).unwrap();
    write_marked(&fs, &one, 1, 60_000_123, 60_500_000);
    remove(&fs, ROOT, "two").unwrap();
    drop((one, two));
    let tree = finish(fs, format, &disk);
    let one = tree["/ONE"].as_ref().unwrap();
    assert!(tree.len() == 1 && one.len() == 60_500_000 && one.iter().enumerate().all(|(at, byte)| *byte == mark(1, at)));
}

/// The count that FAT32 keeps is right also when nothing was written.
#[test]
fn a_removal_alone_leaves_the_right_count_of_free_clusters() {
    let format = Format { clusters: 400, ..FAT32 };
    let disk = format.make();
    let fs = mounted(&disk, "").unwrap();
    write(&fs, &file(&fs, ROOT, "f").unwrap(), 0, &[1; 5000]).unwrap();
    finish(fs, format, &disk);
    let fs = mounted(&disk, "").unwrap();
    remove(&fs, ROOT, "f").unwrap();
    assert!(finish(fs, format, &disk).is_empty());
}

/// A filesystem for mount `id` with a file that is only in memory, and its disk.
pub(crate) fn unwritten(id: usize) -> (Arc<Fat>, Disk) {
    let disk = FAT16.make();
    let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
    let fs = Fat::new(id, Box::new(disk.clone()), options, false).unwrap();
    write(&fs, &file(&fs, ROOT, "f").unwrap(), 0, b"some bytes").unwrap();
    (fs, disk)
}

/// What that file holds on the disk, if it is there.
pub(crate) fn on_disk(disk: &Disk) -> Option<Vec<u8>> {
    let fs = mounted(disk, "").unwrap();
    let node = fs.open(fs.lookup(ROOT, b"f").ok()?).unwrap();
    Some(read(&fs, &node, 0, 100).unwrap())
}

/// A disk on which writes to some sectors fail.
#[derive(Clone)]
struct Failing(Disk, Arc<Mutex<std::ops::Range<u64>>>);

impl BlockDevice for Failing {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if self.1.lock().unwrap().contains(&block) { Err(BlockError::IoError) } else { self.0.write_block(block, bytes) }
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        self.0.num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

/// The table, the root, and then nothing can be written.
#[test]
fn a_write_that_fails_later_is_told_until_the_end() {
    for broken in [1..2, FAT16.root() as u64 / 512..FAT16.data() as u64 / 512, 0..u64::MAX] {
        let disk = Failing(FAT16.make(), Arc::new(Mutex::new(0..0)));
        let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
        let fs = Fat::new(7, Box::new(disk.clone()), options, false).unwrap();
        let node = file(&fs, ROOT, "f").unwrap();
        write(&fs, &node, 0, b"some bytes").unwrap();
        *disk.1.lock().unwrap() = broken.clone();
        // The thread that writes a second later.
        assert_eq!(fs.service(), Err(Errno(EIO)), "{broken:?}");
        *disk.1.lock().unwrap() = 0..0;
        for _ in 0..2 {
            assert_eq!(fs.sync(), Err(Errno(EIO)));
            assert_eq!(fs.fsync(&node, false), Err(Errno(EIO)));
            assert_eq!(fs.shutdown("", u64::MAX), Err(Errno(EIO)));
        }
        assert!(fs.failure().is_some() && fs.read_only().unwrap());
        assert_eq!(write(&fs, &node, 0, b"more"), Err(Errno(EROFS)));
        assert_eq!(fs.service(), Ok(false));
        // What is only in memory is there until the end.
        assert_eq!((listed(&fs, ROOT), read(&fs, &node, 0, 20)), (vec!["f".to_string()], Ok(b"some bytes".to_vec())));
    }
}

/// umount2(2): a filesystem that has stopped for good ends with any unmount, or with the last
/// user's end after MNT_DETACH, and the log says so, once. The unmount is EIO unless somebody
/// was told before it began. Defect: a failure that only the kernel's own writing had met, and
/// one that came in a forced unmount, ended in a success.
#[test]
fn a_failed_filesystem_is_given_up_by_an_unmount_and_with_its_last_user() {
    use crate::statfs_support::{mount as registry, unmount, TEST_MOUNTS};
    let _serial = TEST_MOUNTS.lock();
    for ((failed_before, told), given_up) in [(false, false), (true, false), (true, true)].into_iter()
        .flat_map(|before| [0, unmount::MNT_FORCE, unmount::MNT_DETACH].map(|flags| (before, flags)))
    {
        let disk = Failing(FAT16.make(), Arc::new(Mutex::new(0..0)));
        let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
        let fs = Fat::new(4_715, Box::new(disk.clone()), options, false).unwrap();
        registry::register(registry::MountPoint::new(
            4_715, b"/fat-by-force".to_vec(), "vfat", Default::default(),
            registry::Backend::Fs(fs.clone()), ROOT, Some((0, 4_715)), Some((0, 2)),
        )).unwrap();
        let node = file(&fs, ROOT, "f").unwrap();
        write(&fs, &node, 0, b"some bytes").unwrap();
        drop(node);
        *disk.1.lock().unwrap() = 0..u64::MAX;
        let was = disk.0.bytes();
        if failed_before {
            assert_eq!(fs.service(), Err(Errno(EIO)));
        }
        if told {
            let fs: Arc<dyn FileSystem> = fs.clone();
            assert_eq!(registry::heard(&fs, fs.sync()), Err(Errno(EIO)));
        }
        let lost = || unmount::kernel::LOST.take().len();
        let user = registry::pin(4_715).unwrap();
        if given_up != unmount::MNT_DETACH {
            assert_eq!((unmount::unmount(4_715, given_up), lost()), (Err(Errno(EBUSY)), 0), "with a user");
            drop(user);
            let said = if told { Ok(()) } else { Err(Errno(EIO)) };
            assert_eq!(unmount::unmount(4_715, given_up), said, "failed before: {failed_before}, told: {told}");
        } else {
            assert_eq!((unmount::unmount(4_715, given_up), lost()), (Ok(()), 0));
            assert_eq!((listed(&fs, ROOT), registry::enter((0, 4_715)).is_some()), (vec!["f".to_string()], false));
            drop(user);
            assert_eq!(unmount::end_idle(), None, "nothing is to be asked again");
        }
        assert!(registry::filesystem(4_715).is_err());
        assert_eq!(lost(), 1);
        assert!(fs.failure().is_some());
        assert!(disk.0.bytes() == was);
    }
}

/// A filesystem that is unmounted has ten seconds to stop, FAT as every other. Defect: it
/// never looked at the clock. What it could not begin in time is still there.
#[test]
fn a_shutdown_past_its_deadline_begins_nothing_more() {
    use crate::time::SINCE_BOOT;
    const SECOND: u64 = 1_000_000_000;
    let disk = FAT16.make();
    let fs = mounted(&disk, "").unwrap();
    write(&fs, &file(&fs, ROOT, "f").unwrap(), 0, b"some bytes").unwrap();
    SINCE_BOOT.set(11);
    let was = disk.bytes();
    assert_eq!(fs.shutdown("", 11 * SECOND), Err(Errno(ETIMEDOUT)));
    assert!(disk.bytes() == was && fs.failure().is_none());
    write(&fs, &file(&fs, ROOT, "g").unwrap(), 0, b"more").unwrap();
    assert_eq!(fs.shutdown("", 12 * SECOND), Ok(()));
    let mut names = listed(&mounted(&disk, "").unwrap(), ROOT);
    names.sort_unstable();
    assert_eq!(names, ["f", "g"]);
}

#[test]
fn an_active_swap_file_keeps_its_name() {
    let fs = mounted(&FAT32.make(), "").unwrap();
    crate::swap_files::check(&*fs, false);
    crate::swap_files::check_writes(&*fs);
}

/// A disk that waits in a flush until it is let go.
struct Slow(Disk, Arc<(Mutex<u32>, std::sync::Condvar)>);

impl BlockDevice for Slow {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.0.write_block(block, bytes)
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        self.0.num_blocks()
    }
    /// 1 asks for the next flush to stop, 2 says that it has, and 0 lets it go. 3 lets it
    /// go without memory, and every one after it.
    fn flush(&self) -> Result<(), BlockError> {
        let mut state = self.1 .0.lock().unwrap();
        if *state == 1 {
            *state = 2;
            self.1 .1.notify_all();
            while *state == 2 {
                state = self.1 .1.wait(state).unwrap();
            }
        }
        if *state == 3 { Err(BlockError::OutOfMemory) } else { Ok(()) }
    }
}

pub(crate) type Gate = Arc<(Mutex<u32>, std::sync::Condvar)>;

/// A filesystem on such a disk, mounted as `id`, with something to write.
pub(crate) fn waiting(id: usize) -> (Arc<Fat>, Gate) {
    let gate = Gate::default();
    let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
    let fs = Fat::new(id, Box::new(Slow(FAT12.make(), gate.clone())), options, false).unwrap();
    write(&fs, &file(&fs, ROOT, "f").unwrap(), 0, b"some bytes").unwrap();
    (fs, gate)
}

#[test]
fn a_disk_that_waits_stops_no_other_filesystem() {
    let gate = Arc::new((Mutex::new(0), std::sync::Condvar::new()));
    let options = FatOptions::parse(b"", FatOptions::of(3, 4, 0o022)).unwrap();
    let slow = Fat::new(7, Box::new(Slow(FAT12.make(), gate.clone())), options, false).unwrap();
    let other = mounted(&FAT12.make(), "").unwrap();
    let rounds = crate::fat::Rounds::new();
    rounds.register(&slow).unwrap();
    rounds.register(&other).unwrap();
    write(&slow, &file(&slow, ROOT, "f").unwrap(), 0, b"some bytes").unwrap();
    *gate.0.lock().unwrap() = 1;
    std::thread::scope(|scope| {
        let pass = scope.spawn(|| rounds.pass(0));
        let mut state = gate.0.lock().unwrap();
        while *state != 2 {
            state = gate.1.wait(state).unwrap();
        }
        drop(state);
        // While the first waits for its disk, the second comes to an end, and
        // a third to life.
        let (done, answer) = std::sync::mpsc::channel();
        let (rounds, other) = (&rounds, &other);
        scope.spawn(move || {
            rounds.forget(other, |busy| assert!(!busy.load(std::sync::atomic::Ordering::SeqCst)));
            rounds.register(other).unwrap();
            done.send(()).unwrap();
        });
        let answer = answer.recv_timeout(std::time::Duration::from_secs(20));
        *gate.0.lock().unwrap() = 0;
        gate.1.notify_all();
        // The first one's own end waits for its pass.
        rounds.forget(&slow, |busy| {
            while busy.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::yield_now();
            }
        });
        assert!(answer.is_ok());
        assert_eq!(pass.join().unwrap(), Some(false));
    });
    assert_eq!(rounds.pass(0), Some(false));
    assert_eq!(rounds.pass(1), None);
}
