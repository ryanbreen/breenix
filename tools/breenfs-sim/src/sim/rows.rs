//! bbench's disk cases (userspace/commands/bbench/src/io_work.rs, main.rs file-map),
//! syscall for syscall, through `World`. Each case runs in its own sample
//! directory under the rig's data directory and removes it afterwards, as
//! the rig does.
use super::{engine, world::*};

/// The rig's Breenix data directory (userspace/commands/bbench/rig.py BREENIX_HOME).
pub const DATA: &str = "/etc/breenix/test-ssh/home/bbench/data/sim";

#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub files: usize,
    pub walk_files: usize,
    pub fsyncs: usize,
    pub sequential_mib: usize,
    pub map_mib: usize,
}

pub const FULL: Scale = Scale { files: 10_000, walk_files: 10_000, fsyncs: 32, sequential_mib: 1024, map_mib: 64 };
pub const REDUCED: Scale = Scale { files: 2_000, walk_files: 2_000, fsyncs: 32, sequential_mib: 128, map_mib: 64 };

/// One timed region: virtual nanoseconds and the operations it covered.
#[derive(Clone, Debug, Default)]
pub struct Timed {
    pub ns: u64,
    pub ops: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub create: Timed,
    pub stat: Timed,
    pub unlink: Timed,
    pub walk: Timed,
    pub fsync: Timed,
    pub seq_write: Timed,
    pub seq_read: Timed,
    pub mmap: Timed,
    pub mmap_direct: usize,
    /// walk: bbench's teardown (remove and sync); small-files: its final sync.
    pub teardown: Timed,
    pub sync: Timed,
    /// rewrite: each part's time.
    pub rewrite: Vec<(&'static str, Timed)>,
    /// The counters around those phases, by phase name.
    pub phases: Vec<(String, super::counters::Snapshot, super::counters::Snapshot)>,
    /// Kernel spin-lock acquisitions in the stat loop.
    pub stat_locks: u64,
    pub vfs_pieces: Option<VfsPieces>,
    pub create_components: usize,
    /// Kernel-format counter text per case, before and after its timed part.
    pub counters: Vec<(String, super::counters::Snapshot, super::counters::Snapshot)>,
    /// small-files: the counters over the whole case (setup and removal
    /// included), the window the rig's capture spans.
    pub whole: Option<(super::counters::Snapshot, super::counters::Snapshot)>,
}

fn timed(world: &mut World, ops: u64, run: impl FnOnce(&mut World)) -> Timed {
    world.service();
    let start = engine::fg_now();
    run(world);
    Timed { ns: engine::fg_now() - start, ops }
}

fn path(parts: &[&str]) -> Vec<u8> {
    parts.join("/").into_bytes()
}

fn sample_dir(world: &mut World, name: &str) -> String {
    let dir = format!("{DATA}/{name}");
    world.mkdir_all(dir.as_bytes());
    dir
}

fn make_paths(world: &mut World, dir: &str, count: usize, target: bool) -> Vec<Vec<u8>> {
    let mut paths = Vec::with_capacity(count);
    for shard in 0..count.div_ceil(100) {
        let parent = if target {
            let area = ["deps", "incremental", "build", ".fingerprint"][shard % 4];
            format!("{dir}/target/release/{area}/pkg-{shard:04x}")
        } else {
            format!("{dir}/{shard:04x}")
        };
        world.mkdir_all(parent.as_bytes());
        for entry in 0..(count - shard * 100).min(100) {
            paths.push(path(&[&parent, &format!("artifact-{entry:04x}.o")]));
        }
    }
    paths
}

/// With BREENFS_SIM_TRACE set, the ledger once per 1000 operations.
fn trace(world: &World, what: &str, i: usize) {
    if i % 1000 == 0 && std::env::var_os("BREENFS_SIM_TRACE").is_some() {
        let [charged, next, free, reserve] = crate::breenfs::vfs::measurement::ledger(&world.fs);
        eprintln!("{what} {i}: t={} charged={charged} grants_next={next} free={free} reserve={reserve}", engine::fg_now());
    }
}

/// std::fs::write: File::create, write_all, close.
fn fs_write(world: &mut World, path: &[u8], bytes: &[u8]) {
    let fd = world.open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o666).expect("create");
    world.write(fd, bytes).expect("write");
    world.close(fd).expect("close");
}

