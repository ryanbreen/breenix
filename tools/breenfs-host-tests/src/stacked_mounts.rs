//! K40 (docs/devices/loop-devices.md, "What may wait for what"): a mount
//! whose device is a file on another mount (a loop device). Its worker writes
//! that file while the mount's own commit waits for it, so what the
//! worker's write can wait for must not wait for the mount.
use super::*;
use super::fill_interface::{layout, map_bytes, superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;
use crate::block::cache::PressureWait;
use crate::block::stacked::Worker;
use crate::memory::file_map::{advise_willneed, readahead_charged};
use crate::memory::readahead::Cost;
use alloc::vec;
use std::sync::{atomic::AtomicBool as HostFlag, mpsc::channel};
use std::time::Duration;

const ROOT_DIR: u64 = 2;
const MIB: usize = 1024 * 1024;
type Fs = BreenFs<YieldWait>;

/// A disk that says it is a loop device, or not.
struct Device(Arc<Disk>, bool);

impl BlockDevice for Device {
    fn stacked(&self) -> bool {
        self.1
    }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_blocks(start, count, buf)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.0.write_block(block, buf)
    }
    fn block_size(&self) -> usize {
        self.0.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.0.num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.0.flush()
    }
}

fn mounted(tag: u8, id: usize, stacked: bool) -> (Arc<Device>, Arc<BufferCache<YieldWait>>, Arc<Fs>) {
    const BLOCKS: u64 = 16_384;
    let disk = Arc::new(Disk::with_blocks(BLOCKS));
    let sb = Superblock { total_blocks: BLOCKS, ..superblock(tag) };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let device = Arc::new(Device(disk, stacked));
    let cache = Arc::new(BufferCache::new(YieldWait));
    let fs = BreenFs::mount_writable(device.clone(), cache.clone(), id, 1).unwrap();
    (device, cache, fs)
}

fn write(fs: &Fs, node: &VNode, offset: usize, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset as u64), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).ok().map(|written| written.bytes), Some(bytes.len()));
}

