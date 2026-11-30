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
    writes: HostMutex<Vec<(u64, usize)>>,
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
        self.writes.lock().unwrap().push((block, count));
        Ok(())
    }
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
    let device = Arc::new(WriteRequests {
        bytes: HostMutex::new(vec![0; 16_384 * BS]),
        writes: HostMutex::new(Vec::new()),
    });
    let sb = superblock(0x84);
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(YieldWait)), 3_410_003, 1).unwrap();
    let nodes: Vec<_> = (0..64u8).map(|n| {
        let node = create(&fs, &[b'f', b'0' + n / 10, b'0' + n % 10]);
        write_at(&fs, &node, 0, &[n; BS]);
        node
    }).collect();
    device.writes.lock().unwrap().clear();
    fs.fsync(&nodes[0], false).unwrap();
    let mut blocks = alloc::collections::BTreeSet::new();
    for node in &nodes {
        let extents = fs.inner.state.lock().files.extents(node.ino).unwrap();
        blocks.extend(super::fill_interface::data_blocks(&extents));
    }
    assert_eq!(blocks.len(), 64, "each file holds one data block");
    let runs = blocks.iter().fold((0, None), |(runs, last): (usize, Option<(u64, usize)>), &block| {
        match last {
            Some((end, len)) if end == block && len < crate::block::cache::RUN_BYTES / BS => (runs, Some((block + 1, len + 1))),
            _ => (runs + 1, Some((block + 1, 1))),
        }
    }).0;
    let data: Vec<_> = device.writes.lock().unwrap().iter().copied()
        .filter(|&(start, count)| (start..start + count as u64).any(|block| blocks.contains(&block)))
        .collect();
    assert!(data.iter().all(|&(start, count)| (start..start + count as u64).all(|block| blocks.contains(&block))),
        "a data request also wrote metadata: {data:?}");
    assert_eq!(data.len(), runs, "data write requests for {runs} runs of adjacent blocks: {data:?}");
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

// E3-8b (docs/plans/e3-page-cache.md 9.5, 11.2, 11.2a and 11.5): a page
// stored through a shared writable mapping is write-protected when it enters
// a generation, so its next store faults and re-dirties it for a later
// generation, and a store fault charges the page to the dirty limit.

/// The device block that holds page `page` of `ino` in the open view.
fn page_block(fs: &Fs, ino: u64, page: u64) -> u64 {
    let extents = fs.inner.state.lock().files.extents(ino).unwrap();
    let at = page * BS as u64;
    extents.iter()
        .find_map(|(key, extent)| {
            let span = u64::from(extent.num_blocks) * BS as u64;
            (key.offset <= at && at < key.offset + span)
                .then(|| extent.phys_start + u64::from(extent.extent_offset) + (at - key.offset) / BS as u64)
        })
        .unwrap_or_else(|| panic!("no extent holds page {page} of {ino}"))
}

/// A shared mapped page stored before G's freeze and again after it: the
/// store after G faults once more, because G write-protected the page, and a
/// second store to the page does not fault again. G's image holds the bytes
/// from before the later stores, and G+1's holds them. Red on the old tree,
/// whose mapped writeback left the page's entry writable, so the store after
/// G took no fault.
#[test]
fn a_store_after_a_freeze_faults_once_and_is_redirtied_in_the_next_generation() {
    let (disk, fs, f) = formatted(0x90, 3_408_030, 16_384);
    write_at(&fs, &f, 0, &[b'A'; BS]);
    fs.fsync(&f, false).unwrap();
    let binding = bind_host(f.clone(), BS as u64, true, true, true);
    binding.store(0, b'B').unwrap();
    assert_eq!(binding.faults(), 1, "the first store's fault");
    fs.fsync(&f, false).unwrap();
    let g = Arc::new(disk.copy());
    binding.store(1, b'C').unwrap();
    binding.store(2, b'D').unwrap();
    assert_eq!(binding.faults(), 2, "faults after G's freeze: one for the first store after it, none for the second");
    assert!(f.map.has_dirty(), "the store after G left the page clean");
    fs.fsync(&f, false).unwrap();
    let page = |image: &Arc<Disk>, id| {
        let cold = observer(image, id);
        let node = cold.open(f.ino).unwrap();
        read_at(&cold, &node, 0, 3)
    };
    assert_eq!(page(&g, 3_408_031), b"BAA", "G's image of page 0");
    assert_eq!(page(&disk, 3_408_032), b"BCD", "G+1's image of page 0");
}

