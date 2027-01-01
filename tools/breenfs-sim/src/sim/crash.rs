//! Crash mode (docs/fs/breenfs-design.md section 5) and fault injection.
//!
//! Workloads are ACE-style: up to three core operations, each optionally
//! followed by an fsync, run through the VFS adapter on a small volume with
//! the disk recording each write and flush. A power loss is replayed at
//! each flush boundary: the durable image plus a bounded family of subsets
//! of the writes issued since (the empty and the full set, each subset when there are few,
//! otherwise prefixes, single omissions and singles), and torn variants that
//! keep a prefix of one write's sectors. Each crash image must pass
//! `breenfs-check --full` (warnings allowed: abandoned slots are expected),
//! mount with the real recovery code, take a new file and its fsync, and
//! hold exactly the namespace and contents of the state after some
//! operation (a commit's state: prefix consistency). That operation is no
//! later than the last one started before the crash, and no earlier than
//! the first state holding the last change to each file whose fsync was
//! acknowledged before the crash window (POSIX promises the file, not the
//! volume). Renames are atomic by the same test: the recovered state is one
//! of whole states, before or after. `BREENFS_SIM_CRASH_SELFTEST` is the
//! negative control: a device that loses its last completed flush, which
//! must be reported as lost fsyncs.
use super::disk::{SimDisk, Track};
use super::image;
use super::world::{on_park, reset_parks, Fs, YieldWait};
use crate::block::cache::{bound_for_memory, BufferCache};
use crate::breenfs::vfs::measurement;
use crate::fs::attrs::InodeAttrs;
use crate::fs::errno::Errno;
use crate::fs::vfs::{falloc, mount, FileSystem, NewNode, NodeKind, Remove, RenameMode, SetAttr, WriteAt, WriteReq};
use libjson::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

mod writers;

const VOLUME: u64 = 64 << 20; // breenfs-mkfs's smallest volume, 16384 blocks
const ENOSPC: i32 = 28;

/// Mount with the real recovery code. A foreground that parks runs one
/// pass of this mount's commit worker: no worker thread runs here, and a
/// wait for its receipt would otherwise not end.
fn mount_disk(disk: Arc<SimDisk>) -> Result<Arc<Fs>, Errno> {
    let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(256 << 20)));
    let fs = Fs::mount_writable(disk, cache, mount::allocate_id()?, 1)?;
    let weak = Arc::downgrade(&fs);
    on_park(Some(Box::new(move || {
        if let Some(fs) = weak.upgrade() {
            let _ = measurement::service_at(&fs, u64::MAX / 4);
        }
    })));
    Ok(fs)
}

fn walk(fs: &dyn FileSystem, path: &str) -> Result<u64, Errno> {
    let mut ino = fs.root()?;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        ino = fs.lookup(ino, part.as_bytes())?;
    }
    Ok(ino)
}