fn create(fs: &Fs) -> Arc<VNode> {
    let ino = fs.create(ROOT_DIR, b"f", NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}

/// The inner mount holds the whole dirty limit, and a writer to it waits at
/// the head of the queue. Only a commit of the inner mount frees pages, and
/// that commit writes the outer mount through the loop device's worker. The
/// worker's write must therefore not join the queue.
#[test]
fn a_loop_devices_worker_writes_past_a_full_dirty_limit() {
    let (_, _, inner) = mounted(0xa1, 3_640_001, true);
    let (_, _, outer) = mounted(0xa2, 3_640_002, false);
    // limit 1024 pages (4 MiB). No pass runs until the check runs one.
    measurement::share_dirty_pool(&inner, &outer);
    measurement::fix_dirtyable(&inner, 5_120);
    for fs in [&inner, &outer] {
        measurement::host_worker(fs, true);
    }
    let (inside, backing) = (create(&inner), create(&outer));
    let wrote = Arc::new(HostFlag::new(false));
    let writer = {
        let (inner, inside, wrote) = (inner.clone(), inside.clone(), wrote.clone());
        std::thread::spawn(move || {
            for n in 0..6 {
                write(&inner, &inside, n * MIB, &vec![1; MIB]);
            }
            wrote.store(true, Ordering::Release);
        })
    };
    let pool = inner.inner.state.lock().dirty_charge.clone();
    while pool.pool().throttle_waits() == 0 {
        std::thread::yield_now();
    }
    let (tx, rx) = channel();
    let worker = {
        let (outer, backing) = (outer.clone(), backing.clone());
        std::thread::spawn(move || {
            let _worker = Worker::enter(super::super::node_cache::thread_token()).unwrap();
            write(&outer, &backing, 0, &vec![2; MIB]);
            tx.send(()).unwrap();
        })
    };
    let ended = rx.recv_timeout(Duration::from_secs(5));
    assert!(!wrote.load(Ordering::Acquire), "the inner writer was not waiting");
    // Let both end before the check can fail.
    while !(wrote.load(Ordering::Acquire) && worker.is_finished()) {
        measurement::service(&inner).unwrap();
        measurement::service(&outer).unwrap();
    }
    writer.join().unwrap();
    worker.join().unwrap();
    assert!(ended.is_ok(), "the worker waited behind the writer it serves");
}

/// A mount under cache pressure may submit another mount's ready group. The
/// outer mount must not be the one to submit the inner one's: it would wait
/// for a worker that writes the outer mount.
#[test]
fn a_peer_never_submits_a_loop_mounts_group() {
    for (tag, stacked, relief) in [(0xa3, false, PressureWait::Progress), (0xa4, true, PressureWait::Unavailable)] {
        let (device, cache, fs) = mounted(tag, 3_640_000 + usize::from(tag), stacked);
        let group = fs.write_group().unwrap();
        cache.write(device.as_ref(), group.clone(), 12_000, &vec![3; device.block_size()]).unwrap();
        let publisher = Disk::with_blocks(8);
        assert_eq!(cache.relieve_publication_pressure(&publisher), relief, "stacked {stacked}");
        cache.submit(device.as_ref(), &group).wait().unwrap();
    }
}

/// One thread fills the readahead windows in turn, and a queued window holds its
/// pages until it is filled. A window of a loop mount could wait for a worker
/// that waits for a page of a window queued behind it.
#[test]
fn a_loop_mount_queues_no_readahead() {
    for (tag, stacked) in [(0x59, false), (0x5a, true)] {
        let disk = Arc::new(Disk::new());
        let (ino, _, shadow) = layout(&disk, tag, &[(0, 256)]);
        let device = Arc::new(Device(disk, stacked));
        let cache = Arc::new(BufferCache::new(YieldWait));
        let fs = BreenFs::mount(device, cache, 3_640_100 + usize::from(tag), 1).unwrap();
        let node = fs.open(ino).unwrap();
        let queued = advise_willneed(&node, 128, 64);
        assert_eq!(queued != 0, !stacked, "WILLNEED queued {queued} windows, stacked {stacked}");
        while crate::memory::file_map::readahead_pass() {}

        let stream = crate::sync::SpinLock::new(crate::memory::readahead::Readahead::new());
        assert!(crate::memory::file_map::populate_for_mmap(&node, 0, 4, Some(&stream), true).is_ok());
        assert_eq!(readahead_charged() != Cost::default(), !stacked, "a stream's window, stacked {stacked}");
        while crate::memory::file_map::readahead_pass() {}
        assert!(map_bytes(&node, shadow.len() as u64).unwrap() == shadow, "the file's bytes, stacked {stacked}");
    }
}

/// A freeze waits for the writers under way, and one of those can wait for the
/// inner mount's commit, so the worker is let in until they have gone. After
/// that the freeze holds it like any writer.
#[test]
fn a_starting_freeze_admits_the_worker_until_its_writers_are_gone() {
    let (_, _, outer) = mounted(0xa5, 3_640_005, false);
    let backing = create(&outer);
    let under_way = outer.inner.freeze.try_enter().unwrap();
    let frozen = Arc::new(HostFlag::new(false));
    let freezer = {
        let (outer, frozen) = (outer.clone(), frozen.clone());
        std::thread::spawn(move || {
            FileSystem::freeze(outer.as_ref()).unwrap();
            frozen.store(true, Ordering::Release);
        })
    };
    while outer.inner.freeze.is_thawed() {
        std::thread::yield_now();
    }
    let (tx, rx) = channel();
    let worker = {
        let (outer, backing, frozen) = (outer.clone(), backing.clone(), frozen.clone());
        std::thread::spawn(move || {
            let _worker = Worker::enter(super::super::node_cache::thread_token()).unwrap();
            write(&outer, &backing, 0, &[2; 4096]);
            outer.fsync(&backing, false).unwrap();
            tx.send(()).unwrap();
            while !frozen.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            write(&outer, &backing, 0, &[3; 4096]);
            tx.send(()).unwrap();
        })
    };
    let during = rx.recv_timeout(Duration::from_secs(5));
    assert!(!frozen.load(Ordering::Acquire), "the freeze did not wait for a writer under way");
    // Let each thread end before the check can fail.
    drop(under_way);
    freezer.join().unwrap();
    let held = if during.is_ok() { rx.recv_timeout(Duration::from_millis(100)).is_err() } else { true };
    FileSystem::thaw(outer.as_ref()).unwrap();
    worker.join().unwrap();
    assert!(during.is_ok(), "the worker waited for the freeze, which waits for a writer");
    assert!(held, "the worker wrote to a frozen filesystem");
}

/// A writer of the backing file holds the file's I/O lock and can wait at the
/// dirty limit for the inner mount, whose commit needs that lock through the
/// worker. So while a file backs a writable device, only the worker changes it.
#[test]
fn a_file_that_backs_a_device_is_changed_only_by_its_worker() {
    let (_, _, outer) = mounted(0xa6, 3_640_006, false);
    for (name, committed) in [(b"new", false), (b"old", true)] {
        let ino = outer.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
        let node = outer.open(ino).unwrap();
        if committed {
            write(&outer, &node, 0, &[1; 8192]);
            outer.fsync(&node, false).unwrap();
        }
        let try_write = || {
            let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
            outer.write(&node, req, &[2; 100]).map(|written| written.bytes).map_err(|error| error.errno())
        };
        let size = outer.getattr(ino).unwrap().size;
        let first = MapState::back_disk(&node).unwrap();
        let second = MapState::back_disk(&node).unwrap();
        drop(first);
        for _ in 0..2 {
            assert_eq!(try_write(), Err(Errno(ETXTBSY)));
            assert_eq!(FileSystem::resize(outer.as_ref(), &node, 1, false, &|_| Ok(())), Err(Errno(ETXTBSY)));
            assert_eq!(outer.fallocate(&node, 0, 0, 16_384, false), Err(Errno(ETXTBSY)));
        }
        assert_eq!(outer.getattr(ino).unwrap().size, size);
        assert!(node.map.refuse_text_busy(true, true).is_err(), "a shared mapping that can be written");
        assert!(node.map.refuse_text_busy(true, false).is_ok() && node.map.refuse_text_busy(false, true).is_ok());
        {
            let _worker = Worker::enter(super::super::node_cache::thread_token()).unwrap();
            assert_eq!(try_write(), Ok(100));
        }
        drop(second);
        assert_eq!(try_write(), Ok(100));
    }

    // A mapping that can already store into the file is there first.
    let ino = outer.lookup(ROOT_DIR, b"old").unwrap();
    let node = outer.open(ino).unwrap();
    node.map.shared_stores(&[7; 4096], true);
    assert_eq!(MapState::back_disk(&node).map(drop), Err(Errno(EBUSY)));
}

/// The overlay's write of a file that waits there for its first commit has a
/// path of its own. Mounts do not use it yet (`DEFERRED_ADMISSION`).
#[test]
fn a_file_in_the_overlay_that_backs_a_device_is_refused_too() {
    let (_, _, outer) = mounted(0xa7, 3_640_007, false);
    super::frozen_review::enable_deferred_metadata(&outer);
    let node = create(&outer);
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    let disk = MapState::back_disk(&node).unwrap();
    assert_eq!(outer.write_deferred_birth(&node, req, &[1; 100]).map(|_| ()), Err(Errno(ETXTBSY)));
    drop(disk);
    let written = outer.write_deferred_birth(&node, req, &[1; 100]).unwrap();
    assert_eq!(written.map(|written| written.bytes), Some(100), "the file was not in the overlay");
}

/// A stop waits a limited time, and a disk can be slow, or the filesystem of a
/// loop device's file frozen, for longer. The mount keeps its changes and
/// stays, so the next stop finds them (docs/fs/breenfs-read-only.md).
#[test]
fn a_mount_outlives_a_stop_that_ran_out_of_time() {
    for (tag, id, stacked, late) in [(0xaa, 3_640_010, false, ETIMEDOUT), (0xab, 3_641_100, true, EBUSY)] {
        let (device, cache, fs) = mounted(tag, id, stacked);
        let node = create(&fs);
        write(&fs, &node, 0, &[4; 100]);
        assert_eq!(fs.shutdown("late", 0), Err(Errno(late)));
        assert_eq!(fs.failure(), None);
        write(&fs, &node, 100, &[5; 100]);
        drop(node);
        fs.shutdown("in time", u64::MAX).unwrap();
        drop(fs);
        let fs = BreenFs::mount_writable(device, cache, id + 1, 1).unwrap();
        let node = fs.open(fs.lookup(ROOT_DIR, b"f").unwrap()).unwrap();
        let mut read = [0; 200];
        assert_eq!(fs.read_atime(&node, 0, &mut read, false), Ok(200));
        assert_eq!(read[..], [[4; 100], [5; 100]].concat());
    }
}

/// A stop can run out of time after it closed the mount to changes: a scrub
/// is in a read, or the worker in its last pass. The mount goes on whole then
/// too, with what programs store through their mappings.
#[test]
fn a_stop_that_a_scrub_or_the_worker_outlasts_leaves_the_mount_open() {
    for (step, scrub) in [(0, true), (1, false)] {
        for (tag, id, stacked, late) in [(0xb8, 3_641_200, false, ETIMEDOUT), (0xba, 3_641_300, true, EBUSY)] {
            let (device, cache, fs) = mounted(tag + step, id + usize::from(step) * 10, stacked);
            let node = create(&fs);
            write(&fs, &node, 0, &[4; 4096]);
            fs.init_service().unwrap();
            fs.sync().unwrap();
            let signal = &fs.inner.scrub_signal;
            let refused = if scrub {
                fs.start_scrub().unwrap();
                // Its thread has not ended yet.
                fs.inner.state.lock().scrub_state = SCRUB_DONE;
                fs.shutdown("late", 0)
            } else {
                // A frozen mount has nothing to commit, so only the worker is left.
                FileSystem::freeze(fs.as_ref()).unwrap();
                measurement::keep_worker_busy(true);
                // A loop mount's worker gets ten seconds more, and the host's
                // clock stands: its wait ends in another way.
                if stacked { super::super::commit_signal::interrupt_waits(1); }
                let refused = fs.shutdown("late", 0);
                measurement::keep_worker_busy(false);
                FileSystem::thaw(fs.as_ref()).unwrap();
                refused
            };
            assert_eq!(refused, Err(Errno(if stacked && !scrub { EINTR } else { late })));
            {
                let state = fs.inner.state.lock();
                assert!(!state.closed && !state.reap_shutdown && !state.failed, "the refused stop left the mount closed");
            }
            assert!(!fs.inner.signal.stop.load(Ordering::Acquire) && fs.inner.signal.started.load(Ordering::Acquire));
            assert!(!fs.inner.signal.worker_ends(), "the worker would still end");
            write(&fs, &node, 4096, &[5; 100]);
            // The stores' cache holds no other page.
            fs.sync().unwrap();
            node.map.shared_stores(&[6; 4096], false);
            fs.sync().unwrap();
            node.map.shared_stores(&[7; 4096], false);
            signal.started.store(false, Ordering::Release);
            fs.shutdown("in time", u64::MAX).unwrap();
            drop((node, fs));
            let fs = BreenFs::mount_writable(device, cache, id + usize::from(step) * 10 + 1, 1).unwrap();
            let node = fs.open(fs.lookup(ROOT_DIR, b"f").unwrap()).unwrap();
            let mut read = [0; 4196];
            assert_eq!(fs.read_atime(&node, 0, &mut read, false), Ok(4196));
            assert!(read[..4096] == [7; 4096] && read[4096..] == [5; 100], "stores were lost");
        }
    }
}

/// The commit worker's pass over the mappings can meet the closed admission of
/// a stop that then runs out of time. The refusal is the stop's, not the
/// storage's, though the mount is open again when the worker looks. (Here the
/// root freeze stands in for the closed admission: the stop is over by then.)
#[test]
fn a_worker_refused_by_a_stop_that_ran_out_of_time_tries_again() {
    let (_, _, fs) = mounted(0xad, 3_640_014, true);
    let node = create(&fs);
    write(&fs, &node, 0, &[1; 4096]);
    fs.fsync(&node, false).unwrap();
    measurement::host_worker(&fs, true);
    let (stopping, stored) = (fs.clone(), node.clone());
    super::publication_phases::after("mappings", move || {
        // Without a page to stage, the stop's time ends after it has closed the
        // mount to changes.
        stored.map.shared_stores(&[], true);
        std::thread::scope(|scope| {
            let stop = scope.spawn(|| stopping.shutdown("stacked", 0));
            assert_eq!(stop.join().unwrap(), Err(Errno(EBUSY)));
        });
        assert_eq!(stopping.inner.state.lock().stops, 1);
        // Stores since, in the mapping that this pass has in hand.
        stored.map.shared_stores(&[3; 4096], false);
        stored.map.request_writeback();
        stopping.inner.root_frozen.store(true, Ordering::Release);
    });
    node.map.shared_stores(&[2; 4096], false);
    fs.inner.signal.mappings.store(true, Ordering::Release);
    let _ = measurement::service(&fs);
    assert!(fs.inner.root_frozen.swap(false, Ordering::AcqRel), "the stop did not come during the pass");
    assert_eq!(fs.failure(), None);
    // The stores are still there to be written.
    for _ in 0..4 {
        measurement::service(&fs).unwrap();
    }
    assert!(!node.map.has_dirty(), "the worker forgot the mapping");
}

/// A stop writes out the stores of mappings, for which a writer would wait at
/// the dirty limit. A stop has a time limit, and waits there would pass it.
#[test]
fn a_stop_does_not_wait_at_the_dirty_limit() {
    let (_, _, inner) = mounted(0xae, 3_640_015, true);
    let (_, _, outer) = mounted(0xaf, 3_640_016, false);
    let (inside, backing) = (create(&inner), create(&outer));
    let stored = inner.create(ROOT_DIR, b"stored", NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    let stored = inner.open(stored).unwrap();
    write(&inner, &stored, 0, &[1; 4096]);
    inner.fsync(&stored, false).unwrap();
    outer.fsync(&backing, false).unwrap();

    // limit 1024 pages (4 MiB), which the outer mount's writer fills.
    measurement::share_dirty_pool(&inner, &outer);
    measurement::fix_dirtyable(&inner, 5_120);
    for fs in [&inner, &outer] {
        measurement::host_worker(fs, true);
    }
    write(&inner, &inside, 0, &[1; 4096]);
    stored.map.shared_stores(&[2; 4096], false);
    let writer = {
        let (outer, backing) = (outer.clone(), backing.clone());
        std::thread::spawn(move || {
            for n in 0..6 {
                write(&outer, &backing, n * MIB, &vec![1; MIB]);
            }
        })
    };
    while measurement::throttle_waits(&outer) == 0 {
        std::thread::yield_now();
    }
    let writers = measurement::throttle_waits(&inner);

    let (tx, rx) = channel();
    let stop = {
        let inner = inner.clone();
        std::thread::spawn(move || tx.send(inner.shutdown("stacked", u64::MAX)).unwrap())
    };
    // Both mounts count in the pool they share.
    while measurement::throttle_waits(&inner) == writers && !stop.is_finished() {
        std::thread::yield_now();
    }
    // Its time ends. The host's clock stands at 0.
    inner.inner.stopping.deadline.store(0, Ordering::Release);
    let answer = rx.recv_timeout(Duration::from_secs(5));
    while !(stop.is_finished() && writer.is_finished()) {
        measurement::service(&outer).unwrap();
        measurement::service(&inner).unwrap();
    }
    stop.join().unwrap();
    writer.join().unwrap();
    // Its waits for space have the same limit.
    {
        let _stopping = inner.inner.stopping.enter(0).unwrap();
        let observed = inner.inner.signal.epoch();
        assert_eq!(inner.mutation_wait(CostOp::Writeback, observed, None), Err(Errno(ETIMEDOUT)));
        assert_eq!(inner.shutdown("stacked", u64::MAX), Err(Errno(EBUSY)), "two stops at once");
    }
    // Refused with its changes kept, and not later than it was told.
    assert_eq!(answer, Ok(Err(Errno(EBUSY))), "the stop waited for the writer");
    assert!(!inner.inner.state.lock().closed && inner.failure().is_none());
}

/// A mount with `spare` free blocks and mapped stores to the first `stored` bytes
/// of files that have data from the second offset on: (name, stored, data from).
fn nearly_full(tag: u8, id: usize, spare: u64, files: &[(&str, usize, usize)])
    -> (Arc<Device>, Arc<BufferCache<YieldWait>>, Arc<Fs>, Vec<Arc<VNode>>) {
    nearly_full_on(true, tag, id, spare, files)
}

/// The same on a loop device or on a disk.
fn nearly_full_on(stacked: bool, tag: u8, id: usize, spare: u64, files: &[(&str, usize, usize)])
    -> (Arc<Device>, Arc<BufferCache<YieldWait>>, Arc<Fs>, Vec<Arc<VNode>>) {
    let (device, cache, fs) = mounted(tag, id, stacked);
    let named = |name: &str| {
        let attrs = InodeAttrs::new(0o100600, 0, 0);
        let ino = fs.create(ROOT_DIR, name.as_bytes(), NewNode::Regular { attrs }).unwrap();
        fs.open(ino).unwrap()
    };
    let nodes: Vec<_> = files.iter().map(|&(name, stored, from)| {
        let node = named(name);
        fs.resize(&node, stored as u64, false, &|_| Ok(())).unwrap();
        // Extents of 32 blocks: one is given back when its last is overwritten.
        for at in (from..stored).step_by(32 * 4096) {
            write(&fs, &node, at, &[1; 32 * 4096]);
            fs.sync().unwrap();
        }
        node
    }).collect();
    let filler = named("filler");
    fs.sync().unwrap();
    // Full is what is still full after the commits that give blocks back.
    let (mut at, mut full_at) = (0, None);
    while full_at != Some(at) {
        let req = WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false };
        match fs.write(&filler, req, &[1; 4096]) {
            Ok(written) => at += written.bytes as u64,
            Err(error) => {
                assert_eq!(error.errno(), Errno(ENOSPC));
                full_at = Some(at);
                for _ in 0..3 {
                    fs.sync().unwrap();
                }
                let retry = WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false };
                at += fs.write(&filler, retry, &[1; 4096]).map_or(0, |written| written.bytes as u64);
            }
        }
    }
    fs.resize(&filler, at - spare * 4096, false, &|_| Ok(())).unwrap();
    for _ in 0..3 {
        fs.sync().unwrap();
    }
    for (node, &(_, stored, _)) in nodes.iter().zip(files) {
        node.map.shared_stores(&vec![2; stored], false);
    }
    (device, cache, fs, nodes)
}

