//! F5, ruling DEV-130(2): a foreground create or write wakes the mount's
//! commit worker only when it leaves the worker something due.
//!
//! disk.create (10,000 creates of 128-byte files) slowed when F5 made the
//! worker's publications shorter: the worker then slept between them, and
//! each create's metadata edit and its data write woke it. On the rig the
//! woken worker shared the creator's CPU, so each wake was a switch away
//! from a creator that holds the mount lock. Neither wake made a commit due:
//! the generation freezes on its interval, its share of `background`
//! (admission wakes for that), fsync, or pressure (each of which wakes the
//! worker where it is raised).
use super::*;
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;

const ROOT_DIR: u64 = 2;

fn mount(id: usize) -> Arc<BreenFs<YieldWait>> {
    let disk = Arc::new(Disk::new());
    let sb = superblock(id as u8);
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}
fn regular() -> NewNode<'static> {
    NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }
}
fn write_at(fs: &BreenFs<YieldWait>, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).unwrap().bytes, bytes.len());
}

/// bbench small-files' create step, 32 times: create a file, write 128
/// bytes, close it. No freeze condition holds (32 small files stay under
/// `background` and the reservation trigger), so the worker's wake epoch
/// does not move, and no close asks it to drain the node notifications. Red before
/// the fix: each metadata edit and each data write woke it.
#[test]
fn small_file_creates_wake_no_commit_worker() {
    let fs = mount(3_408_101);
    fs.commit_due(0).unwrap();
    let observed = fs.inner.signal.worker.epoch();
    for n in 0..32u8 {
        let name = [b'f', b'0' + n / 10, b'0' + n % 10];
        let ino = fs.create(ROOT_DIR, &name, regular()).unwrap();
        let node = fs.open(ino).unwrap();
        write_at(&fs, &node, 0, &[0xa5; 128]);
        drop(node);
    }
    assert_eq!(fs.inner.signal.worker.epoch(), observed,
        "creates, writes and closes woke the commit worker with nothing due");
    assert!(!fs.inner.signal.released.load(Ordering::Acquire),
        "a linked file's close asked the worker to drain node notifications");
}

/// #3408 review (Major): a write that brings the open generation exactly to
/// this mount's share of `background` makes a publication due (the worker's
/// check is `>= share`), so admission must wake the worker for it. Red
/// before the fix: admission woke only past the share (`> share`), and the
/// data write no longer wakes the worker, so it slept until the interval.
///
/// Admission charges a write's length in pages plus one, for an unaligned
/// head (`touched_bytes`). A write of 9 pages from half a page in touches 10
/// pages, so admission's estimate and the generation both land on 10.
#[test]
fn a_write_reaching_the_background_share_wakes_the_commit_worker() {
    let fs = mount(3_408_102);
    // 100 dirtyable frames: `background` 10 pages and `limit` 20, so one
    // part (`limit / 2`) carries the whole write.
    measurement::fix_dirtyable(&fs, 100);
    let ino = fs.create(ROOT_DIR, b"share", regular()).unwrap();
    let node = fs.open(ino).unwrap();
    fs.commit_due(0).unwrap();
    let share = {
        let state = fs.inner.state.lock();
        let pool = state.dirty_charge.pool();
        assert_eq!(state.dirty_bytes, 0, "the mount holds dirty data before the write");
        pool.limits().mount_background(pool.writers().max(1))
    };
    assert_eq!(share, 10);
    let observed = fs.inner.signal.worker.epoch();
    write_at(&fs, &node, BLOCK_SIZE as u64 / 2, &[0x3c; 9 * BLOCK_SIZE]);
    assert_eq!(fs.inner.state.lock().dirty_bytes.div_ceil(BLOCK_SIZE as u64), share,
        "the write did not bring the generation exactly to the share");
    assert_ne!(fs.inner.signal.worker.epoch(), observed,
        "a write that reached the background share left the commit worker asleep");
    // The wake is for a pass that is due: the worker freezes before the interval.
    assert_eq!(measurement::as_worker(&fs, || fs.commit_due(0)), Ok(true));
}