/// Pages 0 and 1 stored through a shared mapping enter G; after G only page
/// 1 is stored again. G+1 rewrites page 1's block and leaves page 0's where
/// G put it. Red on the old tree, whose mapped writeback kept every page of
/// a writable shared mapping dirty (2 of 2 after G) and staged page 0 again in G+1, which
/// moved it to a new block.
#[test]
fn a_page_not_stored_after_a_freeze_is_not_written_in_the_next_generation() {
    let (_disk, fs, f) = formatted(0x91, 3_408_033, 16_384);
    write_at(&fs, &f, 0, &[b'A'; 2 * BS]);
    fs.fsync(&f, false).unwrap();
    let binding = bind_host(f.clone(), 2 * BS as u64, true, true, true);
    binding.store(0, b'B').unwrap();
    binding.store(BS as u64, b'C').unwrap();
    fs.fsync(&f, false).unwrap();
    let (page0, page1) = (page_block(&fs, f.ino, 0), page_block(&fs, f.ino, 1));
    assert_eq!(f.map.cache_counts().1, 0, "dirty pages after G");
    binding.store(BS as u64 + 1, b'D').unwrap();
    assert_eq!(f.map.cache_counts().1, 1, "dirty pages after the store to page 1");
    fs.fsync(&f, false).unwrap();
    assert_eq!(page_block(&fs, f.ino, 0), page0, "G+1 wrote page 0, which no store reached after G");
    assert_ne!(page_block(&fs, f.ino, 1), page1, "G+1 did not write page 1");
    assert_eq!(read_at(&fs, &f, BS as u64, 2), b"CD", "page 1's stores");
}

/// Mapped admission around a store fault paused after its lookup: f's page
/// is clean and no write() touched f; G (a write of g) freezes and installs
/// during the pause; then the fault completes and G+1 freezes and installs.
/// G+1's image holds the stored byte and G's does not, and the page's bytes
/// are admitted once (one mapped writeback edit, which reserves the page's
/// space and records f in G+1's changed set). The old tree admits mapped pages through
/// the same writeback, so this guards the admission the change keeps and is
/// not red there.
#[test]
fn a_store_fault_paused_across_a_publication_enters_the_next_generation() {
    use super::super::preempt::context::{self, Event};
    use std::{cell::RefCell, rc::Rc};
    let (disk, fs, f) = formatted(0x92, 3_408_034, 16_384);
    write_at(&fs, &f, 0, &[b'A'; BS]);
    fs.fsync(&f, false).unwrap();
    let g = create(&fs, b"g");
    let binding = bind_host(f.clone(), BS as u64, true, true, true);
    let edits = Rc::new(core::cell::Cell::new(0));
    let counted = edits.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::Phase { op: "writeback", phase: "inode-edit", begin: true }) {
            counted.set(counted.get() + 1);
        }
    })));
    let start = durable(&fs);
    let image = Rc::new(RefCell::new(None));
    let (live, other, device, kept) = (fs.clone(), g.clone(), disk.clone(), image.clone());
    crate::memory::file_map::pause_store_fault(move || {
        write_at(&live, &other, 0, &[b'G'; BS]);
        live.fsync(&other, false).unwrap();
        *kept.borrow_mut() = Some(Arc::new(device.copy()));
    });
    binding.store(0, b'M').unwrap();
    assert_eq!(durable(&fs), start + 1, "G did not install during the paused fault");
    fs.fsync(&f, false).unwrap();
    context::observer(None);
    assert_eq!(durable(&fs), start + 2, "G+1 did not install");
    let g_image = image.borrow_mut().take().expect("the pause ran");
    let view = |image: &Arc<Disk>, id| {
        let cold = observer(image, id);
        let node = cold.open(f.ino).unwrap();
        read_at(&cold, &node, 0, 1)
    };
    assert_eq!(view(&g_image, 3_408_035), b"A", "G's image of f's page");
    assert_eq!(view(&disk, 3_408_036), b"M", "G+1's image of f's page");
    assert_eq!(edits.get(), 1, "mapped writeback edits of f's page");
}