/// The pages from byte `from` on that have what `nearly_full` stored.
fn stored_pages(fs: &Fs, name: &str, from: usize, bytes: usize) -> usize {
    let mut found = vec![0; bytes];
    let node = fs.open(fs.lookup(ROOT_DIR, name.as_bytes()).unwrap()).unwrap();
    assert_eq!(fs.read(&node, from as u64, &mut found).unwrap(), bytes);
    found.chunks(4096).filter(|page| **page == [2; 4096]).count()
}

/// A full volume writes to an allocated page once commits have given back the
/// extents of others, also when a run of 64 pages does not fit. Pages without a
/// block do not keep it from that: in a file before it, or before it in its own.
#[test]
fn a_full_loop_mounts_overwrites_wait_for_the_commits_they_need() {
    let files = [("hole", MIB, MIB), ("data", 2 * MIB, MIB)];
    let (device, cache, fs, nodes) = nearly_full(0xb1, 3_640_019, 48, &files);
    assert_eq!(fs.requested_shutdown("stacked", u64::MAX), Err(Errno(ENOSPC)));
    drop((nodes, fs));
    let fs = BreenFs::mount_writable(device, cache, 3_640_020, 1).unwrap();
    assert_eq!(stored_pages(&fs, "data", MIB, MIB), 256, "stores that needed the space of a commit were not written");
}