pub fn small_files(world: &mut World, name: &str, count: usize, out: &mut Sample) {
    // The rig's capture spans bbench's whole run: the sample directory's
    // setup and removal as well as the timed loops.
    let whole = super::counters::Snapshot::take(world);
    let dir = sample_dir(world, name);
    let paths = make_paths(world, &dir, count, false);
    // bbench settles the directories before the timed creates (`settle` in
    // io_work::small_files): on Breenix that sync returns at the install, and
    // the worker can still be landing the next generation's record while the
    // creates run.
    world.sync().expect("small-files settle");
    let before = super::counters::Snapshot::take(world);
    if std::env::var_os("BREENFS_SIM_VFS_PIECES").is_some() {
        world.vfs_pieces = Some(VfsPieces::default());
        out.create_components = paths.iter().map(|path| {
            path.split(|&byte| byte == b'/').filter(|name| !name.is_empty()).count()
        }).sum();
    }
    out.create = timed(world, count as u64, |world| {
        for (i, path) in paths.iter().enumerate() {
            trace(world, "create", i);
            fs_write(world, path, &[0xa5; 128]);
        }
    });
    let locks_before = crate::counted_mutex::take_acquisitions();
    out.stat = timed(world, count as u64, |world| {
        for path in &paths {
            assert_eq!(world.stat(path).expect("stat"), 128);
        }
    });
    out.vfs_pieces = world.vfs_pieces.take();
    let stat_locks = crate::counted_mutex::take_acquisitions();
    out.stat_locks = stat_locks;
    // Give the counts back to the case's running total.
    super::counters::add_locks(locks_before + stat_locks);
    out.unlink = timed(world, count as u64, |world| {
        for (i, path) in paths.iter().enumerate() {
            trace(world, "unlink", i);
            world.unlink(path).expect("unlink");
        }
    });
    let after = super::counters::Snapshot::take(world);
    out.counters.push(("small-files".into(), before, after));
    // bbench's final settle: sync(2), timed as the case's last phase.
    let before = super::counters::Snapshot::take(world);
    out.sync = timed(world, 1, |world| world.sync().expect("sync"));
    out.phases.push(("sync".into(), before, super::counters::Snapshot::take(world)));
    world.remove_all(dir.as_bytes()).expect("remove sample");
    out.whole = Some((whole, super::counters::Snapshot::take(world)));
}

/// bbench's walk: std's read_dir (opendir, getdents until the end,
/// closedir) depth first from `dir`/target. Returns the files seen.
fn walk_tree(world: &mut World, dir: &str) -> usize {
    let mut files = 0;
    let mut dirs = vec![format!("{dir}/target").into_bytes()];
    while let Some(at) = dirs.pop() {
        let fd = world.open(&at, O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0).expect("opendir");
        loop {
            let entries = world.getdents(fd, 8192).expect("getdents");
            if entries.is_empty() {
                break;
            }
            // The user side: a DirEntry per name; the path of each
            // subdirectory.
            engine::foreground(|| {
                for entry in entries {
                    if entry.name == b"." || entry.name == b".." {
                        continue;
                    }
                    let name = std::hint::black_box(entry.name.clone());
                    if entry.dir {
                        let mut child = at.clone();
                        child.push(b'/');
                        child.extend_from_slice(&name);
                        dirs.push(child);
                    } else {
                        files += 1;
                    }
                }
            });
        }
        world.close(fd).expect("closedir");
    }
    files
}