/// The ENOSPC variant: the volume is filled first, so the mapped admission
/// of f's stored page cannot reserve its space and fsync returns ENOSPC; the
/// page keeps the stored byte and stays dirty. Not red on the old tree,
/// whose mapped writeback reported the same refusal.
#[test]
fn a_mapped_store_on_a_full_volume_fails_fsync_with_enospc_and_keeps_its_bytes() {
    let (_disk, fs, f) = formatted(0x93, 3_408_037, 16_384);
    write_at(&fs, &f, 0, &[b'A'; BS]);
    fs.fsync(&f, false).unwrap();
    let binding = bind_host(f.clone(), BS as u64, true, true, true);
    fill_volume(&fs);
    binding.store(0, b'M').unwrap();
    assert_eq!(fs.fsync(&f, false), Err(Errno(ENOSPC)), "f's fsync on the full volume");
    assert_eq!(binding.load(0), Ok(b'M'), "the stored byte");
    assert!(f.map.has_dirty(), "the refused page left dirty custody");
}

/// Fill `fs` through a new file `fill` until a round after a publication adds
/// no block (admission's worst-case reservation gives space back once a
/// generation installs), and return that file.
fn fill_volume(fs: &Fs) -> Arc<VNode> {
    let fill = create(fs, b"fill");
    let mut at = 0u64;
    loop {
        let round = at;
        for chunk in [256 * BS, BS] {
            while let Ok(n) = write(fs, &fill, at, &vec![b'F'; chunk]) {
                if n == 0 {
                    break;
                }
                at += n as u64;
            }
        }
        let _ = fs.fsync(&fill, false);
        if at == round {
            break;
        }
    }
    fill
}

/// Run `op` on its own thread and give its result if it returns within
/// 10 s; past that, the thread is left parked and the result is empty.
fn within_10s<T: Send + 'static>(op: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(op());
    });
    finished.recv_timeout(std::time::Duration::from_secs(10)).ok()
}

/// A mapped admission refused for space does not throttle writers. Two
/// mounts share a 20-frame dirty limit; 64 pages stored through a shared
/// mapping of f on the full mount charge 64 frames, and f's fsync returns
/// ENOSPC. A 1-byte write to another file on the full mount returns the
/// volume's answer (the byte, or ENOSPC) within 10 s, and a 1-page write on
/// the other mount is admitted, because while
/// the refusal stands the stored frames leave the count, as before the store
/// charge. Once space is freed, f's fsync writes the stores, and the next
/// store fault charges its frame again. Red on the parent (#3396 review
/// Major 1): both writers parked past 10 s with the 64 frames charged.
#[test]
fn a_refused_mapped_admission_does_not_throttle_writers() {
    let (_disk, fs, f) = formatted(0x96, 3_408_041, 16_384);
    let (_other_disk, other, g) = formatted(0x97, 3_408_042, 16_384);
    other.fsync(&g, false).unwrap();
    super::measurement::share_dirty_pool(&fs, &other);
    write_at(&fs, &f, 0, &vec![b'A'; 64 * BS]);
    fs.fsync(&f, false).unwrap();
    let h = create(&fs, b"h");
    let fill = fill_volume(&fs);
    super::measurement::fix_dirtyable(&fs, 100);
    let filled = super::measurement::dirty_charged(&fs);
    let binding = bind_host(f.clone(), 64 * BS as u64, true, true, true);
    for page in 0..64u64 {
        binding.store(page * BS as u64, b'M').unwrap();
    }
    assert_eq!(super::measurement::dirty_charged(&fs), filled + 64, "frames the 64 stores charged");
    assert_eq!(fs.fsync(&f, false), Err(Errno(ENOSPC)), "f's fsync on the full volume");
    let (live, file) = (fs.clone(), h.clone());
    let same = within_10s(move || write(&live, &file, 0, b"x").map_err(WriteError::errno));
    assert!(matches!(same, Some(Ok(1) | Err(Errno(ENOSPC)))), "a 1-byte write on the full mount: {same:?}");
    let (live, file) = (other.clone(), g.clone());
    let across = within_10s(move || write(&live, &file, 0, &[b'G'; BS]).map_err(WriteError::errno));
    assert_eq!(across, Some(Ok(BS)), "a 1-page write on the other mount");
    assert!(super::measurement::dirty_charged(&fs) < 20, "the refused mapped frames stayed in the count");
    fs.resize(&fill, 0, false, &|_| Ok(())).unwrap();
    fs.fsync(&fill, false).unwrap();
    fs.fsync(&f, false).unwrap();
    other.fsync(&g, false).unwrap();
    assert!(!f.map.has_dirty(), "f's stored pages after space was freed");
    binding.store(0, b'N').unwrap();
    assert_eq!(super::measurement::dirty_charged(&fs), 1, "a store fault's charge after the refusal ended");
}