/// Give `spare` more pages back from the end of what filled the volume. The
/// room for new data is there after the commits of this cut.
fn cut_filler(fs: &Arc<Fs>, spare: u64) {
    let filler = fs.open(fs.lookup(ROOT_DIR, b"filler").unwrap()).unwrap();
    let size = fs.getattr(filler.ino).unwrap().size;
    fs.resize(&filler, size - spare * 4096, false, &|_| Ok(())).unwrap();
}

/// The time for the staging of the next stop ends in its first wait for space.
fn end_staging_after_a_commit(fs: &Arc<Fs>) {
    let fs = fs.clone();
    super::publication_phases::after("drain_dirty", move || {
        fs.inner.stopping.deadline.store(0, Ordering::Release);
    });
}

/// A user's store that has no space does not refuse a shutdown that ran out of
/// time without writing a page: each later one would end the same way. This is
/// so also when more blocks are free than there are pages without one, which
/// their metadata would need.
#[test]
fn a_loop_mount_that_makes_no_progress_does_not_refuse_a_shutdown() {
    let (_, _, fs, _nodes) = nearly_full(0xb5, 3_640_025, 0, &[("hole", 4096, 4096)]);
    end_staging_after_a_commit(&fs);
    assert_eq!(fs.requested_shutdown("stacked", u64::MAX), Err(Errno(ENOSPC)));
    assert!(fs.inner.state.lock().closed && fs.failure().is_none());
}

