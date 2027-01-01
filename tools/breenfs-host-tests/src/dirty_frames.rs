//! E3-8 (docs/plans/e3-page-cache.md 6.2, 7.2, 11.1-11.3, 11.6 and section
//! 18): dirty as a page flag. A `write()` through a writable BreenFS mount
//! changes the file's cache pages, and the open generation's dirty map shares
//! those frames; a write into a frame a frozen generation shares gives the
//! frozen generation a copy first; the drain copies each frame once under its
//! slot lock; the pages stay cached after install, clean once the open view
//! adopts the generation; fsync of a file whose last change is durable joins
//! no generation; and each description sees a failed generation once.
use super::*;
use super::fill_interface::{during_publication, observer, superblock, write_at, Disk, YieldWait};
use super::super::commit::DeviceStore;
use crate::memory::file_map::{bind_host, own_lru_pool, page_daemon_pass};
use alloc::vec;
use std::sync::Mutex as HostMutex;

const ROOT_DIR: u64 = 2;
const BS: usize = BLOCK_SIZE;
type Fs = BreenFs<YieldWait>;

/// A writable mount of a freshly formatted disk of `blocks` blocks, and the
/// open file `f` its root holds.
fn formatted(tag: u8, id: usize, blocks: u64) -> (Arc<Disk>, Arc<Fs>, Arc<VNode>) {
    let disk = Arc::new(Disk::with_blocks(blocks));
    let sb = Superblock { total_blocks: blocks, ..superblock(tag) };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let node = create(&fs, b"f");
    (disk, fs, node)
}
fn create(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}
fn write(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, WriteError> {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    fs.write(node, req, bytes).map(|written| written.bytes)
}
/// Read `length` bytes from `offset` as `read(2)` does: 64 KiB at a time.
fn read_at(fs: &Fs, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while bytes.len() < length {
        let mut chunk = vec![0u8; (length - bytes.len()).min(64 * 1024)];
        let n = fs.read(node, offset + bytes.len() as u64, &mut chunk).unwrap();
        bytes.extend_from_slice(&chunk[..n]);
        if n < chunk.len() {
            break;
        }
    }
    bytes
}
fn durable(fs: &Fs) -> u64 {
    fs.inner.state.lock().durable.generation
}

/// Write 64 MiB, fsync, and read the file back: the read makes 0 device
/// reads, because the written pages stay in the cache through each
/// generation's install. Red on the old tree, which dropped the dirty pages
/// at install, so the read read the blocks back (1,034 device requests at
/// the check commit).
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_written_file_reads_back_after_fsync_with_no_device_read, this check's assertions.
#[test]
fn a_written_file_reads_back_after_fsync_with_no_device_read() {
    const MIB: usize = 1024 * 1024;
    let (disk, fs, node) = formatted(0x81, 3_408_001, 32_768);
    let bytes: Vec<u8> = (0..64 * MIB).map(|i| (i / BS * 7 + i % 251) as u8).collect();
    for (n, chunk) in bytes.chunks(MIB).enumerate() {
        assert_eq!(write(&fs, &node, (n * MIB) as u64, chunk).ok(), Some(MIB), "write {n}");
    }
    fs.fsync(&node, false).unwrap();
    disk.take_reads();
    let read = read_at(&fs, &node, 0, bytes.len());
    assert!(read == bytes, "the read back differs from the write");
    assert_eq!(disk.take_reads().len(), 0, "device reads of the read back");
}

/// E3-10 (docs/plans/e3-page-cache.md 14): write 64 MiB, fsync, drop the
/// clean pages and read the file back through this mount, then read it
/// through a read-only mount of the same disk. Neither cache holds an entry
/// for any of the file's blocks, under the device (the commit's writes) or a
/// mount's data view (reads); the file's bytes are right both times. Red on
/// the old tree: the commit staged its data through the block cache and left
/// the last blocks it wrote there clean, and the read-only mount's reads kept
/// their blocks.
#[test]
fn reading_and_writing_64_mib_leaves_no_data_in_the_block_cache() {
    const MIB: usize = 1024 * 1024;
    own_lru_pool();
    let (disk, fs, node) = formatted(0x83, 3_410_001, 32_768);
    let bytes: Vec<u8> = (0..64 * MIB).map(|i| (i / BS * 11 + i % 241) as u8).collect();
    for (n, chunk) in bytes.chunks(MIB).enumerate() {
        assert_eq!(write(&fs, &node, (n * MIB) as u64, chunk).ok(), Some(MIB), "write {n}");
    }
    fs.fsync(&node, false).unwrap();
    page_daemon_pass(100_000);
    assert!(read_at(&fs, &node, 0, bytes.len()) == bytes, "the read back differs from the write");
    let observer = super::fill_interface::observer(&disk, 3_410_002);
    let seen = observer.open(node.ino).unwrap();
    let mut read = vec![0u8; bytes.len()];
    let mut done = 0;
    while done < read.len() {
        let end = (done + MIB).min(read.len());
        done += observer.read(&seen, done as u64, &mut read[done..end]).unwrap();
    }
    assert!(read == bytes, "the read-only mount's read differs from the write");
    let extents = fs.inner.state.lock().files.extents(node.ino).unwrap();
    let blocks = super::fill_interface::data_blocks(&extents);
    assert_eq!(blocks.len(), 64 * MIB / BS, "the file's extents do not cover it");
    for (name, mount) in [("writable", &fs), ("read-only", &observer)] {
        let cache = mount.inner.cache.buffers();
        let entries = blocks.iter()
            .filter(|&&block| cache.status(&*disk, block).is_some() || cache.status(&*mount.inner.data, block).is_some())
            .count();
        assert_eq!(entries, 0, "the {name} mount's block cache holds {entries} data entries");
    }
}

/// Page 5 is written in G, G freezes, another file is written in G+1 so a
/// replay is pending, and G installs; the production reclaim pass runs before
/// `materialize` completes, then page 5 is read. The read returns G's bytes
/// with 0 device reads, and page 5 is still G's Writeback page. The old tree
/// kept installed pages in no reclaimable cache, so this guards the rule the
/// PR adds; it is red there even so (4 device reads at the check
/// commit), because the old cache held no page 5, and the read's miss read
/// the reclaimed pages after it ahead.
#[test]
fn reclaim_in_the_replay_window_keeps_the_installed_page() {
    own_lru_pool();
    let (disk, fs, node) = formatted(0x82, 3_408_002, 16_384);
    // The window between G's install and the end of its replay, which the
    // worker runs after the install (design 6.1).
    super::measurement::set_replay_mode(&fs, super::measurement::ReplayMode::Deferred);
    let other = create(&fs, b"g");
    write_at(&fs, &node, 0, &vec![b'A'; 8 * BS]);
    fs.fsync(&node, false).unwrap();
    // Drop the clean pages, so only G's page 5 holds the file's bytes.
    page_daemon_pass(100_000);
    write_at(&fs, &node, 5 * BS as u64, &[b'G'; BS]);
    let generation = durable(&fs) + 1;
    let (live, file) = (fs.clone(), other.clone());
    during_publication(&fs, move || write_at(&live, &file, 0, &[b'H'; BS]));
    assert_eq!(durable(&fs), generation, "G did not install");
    assert!(fs.inner.state.lock().replaying(), "no replay is pending after G's install");
    page_daemon_pass(100_000);
    disk.take_reads();
    assert!(read_at(&fs, &node, 5 * BS as u64, BS) == [b'G'; BS], "page 5 after reclaim in the replay window");
    assert_eq!(disk.take_reads().len(), 0, "device reads of page 5");
    assert_eq!(node.map.page_generation(5), Some(generation), "page 5 is not G's Writeback page");
    assert!(fs.inner.state.lock().replaying(), "the replay completed before the read");
}

/// A mount has one commit worker, here too. The worker has taken the writes
/// that came during N's publication out of N+1's log, and replays them without
/// the mount lock, when another thread's fsync would stand in for the worker:
/// it waits for that pass. A second replay starts from N's view and the rest
/// of the log, so the writes that the first one holds were gone, and a read
/// after a later fsync found the file shorter
/// (`a_gib_sequential_write_makes_at_most_8_publications`, now and then).
#[test]
fn a_sync_beside_a_pass_waits_for_it() {
    use super::super::preempt::context::{self, Event};
    const PAGES: u64 = 64;
    let (_disk, fs, node) = formatted(0x85, 3_408_005, 16_384);
    super::measurement::set_replay_mode(&fs, super::measurement::ReplayMode::Deferred);
    write_at(&fs, &node, 0, &[1; BS]);
    let (live, file) = (fs.clone(), node.clone());
    // Every other page, so that each write is a record of its own.
    during_publication(&fs, move || for page in 1..PAGES {
        write_at(&live, &file, 2 * page * BS as u64, &[page as u8 + 1; BS]);
    });
    assert!(fs.inner.state.lock().replaying(), "no replay is pending after the install");
    let (beside, synced) = (fs.clone(), Arc::new(HostMutex::new(None)));
    let outcome = synced.clone();
    context::observer(Some(Box::new(move |event| {
        // Between two records, once the first round has emptied the log.
        let taken = |fs: &Fs| fs.inner.state.try_lock()
            .is_some_and(|state| state.files.log.as_ref().is_some_and(|log| log.len() == 0));
        if matches!(event, Event::Point) && outcome.lock().unwrap().is_none() && taken(&beside) {
            let fs = beside.clone();
            let sync = std::thread::spawn(move || {
                // Its first wait ends with EINTR.
                super::super::commit_signal::interrupt_waits(1);
                fs.sync_generation(None, false)
            });
            *outcome.lock().unwrap() = Some(sync.join().unwrap());
        }
    })));
    let replayed = super::measurement::as_worker(&fs, || super::measurement::replay_away(&fs));
    context::observer(None);
    assert_eq!(replayed, Ok(()));
    fs.fsync(&node, false).unwrap();
    for page in 1..PAGES {
        assert!(read_at(&fs, &node, 2 * page * BS as u64, BS) == [page as u8 + 1; BS], "page {} is gone", 2 * page);
    }
    assert_eq!(*synced.lock().unwrap(), Some(Err(Errno(EINTR))), "a sync ran a pass beside the worker's");
}

/// A RAM disk of filesystem blocks that records each write and flush.
struct Recorder {
    bytes: HostMutex<Vec<u8>>,
    events: HostMutex<Vec<Option<(u64, Vec<u8>)>>>,
}
impl BlockDevice for Recorder {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * BS;
        bytes[..BS].copy_from_slice(&self.bytes.lock().unwrap()[at..at + BS]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * BS;
        self.bytes.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        self.events.lock().unwrap().push(Some((block, bytes.to_vec())));
        Ok(())
    }
    fn block_size(&self) -> usize { BS }
    fn num_blocks(&self) -> u64 { 16_384 }
    fn flush(&self) -> Result<(), BlockError> {
        self.events.lock().unwrap().push(None);
        Ok(())
    }
}
/// A RAM disk of filesystem blocks that records each write request as (first
/// block, block count).
struct WriteRequests {
    bytes: HostMutex<Vec<u8>>,
    writes: HostMutex<Vec<(u64, usize, usize)>>,
    write_window: usize,
}
impl BlockDevice for WriteRequests {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * BS;
        bytes[..BS].copy_from_slice(&self.bytes.lock().unwrap()[at..at + BS]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }
    fn write_blocks(&self, block: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * BS;
        self.bytes.lock().unwrap()[at..at + count * BS].copy_from_slice(&bytes[..count * BS]);
        self.writes.lock().unwrap().push((block, count, super::dirty_heap_bound::allocation_peak()));
        Ok(())
    }
    fn max_write_window_bytes(&self) -> usize { self.write_window }
    fn block_size(&self) -> usize { BS }
    fn num_blocks(&self) -> u64 { 16_384 }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

/// E3-10 (docs/plans/e3-page-cache.md 11.3, 14): a commit of 64 one-block
/// files writes their data in one request per run of LBA-adjacent data
/// blocks, at most RUN_BYTES each, as the block cache's staged submit joined
/// them before data stopped passing through it. Red at daa37b47f, which wrote
/// each file's run on its own: 64 requests for 64 adjacent blocks.
#[test]
fn a_commit_joins_adjacent_small_files_into_one_request_per_run() {
    check_small_file_joins(0, &[64]);
}

/// DEV-174: a pooled device joins adjacent extents up to 64 KiB and a
/// second commit, with more extents, reuses the buffer from the first.
#[test]
fn pooled_small_file_joins_are_bounded_and_reused() {
    check_small_file_joins(8 * crate::block::cache::RUN_BYTES, &[32, 64]);
}

fn check_small_file_joins(write_window: usize, generations: &[u8]) {
    const JOIN_BLOCKS: usize = (64 * 1024) / BS;
    let device = Arc::new(WriteRequests {
        bytes: HostMutex::new(vec![0; 16_384 * BS]),
        writes: HostMutex::new(Vec::new()),
        write_window,
    });
    let sb = superblock(0x84);
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let mount = 3_410_003 + usize::from(write_window != 0);
    let fs = BreenFs::mount_writable(
        device.clone(), Arc::new(BufferCache::new(YieldWait)), mount, 1,
    ).unwrap();
    for (generation, &count) in generations.iter().enumerate() {
        let nodes: Vec<_> = (0..count).map(|n| {
            let name = alloc::format!("f{generation}-{n:02}");
            let node = create(&fs, name.as_bytes());
            write_at(&fs, &node, 0, &[n; BS]);
            node
        }).collect();
        device.writes.lock().unwrap().clear();
        // Measure from the start of write-cached up to each data submission.
        // The cache's subsequent metadata batch allocates its own scratch.
        use super::dirty_heap_bound::{reset_allocation_peak, restore_allocation_peak};
        use super::super::preempt::context::{self, Event};
        let mut previous = 0;
        context::observer(Some(Box::new(move |event| match event {
            Event::Phase { op: "commit", phase: "write-cached", begin: true } => {
                previous = reset_allocation_peak();
            }
            Event::Phase { op: "commit", phase: "write-cached", begin: false } => {
                restore_allocation_peak(previous);
            }
            _ => {}
        })));
        let published = fs.fsync(&nodes[0], false);
        context::observer(None);
        published.unwrap();

        let mut blocks = BTreeMap::new();
        for (payload, node) in nodes.iter().enumerate() {
            let extents = fs.inner.state.lock().files.extents(node.ino).unwrap();
            for block in super::fill_interface::data_blocks(&extents) {
                assert!(blocks.insert(block, payload as u8).is_none());
            }
        }
        assert_eq!(blocks.len(), count as usize, "each file holds one data block");
        let runs = blocks.keys().fold((0, None), |(runs, last): (usize, Option<(u64, usize)>), &block| {
            match last {
                Some((end, len)) if end == block && len < JOIN_BLOCKS => (runs, Some((block + 1, len + 1))),
                _ => (runs + 1, Some((block + 1, 1))),
            }
        }).0;
        let data: Vec<_> = device.writes.lock().unwrap().iter().copied()
            .filter(|&(start, count, _)| (start..start + count as u64).any(|block| blocks.contains_key(&block)))
            .collect();
        assert!(data.iter().all(|&(_, count, _)| count <= JOIN_BLOCKS),
            "joined data request exceeds 64 KiB: {data:?}");
        assert!(data.iter().all(|&(start, count, _)| (start..start + count as u64).all(|block| blocks.contains_key(&block))),
            "a data request also wrote metadata: {data:?}");
        assert_eq!(data.len(), runs, "data write requests for {runs} runs of adjacent blocks: {data:?}");
        let disk = device.bytes.lock().unwrap();
        for (block, payload) in blocks {
            let at = block as usize * BS;
            assert_eq!(&disk[at..at + BS], &[payload; BS], "data block {block}");
        }
        if generation != 0 {
            assert!(data.iter().all(|&(_, _, peak)| peak < 64 * 1024),
                "second publication allocated a join-sized buffer before a data write: {data:?}");
        }
    }
}

/// The selections of a flush window's `writes` that reach the media: all of
/// them up to 12 writes; above that every prefix, every single omission and
/// 64 seeded subsets (the corpus's shape, design section 5).
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs selections, this function.
fn selections(writes: usize, mut seed: u64) -> Vec<Vec<bool>> {
    if writes <= 12 {
        return (0..1usize << writes).map(|bits| (0..writes).map(|bit| bits & (1 << bit) != 0).collect()).collect();
    }
    let mut masks: Vec<Vec<bool>> = (0..=writes).map(|prefix| (0..writes).map(|i| i < prefix).collect()).collect();
    masks.extend((0..writes).map(|omitted| (0..writes).map(|i| i != omitted).collect()));
    for _ in 0..64 {
        masks.push((0..writes).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed & 1 != 0
        }).collect());
    }
    masks
}

