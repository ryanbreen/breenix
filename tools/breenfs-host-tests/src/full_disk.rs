//! A volume that is full to its end, through the mounted writer: what a
//! delete gives back, what a write in place still may take, and what df says
//! (design 2.8).
use super::*;
use super::super::{abi::{SnapshotRequest, SNAPSHOT_CREATE, SNAPSHOT_DELETE}, commit::DeviceStore};
use super::super::preempt::context::{self, Event};
use super::fill_interface::{superblock, Disk, YieldWait};
use alloc::vec;
use std::sync::atomic::{AtomicBool as HostFlag, AtomicU64};

const ROOT_DIR: u64 = 2;
const BS: usize = BLOCK_SIZE;
const MIB: usize = 1024 * 1024;
/// 128 MiB, of which mkfs keeps 16 MiB back.
const BLOCKS: u64 = 32_768;
type Fs = BreenFs<YieldWait>;

/// A mount as `breenfs-mkfs` leaves it, with its reserve and a journal, and
/// a thread that runs the worker's passes as the kernel's worker does.
struct Volume {
    fs: Arc<Fs>,
    disk: Arc<Disk>,
    stop: Arc<HostFlag>,
    /// The worker does not write a generation with a delete, until this is cleared.
    hold: Arc<HostFlag>,
    /// The worker makes no pass until this is cleared or a commit is asked for, and
    /// `resting` says that it is in none.
    rest: Arc<HostFlag>,
    resting: Arc<HostFlag>,
    /// The generations that the worker may still write once they are frozen.
    passes: Arc<AtomicU64>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl core::ops::Deref for Volume {
    type Target = Fs;
    fn deref(&self) -> &Fs { &self.fs }
}
impl Volume {
    fn new(tag: u8) -> Self {
        let disk = Arc::new(Disk::with_blocks(BLOCKS));
        let sb = Superblock { total_blocks: BLOCKS, global_reserve: (BLOCKS / 200).clamp(4096, 1 << 18), ..superblock(tag) };
        let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
        files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
        drop(files);
        let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
        super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
        let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 4_800_000 + usize::from(tag), 1).unwrap();
        measurement::fix_dirtyable(&fs, 40_960);
        measurement::host_worker(&fs, true);
        measurement::sync_waits_for_worker(&fs, true);
        let stop = Arc::new(HostFlag::new(false));
        let hold = Arc::new(HostFlag::new(false));
        let (rest, resting) = (Arc::new(HostFlag::new(false)), Arc::new(HostFlag::new(false)));
        let passes = Arc::new(AtomicU64::new(u64::MAX));
        let worker = {
            let (fs, stop, hold) = (fs.clone(), stop.clone(), hold.clone());
            let passes = passes.clone();
            let (rest, resting) = (rest.clone(), resting.clone());
            std::thread::spawn(move || {
                // This phase begins with the generation frozen and no lock held.
                let frozen = fs.clone();
                context::observer(Some(alloc::boxed::Box::new(move |event| {
                    if !matches!(event, Event::Phase { op: "commit", phase: "drain-dirty", begin: true }) { return; }
                    while passes.load(Ordering::Acquire) == 0 { std::thread::yield_now(); }
                    if passes.load(Ordering::Acquire) == 1 { passes.store(0, Ordering::Release); }
                    if frozen.inner.state.lock().releasing != 0 {
                        while hold.load(Ordering::Acquire) { std::thread::yield_now(); }
                    }
                })));
                while !stop.load(Ordering::Acquire) {
                    while rest.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                        if fs.inner.signal.requested.load(Ordering::Acquire) { rest.store(false, Ordering::Release); }
                        resting.store(true, Ordering::Release);
                        std::thread::yield_now();
                    }
                    let seen = fs.inner.signal.worker.epoch();
                    if measurement::service(&fs).is_err() { break; }
                    while fs.inner.signal.worker.epoch() == seen && !stop.load(Ordering::Acquire) && !rest.load(Ordering::Acquire) {
                        std::thread::sleep(std::time::Duration::from_micros(20));
                    }
                }
            })
        };
        Self { fs, disk, stop, hold, rest, resting, passes, worker: Some(worker) }
    }
    /// Have the worker rest until a commit is asked for.
    fn rest_worker(&self) {
        self.fs.inner.signal.requested.store(false, Ordering::Release);
        self.resting.store(false, Ordering::Release);
        self.rest.store(true, Ordering::Release);
        while !self.resting.load(Ordering::Acquire) { std::thread::yield_now(); }
    }
    fn create(&self, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        let ino = self.fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) })?;
        self.fs.open(ino)
    }
    fn write(&self, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, Errno> {
        let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
        self.fs.write(node, req, bytes).map(|written| {
            assert!(!written.limited, "no limit was set");
            written.bytes
        }).map_err(|error| error.errno())
    }
    /// Write new data at the end until it is refused; the bytes taken.
    fn fill(&self, node: &VNode, mut offset: u64) -> u64 {
        let start = offset;
        let bytes = vec![b'f'; MIB];
        loop {
            match self.write(node, offset, &bytes) {
                Ok(n) => offset += n as u64,
                Err(error) => { assert_eq!(error, Errno(ENOSPC)); return offset - start; }
            }
        }
    }
    fn unlink(&self, name: &[u8]) -> Result<(), Errno> {
        let expected = self.fs.lookup(ROOT_DIR, name)?;
        let parent = self.fs.getattr(ROOT_DIR)?.attrs;
        self.fs.remove(ROOT_DIR, name, Remove { directory: false, expected, owner: Kuid::ROOT, parent })
    }
    fn snapshot(&self, command: u64, name: &[u8]) {
        let mut request = SnapshotRequest { flags: 0, name_len: name.len() as u32, name: [0; 256] };
        request.name[..name.len()].copy_from_slice(name);
        let root = self.fs.open(ROOT_DIR).unwrap();
        self.fs.ioctl(&root, command, &request as *const _ as u64).unwrap();
    }
    /// The free blocks, and those new data can have, as df reports them.
    fn df(&self) -> (u64, u64) {
        let stats = self.fs.statfs().unwrap();
        (stats.free_blocks, stats.available_blocks)
    }
    fn generation(&self) -> u64 { self.fs.inner.state.lock().durable.generation }
    fn assert_holds(&self, node: &VNode, page: u64, byte: u8) {
        let mut bytes = [0; BS];
        assert_eq!(self.fs.read(node, page * BS as u64, &mut bytes), Ok(BS));
        assert!(bytes.iter().all(|&b| b == byte), "page {page} holds {} for {byte}", bytes[0]);
    }
    /// End the mount after a sync, and check the disk it leaves.
    fn finish(self) {
        self.fs.sync().unwrap();
        assert!(!self.fs.inner.state.lock().failed);
        let disk = self.disk.clone();
        drop(self);
        let path = std::env::temp_dir().join(alloc::format!("breenfs-full-{}-{:p}.img", std::process::id(), disk));
        let mut bytes = vec![0; BLOCKS as usize * BS];
        disk.read_blocks(0, BLOCKS as usize, &mut bytes).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let output = std::process::Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
            .arg("--full").arg(&path).output().unwrap();
        std::fs::remove_file(&path).unwrap();
        // 1 is for warnings, which the crash simulator allows as well.
        assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    }
}
impl Drop for Volume {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.fs.inner.signal.worker.wake();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

#[test]
fn a_full_volume_takes_every_write_over_its_own_bytes() {
    let v = Volume::new(0x41);
    let pages = 4096u64;
    let a = v.create(b"a").unwrap();
    for part in 0..pages / 256 { assert_eq!(v.write(&a, part * MIB as u64, &vec![1; MIB]), Ok(MIB)); }
    v.fsync(&a, false).unwrap();
    let big = v.create(b"big").unwrap();
    let filled = v.fill(&big, 0);
    let (free, available) = v.df();
    // The last page did not fit: what df still offers is less than the
    // room its write needs, a few nodes.
    assert!(available < 512, "df offers {available} blocks on a full volume");
    assert!(free >= v.fs.inner.state.lock().kept_back());
    let before = v.generation();
    // Each page once, in an order that no run of the file has.
    for i in 0..pages {
        assert_eq!(v.write(&a, i * 1601 % pages * BS as u64, &[2; BS]), Ok(BS), "write {i} in place");
    }
    assert!(v.generation() - before < pages / 4, "{} commits for {pages} writes", v.generation() - before);
    v.fsync(&a, false).unwrap();
    for part in 0..pages / 256 { assert_eq!(v.write(&a, part * MIB as u64, &vec![3; MIB]), Ok(MIB)); }
    // More at once than the room kept back holds, across both ends of runs.
    assert_eq!(v.write(&a, BS as u64 / 2, &vec![4; 14 * MIB]), Ok(14 * MIB));
    v.sync().unwrap();
    v.assert_holds(&a, 1, 4);
    v.assert_holds(&a, pages - 1, 3);
    // Changes of names and attributes take nothing either; new data does.
    v.setattr(a.ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    v.rename(ROOT_DIR, b"a", ROOT_DIR, b"b", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    v.resize(&a, (pages + 100) * BS as u64, false, &|_| Ok(())).unwrap();
    assert_eq!(v.write(&a, (pages + 50) * BS as u64, &vec![5; MIB]).err(), Some(Errno(ENOSPC)), "a hole is new data");
    assert_eq!(v.fill(&big, filled) / MIB as u64, 0);
    drop(big);
    v.unlink(b"big").unwrap();
    v.finish();
}

#[test]
fn the_room_of_a_deleted_file_is_there_for_the_next_write() {
    let v = Volume::new(0x42);
    let mut names = [b"x".as_slice(), b"y".as_slice()];
    let first = v.create(names[0]).unwrap();
    let whole = v.fill(&first, 0);
    drop(first);
    for round in 0..20 {
        // The delete comes in an open generation that holds nothing, that
        // holds other changes, or right behind a commit.
        match round % 3 {
            0 => v.sync().unwrap(),
            1 => v.setattr(ROOT_DIR, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap(),
            _ => {}
        }
        v.unlink(names[0]).unwrap();
        if round % 2 == 0 {
            // df counts a delete when it has finished, which the worker may do.
            let offers = || v.df().1;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while offers() * (BS as u64) < whole - MIB as u64 && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            let available = offers();
            assert!(available * BS as u64 >= whole - MIB as u64, "round {round}: df offers {available} blocks of {}", whole / BS as u64);
        }
        let node = v.create(names[1]).unwrap();
        assert_eq!(v.write(&node, 0, &vec![b'n'; 32 * MIB]), Ok(32 * MIB), "round {round}: the first write after the delete");
        let again = 32 * MIB as u64 + v.fill(&node, 32 * MIB as u64);
        assert!(again + MIB as u64 >= whole, "round {round}: {again} bytes fit where {whole} did");
        names.swap(0, 1);
    }
    v.unlink(names[0]).unwrap();
    v.finish();
}

/// Defect: a worker that took the generation of a delete, and had not written
/// it yet, left df with the room from before the delete.
#[test]
fn df_counts_a_delete_whose_commit_is_under_way() {
    let v = Volume::new(0x4e);
    let node = v.create(b"x").unwrap();
    let whole = v.fill(&node, 0);
    drop(node);
    v.sync().unwrap();
    v.hold.store(true, Ordering::Release);
    v.unlink(b"x").unwrap();
    let (_, available) = std::thread::scope(|scope| {
        scope.spawn(|| v.sync().unwrap());
        while v.fs.inner.state.lock().releasing == 0 { std::thread::yield_now(); }
        v.fs.inner.signal.requested.store(false, Ordering::Release);
        let df = scope.spawn(|| v.df());
        while !df.is_finished() && !v.fs.inner.signal.requested.load(Ordering::Acquire) { std::thread::yield_now(); }
        v.hold.store(false, Ordering::Release);
        df.join().unwrap()
    });
    assert!(available * BS as u64 >= whole - MIB as u64, "df offers {available} blocks of {}", whole / BS as u64);
    v.finish();
}

/// Defect: the room of a file that was deleted while it was open, and closed since,
/// came into df with some later commit.
#[test]
fn df_counts_a_file_deleted_while_it_was_open() {
    let v = Volume::new(0x4f);
    for _ in 0..10 {
        let node = v.create(b"x").unwrap();
        let whole = v.fill(&node, 0);
        v.unlink(b"x").unwrap();
        assert!(v.df().1 < 1024, "an open file keeps its blocks");
        drop(node);
        let (_, available) = v.df();
        assert!(available * BS as u64 >= whole - MIB as u64, "df offers {available} blocks of {}", whole / BS as u64);
    }
    v.finish();
}

/// Defect: df took eight closes from their queue, so the room of a deleted file whose
/// close waited behind more than that came with some later commit.
#[test]
fn df_counts_a_deleted_file_whose_close_waits_behind_others() {
    let v = Volume::new(0x50);
    let others: Vec<_> = (0..20u8).map(|i| {
        let node = v.create(&[b'a' + i]).unwrap();
        assert_eq!(v.write(&node, 0, &[i; BS]), Ok(BS));
        node
    }).collect();
    let node = v.create(b"x").unwrap();
    let whole = v.fill(&node, 0);
    v.unlink(b"x").unwrap();
    v.sync().unwrap();
    v.rest_worker();
    drop(node);
    drop(others);
    let (_, available) = v.df();
    assert!(available * BS as u64 >= whole - MIB as u64, "df offers {available} blocks of {}", whole / BS as u64);
    v.finish();
}

/// Defect: on a disk that was nearly full, df offered blocks, and the first write to an
/// empty file was refused, because it reserves for its worst case in both trees.
#[test]
fn what_df_offers_a_small_file_gets() {
    let v = Volume::new(0x51);
    let mut empty: Vec<_> = (0..400).map(|i| v.create(alloc::format!("empty-{i}").as_bytes()).unwrap()).collect();
    let big = v.create(b"big").unwrap();
    let mut at = v.fill(&big, 0) - MIB as u64;
    v.resize(&big, at, false, &|_| Ok(())).unwrap();
    // By turns a new name, the first bytes of an empty file, and one block more of the
    // big file, with a commit between them or not, until none of them fits.
    let (mut offers, mut refused, mut names) = ([0, 0], [0, 0], 0u32);
    for step in 0.. {
        if step % 3 != 0 { v.sync().unwrap(); }
        let offered = v.df().1;
        let name = v.create(alloc::format!("small-{names:060}").as_bytes()).err();
        assert!(offered == 0 || name.is_none(), "df offers {offered} blocks, and name {names} gets {name:?}");
        offers[0] += u32::from(offered != 0);
        refused[0] += u32::from(name.is_some());
        names += u32::from(name.is_none());
        if step % 4 != 0 { v.sync().unwrap(); }
        let offered = v.df().1;
        let written = v.write(empty.last().unwrap(), 0, &[b's'; BS]);
        assert!(offered == 0 || written == Ok(BS), "df offers {offered} blocks, and an empty file gets {written:?}");
        offers[1] += u32::from(offered != 0);
        refused[1] += u32::from(written.is_err());
        if written.is_ok() { empty.pop(); }
        let more = v.write(&big, at, &[b'f'; BS]);
        at += more.unwrap_or(0) as u64;
        if name.is_some() && written.is_err() && more.is_err() { break; }
    }
    assert!(offers.iter().chain(&refused).all(|&count| count != 0) && v.df().1 == 0,
        "{offers:?} offers and {refused:?} refusals with {names} names");
    drop((big, empty));
    v.unlink(b"big").unwrap();
    v.finish();
}

/// The same with exactly so many blocks left for data and what it needs beside it, and
/// df takes no more off than the next small change reserves.
#[test]
fn what_df_offers_holds_at_each_count_of_free_blocks() {
    for (tag, deferred) in [(0x52, false), (0x53, true)] {
        let v = Volume::new(tag);
        if deferred { super::frozen_review::enable_deferred_metadata(&v.fs); }
        let small = v.fs.inner.state.lock().small_change();
        // Hold all but `left` blocks. Returns the grant and `room_beside`.
        let hold_but = |left: u64| {
            let mut state = v.fs.inner.state.lock();
            let (free, room, beside) = (state.durable.free_blocks, state.room_for_data(), state.room_beside(u64::MAX));
            (state.reservations.reserve(free, room - left, Operation::Allocate).unwrap(), beside)
        };
        let mut offers = 0;
        for left in [0, 1, 40, 41, 100, small - 1, small, small + 1, small + 40, small + 100] {
            v.sync().unwrap();
            v.sync().unwrap();
            v.rest_worker();
            let (held, beside) = hold_but(left);
            let offered = v.df().1;
            assert!(offered <= left && offered >= left.saturating_sub(beside), "df offers {offered} of {left} blocks, less {beside}, deferred {deferred}");
            if offered != 0 {
                offers += 1;
                let node = v.create(b"small").unwrap_or_else(|error| panic!("a name with {left} blocks: {error:?}"));
                drop(node);
                v.unlink(b"small").unwrap();
            }
            v.fs.inner.state.lock().reservations.release(held);
            // An empty file of before, as its first bytes find the disk.
            let node = v.create(b"small").unwrap();
            v.sync().unwrap();
            v.sync().unwrap();
            v.rest_worker();
            let (held, beside) = hold_but(left);
            if v.df().1 != 0 {
                assert_eq!(v.write(&node, 0, &[b's'; BS]), Ok(BS), "{left} blocks, less {beside}");
            }
            v.fs.inner.state.lock().reservations.release(held);
            drop(node);
            v.unlink(b"small").unwrap();
        }
        assert!(offers >= 3, "df offered {offers} times");
        v.finish();
    }
}

#[test]
fn twenty_writers_fill_a_volume_and_write_on_in_place() {
    let v = Volume::new(0x43);
    let nodes: Vec<_> = (0..20u8).map(|i| v.create(&[b'a' + i]).unwrap()).collect();
    let empty = v.df();
    let taken: u64 = std::thread::scope(|scope| {
        let workers: Vec<_> = nodes.iter().map(|node| {
            let v = &v;
            scope.spawn(move || {
                let (bytes, mut at) = (vec![1; 64 * 1024], 0);
                loop {
                    match v.write(node, at, &bytes) {
                        Ok(n) => at += n as u64,
                        Err(error) => { assert_eq!(error, Errno(ENOSPC)); return at; }
                    }
                }
            })
        }).collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).sum()
    });
    let full = v.df();
    assert!(full.1 < 1024, "df offers {} blocks on a full volume", full.1);
    assert!(empty.0 - full.0 >= taken / BS as u64, "df counts {} blocks for {taken} bytes", empty.0 - full.0);
    std::thread::scope(|scope| {
        for node in &nodes {
            let v = &v;
            scope.spawn(move || {
                let pages = v.getattr(node.ino).unwrap().size / BS as u64;
                assert!(pages >= 16);
                for i in 0..200 {
                    assert_eq!(v.write(node, i * 7919 % pages * BS as u64, &[2; BS]), Ok(BS), "write {i} in place");
                    if i % 50 == 49 { v.fsync(node, false).unwrap(); }
                }
            });
        }
    });
    drop(nodes);
    for i in 0..20u8 { v.unlink(&[b'a' + i]).unwrap(); }
    let after = v.df();
    assert!(after.0 + 256 >= empty.0, "df counts {} blocks of {}", after.0, empty.0);
    // What is kept back has grown with the trees, and pieces smaller than a node are not
    // offered, until the two commits that give back what lay between them.
    for _ in 0..2 { v.sync().unwrap(); }
    let after = v.df();
    assert!(after.1 + 256 >= empty.1, "df offers {} blocks of {}", after.1, empty.1);
    v.finish();
}

#[test]
fn a_log_that_filled_the_volume_is_emptied_and_goes_on() {
    let v = Volume::new(0x44);
    let kept = v.create(b"kept").unwrap();
    v.fallocate(&kept, 0, 0, 4 * MIB as u64, false).unwrap();
    let log = v.create(b"log").unwrap();
    let line = [b'l'; 10_000];
    let append = || {
        let mut size = v.getattr(log.ino).unwrap().size;
        loop {
            match v.write(&log, size, &line) {
                Ok(n) => size += n as u64,
                Err(error) => { assert_eq!(error, Errno(ENOSPC)); return size; }
            }
        }
    };
    let first = append();
    // Space that was given to a file is there when the volume is full.
    assert_eq!(v.write(&kept, MIB as u64, &vec![7; MIB]), Ok(MIB));
    assert_eq!(v.fallocate(&kept, 0, 4 * MIB as u64, 4 * MIB as u64, false), Err(Errno(ENOSPC)));
    v.fsync(&log, false).unwrap();
    v.resize(&log, 0, false, &|_| Ok(())).unwrap();
    let second = append();
    assert!(second + MIB as u64 >= first, "{second} bytes fit where {first} did");
    // Half of it: the cut goes on in batches, for which the next write waits.
    v.resize(&log, first / 2, false, &|_| Ok(())).unwrap();
    let other = v.create(b"other").unwrap();
    assert_eq!(v.write(&other, 0, &vec![8; 32 * MIB]), Ok(32 * MIB));
    v.fill(&other, 32 * MIB as u64);
    // A hole in it.
    v.fallocate(&log, falloc::PUNCH_HOLE | falloc::KEEP_SIZE, 0, 16 * MIB as u64, false).unwrap();
    let (_, available) = v.df();
    assert!(available * BS as u64 >= 14 * MIB as u64, "df offers {available} blocks after the hole");
    v.assert_holds(&kept, 256, 7);
    drop((log, other, kept));
    for name in [b"log".as_slice(), b"other", b"kept"] { v.unlink(name).unwrap(); }
    v.finish();
}

#[test]
fn df_does_not_promise_what_a_snapshot_keeps() {
    let v = Volume::new(0x45);
    let old = v.create(b"old").unwrap();
    assert_eq!(v.write(&old, 0, &vec![1; 40 * MIB]), Ok(40 * MIB));
    v.snapshot(SNAPSHOT_CREATE, b"kept");
    let (free, available) = v.df();
    let new = v.create(b"new").unwrap();
    let filled = v.fill(&new, 0);
    assert!(filled <= available * BS as u64, "df offered {available} blocks for {filled} bytes");
    // The snapshot holds the bytes that a write in place would give back.
    assert_eq!(v.write(&old, 0, &vec![2; MIB]).err(), Some(Errno(ENOSPC)));
    // What is the file's own is written in place as ever, page by page too:
    // the snapshot shares some leaves of the tree with it, and not others.
    let pages = filled / BS as u64;
    for i in 0..600 {
        assert_eq!(v.write(&new, i * 7919 % pages * BS as u64, &[3; BS]), Ok(BS), "page {i}");
        if i % 100 == 99 { v.fsync(&new, false).unwrap(); }
    }
    assert_eq!(v.write(&new, 0, &vec![3; MIB]), Ok(MIB));
    v.sync().unwrap();
    v.assert_holds(&new, 7919 % pages, 3);
    v.assert_holds(&old, 5000, 1);
    drop(old);
    v.unlink(b"old").unwrap();
    let (_, after) = v.df();
    assert!(after < 1024, "df offers {after} blocks that the snapshot holds");
    drop(new);
    v.unlink(b"new").unwrap();
    let (_, after) = v.df();
    assert!(after * BS as u64 + 2 * MIB as u64 >= filled, "df offers {after} blocks after {filled} bytes went");
    v.snapshot(SNAPSHOT_DELETE, b"kept");
    v.sync().unwrap();
    for _ in 0..200 { if v.df().0 > free + 10_000 { break; } v.sync().unwrap(); }
    assert!(v.df().0 > free + 10_000, "df counts {:?} after the snapshot went", v.df());
    v.finish();
}

#[test]
fn names_fill_a_volume_and_go_again() {
    let v = Volume::new(0x46);
    let big = v.create(b"big").unwrap();
    let filled = v.fill(&big, 0);
    let mut names = 0u32;
    while v.create(alloc::format!("name-{names:060}").as_bytes()).is_ok() { names += 1; }
    v.sync().unwrap();
    for name in 0..names { v.unlink(alloc::format!("name-{name:060}").as_bytes()).unwrap(); }
    drop(big);
    v.unlink(b"big").unwrap();
    assert!(v.df().1 * BS as u64 + MIB as u64 >= filled);
    v.finish();
}

/// Defect: a small write that was refused while a generation was being published waited
/// for each one that others had begun when it looked again, without an end.
#[test]
fn a_refused_write_waits_for_eight_commits_and_not_for_every_one_of_others() {
    for ends in [false, true] {
        let v = Volume::new(0x54 + u8::from(ends));
        let small: Vec<_> = (0..400).map(|i| v.create(alloc::format!("small-{i}").as_bytes()).unwrap()).collect();
        let big = v.create(b"big").unwrap();
        v.fill(&big, 0);
        for _ in 0..3 { v.sync().unwrap(); }
        let empty = small.iter().find(|node| v.write(node, 0, &[b's'; BS]).is_err()).unwrap().clone();
        // Each generation stays frozen until the writer waits for its commit.
        v.passes.store(0, Ordering::Release);
        let stop = HostFlag::new(false);
        std::thread::scope(|scope| {
            let (v, stop, big) = (&v, &stop, &big);
            scope.spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    v.write(big, 0, &[b'o'; BS]).unwrap();
                    v.sync().unwrap();
                }
            });
            let frozen = |fs: &Fs, after: u64| loop {
                let state = fs.inner.state.lock();
                if state.pending.is_some() && state.durable.generation >= after { break state.durable.generation; }
                drop(state);
                std::thread::yield_now();
            };
            let first = frozen(&v.fs, 0);
            let (fs, passes) = (v.fs.clone(), v.passes.clone());
            context::observer(Some(alloc::boxed::Box::new(move |event| {
                if !matches!(event, Event::CommitWait { .. }) || passes.load(Ordering::Acquire) > 1 { return; }
                let generation = fs.inner.state.lock().durable.generation;
                super::super::commit_signal::set_process_ends(ends && generation >= first + 2);
                if generation >= first + 40 { return passes.store(u64::MAX, Ordering::Release); }
                passes.store(1, Ordering::Release);
                frozen(&fs, generation + 1);
            })));
            let written = v.write(&empty, 0, &[b's'; BS]);
            context::observer(None);
            super::super::commit_signal::set_process_ends(false);
            let waited = v.generation() - first;
            v.passes.store(u64::MAX, Ordering::Release);
            stop.store(true, Ordering::Release);
            // Its own publication and the two commits of a promotion can follow the eight.
            let (answer, commits) = if ends { (EINTR, 2..=4) } else { (ENOSPC, SCRATCH_WAITS..=SCRATCH_WAITS + 4) };
            assert_eq!(written, Err(Errno(answer)), "after {waited} commits");
            assert!(commits.contains(&waited), "{waited} commits, ends {ends}");
        });
        drop((small, empty, big));
        v.unlink(b"big").unwrap();
        v.finish();
    }
}