/// A volume that has room for each store, after the commits in between, is not
/// full. When the time ends before those, the shutdown is refused and the stores
/// are kept. Stores over a file's own blocks wait for nothing, so these are new.
#[test]
fn a_loop_mount_that_is_only_slow_keeps_its_stores() {
    let (device, cache, fs, nodes) = nearly_full(0xb3, 3_640_023, 48, &[("data", MIB, MIB)]);
    cut_filler(&fs, 400);
    end_staging_after_a_commit(&fs);
    let first = fs.requested_shutdown("stacked", u64::MAX);
    assert_eq!((first, fs.inner.state.lock().closed), (Err(Errno(EBUSY)), false));
    assert_eq!(fs.requested_shutdown("stacked", u64::MAX), Ok(()));
    drop((nodes, fs));
    let fs = BreenFs::mount_writable(device, cache, 3_640_024, 1).unwrap();
    assert_eq!(stored_pages(&fs, "data", 0, MIB), 256);
}

/// Pages apart from each other are staged one by one. Those that got in before
/// the volume had no space for the next are progress too.
#[test]
fn a_run_of_pages_that_fits_in_part_is_progress() {
    let (_, _, fs, nodes) = nearly_full(0xb6, 3_640_027, 40, &[("data", MIB / 4, MIB / 4)]);
    nodes[0].map.clean_odd_pages();
    cut_filler(&fs, 200);
    end_staging_after_a_commit(&fs);
    assert_eq!(fs.requested_shutdown("stacked", u64::MAX), Err(Errno(EBUSY)));
    assert!(!fs.inner.state.lock().closed && fs.failure().is_none());
}