/// Stable pages: G freezes with page 0, and a write of page 0 in G+1 runs
/// during G's drain. For every selection of each of G's flush windows' block
/// writes (a sample above 12 writes), the crash image recovers G-1's or G's
/// page 0, never G+1's or a mix, and the cache holds G+1's bytes. The old
/// tree held this through immutable heap pages, so this is not red there: it
/// guards the stable-page rule against the move to frames.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_write_during_the_drain_leaves_every_crash_image_g_or_g_minus_one, this check's assertions.
#[test]
fn a_write_during_the_drain_leaves_every_crash_image_g_or_g_minus_one() {
    let device = Arc::new(Recorder {
        bytes: HostMutex::new(vec![0; 16_384 * BS]),
        events: HostMutex::new(Vec::new()),
    });
    let sb = superblock(0x83);
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(YieldWait)), 3_408_003, 1).unwrap();
    let node = create(&fs, b"f");
    write_at(&fs, &node, 0, &[b'A'; BS]);
    fs.fsync(&node, false).unwrap();
    write_at(&fs, &node, 0, &[b'G'; BS]);
    let mut durable = device.bytes.lock().unwrap().clone();
    let from = device.events.lock().unwrap().len();
    let (live, file) = (fs.clone(), node.clone());
    during_publication(&fs, move || write_at(&live, &file, 0, &[b'H'; BS]));
    assert!(read_at(&fs, &node, 0, BS) == [b'H'; BS], "the cache lost G+1's page 0");
    let mut windows = vec![Vec::new()];
    for event in &device.events.lock().unwrap()[from..] {
        match event {
            Some(write) => windows.last_mut().unwrap().push(write.clone()),
            None => windows.push(Vec::new()),
        }
    }
    assert!(windows.pop().is_some_and(|tail| tail.is_empty()), "writes after G's last flush");
    let (old, new) = (vec![b'A'; BS], vec![b'G'; BS]);
    let mut recovered_new = false;
    for (boundary, writes) in windows.iter().enumerate() {
        for (case, mask) in selections(writes.len(), 0xe308_0000 + boundary as u64).iter().enumerate() {
            let mut image = durable.clone();
            for ((block, bytes), _) in writes.iter().zip(mask).filter(|(_, keep)| **keep) {
                let at = *block as usize * BS;
                image[at..at + bytes.len()].copy_from_slice(bytes);
            }
            // Recovery chooses the newest published generation the image
            // holds (design section 5), read through a view of it.
            let disk = Recorder { bytes: HostMutex::new(image), events: HostMutex::new(Vec::new()) };
            let sb = super::super::recover::recover(&disk, false)
                .unwrap_or_else(|_| panic!("window {boundary} image {case}: no generation recovers"));
            let view = Files::new(DeviceStore(&disk), &sb, 1, false).unwrap();
            let mut page = vec![0u8; BS];
            assert!(view.read(&disk, node.ino, 0, &mut page).is_ok(), "window {boundary} image {case}: read");
            assert!(page == old || page == new, "window {boundary} image {case} recovered another page 0");
            recovered_new |= page == new;
        }
        for (block, bytes) in writes {
            let at = *block as usize * BS;
            durable[at..at + bytes.len()].copy_from_slice(bytes);
        }
    }
    assert!(recovered_new, "no crash image recovered G");
}