/// A store fault on a clean shared page charges that page to the dirty limit
/// at once, a second store to the same page adds 0 frames, and the charge is
/// released once fsync has made the page clean. Red on the old tree, which
/// charged a mapped page only when its writeback admitted it.
#[test]
fn a_store_fault_charges_its_page_to_the_dirty_limit() {
    let (_disk, fs, f) = formatted(0x94, 3_408_038, 16_384);
    write_at(&fs, &f, 0, &[b'A'; 2 * BS]);
    fs.fsync(&f, false).unwrap();
    assert_eq!(super::measurement::dirty_charged(&fs), 0, "frames charged before the stores");
    let binding = bind_host(f.clone(), 2 * BS as u64, true, true, true);
    binding.store(0, b'M').unwrap();
    binding.store(1, b'N').unwrap();
    binding.store(BS as u64, b'O').unwrap();
    assert_eq!(super::measurement::dirty_charged(&fs), 2, "frames charged by the stores to pages 0 and 1");
    fs.fsync(&f, false).unwrap();
    assert_eq!(super::measurement::dirty_charged(&fs), 0, "frames charged once fsync made the pages clean");
}

/// Mapped stores past the dirty limit still reach the disk: 64 pages stored
/// against a 20-frame `limit` are charged at their stores, and fsync's mapped
/// admission, whose progress alone can release those charges, charges its
/// bounce frames without the check once the mount holds no generation bytes,
/// so the fsync completes within 10 s and the image holds the stores. Not red
/// on the old tree, which charged no mapped store; it guards the admission
/// rule the store charge needs (with the rule removed, fsync did not return
/// within the 10 s: 1 of 1 runs).
#[test]
fn mapped_stores_past_the_dirty_limit_still_reach_the_disk() {
    let (disk, fs, f) = formatted(0x95, 3_408_039, 16_384);
    write_at(&fs, &f, 0, &vec![b'A'; 64 * BS]);
    fs.fsync(&f, false).unwrap();
    super::measurement::fix_dirtyable(&fs, 100);
    let binding = bind_host(f.clone(), 64 * BS as u64, true, true, true);
    for page in 0..64u64 {
        binding.store(page * BS as u64, b'M').unwrap();
    }
    assert_eq!(super::measurement::dirty_charged(&fs), 64, "frames the 64 stores charged");
    let (done, finished) = std::sync::mpsc::channel();
    let (live, file) = (fs.clone(), f.clone());
    std::thread::spawn(move || {
        let _ = done.send(live.fsync(&file, false));
    });
    let result = finished.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(result, Ok(Ok(())), "fsync of 64 stored pages past a 20-frame limit");
    let cold = observer(&disk, 3_408_040);
    let node = cold.open(f.ino).unwrap();
    assert_eq!(read_at(&cold, &node, 63 * BS as u64, 2), b"MA", "the last page's store on the device");
}