pub fn walk(world: &mut World, name: &str, count: usize, out: &mut Sample) {
    let dir = sample_dir(world, name);
    for path in make_paths(world, &dir, count, true) {
        let fd = world.open(&path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o666).expect("create");
        world.close(fd).expect("close");
    }
    // bbench's fixture ends with two untimed syncs (probe 6, RIG.md disk.walk).
    world.sync().expect("walk settle");
    world.sync().expect("walk settle");
    let before = super::counters::Snapshot::take(world);
    let mut files = 0;
    out.walk = timed(world, count as u64, |world| files = walk_tree(world, &dir));
    assert_eq!(files, count, "walk saw {files} of {count} files");
    let after = super::counters::Snapshot::take(world);
    out.counters.push(("walk".into(), before, after));
    // bbench's teardown: remove the target tree, then sync, in one timer.
    let before = super::counters::Snapshot::take(world);
    let target = format!("{dir}/target");
    out.teardown = timed(world, count as u64, |world| {
        world.remove_all(target.as_bytes()).expect("teardown");
        world.sync().expect("teardown sync");
    });
    out.phases.push(("teardown".into(), before, super::counters::Snapshot::take(world)));
    world.remove_all(dir.as_bytes()).expect("remove sample");
}

/// What a full-row sitting's compile rows leave on the root (`sitting`'s
/// `artifacts` case): Cargo target directories that stay for the rest of the
/// sitting (rig.py names each `{data}/{sample}-artifacts`, beside the sample
/// directory bbench removes). Each call leaves `trees` of them, each of 16
/// directories and 22 files of 24 KiB: the profile rig's census after one
/// headline pair's compile rows read 1,681 files and 1,217 directories for 75
/// target directories, and Breenix's Cached grew about 78 MiB a pair.
pub fn artifacts(world: &mut World, name: &str, trees: usize) {
    let bytes = vec![0x5a; 24 * 1024];
    for tree in 0..trees {
        let root = format!("{DATA}/{name}-{tree}-artifacts/release");
        for dir in 0..16 {
            let parent = format!("{root}/d{dir:02}");
            world.mkdir_all(parent.as_bytes());
            let files = if dir < 6 { 2 } else { 1 };
            for file in 0..files {
                fs_write(world, &path(&[&parent, &format!("f{file}")]), &bytes);
            }
        }
    }
}

/// Design 6.1, land once (`breenfs-sim land-once`): bbench's walk fixture,
/// frozen as generation N by a checkpoint the worker runs in the
/// background. While N is frozen, another reader's touch is a record in
/// N+1's replay log, as on the rig (rig-check-14.md, sitting a: N+1 logged
/// records while the fixture's sync waited). The caller then waits for N's
/// install, which wakes it while the worker replays N+1's record onto N's
/// next view without the mount lock, and removes an empty directory at
/// once, as the teardown's first rmdir: it settles the front end inside
/// that window. The worker leaves that replay to its next pass
/// (`World::freeze_in_background`), so the window stays open until the
/// worker runs again. Returns the counters before and after, N+1's replay
/// records while N was frozen, and whether the window was open at the rmdir.
pub fn land_once(world: &mut World, name: &str, count: usize)
    -> (super::counters::Snapshot, super::counters::Snapshot, usize, bool)
{
    let dir = sample_dir(world, name);
    let probe = format!("{dir}/probe");
    fs_write(world, probe.as_bytes(), b"probe");
    let empty = format!("{dir}/empty");
    world.mkdir(empty.as_bytes(), 0o755).expect("empty directory");
    world.sync().expect("probe settle");
    let before = super::counters::Snapshot::take(world);
    for path in make_paths(world, &dir, count, true) {
        let fd = world.open(&path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o666).expect("create");
        world.close(fd).expect("close");
    }
    let durable = world.freeze_in_background();
    // The other reader: a read of the landed probe stamps its access time,
    // which the pass applies as a touch record.
    let fd = world.open(probe.as_bytes(), O_RDONLY | O_CLOEXEC, 0).expect("open probe");
    let mut buffer = [0u8; 16];
    world.read(fd, &mut buffer).expect("read probe");
    world.close(fd).expect("close probe");
    let _ = world.stat(probe.as_bytes());
    let records = world.replay_records();
    let open = world.rmdir_after_install(durable, empty.as_bytes());
    world.replay_away_again();
    world.remove_all(format!("{dir}/target").as_bytes()).expect("teardown");
    world.sync().expect("teardown sync");
    let after = super::counters::Snapshot::take(world);
    world.remove_all(dir.as_bytes()).expect("remove sample");
    (before, after, records, open)
}