/// Publish the open generation, running `during` once on this thread at the
/// first commit preemption point after `phase` ends at which the mount
/// exclusion is free.
fn commit_after<T: 'static>(fs: &Fs, phase: &'static str, during: impl FnOnce() -> T + 'static) -> T {
    use super::super::preempt::context::{self, Event};
    use std::{cell::RefCell, rc::Rc};
    let generation = fs.inner.state.lock().durable.generation + 1;
    let lock_id = &fs.inner.state as *const _ as usize;
    let result = Rc::new(RefCell::new(None));
    let (output, mut during, mut armed, mut held) = (result.clone(), Some(during), false, false);
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => held = true,
        Event::Release(id) if id == lock_id => held = false,
        Event::Phase { op: "commit", phase: name, begin: false } if name == phase => armed = true,
        Event::Point if armed && !held => {
            if let Some(run) = during.take() { *output.borrow_mut() = Some(run()); }
        }
        _ => (),
    })));
    let published = fs.commit_generation_up_to(0, generation, true);
    context::observer(None);
    assert_eq!(published, Ok(true), "the commit did not publish");
    let value = result.borrow_mut().take();
    value.expect("the commit reached no free preemption point after its phase")
}

/// A shrink during G's drain whose new last page is in G's batch: once G's
/// drain has written that page and its CRC into G's commit, the file is
/// truncated to the middle of the page, then G completes. G's page reads back
/// whole from a cold mount, and the cache's page holds the kept bytes, then
/// 00s. The old tree zeroed no frozen page (its frozen pages were immutable
/// heap pages), so this guards the copy the PR adds and is not red there.
#[test]
fn a_shrink_during_the_drain_keeps_the_frozen_page_whole() {
    let (disk, fs, node) = formatted(0x84, 3_408_004, 16_384);
    write_at(&fs, &node, 0, &[b'G'; 2 * BS]);
    let (live, file) = (fs.clone(), node.clone());
    let half = BS + BS / 2;
    commit_after(&fs, "drain-dirty", move || live.resize(&file, half as u64, false, &|_| Ok(())).unwrap());
    assert!(read_at(&fs, &node, 0, 2 * BS) == [b'G'; BS + BS / 2], "the file after the shrink");
    let page = node.map.cached_page(1).expect("the shrunk file's last page left the cache");
    assert!(page[..BS / 2] == [b'G'; BS / 2] && page[BS / 2..] == [0; BS / 2], "the cache's last page");
    let cold = observer(&disk, 3_408_005);
    let cold_node = cold.open(node.ino).unwrap();
    assert!(read_at(&cold, &cold_node, 0, 3 * BS) == [b'G'; 2 * BS], "G's image of the file");
    fs.fsync(&node, false).unwrap();
    let cold = observer(&disk, 3_408_006);
    let cold_node = cold.open(node.ino).unwrap();
    assert!(read_at(&cold, &cold_node, 0, 3 * BS) == [b'G'; BS + BS / 2], "the shrunk file on disk");
}

