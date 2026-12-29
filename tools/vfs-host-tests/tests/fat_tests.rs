//! FAT through the VFS interface that the system calls use, on disks that the
//! tests format, and check, by the Microsoft FAT Specification alone.
//!
//! With `FAT_IMAGES=FOLDER` the long mix leaves its disks there, for the
//! checkers and drivers of other systems.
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
        mount_request::FatOptions, FileSystem, NewNode, NodeAttrs, NodeKind, Remove, RenameMode, SetAttr, Timestamp,
        VNode, WriteAt, WriteReq,
    },
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

const ROOT: u64 = 1;
/// December 28, 2026, 12:00:00.
const NOW: u64 = 1_798_459_200;

#[derive(Clone)]
struct Disk(Arc<Mutex<Vec<u8>>>);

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
    fs.shutdown("", 0).unwrap();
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
            let _ = fs.shutdown("", 0);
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
        fs.shutdown("", 0).unwrap();
    }
}

#[test]
fn owners_modes_and_times_are_what_the_format_can_keep() {
    let disk = FAT12.make();
    let fs = mounted(&disk, "uid=5,gid=6,fmask=133,dmask=027").unwrap();
    let node = with_unix_time(NOW + 1, || file(&fs, ROOT, "f")).unwrap();
    let seen = |ino: u64| fs.getattr(ino).unwrap();
    let NodeAttrs { attrs, times, nlink, .. } = seen(node.ino);
    assert_eq!((attrs.mode, attrs.uid, attrs.gid, nlink), (0o100644, 5, 6, 1));
    // Two seconds for a change, a day for a read.
    assert_eq!((times.mtime.sec, times.ctime.sec), (NOW as i64, NOW as i64));
    assert_eq!((times.atime.sec, times.btime.unwrap().sec), (NOW as i64 / 86_400 * 86_400, NOW as i64 + 1));
    let dir = folder(&fs, ROOT, "d").unwrap();
    folder(&fs, dir, "below").unwrap();
    assert_eq!((seen(dir).attrs.mode, seen(dir).nlink, seen(ROOT).nlink), (0o040750, 3, 3));
    let set = |wanted: SetAttr| fs.setattr(node.ino, wanted);
    let none = SetAttr { expected: None, mode: None, uid: None, gid: None, atime: None, mtime: None };
    assert_eq!(set(SetAttr { uid: Some(1), ..none }), Err(Errno(EPERM)));
    assert_eq!(set(SetAttr { uid: Some(5), gid: Some(6), ..none }), Ok(()));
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
        fs.shutdown("", 0).unwrap();
        assert_eq!(disk.bytes()[at] & 1, 1, "{format:?}");
    }
}