pub fn fsync(world: &mut World, name: &str, count: usize, out: &mut Sample) {
    let dir = sample_dir(world, name);
    let file = format!("{dir}/sync");
    let fd = world
        .open(file.as_bytes(), O_WRONLY | O_CREAT | O_EXCL | O_APPEND | O_CLOEXEC, 0o666)
        .expect("create sync");
    // BREENFS_SIM_FSYNC_WRITERS=K: K other files each take a 4 KiB write
    // that is not fsynced before each fsync (a single-threaded stand-in for
    // concurrent writers, the case DEV-297(5c) is about). 0 by default.
    let writers: usize = std::env::var("BREENFS_SIM_FSYNC_WRITERS").ok().and_then(|k| k.parse().ok()).unwrap_or(0);
    let others: Vec<i32> = (0..writers)
        .map(|k| {
            let path = format!("{dir}/writer-{k}");
            world.open(path.as_bytes(), O_WRONLY | O_CREAT | O_EXCL | O_APPEND | O_CLOEXEC, 0o666).expect("create writer")
        })
        .collect();
    // BREENFS_SIM_FSYNC_BYTES=N: each fsync follows an append of N bytes
    // (4,096 by default, the bbench row). Above the inline limit the entry
    // carries the pages out of line (M2 5a).
    let bytes: usize = std::env::var("BREENFS_SIM_FSYNC_BYTES").ok().and_then(|n| n.parse().ok()).unwrap_or(4096);
    let before = super::counters::Snapshot::take(world);
    let mut total = Timed::default();
    for i in 0..count {
        for &other in &others {
            world.write(other, &[i as u8; 4096]).expect("writer append");
        }
        world.write(fd, &vec![i as u8; bytes]).expect("append");
        let one = timed(world, 1, |world| world.fsync(fd).expect("fsync"));
        total.ns += one.ns;
        total.ops += 1;
    }
    out.fsync = total;
    let after = super::counters::Snapshot::take(world);
    out.counters.push(("fsync".into(), before, after));
    for other in others {
        world.close(other).expect("close writer");
    }
    world.close(fd).expect("close");
    world.remove_all(dir.as_bytes()).expect("remove sample");
}