/// Aliases of a Writeback page: a binding maps page 0 shared read-only and
/// reads it; G freezes with page 0; a `write()` of page 0 in G+1 runs during
/// G's drain. The binding's next read returns G+1's bytes, and G's image
/// holds G's. The old tree updated the mapped page in place through the
/// mutation hooks, so this guards that the cache's frame keeps its identity
/// and is not red there.
#[test]
fn a_mapping_of_a_writeback_page_sees_the_later_write() {
    let (disk, fs, node) = formatted(0x85, 3_408_007, 16_384);
    write_at(&fs, &node, 0, &[b'A'; BS]);
    fs.fsync(&node, false).unwrap();
    let binding = bind_host(node.clone(), BS as u64, true, false, true);
    assert_eq!(binding.load(0), Ok(b'A'));
    write_at(&fs, &node, 0, &[b'G'; BS]);
    let (live, file) = (fs.clone(), node.clone());
    during_publication(&fs, move || write_at(&live, &file, 0, &[b'H'; BS]));
    assert_eq!(binding.load(0), Ok(b'H'), "the mapping kept G's bytes");
    let cold = observer(&disk, 3_408_008);
    let cold_node = cold.open(node.ino).unwrap();
    assert!(read_at(&cold, &cold_node, 0, BS) == [b'G'; BS], "G's image of page 0");
}