fn split<'a>(fs: &dyn FileSystem, path: &'a str) -> Result<(u64, &'a [u8]), Errno> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    Ok((walk(fs, dir)?, name.as_bytes()))
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Create(&'static str),
    Mkdir(&'static str),
    Append(&'static str, usize),
    Overwrite(&'static str, u64, usize),
    Fsync(&'static str),
    Rename(&'static str, &'static str),
    Link(&'static str, &'static str),
    Unlink(&'static str),
    Truncate(&'static str, u64),
    Chmod(&'static str, u16),
    /// fallocate(2) with a hole punched, or blocks allocated within the size.
    Punch(&'static str, u64, u64),
    Allocate(&'static str, u64, u64),
    /// Append until the volume has no room for another page.
    Fill(&'static str),
    /// Write every other page, so that the file has this many extents.
    Tear(&'static str, u64),
    /// A timestamp touch (a FIFO-style write's mtime) at a clock the
    /// operation's sequence number sets, applied by the getattr after it.
    Touch(&'static str),
    /// The commit worker's deadline pass: a publication nobody waits for.
    Background,
}

impl Op {
    /// The file a following fsync targets (its name after the operation).
    fn target(self) -> Option<&'static str> {
        match self {
            Op::Create(p) | Op::Append(p, _) | Op::Overwrite(p, _, _) | Op::Truncate(p, _) | Op::Chmod(p, _)
                | Op::Touch(p) | Op::Punch(p, ..) | Op::Allocate(p, ..) | Op::Fill(p) | Op::Tear(p, _) => Some(p),
            Op::Rename(_, to) | Op::Link(_, to) => Some(to),
            _ => None,
        }
    }
}

/// Distinct bytes per operation, so a recovered file shows which writes it holds.
fn pattern(seq: usize, len: usize) -> Vec<u8> {
    (0..len).map(|i| (seq as u32).wrapping_mul(97).wrapping_add(i as u32 / 512) as u8 ^ (i as u8)).collect()
}

fn write_at(fs: &dyn FileSystem, path: &str, at: Option<u64>, data: &[u8]) -> Result<(), Errno> {
    let ino = walk(fs, path)?;
    let node = fs.open(ino)?;
    let offset = match at {
        Some(offset) => offset,
        None => fs.getattr(ino)?.size,
    };
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    let written = fs.write(&node, req, data).map_err(|error| error.errno())?;
    if written.bytes != data.len() {
        return Err(Errno(ENOSPC));
    }
    Ok(())
}

pub fn apply(fs: &Arc<Fs>, op: Op, seq: usize) -> Result<(), Errno> {
    reset_parks();
    let dynfs: &dyn FileSystem = fs.as_ref();
    match op {
        Op::Create(path) => {
            let (dir, name) = split(dynfs, path)?;
            dynfs.create_open(dir, name, NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)), &mut |_| Ok(()))
        }
        Op::Mkdir(path) => {
            let (dir, name) = split(dynfs, path)?;
            dynfs.create(dir, name, NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).map(drop)
        }
        Op::Append(path, len) => write_at(dynfs, path, None, &pattern(seq, len)),
        Op::Overwrite(path, offset, len) => write_at(dynfs, path, Some(offset), &pattern(seq, len)),
        Op::Fsync(path) => {
            let node = dynfs.open(walk(dynfs, path)?)?;
            dynfs.fsync(&node, false)
        }
        Op::Rename(from, to) => {
            let (from_dir, from_name) = split(dynfs, from)?;
            let (to_dir, to_name) = split(dynfs, to)?;
            dynfs.rename(from_dir, from_name, to_dir, to_name, RenameMode::Replace, &|_, _, _, _| Ok(()))
        }
        Op::Link(from, to) => {
            let ino = walk(dynfs, from)?;
            let (dir, name) = split(dynfs, to)?;
            dynfs.link(ino, dir, name, &|_, _| Ok(()))
        }
        Op::Unlink(path) => {
            let (dir, name) = split(dynfs, path)?;
            let ino = dynfs.lookup(dir, name)?;
            let victim = dynfs.getattr(ino)?;
            let parent = dynfs.getattr(dir)?;
            dynfs.remove(dir, name, Remove { directory: false, expected: ino, owner: victim.attrs.uid, parent: parent.attrs })
        }
        Op::Truncate(path, size) => {
            let node = dynfs.open(walk(dynfs, path)?)?;
            dynfs.resize(&node, size, false, &|_| Ok(()))
        }
        Op::Chmod(path, mode) => {
            let ino = walk(dynfs, path)?;
            dynfs.setattr(ino, SetAttr { mode: Some(mode), ..SetAttr::default() })
        }
        Op::Punch(path, offset, len) | Op::Allocate(path, offset, len) => {
            let node = dynfs.open(walk(dynfs, path)?)?;
            let hole = if matches!(op, Op::Punch(..)) { falloc::PUNCH_HOLE } else { 0 };
            dynfs.fallocate(&node, falloc::KEEP_SIZE | hole, offset, len, false)
        }
        Op::Fill(path) => {
            for len in [1 << 20, 4096] {
                loop {
                    match write_at(dynfs, path, None, &pattern(seq, len)) {
                        Ok(()) => {}
                        Err(Errno(ENOSPC)) => break,
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(())
        }
        Op::Tear(path, extents) => {
            for n in 0..extents { write_at(dynfs, path, Some(n * 8192), &pattern(seq + n as usize, 4096))?; }
            Ok(())
        }
        Op::Touch(path) => {
            let ino = walk(dynfs, path)?;
            let node = dynfs.open(ino)?;
            crate::time::with_unix_time(1_000 + seq as u64, || dynfs.touch(&node, false));
            dynfs.getattr(ino).map(drop)
        }
        Op::Background => measurement::service_at(fs, u64::MAX / 4).map(drop),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    ino: u64,
    kind: u8,
    mode: u32,
    nlink: u64,
    size: u64,
    data: u64,
}

type State = BTreeMap<String, Entry>;

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    }
}

/// Each regular file's bytes, by inode number.
type Contents = BTreeMap<u64, Vec<u8>>;

/// The namespace under the root, with each file's attributes and a hash of
/// its contents (timestamps excluded).
fn snapshot(fs: &dyn FileSystem) -> Result<State, Errno> {
    snapshot_full(fs).map(|(state, _)| state)
}

/// `snapshot`, with each regular file's bytes.
fn snapshot_full(fs: &dyn FileSystem) -> Result<(State, Contents), Errno> {
    let mut contents = Contents::new();
    let mut state = State::new();
    let mut dirs = vec![(String::new(), fs.root()?)];
    while let Some((path, dir)) = dirs.pop() {
        let mut names = Vec::new();
        fs.readdir(dir, 0, &mut |entry, _| {
            names.push((entry.name.clone(), entry.ino));
            Ok(true)
        })?;
        for (name, ino) in names {
            let child = format!("{path}/{}", String::from_utf8_lossy(&name));
            let attrs = fs.getattr(ino)?;
            let mut data = 0xcbf2_9ce4_8422_2325u64;
            match attrs.kind {
                NodeKind::Directory => dirs.push((child.clone(), ino)),
                NodeKind::Regular => {
                    let node = fs.open(ino)?;
                    let mut buffer = vec![0u8; 64 << 10];
                    let mut bytes = Vec::new();
                    let mut offset = 0;
                    while offset < attrs.size {
                        let n = fs.read(&node, offset, &mut buffer)?;
                        if n == 0 {
                            break;
                        }
                        fnv(&mut data, &buffer[..n]);
                        bytes.extend_from_slice(&buffer[..n]);
                        offset += n as u64;
                    }
                    if offset != attrs.size {
                        data ^= 0xdead;
                    }
                    contents.insert(ino, bytes);
                }
                _ => {}
            }
            state.insert(child, Entry { ino, kind: attrs.kind as u8, mode: attrs.attrs.mode, nlink: attrs.nlink, size: attrs.size, data });
        }
    }
    Ok((state, contents))
}

/// Design 3.1's statement as a check, for per-file entries (design 3.9,
/// open question 8 option b). The recovered namespace, sizes included,
/// equals some state P in `lo..=hi`; each regular file's byte at each
/// offset is that inode's byte (0x00 past its size) at some state from
/// `floor[ino]` (its last acknowledged fsync's state, else the first) to P.
/// So file data may lag the namespace but not lead it, and does not fall
/// behind an acknowledged fsync of that file.
fn allowed_per_file(
    recovered: &State,
    bytes: &Contents,
    states: &[State],
    contents: &[Contents],
    lo: usize,
    hi: usize,
    floor: &BTreeMap<u64, usize>,
) -> bool {
    let same_names = |a: &State, b: &State| {
        a.len() == b.len()
            && a.iter().zip(b).all(|((pa, ea), (pb, eb))| {
                pa == pb && ea.ino == eb.ino && ea.kind == eb.kind && ea.nlink == eb.nlink && ea.size == eb.size
            })
    };
    (lo..=hi.max(lo)).any(|p| {
        same_names(recovered, &states[p])
            && recovered.values().filter(|e| e.kind == NodeKind::Regular as u8).all(|entry| {
                let Some(data) = bytes.get(&entry.ino) else { return false };
                if contents[p].get(&entry.ino) == Some(data) { return true; }
                let from = floor.get(&entry.ino).copied().unwrap_or(0).min(p);
                data.iter().enumerate().all(|(offset, &byte)| {
                    (from..=p).any(|k| {
                        let at = contents[k].get(&entry.ino).map_or(0, |old| old.get(offset).copied().unwrap_or(0));
                        at == byte
                    })
                })
            })
    })
}

/// breenfs-check runs, a few at a time.
struct Checker {
    exe: &'static str,
    dir: PathBuf,
    next: usize,
    running: Vec<(String, Child, PathBuf)>,
    pub run: usize,
    pub failures: Vec<String>,
}

impl Checker {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("breenfs-sim-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self { exe: env!("CARGO_BIN_FILE_BREENFS_breenfs-check"), dir, next: 0, running: Vec::new(), run: 0, failures: Vec::new() }
    }

    fn submit(&mut self, case: String, disk: &SimDisk) {
        while self.running.len() >= 8 {
            self.reap_one();
        }
        let path = self.dir.join(format!("{}.img", self.next));
        self.next += 1;
        disk.write_sparse(&path).unwrap();
        let child = Command::new(self.exe)
            .arg("--full")
            .arg(&path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        self.running.push((case, child, path));
    }

    fn reap_one(&mut self) {
        let (case, child, path) = self.running.remove(0);
        let output = child.wait_with_output().unwrap();
        let _ = std::fs::remove_file(&path);
        self.run += 1;
        // 0 clean, 1 warnings only (abandoned slots after a crash).
        if !matches!(output.status.code(), Some(0 | 1)) {
            let text = String::from_utf8_lossy(&output.stdout);
            let first: Vec<&str> = text.lines().filter(|l| l.starts_with("error")).take(3).collect();
            self.failures.push(format!("{case}: breenfs-check {:?} {}", output.status.code(), first.join("; ")));
        }
    }

    fn finish(mut self) -> (usize, Vec<String>) {
        while !self.running.is_empty() {
            self.reap_one();
        }
        let _ = std::fs::remove_dir(&self.dir);
        (self.run, self.failures)
    }
}

/// The populated starting volume: `/a` (8 KiB), `/b` (1 KiB), `/d/x` (2 KiB), committed.
/// `full`: with `/log` (2 MiB) and `/old` (1 MiB) as well, and `/big`, which
/// takes the rest.
/// `torn`: with `/torn`, a published file of 1200 extents.
fn base_volume(kind: Base) -> Result<SimDisk, String> {
    let (full, torn) = (kind == Base::Full, kind == Base::Torn);
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount base: errno {}", e.0))?;
    let setup = [
        Op::Mkdir("d"),
        Op::Create("a"),
        Op::Append("a", 8192),
        Op::Create("b"),
        Op::Append("b", 1024),
        Op::Create("d/x"),
        Op::Append("d/x", 2048),
        Op::Fsync("a"),
    ];
    let fill = [
        Op::Create("log"),
        Op::Append("log", 2 << 20),
        Op::Create("old"),
        Op::Append("old", 1 << 20),
        Op::Create("big"),
        Op::Fill("big"),
    ];
    for (seq, op) in setup.into_iter().chain(fill.into_iter().filter(|_| full)).enumerate() {
        apply(&fs, op, 1000 + seq).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    for op in [Op::Create("torn"), Op::Tear("torn", 1200), Op::Background, Op::Background].into_iter().filter(|_| torn) {
        apply(&fs, op, 1100).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    // Commits give back what the filling replaced, which is filled as well. What
    // is left then is less than the nodes that one more page may need.
    let mut left = u64::MAX;
    for _ in 0..if full { 20 } else { 0 } {
        for op in [Op::Background, Op::Background, Op::Background, Op::Fill("big"), Op::Fsync("big")] {
            apply(&fs, op, 2000).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
        }
        left = fs.statfs().map_err(|e| format!("statfs: errno {}", e.0))?.available_blocks;
        if left < 256 { break; }
    }
    if full && left >= 256 { return Err(format!("{left} blocks are left on the full volume")); }
    // A used ring holds stale bytes past its head (earlier laps' entries)
    // rather than 0x00. Fill the region from the head on with a pattern, so a
    // run-area block that did not persist reads back as wrong bytes rather
    // than as the 0x00 design 3.1 allows past a file's old size (DEV-298(3b)).
    if let (Some((start, blocks)), Some((head, _))) = (measurement::journal_region(fs.as_ref()), measurement::journal_head(fs.as_ref())) {
        use crate::block::BlockDevice;
        use crate::breenfs::format::BLOCK_SIZE;
        let per_block = (BLOCK_SIZE / super::disk::SECTOR) as u64;
        for block in head % blocks..blocks {
            let stale: Vec<u8> = (0..BLOCK_SIZE).map(|i| (0xa5 ^ (block as usize * 7 + i / 64)) as u8 | 1).collect();
            disk.write_blocks((start + block) * per_block, per_block as usize, &stale)
                .map_err(|_| "stale ring fill".to_string())?;
        }
    }
    drop(fs);
    Ok(disk.fork())
}

/// Each core operation of the workloads.
const CORE: [Op; 17] = [
    Op::Create("c"),
    Op::Create("d/c"),
    Op::Append("a", 4096),
    Op::Overwrite("a", 1000, 3000),
    Op::Append("b", 70000),
    Op::Rename("a", "c"),
    Op::Rename("b", "a"),
    Op::Rename("a", "d/a"),
    Op::Link("a", "d/l"),
    Op::Unlink("a"),
    Op::Unlink("b"),
    Op::Truncate("a", 0),
    Op::Truncate("a", 6000),
    Op::Truncate("b", 20000),
    Op::Chmod("a", 0o600),
    // Above the inline limit: an fsync of it writes its pages out of line,
    // in the entry's run area (M2 5a).
    Op::Append("a", 400_000),
    Op::Background,
];

/// Creates and unlinks in one open generation (design 7.2): cancelled ones
/// beside kept creates, data and fsyncs of other files after them, a name
/// re-created, a create the file's own fsync or another file's fsync took
/// into an entry before its unlink cancelled it (DEV-330(2)), and a
/// checkpoint between, which must not cancel.
const CANCEL: [&[Op]; 12] = [
    &[Op::Create("c"), Op::Unlink("c"), Op::Fsync("d/x")],
    &[Op::Create("c"), Op::Append("c", 4096), Op::Unlink("c"), Op::Create("e"), Op::Fsync("e")],
    &[Op::Create("c"), Op::Create("e"), Op::Append("e", 4096), Op::Unlink("c"), Op::Fsync("e")],
    &[Op::Create("c"), Op::Create("d/c"), Op::Unlink("c"), Op::Append("d/c", 70000), Op::Fsync("d/c")],
    &[Op::Create("c"), Op::Append("c", 70000), Op::Unlink("c"), Op::Background, Op::Create("e"), Op::Fsync("e")],
    &[Op::Create("c"), Op::Unlink("c"), Op::Create("c"), Op::Append("c", 4096), Op::Fsync("c")],
    &[Op::Create("c"), Op::Create("e"), Op::Unlink("e"), Op::Unlink("c"), Op::Append("a", 4096), Op::Fsync("a")],
    &[Op::Create("c"), Op::Append("c", 4096), Op::Fsync("c"), Op::Unlink("c"), Op::Fsync("d/x")],
    &[Op::Create("c"), Op::Fsync("d/x"), Op::Unlink("c"), Op::Fsync("d/x")],
    &[Op::Create("c"), Op::Background, Op::Unlink("c"), Op::Create("e"), Op::Fsync("e")],
    // A front-end rename and chmod of a file whose create the list holds
    // (DEV-306): the renamed file is not cancelled, the chmod is an edit.
    &[Op::Create("c"), Op::Rename("c", "e"), Op::Unlink("e"), Op::Fsync("d/x")],
    &[Op::Create("c"), Op::Chmod("c", 0o600), Op::Unlink("c"), Op::Create("e"), Op::Fsync("e")],
];

/// Writes in place (over a file's own bytes), again and again: before and
/// after a commit, over whole and partial pages, in a file far larger than
/// what is written, and with the end of the file cut between two of them.
const REWRITES: [&[Op]; 5] = [
    &[Op::Overwrite("a", 0, 8192), Op::Overwrite("a", 0, 8192), Op::Fsync("a"), Op::Overwrite("a", 4096, 4096)],
    &[Op::Overwrite("a", 4096, 4096), Op::Background, Op::Overwrite("a", 4096, 4096), Op::Fsync("a")],
    &[Op::Append("a", 400_000), Op::Background, Op::Overwrite("a", 40_960, 4096), Op::Overwrite("a", 200_000, 5000),
        Op::Fsync("a"), Op::Overwrite("a", 40_960, 4096)],
    &[Op::Overwrite("a", 0, 4096), Op::Truncate("a", 4096), Op::Overwrite("a", 4096, 4096), Op::Fsync("a")],
    &[Op::Append("a", 400_000), Op::Fsync("a"), Op::Overwrite("a", 8192, 300_000), Op::Background,
        Op::Overwrite("b", 0, 1024), Op::Fsync("b")],
];

/// On a volume that is full to its end: a delete and the write that takes its
/// room, writes in place here and there, a file cut to nothing and to a part
/// and grown again, a hole, a write that has no room, and names.
const FULL: [&[Op]; 9] = [
    &[Op::Unlink("old"), Op::Append("a", 900_000), Op::Fsync("a")],
    &[Op::Unlink("old"), Op::Create("c"), Op::Append("c", 900_000), Op::Background, Op::Unlink("c"), Op::Append("b", 900_000)],
    &[Op::Overwrite("log", 40_960, 4096), Op::Overwrite("log", 1_200_128, 4096), Op::Overwrite("log", 700_416, 9000),
        Op::Fsync("log"), Op::Overwrite("log", 1_200_128, 4096), Op::Background, Op::Overwrite("log", 0, 4096), Op::Background],
    &[Op::Truncate("log", 0), Op::Append("log", 1_500_000), Op::Fsync("log")],
    &[Op::Truncate("log", 1_000_000), Op::Append("log", 600_000), Op::Background, Op::Overwrite("log", 500_000, 4096), Op::Fsync("log")],
    &[Op::Punch("log", 0, 1 << 20), Op::Append("a", 800_000), Op::Fsync("a"), Op::Allocate("log", 0, 4096)],
    &[Op::Append("log", 70_000), Op::Fsync("log"), Op::Append("a", 4096), Op::Fsync("a"), Op::Background],
    &[Op::Rename("a", "old"), Op::Chmod("b", 0o600), Op::Create("c"), Op::Fsync("b"), Op::Truncate("b", 20_000), Op::Fsync("b")],
    &[Op::Unlink("big"), Op::Background, Op::Append("a", 2_000_000), Op::Fsync("a")],
];

/// A file of more extents than one commit cuts or removes, whose rest goes on
/// in the commits after it: removed, cut, cut and grown again, and removed
/// while its cut is not at its end.
const TORN: [&[Op]; 4] = [
    &[Op::Unlink("torn"), Op::Background, Op::Background, Op::Background],
    &[Op::Truncate("torn", 50_000), Op::Background, Op::Append("b", 4096), Op::Background, Op::Background],
    &[Op::Truncate("torn", 50_000), Op::Background, Op::Overwrite("torn", 4_500_000, 4096), Op::Fsync("torn"), Op::Background],
    &[Op::Truncate("torn", 50_000), Op::Background, Op::Unlink("torn"), Op::Create("c"), Op::Fsync("c"), Op::Background,
        Op::Background],
];

/// The volume a workload starts on (`base_volume`).
#[derive(Clone, Copy, PartialEq)]
enum Base { Plain, Full, Torn }

/// A core operation followed by an fsync of its file, of an unrelated file, or no fsync.
fn steps(op: Op, persist: usize) -> Vec<Op> {
    match (persist, op.target()) {
        (0, Some(target)) => vec![op, Op::Fsync(target)],
        (1, _) => vec![op, Op::Fsync("d/x")],
        _ => vec![op],
    }
}

fn workloads(set: &str) -> Vec<Vec<Op>> {
    let mut out = Vec::new();
    let units: Vec<Vec<Op>> = CORE.iter().flat_map(|&op| (0..3).map(move |p| steps(op, p))).collect();
    for unit in &units {
        out.push(unit.clone());
    }
    if set == "full" {
        // The 900 pairs of the 30 units that end in an fsync of their own file or no fsync,
        // and a seeded sample of triples.
        let short: Vec<&Vec<Op>> = CORE.iter().enumerate().flat_map(|(i, _)| [&units[i * 3], &units[i * 3 + 2]]).collect();
        for a in &short {
            for b in &short {
                out.push(a.iter().chain(b.iter()).copied().collect());
            }
        }
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..300 {
            let w: Vec<Op> = (0..3).flat_map(|_| units[next(units.len())].clone()).collect();
            out.push(w);
        }
    }
    out
}

/// The workloads, each with whether its images come from a quiet run
/// (`record`), and the volume it starts on: the cancellation
/// workloads, the writes in place, those on the full volume, and the files of
/// many extents, last, so the others keep their indices and seeds.
/// `disk-full` and `torn` are one of the last two alone.
fn all_workloads(set: &str) -> Vec<(Vec<Op>, bool, Base)> {
    let mut out: Vec<(Vec<Op>, bool, Base)> = Vec::new();
    if !matches!(set, "disk-full" | "torn") {
        out.extend(workloads(set).into_iter().map(|w| (w, false, Base::Plain)));
        out.extend(CANCEL.iter().chain(&REWRITES).map(|w| (w.to_vec(), true, Base::Plain)));
    }
    if set != "torn" { out.extend(FULL.iter().map(|w| (w.to_vec(), false, Base::Full))); }
    if set != "disk-full" { out.extend(TORN.iter().map(|w| (w.to_vec(), false, Base::Torn))); }
    out
}

struct Recorded {
    track: Track,
    states: Vec<State>,
    /// Per operation: (writes, flushes) recorded when it started and ended.
    starts: Vec<(usize, usize)>,
    ends: Vec<(usize, usize)>,
    acked: Vec<bool>,
    /// Per acknowledged fsync of a file: the first state that holds the last
    /// change to that path's entry before the fsync (POSIX promises the
    /// file, not the volume).
    need: Vec<usize>,
    /// Each state's file bytes, for the per-file rule.
    contents: Vec<Contents>,
    /// The operations that failed.
    refused: Vec<Op>,
}

/// The first state holding the last change to `path`'s entry made before op `k`.
fn first_with(states: &[State], path: &str, k: usize) -> usize {
    let key = format!("/{path}");
    (0..k).rev().find(|&i| states[i].get(&key) != states[i + 1].get(&key)).map_or(0, |i| i + 1)
}

/// Record a workload: the state after each operation and the device's
/// writes and flushes. `quiet`: the snapshots' file reads settle the front
/// end, which ends the births before an unlink could cancel one (design
/// 7.2), so the images come from a second run of the same operations on a
/// fresh fork with no reads between them; it must return the same results
/// and end in the same state.
fn record(base: &SimDisk, ops: &[Op], quiet: bool) -> Result<Recorded, String> {
    let disk = Arc::new(base.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let (first, first_bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    let (mut states, mut contents) = (vec![first], vec![first_bytes]);
    disk.track();
    let (mut starts, mut ends, mut acked, mut oks) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (seq, &op) in ops.iter().enumerate() {
        starts.push(disk.position());
        let result = apply(&fs, op, seq);
        ends.push(disk.position());
        acked.push(matches!(op, Op::Fsync(_)) && result.is_ok());
        oks.push(result.is_ok());
        let (state, bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
        if result.is_err() && state != states[states.len() - 1] {
            return Err(format!("{op:?} failed with {:?} but changed the namespace", result.err()));
        }
        states.push(state);
        contents.push(bytes);
    }
    let mut track = disk.take_track().unwrap();
    drop(fs);
    if quiet {
        let disk = Arc::new(base.fork());
        let fs = mount_disk(disk.clone()).map_err(|e| format!("quiet mount: errno {}", e.0))?;
        disk.track();
        (starts.clear(), ends.clear());
        for (seq, &op) in ops.iter().enumerate() {
            starts.push(disk.position());
            let result = apply(&fs, op, seq);
            ends.push(disk.position());
            if result.is_ok() != oks[seq] {
                return Err(format!("quiet run: {op:?} returned {result:?}, the recorded run did not"));
            }
        }
        track = disk.take_track().unwrap();
        let last = snapshot(fs.as_ref()).map_err(|e| format!("quiet snapshot: errno {}", e.0))?;
        if Some(&last) != states.last() {
            return Err("the quiet run ends in another state".into());
        }
        drop(fs);
    }
    let need = ops
        .iter()
        .enumerate()
        .map(|(k, op)| match op {
            Op::Fsync(path) if acked[k] => first_with(&states, path, k),
            _ => 0,
        })
        .collect();
    let refused = ops.iter().zip(&oks).filter(|(_, &ok)| !ok).map(|(&op, _)| op).collect();
    Ok(Recorded { track, states, starts, ends, acked, need, contents, refused })
}

/// The bounded family of crash images at one flush boundary: (label, kept writes).
type Keep = Vec<(usize, Option<Vec<bool>>)>;

/// Seeded random subsets per epoch with more writes than `every_subset`
/// (DEV-298(3b)).
const RANDOM_SUBSETS: usize = 16;
/// At most this many single-block drops per multi-block write (DEV-298(3b)).
const BLOCK_DROPS: usize = 8;

fn subsets(tail: std::ops::Range<usize>, track: &Track, every_subset: usize, seed: u64) -> Vec<(String, Keep)> {
    let n = tail.len();
    let whole = |indices: &[usize]| -> Keep { indices.iter().map(|&i| (i, None)).collect() };
    let all: Vec<usize> = tail.clone().collect();
    let mut out = vec![("none".to_string(), Vec::new())];
    if n == 0 {
        return out;
    }
    out.push(("all".into(), whole(&all)));
    if n <= every_subset {
        for mask in 1..(1u32 << n) - 1 {
            let kept: Vec<usize> = all.iter().enumerate().filter(|(bit, _)| mask >> bit & 1 == 1).map(|(_, &i)| i).collect();
            out.push((format!("subset{mask:x}"), whole(&kept)));
        }
    } else {
        for k in 1..n {
            out.push((format!("prefix{k}"), whole(&all[..k])));
            let omit: Vec<usize> = all.iter().copied().filter(|&i| i != all[k]).collect();
            out.push((format!("omit{k}"), whole(&omit)));
        }
        out.push(("omit0".into(), whole(&all[1..])));
        for &i in &all {
            out.push((format!("single{i}"), whole(&[i])));
        }
    }
    // DEV-298(3b): an xorshift stream seeded by the workload and boundary,
    // so each run builds the same images.
    let mut state = seed | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    if n > every_subset {
        for r in 0..RANDOM_SUBSETS {
            let kept: Vec<usize> = all.iter().copied().filter(|_| next() & 1 == 1).collect();
            out.push((format!("random{r}"), whole(&kept)));
        }
    }
    // DEV-298(3b): the epoch's writes persisted except one block of a
    // multi-block write (a run area's page, or a block of an entry or a node
    // run). The property: a record that validates implies each data block it
    // covers is present, so the recovered state must still be allowed.
    let per_block = crate::breenfs::format::BLOCK_SIZE / super::disk::SECTOR;
    for &i in &all {
        let sectors = track.writes[i].data.len() / super::disk::SECTOR;
        let blocks = sectors / per_block;
        if blocks < 2 {
            continue;
        }
        let mut chosen: Vec<usize> = (0..blocks).collect();
        while chosen.len() > BLOCK_DROPS {
            let at = (next() % chosen.len() as u64) as usize;
            chosen.remove(at);
        }
        for b in chosen {
            let mask: Vec<bool> = (0..sectors).map(|s| s / per_block != b).collect();
            let keep: Keep = all.iter().map(|&j| (j, (j == i).then(|| mask.clone()))).collect();
            out.push((format!("drop{i}.{b}"), keep));
        }
    }
    // Torn: the writes before one, then a prefix of that write's sectors.
    for (k, &i) in all.iter().enumerate() {
        let sectors = track.writes[i].data.len() / super::disk::SECTOR;
        if sectors < 2 {
            continue;
        }
        let keep_sectors = (sectors / 2).max(1);
        let mask: Vec<bool> = (0..sectors).map(|s| s < keep_sectors).collect();
        let mut keep = whole(&all[..k]);
        keep.push((i, Some(mask)));
        out.push((format!("torn{i}"), keep));
    }
    out
}

pub fn run(set: &str) -> Value {
    let started = Instant::now();
    let every_subset = if set == "full" { 8 } else { 5 };
    let cancelled_before = crate::breenfs::front::counters::CANCELLED.load(std::sync::atomic::Ordering::Relaxed);
    let front_before = crate::breenfs::front::counters::CREATES.load(std::sync::atomic::Ordering::Relaxed);
    let renames_before = crate::breenfs::front::counters::RENAMES.load(std::sync::atomic::Ordering::Relaxed);
    let inode_edits_before = crate::breenfs::front::counters::INODE_EDITS.load(std::sync::atomic::Ordering::Relaxed);
    let bases = || Ok::<_, String>([base_volume(Base::Plain)?, base_volume(Base::Full)?, base_volume(Base::Torn)?]);
    let [base, full_base, torn_base] = match bases() {
        Ok(bases) => bases,
        Err(error) => return json!({"set": set, "run": 0, "failed": 1, "failures": [error]}),
    };
    let mut checker = Checker::new();
    let (mut images, mut workloads_run, mut renames) = (0usize, 0usize, 0usize);
    let mut failures: Vec<String> = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    let selftest = std::env::var_os("BREENFS_SIM_CRASH_SELFTEST").is_some();
    // Recovered states past the initial one, and images whose allowed range
    // the fsync bound narrowed.
    let (mut advanced, mut bounded, mut per_file_only) = (0usize, 0usize, 0usize);
    for (index, (ops, quiet, kind)) in all_workloads(set).iter().enumerate() {
        let name = format!("w{index} {ops:?}");
        let full = *kind == Base::Full;
        let base = match kind {
            Base::Plain => &base,
            Base::Full => &full_base,
            Base::Torn => &torn_base,
        };
        let recorded = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| record(base, ops, *quiet))) {
            Ok(Ok(recorded)) => recorded,
            Ok(Err(error)) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
            Err(_) => {
                failures.push(format!("{name}: panicked"));
                continue;
            }
        };
        workloads_run += 1;
        if full { refused.extend(recorded.refused.iter().map(|op| format!("w{index} {op:?}"))); }
        let has_rename = ops.iter().any(|op| matches!(op, Op::Rename(..)));
        let track = &recorded.track;
        for boundary in 0..=track.flushes.len() {
            let durable = if boundary == 0 { 0 } else { track.flushes[boundary - 1] };
            let tail_end = track.flushes.get(boundary).copied().unwrap_or(track.writes.len());
            // Operations surely done before the crash window opened, and
            // those started before it closed.
            let lo = (0..ops.len())
                .filter(|&k| recorded.acked[k] && recorded.ends[k].1 <= boundary && recorded.ends[k].0 <= durable)
                .map(|k| recorded.need[k])
                .max()
                .unwrap_or(0);
            let hi = (0..ops.len()).filter(|&k| recorded.starts[k].1 <= boundary).map(|k| k + 1).max().unwrap_or(0);
            // Per inode, the state its last acknowledged fsync made durable
            // (the per-file rule's floor).
            let mut floor = BTreeMap::new();
            for k in 0..ops.len() {
                if let Op::Fsync(path) = ops[k] {
                    if recorded.acked[k] && recorded.ends[k].1 <= boundary && recorded.ends[k].0 <= durable {
                        let need = recorded.need[k];
                        if let Some(entry) = recorded.states[need].get(&format!("/{path}")) {
                            let at = floor.entry(entry.ino).or_insert(0);
                            *at = (*at).max(need);
                        }
                    }
                }
            }
            // The negative control: a device that loses everything since its
            // second-to-last completed flush. Acknowledged fsyncs must then
            // be reported lost.
            let (durable, tail_end) = if selftest && boundary >= 1 {
                let kept = if boundary >= 2 { track.flushes[boundary - 2] } else { 0 };
                (kept, kept)
            } else {
                (durable, tail_end)
            };
            let seed = (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (boundary as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            for (label, keep) in subsets(durable..tail_end, track, every_subset, seed) {
                let case = format!("{name} flush{boundary} {label}");
                let disk = track.disk(durable, &keep);
                checker.submit(case.clone(), &disk);
                images += 1;
                renames += usize::from(has_rename);
                bounded += usize::from(lo > 0);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
                    let disk = Arc::new(disk);
                    let fs = mount_disk(disk.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
                    let (state, bytes) =
                        snapshot_full(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
                    advanced += usize::from(state != recorded.states[0]);
                    let whole = recorded.states[lo..=hi.max(lo)].contains(&state);
                    // Per-file entries are checked against design 3.1's
                    // statement; M1's entries against the whole-state rule.
                    let per_file = !whole
                        && crate::breenfs::journal_apply::per_file()
                        && allowed_per_file(&state, &bytes, &recorded.states, &recorded.contents, lo, hi, &floor);
                    per_file_only += usize::from(per_file);
                    if !whole && !per_file {
                        let matched = recorded.states.iter().position(|s| *s == state);
                        return Err(format!("recovered state matches op {matched:?}, allowed {lo}..={hi}: {state:?}"));
                    }
                    // The recovered volume takes writes and commits them. A
                    // full one takes those in place, and gives room back.
                    if full {
                        let rewrite = Op::Overwrite("d/x", 0, 2048);
                        for op in [rewrite, Op::Fsync("d/x"), Op::Unlink("log"), Op::Background] {
                            apply(&fs, op, 8999).map_err(|e| format!("post-recovery {op:?}: errno {}", e.0))?;
                        }
                    }
                    apply(&fs, Op::Create("post"), 9000).map_err(|e| format!("post-recovery create: errno {}", e.0))?;
                    apply(&fs, Op::Fsync("post"), 9001).map_err(|e| format!("post-recovery fsync: errno {}", e.0))?;
                    Ok(())
                }));
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => failures.push(format!("{case}: {error}")),
                    Err(_) => failures.push(format!("{case}: panicked")),
                }
            }
        }
    }
    if crate::breenfs::journal_apply::feature() {
        match frozen_truncate_cuts(selftest) {
            Ok(cuts) => {
                workloads_run += 1;
                for (when, disk) in cuts {
                    let case = format!("frozen truncate and regrow, {when}");
                    checker.submit(case.clone(), &disk);
                    images += 1;
                    bounded += 1;
                    match recover_frozen_hole(disk) {
                        Ok(()) => advanced += 1,
                        Err(error) => failures.push(format!("{case}: {error}")),
                    }
                }
            }
            Err(error) => failures.push(format!("frozen truncate and regrow: {error}")),
        }
    }
    match writers::cuts(&mut checker, selftest) {
        Ok((cut, lost)) => {
            workloads_run += 1;
            images += cut;
            failures.extend(lost);
        }
        Err(error) => failures.push(format!("many writers: {error}")),
    }
    let (checks, check_failures) = checker.finish();
    failures.extend(check_failures);
    let failed = failures.len();
    let mut kinds = BTreeMap::new();
    for failure in &failures {
        let kind = ["recovery mount", "recovered read", "allowed", "post-recovery", "breenfs-check", "panicked"]
            .into_iter()
            .find(|k| failure.contains(k))
            .unwrap_or("other");
        *kinds.entry(kind).or_insert(0usize) += 1;
    }
    failures.truncate(20);
    json!({
        "set": set,
        "failure_kinds": kinds,
        "workloads": workloads_run,
        "refused_when_full": refused,
        "front_cancelled": crate::breenfs::front::counters::CANCELLED.load(std::sync::atomic::Ordering::Relaxed) - cancelled_before,
        "front_creates": crate::breenfs::front::counters::CREATES.load(std::sync::atomic::Ordering::Relaxed) - front_before,
        "front_renames": crate::breenfs::front::counters::RENAMES.load(std::sync::atomic::Ordering::Relaxed) - renames_before,
        "front_inode_edits": crate::breenfs::front::counters::INODE_EDITS.load(std::sync::atomic::Ordering::Relaxed) - inode_edits_before,
        "run": images,
        "rename_cases": renames,
        "recovered_past_start": advanced,
        "fsync_bounded": bounded,
        "per_file_rule_only": per_file_only,
        "journal_replays": crate::breenfs::journal_apply::REPLAYS.load(std::sync::atomic::Ordering::Relaxed),
        "journal_entries_replayed": crate::breenfs::journal_apply::REPLAYED_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        "journal_data_skipped": crate::breenfs::journal_apply::REPLAY_SKIPPED_DATA.load(std::sync::atomic::Ordering::Relaxed),
        "run_entries": crate::breenfs::journal::runs::ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        "run_blocks": crate::breenfs::journal::runs::BLOCKS.load(std::sync::atomic::Ordering::Relaxed),
        "scans_ended_by_missing_data": crate::breenfs::journal::runs::DATA_ENDS.load(std::sync::atomic::Ordering::Relaxed),
        "fallbacks": fallback_counts(),
        "selftest": selftest,
        "checks": checks,
        "failed": failed,
        "failures": failures,
        "secs": super::report::round(started.elapsed().as_secs_f64()),
    })
}

/// Freeze an uncheckpointed page, truncate it away, extend as a hole and
/// journal-fsync it while the checkpoint is still draining. Retain the two
/// durable cuts that recover the entry over different checkpoints.
fn frozen_truncate_cuts(selftest: bool) -> Result<[(&'static str, SimDisk); 2], String> {
    use crate::breenfs::{format::BLOCK_SIZE, preempt::context::{self, Event}};

    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    for op in [Op::Create("hole"), Op::Append("hole", BLOCK_SIZE)] {
        apply(&fs, op, 1).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    disk.track();
    let (foreground, recording) = (fs.clone(), disk.clone());
    let (send, receive) = std::sync::mpsc::channel();
    let mut sender = Some(send);
    context::observer(Some(Box::new(move |event| {
        if !matches!(event, Event::Phase { op: "commit", phase: "drain-dirty", begin: true }) {
            return;
        }
        let Some(sender) = sender.take() else { return };
        // A distinct thread runs the foreground without the publisher's worker context.
        let result = std::thread::scope(|scope| scope.spawn(|| -> Result<_, String> {
            let (_, seq) = measurement::journal_head(&foreground).ok_or("missing journal")?;
            for op in [Op::Truncate("hole", 0), Op::Truncate("hole", BLOCK_SIZE as u64), Op::Fsync("hole")] {
                apply(&foreground, op, 2).map_err(|e| format!("{op:?}: errno {}", e.0))?;
            }
            if measurement::journal_head(&foreground).map(|(_, next)| next) != Some(seq + 1) {
                return Err("fsync did not write a journal entry while frozen".into());
            }
            Ok(recording.position())
        }).join()).unwrap_or_else(|_| Err("foreground panicked".into()));
        let _ = sender.send(result);
    })));
    let installed = measurement::service_at(&fs, u64::MAX / 4);
    super::engine::install_thread();
    if !installed.map_err(|e| format!("checkpoint: errno {}", e.0))?.0 {
        return Err("checkpoint did not install".into());
    }
    let (writes, flushes) = receive.try_recv().map_err(|_| "checkpoint did not freeze")??;
    let track = disk.take_track().ok_or("missing write track")?;
    if flushes == 0 || track.flushes.get(flushes - 1) != Some(&writes) || track.flushes.len() <= flushes {
        return Err("expected an fsync flush followed by checkpoint flushes".into());
    }
    let cut = |flush: usize| {
        let completed = flush - usize::from(selftest);
        track.disk(completed.checked_sub(1).map_or(0, |i| track.flushes[i]), &[])
    };
    Ok([("before install", cut(flushes)), ("after install", cut(track.flushes.len()))])
}

fn recover_frozen_hole(disk: SimDisk) -> Result<(), String> {
    use crate::breenfs::format::BLOCK_SIZE;

    let fs = mount_disk(Arc::new(disk)).map_err(|e| format!("recovery mount: errno {}", e.0))?;
    let read = || -> Result<_, Errno> {
        let ino = walk(fs.as_ref(), "hole")?;
        let node = fs.open(ino)?;
        let mut bytes = [0xff; BLOCK_SIZE];
        let len = fs.read(&node, 0, &mut bytes)?;
        Ok((fs.getattr(ino)?.size, len, bytes))
    };
    let (size, len, bytes) = read().map_err(|e| format!("recovered read: errno {}", e.0))?;
    if size != BLOCK_SIZE as u64 || len != BLOCK_SIZE || bytes != [0; BLOCK_SIZE] {
        return Err("the fsynced hole did not recover as a full page of zeros".into());
    }
    Ok(())
}

/// ENOSPC on a 64 MiB volume: data fill, then metadata fill; each must end
/// in ENOSPC (no other error, no panic), keep each acknowledged byte, take
/// writes again once space is freed, and recover clean.
pub fn enospc(only: Option<&str>) -> Value {
    let started = Instant::now();
    let mut results = Vec::new();
    for (name, chunk, files) in [("data-fill", 1usize << 20, 1usize), ("file-fill", 4096, usize::MAX)] {
        if only.is_some_and(|only| only != name) {
            continue;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fill(chunk, files)));
        let result = match outcome {
            Ok(Ok(detail)) => json!({"case": name, "pass": true, "detail": detail}),
            Ok(Err(error)) => json!({"case": name, "pass": false, "detail": error}),
            Err(_) => json!({"case": name, "pass": false, "detail": "panicked"}),
        };
        results.push(result);
    }
    if crate::breenfs::journal_apply::feature() {
        let journal_cases: [(&str, fn() -> Result<Value, String>); 5] =
            [("fsync-fill", fsync_fill), ("rewrite-replay", rewrite_replay), ("no-region", no_region),
                ("rewrite-shrink", rewrite_shrink), ("read-only-replay", read_only_replay)];
        let front_cases: &[(&str, fn() -> Result<Value, String>)] =
            if crate::breenfs::front::enabled() { &[("front-readdir", front_readdir), ("front-cancel", front_cancel)] } else { &[] };
        for &(name, case) in journal_cases.iter().chain(front_cases) {
            if only.is_some_and(|only| only != name) {
                continue;
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(case));
            results.push(match outcome {
                Ok(Ok(detail)) => json!({"case": name, "pass": true, "detail": detail}),
                Ok(Err(error)) => json!({"case": name, "pass": false, "detail": error}),
                Err(_) => json!({"case": name, "pass": false, "detail": "panicked"}),
            });
        }
    }
    let failed = results.iter().filter(|r| r["pass"] != json!(true)).count();
    json!({"cases": results, "failed": failed, "secs": super::report::round(started.elapsed().as_secs_f64())})
}

pub fn fallback_counts() -> Vec<u64> {
    use crate::breenfs::journal::fallback::COUNTS;
    COUNTS.iter().map(|c| c.load(std::sync::atomic::Ordering::Relaxed)).collect()
}

/// The journal fallbacks since `before`, by reason (nonzero ones only).
pub fn fallback_delta(before: &[u64]) -> Value {
    use crate::breenfs::journal::fallback::NAMES;
    let now = fallback_counts();
    let mut out = libjson::Map::new();
    for (i, name) in NAMES.iter().enumerate() {
        if now[i] > before[i] {
            out.insert((*name).into(), json!(now[i] - before[i]));
        }
    }
    Value::Object(out)
}

/// One file's entry as `snapshot` records it.
fn entry_of(fs: &dyn FileSystem, path: &str) -> Result<Entry, Errno> {
    let ino = walk(fs, path)?;
    let attrs = fs.getattr(ino)?;
    let node = fs.open(ino)?;
    let mut buffer = vec![0u8; attrs.size as usize];
    let n = fs.read(&node, 0, &mut buffer)?;
    let mut data = 0xcbf2_9ce4_8422_2325u64;
    fnv(&mut data, &buffer[..n]);
    if n as u64 != attrs.size {
        data ^= 0xdead;
    }
    Ok(Entry { ino, kind: attrs.kind as u8, mode: attrs.attrs.mode, nlink: attrs.nlink, size: attrs.size, data })
}

/// The journal's ENOSPC site (design 4.3): small files, each fsynced through
/// the journal, until the volume refuses one. Crashes follow at three
/// points: after the last journal entry before the refusal's checkpoint
/// (each file acknowledged by then must recover, through a replay that
/// must find the space it needs), with that entry torn (each file
/// acknowledged before it must recover), and after the final flush.
/// Each recovered image passes breenfs-check and takes new files once space
/// is freed.
fn fsync_fill() -> Result<Value, String> {
    use crate::breenfs::journal_apply::{REPLAYED_ENTRIES, REPLAY_FREE_AFTER, REPLAY_FREE_BEFORE};
    use std::sync::atomic::Ordering::Relaxed;
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let (start, blocks) = measurement::journal_region(&fs).ok_or("the mount has no journal region")?;
    let per_block = (crate::breenfs::format::BLOCK_SIZE / super::disk::SECTOR) as u64;
    let region = start * per_block..(start + blocks) * per_block;
    disk.track();
    let reasons = fallback_counts();
    // Each acknowledged file with the number of flushes completed when its fsync returned.
    let mut acked: Vec<(String, Entry, usize)> = Vec::new();
    let mut seq = 0;
    let refusal = 'fill: loop {
        let path: &'static str = Box::leak(format!("f{}", acked.len()).into_boxed_str());
        for op in [Op::Create(path), Op::Append(path, 4096), Op::Fsync(path)] {
            seq += 1;
            if let Err(e) = apply(&fs, op, seq) {
                break 'fill (op, e.0);
            }
        }
        let entry = entry_of(fs.as_ref(), path).map_err(|e| format!("read back {path}: errno {}", e.0))?;
        acked.push((format!("/{path}"), entry, disk.position().1));
    };
    if refusal.1 != ENOSPC {
        return Err(format!("fill ended with {:?} errno {}, not ENOSPC, after {} files", refusal.0, refusal.1, acked.len()));
    }
    drop(fs);
    let track = disk.take_track().ok_or("no write track")?;
    let flushes = track.flushes.len();
    // The last flush whose writes since the previous flush lie inside the journal region.
    let in_region = |i: usize| {
        let from = if i == 0 { 0 } else { track.flushes[i - 1] };
        from < track.flushes[i]
            && track.writes[from..track.flushes[i]].iter().all(|w| region.contains(&w.sector))
    };
    let entry_flush = (1..flushes).rev().find(|&i| in_region(i)).ok_or("no journal entry in the fill")?;
    let entry_from = track.flushes[entry_flush - 1];
    let entry_end = track.flushes[entry_flush];
    // The entry's last write, torn: its first half of sectors persisted.
    let torn: Vec<(usize, Option<Vec<bool>>)> = (entry_from..entry_end)
        .map(|i| {
            let sectors = track.writes[i].data.len() / super::disk::SECTOR;
            let mask = (i + 1 == entry_end).then(|| (0..sectors).map(|s| s < sectors.div_ceil(2)).collect());
            (i, mask)
        })
        .collect();
    let durable_by = |flush_count: usize| acked.iter().filter(|a| a.2 <= flush_count).count();
    let mut detail = json!({"files_acknowledged": acked.len(), "refused": format!("{:?}", refusal.0), "flushes": flushes,
        "entry_flush": entry_flush, "fallbacks": fallback_delta(&reasons)});
    let mut checker = Checker::new();
    for (name, durable, keep, must) in [
        ("last-entry", entry_end, Vec::new(), durable_by(entry_flush + 1)),
        ("torn-entry", entry_from, torn, durable_by(entry_flush)),
        ("after-last-flush", track.flushes[flushes - 1], Vec::new(), acked.len()),
    ] {
        let replayed = REPLAYED_ENTRIES.load(Relaxed);
        REPLAY_FREE_BEFORE.store(0, Relaxed);
        REPLAY_FREE_AFTER.store(0, Relaxed);
        let crashed = Arc::new(track.disk(durable, &keep));
        let fs = mount_disk(crashed.clone()).map_err(|e| format!("{name}: recovery mount: errno {}", e.0))?;
        let entries = REPLAYED_ENTRIES.load(Relaxed) - replayed;
        let recovered = snapshot(fs.as_ref()).map_err(|e| format!("{name}: recovered read: errno {}", e.0))?;
        for (path, entry, _) in &acked[..must] {
            if recovered.get(path) != Some(entry) {
                return Err(format!("{name}: acknowledged {path} recovered as {:?}", recovered.get(path)));
            }
        }
        let free = (REPLAY_FREE_BEFORE.load(Relaxed), REPLAY_FREE_AFTER.load(Relaxed));
        // The recovered volume works: free a quarter, then a new file fsyncs.
        for (path, _, _) in acked.iter().take(acked.len().div_ceil(4)) {
            let path: &'static str = Box::leak(path[1..].to_string().into_boxed_str());
            match apply(&fs, Op::Unlink(path), 0) {
                Ok(()) | Err(Errno(2)) => {}
                Err(e) => return Err(format!("{name}: unlink {path}: errno {}", e.0)),
            }
        }
        for (i, op) in [Op::Create("again"), Op::Append("again", 1 << 20), Op::Fsync("again")].into_iter().enumerate() {
            apply(&fs, op, seq + 10 + i).map_err(|e| format!("{name}: {op:?} after freeing: errno {}", e.0))?;
        }
        drop(fs);
        checker.submit(name.into(), &crashed);
        detail[name] = json!({"must_recover": must, "entries_replayed": entries, "replay_free_before": free.0,
            "replay_free_after": free.1, "recovered_files": recovered.len()});
    }
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(detail)
}

/// The replay reserve under rewrites (design 4.1, review Minor 1 on #3594):
/// a checkpointed 256 KiB file is rewritten whole and fsynced 16 times, each
/// fsync one journal entry, then power is lost after the last flush. The
/// rewrites hold a data grant of 64 blocks, so the replay may allocate those
/// 64 data blocks and its metadata copies, not one block per page per entry
/// (1,044 blocks before replay kept only each page's last DATA record).
fn rewrite_replay() -> Result<Value, String> {
    use crate::breenfs::journal_apply::{REPLAYED_ENTRIES, REPLAY_FREE_AFTER, REPLAY_FREE_BEFORE};
    use std::sync::atomic::Ordering::Relaxed;
    const ROUNDS: usize = 16;
    const PAGES: u64 = 64;
    // Metadata copies the replay commit may make: 16 nodes of 4 blocks.
    const METADATA_BLOCKS: u64 = 64;
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let size = PAGES as usize * crate::breenfs::format::BLOCK_SIZE;
    for (seq, op) in [Op::Create("hot"), Op::Append("hot", size), Op::Fsync("hot"), Op::Background].into_iter().enumerate() {
        apply(&fs, op, seq).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    disk.track();
    let reasons = fallback_counts();
    for round in 0..ROUNDS {
        for op in [Op::Overwrite("hot", 0, size), Op::Fsync("hot")] {
            apply(&fs, op, 10 + round).map_err(|e| format!("round {round} {op:?}: errno {}", e.0))?;
        }
    }
    let expected = entry_of(fs.as_ref(), "hot").map_err(|e| format!("read back: errno {}", e.0))?;
    drop(fs);
    let track = disk.take_track().ok_or("no write track")?;
    let last = *track.flushes.last().ok_or("no flush in the rounds")?;
    let replayed = REPLAYED_ENTRIES.load(Relaxed);
    let crashed = Arc::new(track.disk(last, &[]));
    let fs = mount_disk(crashed.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
    let entries = REPLAYED_ENTRIES.load(Relaxed) - replayed;
    let recovered = entry_of(fs.as_ref(), "hot").map_err(|e| format!("recovered read: errno {}", e.0))?;
    drop(fs);
    let used = REPLAY_FREE_BEFORE.load(Relaxed).saturating_sub(REPLAY_FREE_AFTER.load(Relaxed));
    let detail = json!({"entries_replayed": entries, "replay_blocks": used, "data_grant": PAGES,
        "fallbacks": fallback_delta(&reasons)});
    if recovered != expected {
        return Err(format!("hot recovered as {recovered:?}, not its last acknowledged contents; {detail}"));
    }
    if entries < ROUNDS as u64 / 2 {
        return Err(format!("only {entries} entries replayed, the case does not exercise the reserve; {detail}"));
    }
    if used > PAGES + METADATA_BLOCKS {
        return Err(format!("replay allocated {used} blocks against a data grant of {PAGES}; {detail}"));
    }
    let mut checker = Checker::new();
    checker.submit("rewrite-replay".into(), &crashed);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(detail)
}

/// Superseded DATA across growth and shrinks (design 4.1): each round
/// rewrites a file's first two pages, appends a page (growth: the rewrites
/// still supersede) and truncates 1,000 bytes off (a partial cut: the cut
/// page's run restarts), then fsyncs. After power loss at the last flush the
/// file must hold exactly its acknowledged contents, with DATA records
/// skipped.
fn rewrite_shrink() -> Result<Value, String> {
    use crate::breenfs::journal_apply::REPLAY_SKIPPED_DATA;
    use std::sync::atomic::Ordering::Relaxed;
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    for (seq, op) in [Op::Create("warm"), Op::Append("warm", 16384), Op::Fsync("warm"), Op::Background].into_iter().enumerate() {
        apply(&fs, op, seq).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    disk.track();
    let mut size = 16384u64;
    for round in 0..8 {
        size += 4096 - 1000;
        for op in [Op::Overwrite("warm", 0, 8192), Op::Append("warm", 4096), Op::Truncate("warm", size), Op::Fsync("warm")] {
            apply(&fs, op, 20 + round).map_err(|e| format!("round {round} {op:?}: errno {}", e.0))?;
        }
    }
    let expected = entry_of(fs.as_ref(), "warm").map_err(|e| format!("read back: errno {}", e.0))?;
    drop(fs);
    let track = disk.take_track().ok_or("no write track")?;
    let last = *track.flushes.last().ok_or("no flush in the rounds")?;
    let skipped = REPLAY_SKIPPED_DATA.load(Relaxed);
    let crashed = Arc::new(track.disk(last, &[]));
    let fs = mount_disk(crashed.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
    let skipped = REPLAY_SKIPPED_DATA.load(Relaxed) - skipped;
    let recovered = entry_of(fs.as_ref(), "warm").map_err(|e| format!("recovered read: errno {}", e.0))?;
    drop(fs);
    if recovered != expected {
        return Err(format!("warm recovered as {recovered:?}, not {expected:?} ({skipped} DATA skipped)"));
    }
    if skipped == 0 {
        return Err("no DATA record was skipped; the case does not exercise supersession".into());
    }
    let mut checker = Checker::new();
    checker.submit("rewrite-shrink".into(), &crashed);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"data_skipped": skipped, "size": expected.size}))
}

/// Read-only recovery (design 3.1, review Minor 7 on #3594): a file
/// fsynced only into the journal, then power lost. A read-only mount must
/// show the acknowledged contents, replayed in memory, with 0 device writes;
/// a writable mount afterwards replays the same entries onto the media.
fn read_only_replay() -> Result<Value, String> {
    let disk = Arc::new(base_volume(Base::Plain)?.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    for (seq, op) in [Op::Background, Op::Create("ro"), Op::Append("ro", 12288), Op::Fsync("ro")].into_iter().enumerate() {
        apply(&fs, op, 400 + seq).map_err(|e| format!("{op:?}: errno {}", e.0))?;
    }
    let acknowledged = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    // Power is lost right after the acknowledgement, before any unmount.
    let crashed = Arc::new(disk.fork());
    drop(fs);
    crashed.track();
    let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(256 << 20)));
    let ro = Fs::mount(crashed.clone(), cache, mount::allocate_id().map_err(|e| format!("id: errno {}", e.0))?, 1)
        .map_err(|e| format!("read-only mount: errno {}", e.0))?;
    let seen = snapshot(ro.as_ref()).map_err(|e| format!("read-only read: errno {}", e.0))?;
    drop(ro);
    let writes = crashed.position();
    if seen != acknowledged {
        let missing: Vec<&String> = acknowledged.keys().filter(|k| seen.get(*k) != acknowledged.get(*k)).collect();
        return Err(format!("the read-only mount misses acknowledged state: {missing:?}"));
    }
    if writes != (0, 0) {
        return Err(format!("the read-only mount wrote to the device: {writes:?} (writes, flushes)"));
    }
    let _ = crashed.take_track();
    let fs = mount_disk(crashed.clone()).map_err(|e| format!("writable mount: errno {}", e.0))?;
    let recovered = snapshot(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
    // A read-only mount beside the live writer (DEV-356(4)(ii)) reads a
    // checkpoint the writer publishes for it, which holds each of the
    // writer's entries.
    let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(256 << 20)));
    let beside = Fs::mount(crashed.clone(), cache, mount::allocate_id().map_err(|e| format!("id: errno {}", e.0))?, 1)
        .map_err(|e| format!("read-only mount beside a writer: errno {}", e.0))?;
    let seen = snapshot(beside.as_ref()).map_err(|e| format!("beside read: errno {}", e.0))?;
    drop(beside);
    if seen != acknowledged {
        return Err("the read-only mount beside the writer misses acknowledged state".into());
    }
    drop(fs);
    if recovered != acknowledged {
        return Err("the writable mount after the read-only one lost acknowledged state".into());
    }
    let mut checker = Checker::new();
    checker.submit("read-only-replay".into(), &crashed);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"files": acknowledged.len()}))
}

/// readdir through the front end's overlay (design 7): with creates,
/// unlinks and a re-created name held in the overlay, a listing read a few
/// entries per call must name each live file once, in rising cookies,
/// without settling the front end; after a sync it must list the same.
fn front_readdir() -> Result<Value, String> {
    use crate::breenfs::front::counters;
    use std::sync::atomic::Ordering::Relaxed;
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk).map_err(|e| format!("mount: errno {}", e.0))?;
    let dynfs: &dyn FileSystem = fs.as_ref();
    // Tree-held names first, so the listing merges both sources.
    let mut live = std::collections::BTreeSet::new();
    for i in 0..40 {
        let path: &'static str = Box::leak(format!("t{i}").into_boxed_str());
        apply(&fs, Op::Create(path), i).map_err(|e| format!("create {path}: errno {}", e.0))?;
        live.insert(path.to_string());
    }
    fs.sync().map_err(|e| format!("sync: errno {}", e.0))?;
    let created = counters::CREATES.load(Relaxed);
    for i in 0..100 {
        let path: &'static str = Box::leak(format!("f{i}").into_boxed_str());
        apply(&fs, Op::Create(path), 100 + i).map_err(|e| format!("create {path}: errno {}", e.0))?;
        live.insert(path.to_string());
    }
    let removed = (0..100).step_by(3).map(|i| format!("f{i}")).chain((0..40).step_by(4).map(|i| format!("t{i}")));
    for name in removed {
        let path: &'static str = Box::leak(name.into_boxed_str());
        apply(&fs, Op::Unlink(path), 0).map_err(|e| format!("unlink {path}: errno {}", e.0))?;
        live.remove(path);
    }
    for path in ["f3", "t4"] {
        apply(&fs, Op::Create(path), 300).map_err(|e| format!("re-create {path}: errno {}", e.0))?;
        live.insert(path.to_string());
    }
    let through_front = counters::CREATES.load(Relaxed) - created;
    let root = dynfs.root().map_err(|e| format!("root: errno {}", e.0))?;
    let list = |label: &str| -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        let mut cookie = 0;
        loop {
            let mut taken = 0;
            let mut last = cookie;
            let end = dynfs.readdir(root, cookie, &mut |entry, next| {
                if taken == 7 {
                    return Ok(false);
                }
                if next <= last {
                    return Err(Errno(crate::syscall_errno::EIO));
                }
                // A listed name must be a regular file, whichever source it came from.
                if entry.kind != NodeKind::Regular {
                    return Err(Errno(crate::syscall_errno::EIO));
                }
                last = next;
                taken += 1;
                names.push(String::from_utf8_lossy(&entry.name).into_owned());
                Ok(true)
            }).map_err(|e| format!("{label} readdir: errno {}", e.0))?;
            if taken == 0 {
                break;
            }
            cookie = end;
        }
        Ok(names)
    };
    let held = measurement::front_names(&fs);
    if held == 0 {
        return Err("the overlay held no names when the listing began".into());
    }
    let materialized = counters::MATERIALIZED.load(Relaxed);
    // A listing's `..` (the VFS asks the parent) reads through the overlay too.
    let parent = dynfs.parent(root).map_err(|e| format!("parent: errno {}", e.0))?;
    if parent != root {
        return Err(format!("the root's parent is {parent}, want {root}"));
    }
    let pending = list("pending")?;
    if counters::MATERIALIZED.load(Relaxed) != materialized {
        return Err("the listing or its parent lookup settled the front end".into());
    }
    let settled = { fs.sync().map_err(|e| format!("sync: errno {}", e.0))?; list("synced")? };
    let want: Vec<String> = live.iter().cloned().collect();
    for (label, names) in [("pending", &pending), ("synced", &settled)] {
        let mut sorted = names.clone();
        sorted.sort();
        if sorted != want {
            return Err(format!("{label} listing {} names, want {}: {sorted:?}", names.len(), want.len()));
        }
    }
    Ok(json!({"live": want.len(), "front_creates": through_front, "overlay_names": held}))
}

/// Cancelled creates (design 7.2). A create whose unlink follows in the
/// same open generation is cancelled, also when a journal entry took its
/// record: an fsynced create and a create another file's fsync logged
/// (DEV-330(2)). A create a checkpoint took is unlinked the usual way. A file's writes fold
/// into its create (design 7.3), so eight of them still cancel. The creates after cancelled ones keep
/// their inode numbers through the checkpoint, whose apply checks each,
/// and a remount lists exactly the live files with those numbers.
fn front_cancel() -> Result<Value, String> {
    use crate::breenfs::front::counters;
    use std::sync::atomic::Ordering::Relaxed;
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let path = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };
    for op in [Op::Mkdir("d"), Op::Create("d/x"), Op::Append("d/x", 2048)] {
        apply(&fs, op, 0).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    fs.sync().map_err(|e| format!("sync: errno {}", e.0))?;
    let mut seq = 1;
    let mut run = |label: &str, ops: &[Op], want: u64| -> Result<(), String> {
        let before = counters::CANCELLED.load(Relaxed);
        for &op in ops {
            if matches!(op, Op::Background) {
                fs.sync().map_err(|e| format!("{label}: sync: errno {}", e.0))?;
            } else {
                apply(&fs, op, seq).map_err(|e| format!("{label}: {op:?}: errno {}", e.0))?;
            }
            seq += 1;
        }
        let got = counters::CANCELLED.load(Relaxed) - before;
        if got != want { Err(format!("{label}: {got} cancellations, want {want}")) } else { Ok(()) }
    };
    run("written then unlinked", &[Op::Create("c"), Op::Append("c", 4096), Op::Append("c", 100), Op::Unlink("c")], 1)?;
    run("fsynced", &[Op::Create("c"), Op::Append("c", 4096), Op::Fsync("c"), Op::Unlink("c")], 1)?;
    // An fsync of a clean file writes no entry, so it does not count.
    run("a clean file's fsync", &[Op::Create("c"), Op::Fsync("d/x"), Op::Unlink("c")], 1)?;
    run("another file's fsync", &[Op::Create("c"), Op::Append("d/x", 100), Op::Fsync("d/x"), Op::Unlink("c")], 1)?;
    run("a checkpoint between", &[Op::Create("c"), Op::Background, Op::Unlink("c")], 0)?;
    let appends = || (0..8).map(|_| Op::Append("c", 512));
    let edits: Vec<Op> = std::iter::once(Op::Create("c")).chain(appends()).chain([Op::Unlink("c")]).collect();
    // Eight writes' inode edits fold into the create (design 7.3), so the
    // birth tracks 0 of the 8 and the unlink cancels.
    let folded = counters::FOLDED_EDITS.load(Relaxed);
    run("writes folded into the create", &edits, 1)?;
    if counters::FOLDED_EDITS.load(Relaxed) - folded != 8 {
        return Err(format!("{} of 8 writes folded into the create", counters::FOLDED_EDITS.load(Relaxed) - folded));
    }
    // A touch is deferred on its own, which ends the fold: the eight writes
    // after it are deferred inode edits, more than the birth's six, and the
    // unlink keeps the create (#3635 review).
    let folded = counters::FOLDED_EDITS.load(Relaxed);
    let edits: Vec<Op> = [Op::Create("c"), Op::Touch("c")].into_iter().chain(appends()).chain([Op::Unlink("c")]).collect();
    run("more edits than a birth tracks", &edits, 0)?;
    if counters::FOLDED_EDITS.load(Relaxed) != folded {
        return Err("a write after the touch folded into the create".to_string());
    }
    // Alternate files cancelled among kept ones, then a checkpoint.
    let names: Vec<&'static str> = (0..12).map(|i| path(format!("f{i}"))).collect();
    let mut ops = Vec::new();
    for &name in &names {
        ops.extend([Op::Create(name), Op::Append(name, 3000)]);
    }
    ops.extend(names.iter().step_by(2).map(|&name| Op::Unlink(name)));
    run("alternate", &ops, 6)?;
    run("a name re-created after its cancel", &[Op::Create("f0"), Op::Append("f0", 1000), Op::Fsync("f0")], 0)?;
    let dynfs: &dyn FileSystem = fs.as_ref();
    let numbers: Vec<(String, u64)> = names.iter().skip(1).step_by(2).chain(["f0"].iter())
        .map(|&name| walk(dynfs, name).map(|ino| (name.to_string(), ino)))
        .collect::<Result<_, _>>().map_err(|e| format!("lookup: errno {}", e.0))?;
    // Each name's cookie (its directory index + 1) through the overlay.
    let cookies = |dynfs: &dyn FileSystem| -> Result<Vec<(Vec<u8>, u64)>, String> {
        let mut out = Vec::new();
        let root = dynfs.root().map_err(|e| format!("root: errno {}", e.0))?;
        dynfs.readdir(root, 0, &mut |entry, next| {
            out.push((entry.name.clone(), next));
            Ok(true)
        }).map_err(|e| format!("readdir: errno {}", e.0))?;
        out.sort();
        Ok(out)
    };
    let listed = cookies(dynfs)?;
    let live = snapshot(dynfs).map_err(|e| format!("snapshot: errno {}", e.0))?;
    fs.sync().map_err(|e| format!("final sync: errno {}", e.0))?;
    drop(fs);
    let fs = mount_disk(disk).map_err(|e| format!("remount: errno {}", e.0))?;
    let dynfs: &dyn FileSystem = fs.as_ref();
    let recovered = snapshot(dynfs).map_err(|e| format!("remount snapshot: errno {}", e.0))?;
    if recovered != live {
        return Err(format!("remount lists {:?}, want {:?}", recovered.keys().collect::<Vec<_>>(), live.keys().collect::<Vec<_>>()));
    }
    for (name, ino) in &numbers {
        let now = walk(dynfs, name).map_err(|e| format!("remount lookup {name}: errno {}", e.0))?;
        if now != *ino {
            return Err(format!("{name} is inode {now} after the checkpoint, was {ino}"));
        }
    }
    let relisted = cookies(dynfs)?;
    if relisted != listed {
        return Err(format!("cookies after the checkpoint {relisted:?}, through the overlay {listed:?}"));
    }
    Ok(json!({"cancelled": counters::CANCELLED.load(Relaxed), "live": live.len()}))
}

/// v1 conversion without room (design 2.1, review Minor 4 on #3594): a v1
/// volume whose free space holds no contiguous run of the region's size
/// (4 KiB files to ENOSPC, alternate ones unlinked, then one file appended
/// to ENOSPC so the tail fills and the holes remain) refuses explicit
/// conversion. It must still mount as v1, keep the namespace, and take a
/// write and its fsync.
fn no_region() -> Result<Value, String> {
    use crate::breenfs::{journal, journal_apply, recover};
    let disk = Arc::new(SimDisk::from_bytes(&image::format(VOLUME, false)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("v1 mount: errno {}", e.0))?;
    let mut files = Vec::new();
    let mut seq = 0;
    let refused = loop {
        let path: &'static str = Box::leak(format!("f{}", files.len()).into_boxed_str());
        seq += 1;
        if let Err(e) = apply(&fs, Op::Create(path), seq).and_then(|()| apply(&fs, Op::Append(path, 4096), seq)) {
            break e.0;
        }
        files.push(path);
    };
    if refused != ENOSPC {
        return Err(format!("file fill ended with errno {refused}"));
    }
    for path in files.iter().step_by(2) {
        apply(&fs, Op::Unlink(path), 0).map_err(|e| format!("unlink {path}: errno {}", e.0))?;
    }
    fs.sync().map_err(|e| format!("sync: errno {}", e.0))?;
    let tail = loop {
        seq += 1;
        let op = if seq % 64 == 0 { Op::Fsync("f1") } else { Op::Append("f1", 4096) };
        if let Err(e) = apply(&fs, op, seq) {
            break e.0;
        }
    };
    if tail != ENOSPC {
        return Err(format!("tail fill ended with errno {tail}"));
    }
    fs.sync().map_err(|e| format!("sync: errno {}", e.0))?;
    let before = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    drop(fs);
    let converted = Arc::new(disk.fork());
    let chosen = recover::recover(converted.as_ref(), false).map_err(|e| format!("v1 recovery: {e:?}"))?;
    if journal_apply::add_region(converted.as_ref(), chosen, journal::DEFAULT_REGION_BLOCKS)
        .map_err(|e| format!("conversion: {e:?}"))?.is_some()
    {
        return Err("the volume had room for the journal".into());
    }
    let fs = mount_disk(converted.clone()).map_err(|e| format!("v1 remount: errno {}", e.0))?;
    let region = measurement::journal_region(&fs);
    if region.is_some() {
        return Err(format!("the volume gained a region {region:?}; the case needs one that cannot"));
    }
    let after = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    if after != before {
        return Err("the namespace changed across the skipped conversion".into());
    }
    let victim: &'static str = files[1];
    for op in [Op::Overwrite(victim, 0, 4096), Op::Fsync(victim)] {
        seq += 1;
        apply(&fs, op, seq).map_err(|e| format!("{op:?} on the v1 mount: errno {}", e.0))?;
    }
    drop(fs);
    let mut checker = Checker::new();
    checker.submit("no-region".into(), &converted);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"files": files.len(), "unlinked": files.len().div_ceil(2)}))
}

fn fill(chunk: usize, files_cap: usize) -> Result<Value, String> {
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let errno = |e: Errno| e.0;
    let mut files: Vec<String> = Vec::new();
    let mut written = 0u64;
    let mut seq = 0;
    let refusal: i32 = 'fill: loop {
        let path: &'static str = Box::leak(format!("f{}", files.len()).into_boxed_str());
        if let Err(e) = apply(&fs, Op::Create(path), seq) {
            break 'fill errno(e);
        }
        files.push(path.to_string());
        loop {
            seq += 1;
            match apply(&fs, Op::Append(path, chunk), seq) {
                Ok(()) => written += chunk as u64,
                Err(e) => break 'fill errno(e),
            }
            if files_cap == usize::MAX {
                break;
            }
        }
    };
    if refusal != ENOSPC {
        return Err(format!("fill ended with errno {refusal}, not ENOSPC, after {written} bytes in {} files", files.len()));
    }
    // The accepted bytes commit.
    let last = files.last().cloned().unwrap_or_default();
    let sync_last = apply(&fs, Op::Fsync(Box::leak(last.into_boxed_str())), seq + 1).map_err(errno);
    let full_state = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    if let Err(e) = sync_last {
        return Err(format!("fsync after ENOSPC failed with errno {e}"));
    }
    // Free space, then the volume takes a new file again.
    for path in files.iter().take(files.len().div_ceil(4)) {
        apply(&fs, Op::Unlink(Box::leak(path.clone().into_boxed_str())), seq + 2).map_err(|e| format!("unlink after ENOSPC: errno {}", e.0))?;
    }
    fs.sync().map_err(|e| format!("sync after unlink: errno {}", e.0))?;
    apply(&fs, Op::Create("again"), seq + 3).map_err(|e| format!("create after freeing: errno {}", e.0))?;
    apply(&fs, Op::Append("again", 1 << 20), seq + 4).map_err(|e| format!("write after freeing: errno {}", e.0))?;
    apply(&fs, Op::Fsync("again"), seq + 5).map_err(|e| format!("fsync after freeing: errno {}", e.0))?;
    let live = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    drop(fs);
    let recovered_disk = Arc::new(disk.fork());
    let fs = mount_disk(recovered_disk.clone()).map_err(|e| format!("remount: errno {}", e.0))?;
    let recovered = snapshot(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
    if recovered != live {
        return Err("remounted state differs from the last fsync's".into());
    }
    drop(fs);
    let mut checker = Checker::new();
    checker.submit("enospc".into(), &recovered_disk);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"bytes_accepted": written, "files": files.len(), "entries_at_full": full_state.len()}))
}

/// Named fault sites. Each runs in a child process (`breenfs-sim fault
/// SITE`), since a refused allocation on an infallible path aborts.
pub const SITES: [&str; 8] = ["space-allocation", "sync-receipt", "node-read", "inode-copy", "dirty-page", "commit-node",
    "journal-append", "journal-scan"];

pub fn faults() -> Value {
    let started = Instant::now();
    let exe = std::env::current_exe().unwrap();
    let mut cases = Vec::new();
    for site in SITES {
        let output = Command::new(&exe).args(["fault", site]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let parsed: Option<Value> = text.lines().last().and_then(|line| libjson::from_str(line).ok());
        cases.push(match (output.status.success(), parsed) {
            (true, Some(value)) => value,
            (_, parsed) => json!({"site": site, "pass": false, "detail": format!("exit {:?} {:?} {}", output.status.code(), parsed,
                String::from_utf8_lossy(&output.stderr).lines().last().unwrap_or(""))}),
        });
    }
    let failed = cases.iter().filter(|c| c["pass"] != json!(true)).count();
    json!({"sites": cases, "failed": failed, "secs": super::report::round(started.elapsed().as_secs_f64())})
}

/// One fault site, in this process: the faulted operation fails cleanly or
/// succeeds, a failure leaves the namespace as it was, the mount either
/// keeps working or latches its failure, and the durable image recovers to
/// a state at or after the last acknowledged fsync and passes breenfs-check.
pub fn fault_site(site: &str) -> Value {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fault_body(site)));
    match result {
        Ok(Ok(detail)) => json!({"site": site, "pass": true, "detail": detail}),
        Ok(Err(error)) => json!({"site": site, "pass": false, "detail": error}),
        Err(_) => json!({"site": site, "pass": false, "detail": "panicked"}),
    }
}

/// The `journal-scan` site (review Minor 3 on #3594): recovery's entry
/// buffer is refused while the journal holds an acknowledged fsync. The
/// recovery mount must fail with ENOMEM rather than end the log early and
/// commit without the entry, and a later mount must recover the fsync.
fn journal_scan_fault() -> Result<Value, String> {
    use crate::block::BlockDevice;
    use crate::breenfs::format::BLOCK_SIZE;
    use crate::breenfs::journal::Header;
    let disk = Arc::new(base_volume(Base::Plain)?.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    for (seq, op) in [Op::Background, Op::Append("a", 16384)].into_iter().enumerate() {
        apply(&fs, op, 300 + seq).map_err(|e| format!("{op:?}: errno {}", e.0))?;
    }
    // The fsync's entry goes at the ring's head, or at the next lap's start
    // when it does not fit before the region's end. The base volume's own
    // fsync left an older entry at the region's start.
    let (head, seq) = measurement::journal_head(&fs).ok_or("the mount has no journal region")?;
    apply(&fs, Op::Fsync("a"), 302).map_err(|e| format!("fsync: errno {}", e.0))?;
    let acknowledged = entry_of(fs.as_ref(), "a").map_err(|e| format!("read back: errno {}", e.0))?;
    let (start, blocks) = measurement::journal_region(&fs).ok_or("the mount has no journal region")?;
    // The crash is right after the acknowledgement: an unmount may commit a
    // checkpoint (pages no entry holds), and then recovery reads no entry.
    let crashed = Arc::new(disk.fork());
    drop(fs);
    let per_block = BLOCK_SIZE / super::disk::SECTOR;
    let mut first = vec![0u8; BLOCK_SIZE];
    let mut entry = None;
    for at in [head % blocks, 0] {
        crashed.read_blocks((start + at) * per_block as u64, per_block, &mut first).map_err(|e| format!("read entry: {e:?}"))?;
        entry = Header::parse(&first).filter(|h| h.seq == seq);
        if entry.is_some() { break; }
    }
    let entry = entry.ok_or(format!("no journal entry {seq} at the ring's head"))?;
    let entry_bytes = entry.blocks as usize * BLOCK_SIZE;
    let (refused, reached) = measurement::refuse_allocation(entry_bytes, 1, || mount_disk(crashed.clone()).map(drop));
    if !reached {
        return Err(format!("recovery never allocated the {entry_bytes}-byte entry buffer"));
    }
    if refused != Err(Errno(12)) {
        return Err(format!("recovery with the entry buffer refused returned {refused:?}, not ENOMEM"));
    }
    let fs = mount_disk(crashed.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
    let recovered = entry_of(fs.as_ref(), "a").map_err(|e| format!("recovered read: errno {}", e.0))?;
    drop(fs);
    if recovered != acknowledged {
        return Err(format!("a recovered as {recovered:?}, not its acknowledged {acknowledged:?}"));
    }
    let mut checker = Checker::new();
    checker.submit("journal-scan".into(), &crashed);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"reached": true, "errno": 12, "entry_bytes": entry_bytes}))
}

fn fault_body(site: &str) -> Result<Value, String> {
    use crate::breenfs::format::{Inode, BLOCK_SIZE, NODE_SIZE};
    let journal = crate::breenfs::journal_apply::feature();
    if site == "journal-scan" {
        return if journal { journal_scan_fault() } else { Ok(json!({"skipped": "the journal feature is off"})) };
    }
    let base = base_volume(Base::Plain)?;
    let disk = Arc::new(base.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    // The operation to fault, after any preparation, and the fault itself.
    // With the journal, fsync writes no nodes: the checkpoint (the worker's
    // deadline pass) is the commit, and a cold node read is reached by a write.
    if site == "journal-append" && !journal {
        return Ok(json!({"skipped": "the journal feature is off"}));
    }
    let (prepare, op): (Vec<Op>, Op) = match site {
        "commit-node" if journal => (vec![Op::Append("a", 65536)], Op::Background),
        "node-read" if journal => (vec![], Op::Background),
        "space-allocation" | "sync-receipt" | "commit-node" | "journal-append" => (vec![Op::Append("a", 65536)], Op::Fsync("a")),
        "node-read" => (vec![], Op::Fsync("d/x")),
        "inode-copy" => (vec![Op::Fsync("a")], Op::Append("a", 4096)),
        "dirty-page" => (vec![Op::Create("c")], Op::Append("c", 8192)),
        _ => return Err(format!("unknown site {site}")),
    };
    let (first, first_bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
    let (mut states, mut contents) = (vec![first], vec![first_bytes]);
    for (seq, &step) in prepare.iter().enumerate() {
        apply(&fs, step, seq).map_err(|e| format!("prepare {step:?}: errno {}", e.0))?;
        let (state, bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
        states.push(state);
        contents.push(bytes);
    }
    // A cold metadata cache for node-read: remount the committed image.
    // With the journal, a checkpoint first (no replay warms the remount), then
    // an unfaulted write so the faulted checkpoint reads the cold SPACE tree.
    let fs = if site == "node-read" {
        apply(&fs, Op::Fsync("a"), 50).map_err(|e| format!("errno {}", e.0))?;
        if journal {
            apply(&fs, Op::Background, 51).map_err(|e| format!("checkpoint: errno {}", e.0))?;
        }
        drop(fs);
        let fs = mount_disk(disk.clone()).map_err(|e| format!("remount: errno {}", e.0))?;
        if journal {
            apply(&fs, Op::Append("d/x", 4096), 52).map_err(|e| format!("write: errno {}", e.0))?;
            let (state, bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
            states.push(state);
            contents.push(bytes);
        }
        fs
    } else {
        fs
    };
    let (result, reached) = match site {
        "space-allocation" => {
            crate::btree::measurement::refuse_allocations(true);
            let result = apply(&fs, op, 100);
            crate::btree::measurement::refuse_allocations(false);
            (result, true)
        }
        "sync-receipt" => {
            measurement::refuse_receipt(1);
            let result = apply(&fs, op, 100);
            measurement::refuse_receipt(0);
            (result, true)
        }
        "node-read" => measurement::refuse_allocation(NODE_SIZE, 1, || apply(&fs, op, 100)),
        "inode-copy" => measurement::refuse_allocation(Inode::default().encode().len(), 1, || apply(&fs, op, 100)),
        "dirty-page" => measurement::refuse_allocation(BLOCK_SIZE, 1, || apply(&fs, op, 100)),
        "commit-node" => measurement::refuse_allocation(NODE_SIZE, 1, || apply(&fs, op, 100)),
        "journal-append" => {
            // The entry's write fails: the fsync must fail and latch the mount.
            let (start, blocks) = measurement::journal_region(&fs).ok_or("the mount has no journal region")?;
            let per_block = (BLOCK_SIZE / super::disk::SECTOR) as u64;
            disk.fail_writes(Some(start * per_block..(start + blocks) * per_block));
            let result = apply(&fs, op, 100);
            disk.fail_writes(None);
            let reached = result.is_err();
            (result, reached)
        }
        _ => unreachable!(),
    };
    if !reached {
        return Err(format!("{op:?} never reached the refused allocation"));
    }
    let (after, after_bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("snapshot after fault: errno {}", e.0))?;
    let fault_errno = result.err().map(|e| e.0);
    if let Some(e) = fault_errno {
        if ![5, 12, 28, 30].contains(&e) {
            return Err(format!("faulted {op:?} returned errno {e}"));
        }
        if !matches!(op, Op::Fsync(_)) && after != states[states.len() - 1] {
            return Err(format!("faulted {op:?} failed with errno {e} but changed the namespace"));
        }
    }
    states.push(after);
    contents.push(after_bytes);
    // Afterwards: an fsync of the faulted file works, or the mount latched
    // a failure. A working fsync makes that file's changes durable.
    let path = match op {
        Op::Fsync(path) => path,
        other => other.target().unwrap_or("a"),
    };
    let retry = apply(&fs, Op::Fsync(path), 200);
    let latched = FileSystem::failure(fs.as_ref());
    if retry.is_err() && latched.is_none() {
        return Err(format!("fsync after the fault failed with {:?} and no failure is latched", retry.err()));
    }
    let lo = if retry.is_ok() { first_with(&states, path, states.len() - 1) } else { 0 };
    drop(fs);
    let recovered_disk = Arc::new(disk.fork());
    let fs = mount_disk(recovered_disk.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
    let (recovered, bytes) = snapshot_full(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
    // Per-file entries (design 3.1, 3.9): the fsynced file's bytes are at
    // least its fsync's; another file's may be older than the namespace.
    let last = states.len() - 1;
    let floor: BTreeMap<u64, usize> = if retry.is_ok() {
        states[last].get(&format!("/{path}")).map(|entry| (entry.ino, last)).into_iter().collect()
    } else {
        BTreeMap::new()
    };
    let per_file = crate::breenfs::journal_apply::per_file()
        && allowed_per_file(&recovered, &bytes, &states, &contents, lo, last, &floor);
    if !states[lo..].contains(&recovered) && !per_file {
        return Err(format!("recovered state is not one of states {lo}.. ({:?})", states.iter().position(|s| *s == recovered)));
    }
    drop(fs);
    let mut checker = Checker::new();
    checker.submit(site.into(), &recovered_disk);
    let (_, failures) = checker.finish();
    if let Some(failure) = failures.first() {
        return Err(failure.clone());
    }
    Ok(json!({"reached": reached, "errno": fault_errno, "latched": latched.map(|(what, e)| format!("{what} {e}")),
        "retry_ok": retry.is_ok()}))
}