/// Defect: a refused write that looked while a commit was under way asked for one more. The
/// worker began that one before the write could look at trees without a view, up to eight
/// times, and the write got ENOSPC where it had room.
#[test]
fn a_refused_write_asks_for_no_commit_while_one_is_under_way() {
    let v = Volume::new(0x58);
    let (small, big) = (v.create(b"small").unwrap(), v.create(b"big").unwrap());
    v.write(&big, 0, &vec![b'b'; 4 * MIB]).unwrap();
    for _ in 0..3 { v.sync().unwrap(); }
    drop(big);
    v.unlink(b"big").unwrap();
    v.sync().unwrap();
    v.rest_worker();
    let held = {
        let mut state = v.fs.inner.state.lock();
        assert!(state.durable_pending.unwrap().returning_in_nodes(u64::MAX) >= 1024, "the deleted blocks are not on their way");
        let (free, room) = (state.durable.free_blocks, state.room_for_data());
        state.reservations.reserve(free, room, Operation::Allocate).unwrap()
    };
    // The commit that the write asks for stays frozen until the write has looked again.
    v.passes.store(0, Ordering::Release);
    let waits = Arc::new(AtomicU64::new(0));
    let (fs, passes, seen) = (v.fs.clone(), v.passes.clone(), waits.clone());
    context::observer(Some(alloc::boxed::Box::new(move |event| {
        if !matches!(event, Event::CommitWait { .. }) { return; }
        match seen.fetch_add(1, Ordering::AcqRel) {
            0 => {
                while fs.inner.state.lock().pending.is_none() { std::thread::yield_now(); }
                fs.inner.signal.wake_waiters();
            }
            1 => {
                let asked = fs.inner.state.lock().reservation_pressure;
                passes.store(u64::MAX, Ordering::Release);
                assert!(!asked, "the write asks for a commit while one is under way");
            }
            _ => {}
        }
    })));
    let written = v.write(&small, 0, &[b's'; BS]);
    context::observer(None);
    assert_eq!(written, Ok(BS));
    assert!(waits.load(Ordering::Acquire) >= 2);
    v.fs.inner.state.lock().reservations.release(held);
    drop(small);
    v.finish();
}