/// A failed write keeps earlier writes: page 0 is written, then a write of
/// pages 0 and 1 is refused the frame for page 1 (page 0 is resident and
/// changes in place). The second write returns ENOMEM, and a read of page 0
/// returns the first write's bytes with 0 device reads. The old tree's dirty
/// pages were not in the cache, so this guards the prepare-then-publish rule
/// the PR adds and cannot be red there.
#[test]
fn a_write_refused_a_frame_keeps_the_earlier_write() {
    let (disk, fs, node) = formatted(0x86, 3_408_009, 16_384);
    write_at(&fs, &node, 0, &[b'A'; BS]);
    let refused = super::dirty_heap_bound::fail_allocation(BS, 1, || write(&fs, &node, 0, &[b'B'; 2 * BS]));
    assert!(matches!(refused, Err(WriteError::Filesystem(Errno(ENOMEM)))), "the refused write: {refused:?}");
    disk.take_reads();
    assert!(read_at(&fs, &node, 0, 2 * BS) == [b'A'; BS], "page 0 after the refused write");
    assert_eq!(disk.take_reads().len(), 0, "device reads of page 0");
}

/// fsync of a clean file whose last change is durable joins no generation.
/// Red on the old tree, whose fsync published a generation each time.
#[test]
fn fsync_of_a_file_whose_last_change_is_durable_joins_no_generation() {
    let (_disk, fs, node) = formatted(0x87, 3_408_010, 16_384);
    write_at(&fs, &node, 0, &[b'A'; BS]);
    fs.fsync(&node, false).unwrap();
    let published = durable(&fs);
    fs.fsync(&node, false).unwrap();
    assert_eq!(durable(&fs), published, "an fsync of a durable file published a generation");
    write_at(&fs, &node, 0, &[b'B'; BS]);
    fs.fsync(&node, false).unwrap();
    assert!(durable(&fs) > published, "an fsync of a changed file published nothing");
}