/// Finish the second chain first and pause with the first still outstanding.
#[test]
fn fsync_drains_the_pooled_write_window_before_both_publication_flushes() {
    use std::sync::{mpsc, Mutex as HostMutex};
    const PAGES: usize = 32;
    const BYTES: usize = PAGES * BLOCK_SIZE;
    const HALF: usize = PAGES / 2;
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Event { Done(usize), Flush, Superblock }
    struct PooledDisk {
        disk: Disk,
        completed_second: mpsc::Sender<()>,
        complete_first: HostMutex<mpsc::Receiver<()>>,
        events: HostMutex<Vec<Event>>,
        armed: AtomicBool,
    }
    impl BlockDevice for PooledDisk {
        fn block_size(&self) -> usize { BLOCK_SIZE }
        fn num_blocks(&self) -> u64 { self.disk.num_blocks() }
        fn max_single_write_bytes(&self) -> usize { HALF * BLOCK_SIZE }
        fn max_write_window_bytes(&self) -> usize { BYTES }
        fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
            self.disk.read_block(n, bytes)
        }
        fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> {
            if self.armed.load(Ordering::Acquire)
                && ((16..20).contains(&n) || n >= self.num_blocks() - 4)
            {
                self.events.lock().unwrap().push(Event::Superblock);
            }
            self.disk.write_block(n, bytes)
        }
        fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
            if self.armed.load(Ordering::Acquire) && bytes.first() == Some(&0xa5) && count >= HALF {
                assert_eq!(count, PAGES, "adjacent file data must reach both chains in one call");
                for part in [HALF..PAGES, 0..HALF] {
                    if part.start == 0 {
                        self.complete_first.lock().unwrap().recv().unwrap();
                    }
                    for i in part.clone() {
                        self.disk.write_block(start + i as u64, &bytes[i * BLOCK_SIZE..][..BLOCK_SIZE])?;
                    }
                    self.events.lock().unwrap().push(Event::Done(part.start));
                    if part.start == HALF {
                        self.completed_second.send(()).unwrap();
                    }
                }
                return Ok(());
            }
            for (i, block) in bytes.chunks_exact(BLOCK_SIZE).enumerate() {
                self.write_block(start + i as u64, block)?;
            }
            Ok(())
        }
        fn flush(&self) -> Result<(), BlockError> {
            if self.armed.load(Ordering::Acquire) {
                self.events.lock().unwrap().push(Event::Flush);
            }
            Ok(())
        }
    }

    let (second_tx, second_rx) = mpsc::channel();
    let (first_tx, first_rx) = mpsc::channel();
    let disk = Arc::new(PooledDisk {
        disk: Disk::new(),
        completed_second: second_tx,
        complete_first: HostMutex::new(first_rx),
        events: HostMutex::new(Vec::new()),
        armed: AtomicBool::new(false),
    });
    let sb = superblock(174);
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3462_171, 1).unwrap();
    measurement::fix_dirtyable(&fs, 2048);
    let ino = fs.create(ROOT_DIR, b"window", regular()).unwrap();
    let node = fs.open(ino).unwrap();
    write_at(&fs, &node, 0, &[0xa5; BYTES]);
    let initial = fs.inner.state.lock().durable.generation;
    disk.armed.store(true, Ordering::Release);

    std::thread::scope(|scope| {
        let sync = scope.spawn(|| fs.fsync(&node, false));
        // A failure before submission must end the check instead of blocking.
        while second_rx.try_recv().is_err() {
            assert!(!sync.is_finished(), "fsync finished before issuing both chains");
            std::thread::yield_now();
        }
        let events = disk.events.lock().unwrap().clone();
        let pending = !sync.is_finished();
        let before = fs.inner.state.lock().durable.generation;
        first_tx.send(()).unwrap();
        sync.join().unwrap().unwrap();
        assert!(pending, "fsync returned with the first chain outstanding");
        assert_eq!(before, initial);
        assert_eq!(events, [Event::Done(HALF)]);
    });
    assert_eq!(*disk.events.lock().unwrap(), [
        Event::Done(HALF), Event::Done(0), Event::Flush, Event::Superblock,
        Event::Superblock, Event::Flush,
    ]);
    assert_eq!(fs.inner.state.lock().durable.generation, initial + 1);
}

/// DEV-329(3): a checkpoint's drain computes each data run's CRCs from its
/// staged bytes and starts the run's write from those bytes in the same
/// hold, so preparation does not checksum a started run a second time. On
/// the rig that second pass was 70.7 ms of the commit worker's 318 ms per GiB
/// (`ck.data_check`). Red before the fix: preparation checksummed each
/// started byte again, 8 MiB for this 4 MiB file. A run the drain did not
/// start is still checked (`a_staged_block_changed_after_checksumming_is_refused_before_any_write`).
#[test]
fn a_checkpoint_checksums_each_started_data_block_once() {
    const BYTES: usize = 4 << 20;
    struct StartedDisk {
        disk: Disk,
        started: AtomicU64,
    }
    impl BlockDevice for StartedDisk {
        fn block_size(&self) -> usize { BLOCK_SIZE }
        fn num_blocks(&self) -> u64 { self.disk.num_blocks() }
        fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
            self.disk.read_block(n, bytes)
        }
        fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> {
            self.disk.write_block(n, bytes)
        }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
        fn max_started_write_bytes(&self) -> usize { 128 * BLOCK_SIZE }
        // The bytes land at the call, and the ticket keeps the run started.
        fn start_write(&self, start: u64, bytes: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
            for (i, block) in bytes.chunks_exact(BLOCK_SIZE).enumerate() {
                self.disk.write_block(start + i as u64, block)?;
            }
            self.started.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            Ok(Some(crate::block::WriteTicket { slot: 0, token: 0, record: 0, bytes: bytes.len() }))
        }
        fn finish_write(&self, _: crate::block::WriteTicket) -> Result<(), BlockError> { Ok(()) }
    }
    let disk = Arc::new(StartedDisk { disk: Disk::new(), started: AtomicU64::new(0) });
    let sb = superblock(175);
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_329_301, 1).unwrap();
    measurement::fix_dirtyable(&fs, 65_536);
    let ino = fs.create(ROOT_DIR, b"stream", regular()).unwrap();
    let node = fs.open(ino).unwrap();
    let payload: Vec<u8> = (0..BYTES).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]).collect();
    write_at(&fs, &node, 0, &payload);
    let initial = fs.inner.state.lock().durable.generation;
    let checksummed = super::super::crc32c::DATA_BYTES.with(core::cell::Cell::get);
    fs.fsync(&node, false).unwrap();
    let checksummed = super::super::crc32c::DATA_BYTES.with(core::cell::Cell::get) - checksummed;
    assert!(fs.inner.state.lock().durable.generation > initial, "the fsync published no checkpoint");
    assert_eq!(disk.started.load(Ordering::Relaxed), BYTES as u64,
        "the drain did not start each data run of the file");
    assert_eq!(checksummed, BYTES as u64,
        "the publication checksummed {checksummed} data bytes for a {BYTES}-byte file");
}

#[path = "small_file_writeback.rs"]
mod small_file_writeback;