/// Stores that do not fit are lost at an orderly shutdown, but they do not keep
/// the machine up, however many files they are in. A try whose time ends before
/// that is settled refuses only if it wrote pages that no try before it did.
/// Defect: a disk's filesystem gave up at the first page without space, with
/// everything that had not been committed.
#[test]
fn a_full_mount_commits_the_rest_at_a_shutdown() {
    let names: Vec<_> = (0..40).map(|n| std::format!("hole{n}")).collect();
    let files: Vec<_> = names.iter().map(|name| (name.as_str(), MIB / 4, MIB / 4)).collect();
    for (tag, id, late, stacked) in [(0xb0, 3_640_017, false, true), (0xb2, 3_640_021, true, true), (0xb7, 3_640_029, false, false)] {
        let (device, cache, fs, nodes) = nearly_full_on(stacked, tag, id, 64, &files);
        let kept = fs.lookup(ROOT_DIR, b"filler").unwrap();
        fs.setattr(kept, SetAttr { mode: Some(0o620), ..SetAttr::default() }).unwrap();
        let before = fs.inner.state.lock().durable.generation;
        let mut refused = 0;
        let answer = loop {
            if late {
                end_staging_after_a_commit(&fs);
            }
            match fs.requested_shutdown("stacked", u64::MAX) {
                Err(Errno(EBUSY)) if refused < 20 => refused += 1,
                answer => break answer,
            }
        };
        assert_eq!((answer, refused > 0), (Err(Errno(ENOSPC)), late), "refused {refused} times");
        // A few waits for commits, not some for each file.
        let commits = fs.inner.state.lock().durable.generation - before;
        assert!(late || commits <= 16, "{commits} commits for {} files", files.len());
        assert!(fs.inner.state.lock().closed && fs.failure().is_none());
        assert_eq!(fs.requested_shutdown("stacked", u64::MAX), Ok(()));
        drop((nodes, fs));

        let fs = BreenFs::mount_writable(device, cache, id + 1, 1).unwrap();
        assert_eq!(fs.getattr(kept).unwrap().attrs.mode & 0o777, 0o620, "a change with space was not committed");
        let written: usize = names.iter().map(|name| stored_pages(&fs, name, 0, MIB / 4)).sum();
        assert!(written > 0, "pages with space were not written");
    }
}