#[test]
fn orphan_reclaim_after_remount_and_two_checkpoints() {
    const DATA_BLOCKS: u64 = 256;
    let (disk, fs, orphan) = formatted(0x91, 3_408_020, 16_384);
    let data = vec![0x5a; DATA_BLOCKS as usize * BS];
    write_at(&fs, &orphan, 0, &data);
    fs.remove(ROOT_DIR, b"f", Remove {
        directory: false, expected: orphan.ino, owner: Kuid::ROOT,
        parent: fs.getattr(ROOT_DIR).unwrap().attrs,
    }).unwrap();
    fs.fsync(&orphan, false).unwrap();
    let checkpoints = |fs: &Fs, directory: &VNode| {
        for mode in [0o700, 0o755] {
            fs.setattr(directory.ino, SetAttr { mode: Some(mode), ..SetAttr::default() }).unwrap();
            fs.fsync(directory, false).unwrap();
        }
    };
    assert_eq!(read_at(&fs, &orphan, 0, data.len()), data);
    checkpoints(&fs, &fs.open(ROOT_DIR).unwrap());
    let free_before = fs.statfs().unwrap().free_blocks;
    drop(orphan);
    fs.shutdown("orphan-checkpoint", u64::MAX).unwrap();
    drop(fs);

    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 3_408_021, 1).unwrap();
    assert_eq!(fs.lookup(ROOT_DIR, b"f"), Err(Errno(ENOENT)));
    let directory = fs.open(ROOT_DIR).unwrap();
    let release = durable(&fs);
    checkpoints(&fs, &directory);
    let free_after = fs.statfs().unwrap().free_blocks;
    assert!(free_after >= free_before + DATA_BLOCKS,
        "FREE {free_before} -> {free_after}, durable generation {release} -> {}", durable(&fs));
    assert!(durable(&fs) >= release + 2);
}

/// A disk whose flushes fail while `failing` is set.
struct FlushFailing(Disk, AtomicBool);
impl BlockDevice for FlushFailing {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_block(block, bytes)
    }
    fn read_blocks(&self, block: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_blocks(block, count, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.0.write_block(block, bytes)
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> {
        if self.1.load(Ordering::Acquire) { Err(BlockError::IoError) } else { Ok(()) }
    }
}

/// Two descriptions of a file whose generation fails: each sees EIO once
/// from fsync, and a description opened after the failure sees none. Red on
/// the old tree, whose fsync on the latched mount returned EIO every time.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs each_description_sees_a_failed_generation_once, this check's assertions.
#[test]
fn each_description_sees_a_failed_generation_once() {
    let disk = Arc::new(FlushFailing(Disk::new(), AtomicBool::new(false)));
    let sb = superblock(0x88);
    let mut files = Files::format(DeviceStore(&disk.0), &sb).unwrap();
    files.fsync(&disk.0, &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_408_011, 1).unwrap();
    let node = create(&fs, b"f");
    write_at(&fs, &node, 0, &[b'A'; BS]);
    fs.fsync(&node, false).unwrap();
    let (a, b) = (AtomicU64::new(node.map.wb_err_seq()), AtomicU64::new(node.map.wb_err_seq()));
    write_at(&fs, &node, 0, &[b'B'; BS]);
    disk.1.store(true, Ordering::Release);
    assert_eq!(fs.fsync_description(&node, false, &a), Err(Errno(EIO)), "A's fsync of the failing generation");
    assert_eq!(fs.fsync_description(&node, false, &a), Ok(()), "A's second fsync");
    assert_eq!(fs.fsync_description(&node, false, &b), Err(Errno(EIO)), "B's first fsync after the failure");
    assert_eq!(fs.fsync_description(&node, false, &b), Ok(()), "B's second fsync");
    let c = AtomicU64::new(node.map.wb_err_seq());
    assert_eq!(fs.fsync_description(&node, false, &c), Ok(()), "a description opened after the failure");
}

/// A shrink refused the frame for the frozen generation's copy keeps the
/// file whole: G freezes with pages 0 and 1; during G's drain page 2 is written
/// in G+1, then a truncate to the middle of page 1 (whose frame G shares) is
/// refused that copy's frame. The truncate returns ENOMEM, and after an fsync
/// a cold mount reads G, G and H. Red on the old code, which trimmed G+1's
/// dirty map before it took the copy, so page 2 read 00s.
#[test]
fn a_shrink_refused_the_frozen_copy_keeps_the_later_write() {
    let (disk, fs, node) = formatted(0x89, 3_408_012, 16_384);
    write_at(&fs, &node, 0, &[b'G'; 2 * BS]);
    let (live, file) = (fs.clone(), node.clone());
    let refused = commit_after(&fs, "drain-dirty", move || {
        write_at(&live, &file, 2 * BS as u64, &[b'H'; BS]);
        super::dirty_heap_bound::fail_allocation(BS, 1, || {
            live.resize(&file, (BS + BS / 2) as u64, false, &|_| Ok(()))
        })
    });
    assert_eq!(refused, Err(Errno(ENOMEM)), "the refused shrink");
    let mut expected = vec![b'G'; 2 * BS];
    expected.extend_from_slice(&[b'H'; BS]);
    assert!(read_at(&fs, &node, 0, 4 * BS) == expected, "the file after the refused shrink");
    fs.fsync(&node, false).unwrap();
    let cold = observer(&disk, 3_408_013);
    let cold_node = cold.open(node.ino).unwrap();
    assert!(read_at(&cold, &cold_node, 0, 4 * BS) == expected, "the file on disk");
}

/// fsync of a file `create_open` made publishes it: a cold mount finds its
/// name. Red on the old code, whose new cache's last change was generation
/// 0, so the fsync took the durable-file shortcut and published no generation.
#[test]
fn fsync_of_a_created_file_publishes_it() {
    let (disk, fs, _) = formatted(0x8a, 3_408_014, 16_384);
    let mut made = None;
    fs.create_open(ROOT_DIR, b"new", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o600, 0, 0)), &mut |node| {
        made = Some(node);
        Ok(())
    })
    .unwrap();
    let node = made.expect("the created VNode");
    let before = durable(&fs);
    fs.fsync(&node, false).unwrap();
    assert!(durable(&fs) > before, "the created file's fsync published nothing");
    let cold = observer(&disk, 3_408_015);
    assert_eq!(cold.lookup(ROOT_DIR, b"new"), Ok(node.ino), "the created file on a cold mount");
}

