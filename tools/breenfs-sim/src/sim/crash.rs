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
use crate::fs::vfs::{mount, FileSystem, NewNode, NodeKind, Remove, RenameMode, WriteAt, WriteReq};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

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
    /// The commit worker's deadline pass: a publication nobody waits for.
    Background,
}

impl Op {
    /// The file a following fsync targets (its name after the operation).
    fn target(self) -> Option<&'static str> {
        match self {
            Op::Create(p) | Op::Append(p, _) | Op::Overwrite(p, _, _) | Op::Truncate(p, _) => Some(p),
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
        Op::Background => measurement::service_at(fs, u64::MAX / 4).map(drop),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    ino: u64,
    kind: u8,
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

/// The namespace under the root, with each file's attributes and a hash of
/// its contents (timestamps excluded).
fn snapshot(fs: &dyn FileSystem) -> Result<State, Errno> {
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
                    let mut offset = 0;
                    while offset < attrs.size {
                        let n = fs.read(&node, offset, &mut buffer)?;
                        if n == 0 {
                            break;
                        }
                        fnv(&mut data, &buffer[..n]);
                        offset += n as u64;
                    }
                    if offset != attrs.size {
                        data ^= 0xdead;
                    }
                }
                _ => {}
            }
            state.insert(child, Entry { ino, kind: attrs.kind as u8, nlink: attrs.nlink, size: attrs.size, data });
        }
    }
    Ok(state)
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
fn base_volume() -> Result<SimDisk, String> {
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
    for (seq, op) in setup.into_iter().enumerate() {
        apply(&fs, op, 1000 + seq).map_err(|e| format!("setup {op:?}: errno {}", e.0))?;
    }
    drop(fs);
    Ok(disk.fork())
}

/// Each core operation of the workloads.
const CORE: [Op; 15] = [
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
    Op::Background,
];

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
}

/// The first state holding the last change to `path`'s entry made before op `k`.
fn first_with(states: &[State], path: &str, k: usize) -> usize {
    let key = format!("/{path}");
    (0..k).rev().find(|&i| states[i].get(&key) != states[i + 1].get(&key)).map_or(0, |i| i + 1)
}