/// ROOT_FREEZE makes writes to the booted tree fail, and a mount on a loop
/// device does not survive a failed write.
#[test]
fn a_root_freeze_and_a_loop_devices_file_exclude_each_other() {
    let (_, _, fs) = mounted(0xac, 3_640_013, false);
    let node = create(&fs);
    let disk = MapState::back_disk(&node).unwrap();
    assert_eq!(fs.root_freeze().map(|_| ()).map_err(|(error, _)| error), Err(Errno(EBUSY)));
    assert!(!fs.inner.root_frozen.load(Ordering::Acquire));
    drop(disk);
    fs.root_freeze().map_err(|(error, _)| error).unwrap();
    assert_eq!(MapState::back_disk(&node).map(drop), Err(Errno(EBUSY)));
    fs.root_thaw(&|_| Ok(())).unwrap();
    MapState::back_disk(&node).unwrap();
}

/// The freeze writes out the stores of mappings that are gone, and for that it
/// waits at the dirty limit as a writer does. The inner mount can hold the
/// whole limit, so the worker is let in until those pages are written too.
#[test]
fn a_freeze_that_waits_at_the_dirty_limit_admits_the_worker() {
    let (_, _, inner) = mounted(0xa8, 3_640_008, true);
    let (_, _, outer) = mounted(0xa9, 3_640_009, false);
    let (inside, backing) = (create(&inner), create(&outer));
    let stored = outer.create(ROOT_DIR, b"stored", NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    let stored = outer.open(stored).unwrap();
    write(&outer, &stored, 0, &[1; 4096]);
    outer.fsync(&stored, false).unwrap();
    stored.map.shared_stores(&[2; 4096], false);

    measurement::share_dirty_pool(&inner, &outer);
    measurement::fix_dirtyable(&inner, 5_120);
    for fs in [&inner, &outer] {
        measurement::host_worker(fs, true);
    }
    let writer = {
        let (inner, inside) = (inner.clone(), inside.clone());
        std::thread::spawn(move || {
            for n in 0..6 {
                write(&inner, &inside, n * MIB, &vec![1; MIB]);
            }
        })
    };
    let pool = inner.inner.state.lock().dirty_charge.clone();
    let parked = |waits| {
        while pool.pool().throttle_waits() < waits {
            std::thread::yield_now();
        }
    };
    parked(1);
    let freezer = {
        let outer = outer.clone();
        std::thread::spawn(move || FileSystem::freeze(outer.as_ref()).unwrap())
    };
    parked(2);
    assert!(!freezer.is_finished() && !outer.inner.freeze.is_frozen());
    let (tx, rx) = channel();
    let worker = {
        let (outer, backing) = (outer.clone(), backing.clone());
        std::thread::spawn(move || {
            let _worker = Worker::enter(super::super::node_cache::thread_token()).unwrap();
            write(&outer, &backing, 0, &[3; 4096]);
            tx.send(()).unwrap();
        })
    };
    let ended = rx.recv_timeout(Duration::from_secs(5));
    // Let each thread end before the check can fail.
    while !(writer.is_finished() && freezer.is_finished()) {
        measurement::service(&inner).unwrap();
        measurement::service(&outer).unwrap();
    }
    writer.join().unwrap();
    freezer.join().unwrap();
    FileSystem::thaw(outer.as_ref()).unwrap();
    while !worker.is_finished() {
        measurement::service(&outer).unwrap();
    }
    worker.join().unwrap();
    assert!(ended.is_ok(), "the worker waited for the freeze, which waits for the mount it serves");
}