/// A failed generation whose only change to file f was its mode: g's fsync
/// of that generation fails, and a description of f opened before the
/// failure then sees EIO once from fsync, then 0. Red on the old code, whose
/// latch advanced the error sequence only for files with dirty pages, so
/// f's description saw 0.
#[test]
fn a_description_sees_a_failed_metadata_change_once() {
    let disk = Arc::new(FlushFailing(Disk::new(), AtomicBool::new(false)));
    let sb = superblock(0x8b);
    let mut files = Files::format(DeviceStore(&disk.0), &sb).unwrap();
    files.fsync(&disk.0, &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_408_016, 1).unwrap();
    let (f, g) = (create(&fs, b"f"), create(&fs, b"g"));
    fs.fsync(&f, false).unwrap();
    let seen = AtomicU64::new(f.map.wb_err_seq());
    fs.setattr(f.ino, SetAttr { mode: Some(0o644), ..SetAttr::default() }).unwrap();
    write_at(&fs, &g, 0, &[b'B'; BS]);
    disk.1.store(true, Ordering::Release);
    assert_eq!(fs.fsync(&g, false), Err(Errno(EIO)), "g's fsync of the failing generation");
    assert_eq!(fs.fsync_description(&f, false, &seen), Err(Errno(EIO)), "f's fsync after the failure");
    assert_eq!(fs.fsync_description(&f, false, &seen), Ok(()), "f's second fsync");
}

/// A store through a shared writable mapping of f, held only by the page's
/// DIRTY tag, then g's generation fails and the mount latches: the latch
/// counts f, and fsync of f returns EIO through a description that predates
/// the failure, again on a second fsync, and through one opened after it,
/// because the store can no longer reach the disk. Red on the old code,
/// whose latch did not count map dirt and whose fsync on a failed mount
/// returned 0 to a description.
#[test]
fn a_mapped_store_on_a_latched_mount_is_not_reported_durable() {
    let disk = Arc::new(FlushFailing(Disk::new(), AtomicBool::new(false)));
    let sb = superblock(0x8c);
    let mut files = Files::format(DeviceStore(&disk.0), &sb).unwrap();
    files.fsync(&disk.0, &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_408_017, 1).unwrap();
    let (f, g) = (create(&fs, b"f"), create(&fs, b"g"));
    write_at(&fs, &f, 0, &[b'A'; BS]);
    fs.fsync(&f, false).unwrap();
    let (seen, before) = (AtomicU64::new(f.map.wb_err_seq()), f.map.wb_err_seq());
    let binding = bind_host(f.clone(), BS as u64, true, true, true);
    binding.store(0, b'M').unwrap();
    assert!(f.map.has_dirty(), "the shared store left f's page dirty");
    write_at(&fs, &g, 0, &[b'B'; BS]);
    disk.1.store(true, Ordering::Release);
    assert_eq!(fs.fsync(&g, false), Err(Errno(EIO)), "g's fsync of the failing generation");
    assert_ne!(f.map.wb_err_seq(), before, "the latch did not count f's mapped store");
    assert_eq!(fs.fsync_description(&f, false, &seen), Err(Errno(EIO)), "f's fsync after the failure");
    assert_eq!(fs.fsync_description(&f, false, &seen), Err(Errno(EIO)), "f's second fsync, the store still dirty");
    let later = AtomicU64::new(f.map.wb_err_seq());
    assert_eq!(fs.fsync_description(&f, false, &later), Err(Errno(EIO)), "a description opened after the failure");
}