pub fn sequential(world: &mut World, name: &str, mib: usize, out: &mut Sample) {
    let dir = sample_dir(world, name);
    let file = format!("{dir}/stream");
    let payload: Vec<u8> = (0..1024 * 1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let before = super::counters::Snapshot::take(world);
    let mut fd = 0;
    out.seq_write = timed(world, mib as u64, |world| {
        fd = world.open(file.as_bytes(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o666).expect("create");
        for _ in 0..mib {
            assert_eq!(world.write(fd, &payload).expect("write"), payload.len());
        }
        world.fsync(fd).expect("fsync");
    });
    world.close(fd).expect("close");
    let mut block = vec![0u8; payload.len()];
    out.seq_read = timed(world, mib as u64, |world| {
        let fd = world.open(file.as_bytes(), O_RDONLY | O_CLOEXEC, 0).expect("open");
        let mut bytes = 0;
        while bytes < mib << 20 {
            let mut got = 0;
            while got < block.len() {
                let n = world.read(fd, &mut block[got..]).expect("read");
                assert!(n > 0, "short file");
                got += n;
            }
            assert!(block[0] == payload[0] && block[block.len() - 1] == payload[payload.len() - 1]);
            bytes += got;
        }
        assert_eq!(world.read(fd, &mut block[..1]).expect("read eof"), 0);
        world.close(fd).expect("close");
    });
    let after = super::counters::Snapshot::take(world);
    out.counters.push(("sequential".into(), before, after));
    world.remove_all(dir.as_bytes()).expect("remove sample");
}

/// The file that `rewrite` writes.
pub const REWRITE_MIB: usize = 200;

/// rewrite: a file of `mib` MiB written in pieces of 4 KiB, then written again
/// in place, in order, at random places, and with an fsync after every 100
/// pieces (an eighth of the pieces). Each part ends with an fsync, and is a
/// phase of the sample with its own time.
pub fn rewrite(world: &mut World, name: &str, mib: usize, out: &mut Sample) {
    let dir = sample_dir(world, name);
    let file = format!("{dir}/again");
    let fd = world.open(file.as_bytes(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o666).expect("create");
    let pieces = mib as u64 * 256;
    let first = super::counters::Snapshot::take(world);
    for (part, count, stride, every) in [
        ("new", pieces, 1, u64::MAX),
        ("order", pieces, 1, u64::MAX),
        // No factor in common with the number of pieces: each one once.
        ("random", pieces, 2_654_435_761, u64::MAX),
        ("order2", pieces, 1, u64::MAX),
        ("fsync100", pieces / 8, 2_654_435_761, 100),
    ] {
        let before = super::counters::Snapshot::take(world);
        let time = timed(world, count, |world| {
            for i in 0..count {
                let at = i.wrapping_mul(stride) % pieces;
                assert_eq!(world.pwrite(fd, &[i as u8; 4096], at * 4096).expect("write"), 4096);
                if (i + 1) % every == 0 {
                    world.fsync(fd).expect("fsync");
                }
            }
            world.fsync(fd).expect("fsync");
        });
        out.rewrite.push((part, time));
        out.phases.push((part.into(), before, super::counters::Snapshot::take(world)));
    }
    out.counters.push(("rewrite".into(), first, super::counters::Snapshot::take(world)));
    world.close(fd).expect("close");
    world.remove_all(dir.as_bytes()).expect("remove sample");
}

/// file-map: a synced file of `mib` MiB (attr_work.rs), opened, then the
/// timed mmap; only its filesystem part runs here.
pub fn file_map(world: &mut World, name: &str, mib: usize, out: &mut Sample) {
    let dir = sample_dir(world, name);
    let file = format!("{dir}/map");
    let chunk = vec![0x5au8; 1 << 20];
    let fd = world.open(file.as_bytes(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o644).expect("create");
    for _ in 0..mib {
        world.write(fd, &chunk).expect("write");
    }
    world.fsync(fd).expect("fsync");
    world.close(fd).expect("close");
    let fd = world.open(file.as_bytes(), O_RDONLY | O_CLOEXEC, 0).expect("open");
    let _ = world.stat(file.as_bytes());
    // The rig takes one map per sample and the median over samples; one
    // native call is too short to time alone, so the median of 101 calls.
    let before = super::counters::Snapshot::take(world);
    let transfer = std::env::var_os("BREENFS_SIM_MMAP_TRANSFER").is_some_and(|value| value == "1");
    let mut each: Vec<u64> = (0..101)
        .map(|_| timed(world, 1, |world| {
            out.mmap_direct += usize::from(world.mmap_fs_part(fd, transfer).expect("mmap"));
        }).ns)
        .collect();
    each.sort_unstable();
    out.mmap = Timed { ns: each[each.len() / 2], ops: 1 };
    let after = super::counters::Snapshot::take(world);
    out.counters.push(("file-map".into(), before, after));
    world.close(fd).expect("close");
    world.remove_all(dir.as_bytes()).expect("remove sample");
}

/// One rig round of the disk cases, in the rig's case order (rig.py CASES:
/// file-map, fsync, small-files, walk, sequential).
pub fn round(world: &mut World, round: usize, scale: Scale) -> Sample {
    let mut out = Sample::default();
    file_map(world, &format!("file-map-{round}"), scale.map_mib, &mut out);
    fsync(world, &format!("fsync-{round}"), scale.fsyncs, &mut out);
    small_files(world, &format!("small-files-{round}"), scale.files, &mut out);
    walk(world, &format!("walk-{round}"), scale.walk_files, &mut out);
    sequential(world, &format!("sequential-{round}"), scale.sequential_mib, &mut out);
    out
}