fn record(base: &SimDisk, ops: &[Op]) -> Result<Recorded, String> {
    let disk = Arc::new(base.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    let mut states = vec![snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?];
    disk.track();
    let (mut starts, mut ends, mut acked) = (Vec::new(), Vec::new(), Vec::new());
    for (seq, &op) in ops.iter().enumerate() {
        starts.push(disk.position());
        let result = apply(&fs, op, seq);
        ends.push(disk.position());
        acked.push(matches!(op, Op::Fsync(_)) && result.is_ok());
        let state = snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?;
        if result.is_err() && state != states[states.len() - 1] {
            return Err(format!("{op:?} failed with {:?} but changed the namespace", result.err()));
        }
        states.push(state);
    }
    let track = disk.take_track().unwrap();
    drop(fs);
    let need = ops
        .iter()
        .enumerate()
        .map(|(k, op)| match op {
            Op::Fsync(path) if acked[k] => first_with(&states, path, k),
            _ => 0,
        })
        .collect();
    Ok(Recorded { track, states, starts, ends, acked, need })
}

/// The bounded family of crash images at one flush boundary: (label, kept writes).
type Keep = Vec<(usize, Option<Vec<bool>>)>;

fn subsets(tail: std::ops::Range<usize>, track: &Track, every_subset: usize) -> Vec<(String, Keep)> {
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
    let base = match base_volume() {
        Ok(base) => base,
        Err(error) => return json!({"set": set, "run": 0, "failed": 1, "failures": [error]}),
    };
    let mut checker = Checker::new();
    let (mut images, mut workloads_run, mut renames) = (0usize, 0usize, 0usize);
    let mut failures: Vec<String> = Vec::new();
    let selftest = std::env::var_os("BREENFS_SIM_CRASH_SELFTEST").is_some();
    // Recovered states past the initial one, and images whose allowed range
    // the fsync bound narrowed.
    let (mut advanced, mut bounded) = (0usize, 0usize);
    for (index, ops) in workloads(set).iter().enumerate() {
        let name = format!("w{index} {ops:?}");
        let recorded = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| record(&base, ops))) {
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
            // The negative control: a device that loses everything since its
            // second-to-last completed flush. Acknowledged fsyncs must then
            // be reported lost.
            let (durable, tail_end) = if selftest && boundary >= 1 {
                let kept = if boundary >= 2 { track.flushes[boundary - 2] } else { 0 };
                (kept, kept)
            } else {
                (durable, tail_end)
            };
            for (label, keep) in subsets(durable..tail_end, track, every_subset) {
                let case = format!("{name} flush{boundary} {label}");
                let disk = track.disk(durable, &keep);
                checker.submit(case.clone(), &disk);
                images += 1;
                renames += usize::from(has_rename);
                bounded += usize::from(lo > 0);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
                    let disk = Arc::new(disk);
                    let fs = mount_disk(disk.clone()).map_err(|e| format!("recovery mount: errno {}", e.0))?;
                    let state = snapshot(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
                    advanced += usize::from(state != recorded.states[0]);
                    if !recorded.states[lo..=hi.max(lo)].contains(&state) {
                        let matched = recorded.states.iter().position(|s| *s == state);
                        return Err(format!("recovered state matches op {matched:?}, allowed {lo}..={hi}: {state:?}"));
                    }
                    // The recovered volume takes writes and commits them.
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
        "run": images,
        "rename_cases": renames,
        "recovered_past_start": advanced,
        "fsync_bounded": bounded,
        "journal_replays": crate::breenfs::journal_apply::REPLAYS.load(std::sync::atomic::Ordering::Relaxed),
        "journal_entries_replayed": crate::breenfs::journal_apply::REPLAYED_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        "selftest": selftest,
        "checks": checks,
        "failed": failed,
        "failures": failures,
        "secs": super::report::round(started.elapsed().as_secs_f64()),
    })
}

/// ENOSPC on a 64 MiB volume: data fill, then metadata fill; each must end
/// in ENOSPC (no other error, no panic), keep each acknowledged byte, take
/// writes again once space is freed, and recover clean.
pub fn enospc() -> Value {
    let started = Instant::now();
    let mut results = Vec::new();
    for (name, chunk, files) in [("data-fill", 1usize << 20, 1usize), ("file-fill", 4096, usize::MAX)] {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fill(chunk, files)));
        let result = match outcome {
            Ok(Ok(detail)) => json!({"case": name, "pass": true, "detail": detail}),
            Ok(Err(error)) => json!({"case": name, "pass": false, "detail": error}),
            Err(_) => json!({"case": name, "pass": false, "detail": "panicked"}),
        };
        results.push(result);
    }
    if crate::breenfs::journal_apply::feature() {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(fsync_fill));
        results.push(match outcome {
            Ok(Ok(detail)) => json!({"case": "fsync-fill", "pass": true, "detail": detail}),
            Ok(Err(error)) => json!({"case": "fsync-fill", "pass": false, "detail": error}),
            Err(_) => json!({"case": "fsync-fill", "pass": false, "detail": "panicked"}),
        });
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
    let mut out = serde_json::Map::new();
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
    Ok(Entry { ino, kind: attrs.kind as u8, nlink: attrs.nlink, size: attrs.size, data })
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
pub const SITES: [&str; 7] = ["space-allocation", "sync-receipt", "node-read", "inode-copy", "dirty-page", "commit-node",
    "journal-append"];

pub fn faults() -> Value {
    let started = Instant::now();
    let exe = std::env::current_exe().unwrap();
    let mut cases = Vec::new();
    for site in SITES {
        let output = Command::new(&exe).args(["fault", site]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let parsed: Option<Value> = text.lines().last().and_then(|line| serde_json::from_str(line).ok());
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

fn fault_body(site: &str) -> Result<Value, String> {
    use crate::breenfs::format::{Inode, BLOCK_SIZE, NODE_SIZE};
    let base = base_volume()?;
    let disk = Arc::new(base.fork());
    let fs = mount_disk(disk.clone()).map_err(|e| format!("mount: errno {}", e.0))?;
    // The operation to fault, after any preparation, and the fault itself.
    // With the journal, fsync writes no nodes: the checkpoint (the worker's
    // deadline pass) is the commit, and a cold node read is reached by a write.
    let journal = crate::breenfs::journal_apply::feature();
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
    let mut states = vec![snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?];
    for (seq, &step) in prepare.iter().enumerate() {
        apply(&fs, step, seq).map_err(|e| format!("prepare {step:?}: errno {}", e.0))?;
        states.push(snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?);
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
            states.push(snapshot(fs.as_ref()).map_err(|e| format!("snapshot: errno {}", e.0))?);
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
    let after = snapshot(fs.as_ref()).map_err(|e| format!("snapshot after fault: errno {}", e.0))?;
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
    let recovered = snapshot(fs.as_ref()).map_err(|e| format!("recovered read: errno {}", e.0))?;
    if !states[lo..].contains(&recovered) {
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