/// One step of the cache invariant's model sequences.
#[derive(Clone, Copy, Debug)]
enum Step {
    Write { offset: u64, length: usize, byte: u8 },
    Truncate(u64),
    Commit,
    /// A commit, with a write of `Step::Write`'s shape during its drain.
    CommitWithWrite { offset: u64, length: usize, byte: u8 },
}
const MODEL_PAGES: u64 = 12;
fn random_step(seed: &mut u64) -> Step {
    let mut next = |n: u64| {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed % n
    };
    let byte = next(250) as u8 + 1;
    let offset = next(MODEL_PAGES * BS as u64);
    let length = next(3 * BS as u64) as usize + 1;
    match next(10) {
        0..=4 => Step::Write { offset, length, byte },
        5 | 6 => Step::Truncate(next(MODEL_PAGES * BS as u64)),
        7 | 8 => Step::Commit,
        _ => Step::CommitWithWrite { offset, length, byte },
    }
}
/// The file's bytes as the open view's extents give them, page `index`
/// (docs/plans/e3-page-cache.md 6.2's absent case).
fn extent_page(fs: &Fs, ino: u64, index: u64) -> Vec<u8> {
    let mut page = vec![0u8; BS];
    let state = fs.inner.state.lock();
    let result = state.files.read_runs(fs.inner.data.as_ref(), ino, index * BS as u64, &mut page, &mut |_, _| {}, None);
    assert!(result.is_ok(), "the open view failed to read page {index}");
    page
}
/// The cache invariant (docs/plans/e3-page-cache.md 6.2): for every page
/// below the size, the cache's page holds the file's bytes, or the page is
/// absent and the open view's extents give its bytes.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs check_invariant, this function.
fn check_invariant(fs: &Fs, node: &VNode, model: &[u8], context: &str) {
    let size = model.len();
    for index in 0..(size as u64).div_ceil(BS as u64) {
        let start = index as usize * BS;
        let stop = (start + BS).min(size);
        let want = &model[start..stop];
        let cached = node.map.cached_page(index);
        let got = match &cached {
            Some(page) => page[..stop - start].to_vec(),
            None => extent_page(fs, node.ino, index)[..stop - start].to_vec(),
        };
        assert!(got == want, "{context}: page {index} ({}) differs from the model",
            if cached.is_some() { "cached" } else { "absent" });
    }
}
fn apply(model: &mut Vec<u8>, offset: u64, length: usize, byte: u8) {
    let end = offset as usize + length;
    if model.len() < end {
        model.resize(end, 0);
    }
    model[offset as usize..end].fill(byte);
}

/// The cache invariant of 6.2 holds after every step of seeded sequences of
/// writes, truncations and commits, some with a write during the commit's
/// drain. Red on the old tree, where written pages that were not resident
/// held their bytes only in the dirty maps, so an absent page's extents gave
/// older bytes.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs the_cache_invariant_holds_after_every_step_seed_e3080001, this check's assertions.
#[test]
fn the_cache_invariant_holds_after_every_step_seed_e3080001() {
    for seed in [0xe308_0001u64, 0xe308_0002, 0xe308_0003] {
        let (_disk, fs, node) = formatted(0x89, 3_408_012 + seed as usize % 8, 16_384);
        let model = Arc::new(HostMutex::new(Vec::new()));
        let mut random = seed;
        for step in 0..60 {
            let action = random_step(&mut random);
            let context = alloc::format!("seed {seed:#x} step {step} {action:?}");
            match action {
                Step::Write { offset, length, byte } => {
                    write_at(&fs, &node, offset, &vec![byte; length]);
                    apply(&mut model.lock().unwrap(), offset, length, byte);
                }
                Step::Truncate(size) => {
                    fs.resize(&node, size, false, &|_| Ok(())).unwrap();
                    model.lock().unwrap().resize(size as usize, 0);
                }
                Step::Commit => fs.fsync(&node, false).unwrap(),
                Step::CommitWithWrite { offset, length, byte } => {
                    let (live, file, during) = (fs.clone(), node.clone(), model.clone());
                    let context = context.clone();
                    during_publication(&fs, move || {
                        check_invariant(&live, &file, &during.lock().unwrap(), &context);
                        write_at(&live, &file, offset, &vec![byte; length]);
                        apply(&mut during.lock().unwrap(), offset, length, byte);
                        check_invariant(&live, &file, &during.lock().unwrap(), &context);
                    });
                }
            }
            check_invariant(&fs, &node, &model.lock().unwrap(), &context);
        }
    }
}

/// The cache index under many kept caches: 2,000 written files keep their
/// caches (and pages) in the mount's index, then an empty directory is opened
/// and closed 200 times, as a path walk through it does. Each close takes
/// the directory's idle cache out of the index and each open puts it back;
/// those 400 updates move at most a chunk's worth of entries each, not the
/// whole index. Red on the old tree, whose sorted-vector index moved the
/// entries after the directory's on each update (the rig's small-files row:
/// 1.87 billion entries moved on insert in one sample).
#[test]
fn index_updates_move_few_entries_beside_many_kept_caches() {
    let (_disk, fs, _) = formatted(0x8a, 3_408_020, 16_384);
    let dir = fs.create(ROOT_DIR, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    for n in 0..2_000u32 {
        let node = create(&fs, format!("k{n:05}").as_bytes());
        write_at(&fs, &node, 0, &[n as u8; BS]);
    }
    let other = fs.open(ROOT_DIR).unwrap();
    super::cache_index_growth::take_moved();
    for _ in 0..200 {
        drop(fs.open(dir).unwrap());
        // The next holder takes the close notification (`retain_open`).
        drop(fs.open(ROOT_DIR).unwrap());
    }
    drop(other);
    let moved = super::cache_index_growth::take_moved();
    assert!(fs.inner.state.lock().caches.len() >= 2_000, "the written files' caches left the index");
    assert!(moved <= 400 * 128, "{moved} index entries moved by 400 updates");
}