/// Defect: df counted every block that a delete gives back, and pieces between live data
/// that hold no node give a small write nothing.
#[test]
fn df_offers_no_pieces_that_hold_no_node() {
    for (tag, random) in [(0x56, false), (0x57, true)] {
        let v = Volume::new(tag);
        let mut empty: Vec<_> = (0..400).map(|i| v.create(alloc::format!("empty-{i}").as_bytes()).unwrap()).collect();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |count: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % count + 1
        };
        let (mut offers, mut none) = (0, 0);
        for (round, left) in [0, 8, 24, 100, 200, 300].into_iter().enumerate() {
            // 480 files that lie one after the other, and every second one goes.
            let name = |i: usize| alloc::format!("piece-{round}-{i}");
            let mut pieces = 0;
            for i in 0..480 {
                let blocks = if random { next(6) } else { 3 };
                if i % 2 == 0 { pieces += blocks; }
                let node = v.create(name(i).as_bytes()).unwrap();
                v.write(&node, 0, &vec![b'p'; blocks as usize * BS]).unwrap();
            }
            for _ in 0..3 { v.sync().unwrap(); }
            for i in (0..480).step_by(2) { v.unlink(name(i).as_bytes()).unwrap(); }
            v.sync().unwrap();
            v.rest_worker();
            // Hold all of FREE but `left` blocks: a small write has these and what comes back.
            let held = {
                let mut state = v.fs.inner.state.lock();
                let pending = state.durable_pending.unwrap();
                let blocks = pending.returning(u64::MAX);
                let in_nodes = pending.returning_in_nodes(u64::MAX);
                assert!(blocks >= pieces && in_nodes + 200 < blocks, "of {blocks} blocks {in_nodes} hold nodes, after {pieces}");
                let (free, room) = (state.durable.free_blocks, state.room_for_data());
                state.reservations.reserve(free, room - left, Operation::Allocate).unwrap()
            };
            loop {
                v.rest_worker();
                let offered = v.df().1;
                let done = v.write(&empty.pop().unwrap(), 0, &[b's'; BS]);
                assert!(offered == 0 || done.is_ok(), "df offers {offered} blocks with {left} left, and a small file gets {done:?}");
                offers += u32::from(offered != 0);
                none += u32::from(done.is_err());
                // How many nodes come back beside the pieces depends on the commits that the
                // worker made, and a write can have those. One that gets none shows that the
                // pieces are of no use to it.
                if offered == 0 && (done.is_err() || random || left != 0) { break; }
            }
            v.fs.inner.state.lock().reservations.release(held);
        }
        // Random pieces of up to six blocks give back nodes enough each time.
        assert!(offers != 0 && (random || none != 0), "{offers} offers and {none} refusals");
        drop(empty);
        v.finish();
    }
}
