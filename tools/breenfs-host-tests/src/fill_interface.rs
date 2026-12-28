//! E3-4 (docs/plans/e3-page-cache.md 6.1-6.4 and section 18): the fill
//! interface. Population fills the frames it claimed through
//! `FileSystem::fill`, which reports each page Data, Hole or Error. BreenFS's
//! fill reads each run of blocks that are adjacent in the file and on the
//! device as one request, at most the block layer's `RUN_BYTES`, into a
//! bounce buffer the fill owns, checks each block against its REF CRC and
//! copies the blocks into their frames, without the block cache.
use super::*;
use super::super::{commit::DeviceStore, format::{Extent, Key}};
use super::super::preempt::context::{self, Event};
use crate::memory::file_map::{bind_populated, fill_window, populate, FillBatch, FillPage};
use alloc::vec;
use std::{cell::RefCell, rc::Rc, sync::Mutex as HostMutex};

const RUN_BLOCKS: usize = crate::block::cache::RUN_BYTES / BLOCK_SIZE;
const DISK_BLOCKS: u64 = 16384;
const ROOT_DIR: u64 = 2;

pub(super) struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 { 0 }
    fn wait(&self, _: u64) { std::thread::yield_now(); }
    fn wake_all(&self) {}
}
pub(super) type Fs = BreenFs<YieldWait>;

/// A RAM disk of filesystem-block sectors that records each read request as
/// (first block, block count). A request that reaches block `short` returns
/// success having copied only the blocks before it. A request that reaches
/// the block of `fail` fails with its error.
pub(super) struct Disk {
    blocks: u64,
    bytes: HostMutex<Vec<u8>>,
    reads: HostMutex<Vec<(u64, usize)>>,
    short: HostMutex<Option<u64>>,
    fail: HostMutex<Option<(u64, BlockError)>>,
}
impl Disk {
    pub(super) fn new() -> Self {
        Self::with_blocks(DISK_BLOCKS)
    }
    /// A disk of `blocks` filesystem blocks.
    pub(super) fn with_blocks(blocks: u64) -> Self {
        Self {
            blocks,
            bytes: HostMutex::new(vec![0; blocks as usize * BLOCK_SIZE]),
            reads: HostMutex::new(Vec::new()),
            short: HostMutex::new(None),
            fail: HostMutex::new(None),
        }
    }
    /// A disk holding this disk's bytes now: a crash image.
    pub(super) fn copy(&self) -> Self {
        let disk = Self::with_blocks(self.blocks);
        disk.bytes.lock().unwrap().copy_from_slice(&self.bytes.lock().unwrap());
        disk
    }
    pub(super) fn take_reads(&self) -> Vec<(u64, usize)> {
        core::mem::take(&mut *self.reads.lock().unwrap())
    }
    /// Fail the requests that reach `block` with `error`, or clear that
    /// failure.
    pub(super) fn fail_at(&self, fail: Option<(u64, BlockError)>) {
        *self.fail.lock().unwrap() = fail;
    }
}
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, bytes)
    }
    fn read_blocks(&self, block: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.reads.lock().unwrap().push((block, count));
        if let Some((bad, error)) = *self.fail.lock().unwrap() {
            if block <= bad && bad < block + count as u64 {
                return Err(error);
            }
        }
        let copied = match *self.short.lock().unwrap() {
            Some(short) if block <= short && short < block + count as u64 => (short - block) as usize,
            _ => count,
        };
        let at = block as usize * BLOCK_SIZE;
        bytes[..copied * BLOCK_SIZE].copy_from_slice(&self.bytes.lock().unwrap()[at..at + copied * BLOCK_SIZE]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * BLOCK_SIZE;
        self.bytes.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { self.blocks }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

pub(super) fn at(tick: i64) -> Time { Time { seconds: tick, nanos: 3 } }
pub(super) fn superblock(tag: u8) -> Superblock {
    Superblock { fs_uuid: [tag; 16], generation: 1, slot: 1, total_blocks: DISK_BLOCKS,
        global_reserve: 1024, next_root_id: 2, ..Superblock::default() }
}
/// Bytes of chunk `chunk` of a file tagged `tag`, distinct per page.
fn pattern(tag: u8, chunk: usize, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i / 7 + (i / BLOCK_SIZE) * 13 + chunk * 101 + usize::from(tag) * 31) as u8).collect()
}
fn commit<'d>(files: &mut Files<'d, DeviceStore<'d>>, disk: &'d Disk, committer: &mut Committer) -> Superblock {
    let sb = files.fsync(disk, committer).unwrap();
    *files = Files::new(DeviceStore(disk), &sb, 1, true).unwrap();
    sb
}

/// A committed image whose file `f` is written as `chunks` of (page offset,
/// pages), each its own extent: one block of file `g` follows each chunk on
/// the device, so no two of `f`'s extents are adjacent there. Returns `f`'s
/// inode, its extents and its bytes.
pub(super) fn layout(disk: &Disk, tag: u8, chunks: &[(usize, usize)]) -> (u64, Vec<(Key, Extent)>, Vec<u8>) {
    let sb = superblock(tag);
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(disk), &sb).unwrap();
    let f = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    let g = files.create(ROOT_DIR, b"g", 0o100644, at(1)).unwrap();
    let mut shadow = Vec::new();
    let mut durable = sb;
    for (chunk, &(page, pages)) in chunks.iter().enumerate() {
        let bytes = pattern(tag, chunk, pages * BLOCK_SIZE);
        let offset = page * BLOCK_SIZE;
        files.write(disk, f, offset as u64, &bytes, at(2)).unwrap();
        files.write(disk, g, (chunk * BLOCK_SIZE) as u64, &bytes[..BLOCK_SIZE], at(2)).unwrap();
        if shadow.len() < offset + bytes.len() {
            shadow.resize(offset + bytes.len(), 0);
        }
        shadow[offset..offset + bytes.len()].copy_from_slice(&bytes);
        durable = commit(&mut files, disk, &mut committer);
    }
    drop(files);
    let extents = Files::new(DeviceStore(disk), &durable, 1, false).unwrap().extents(f).unwrap();
    (f, extents, shadow)
}
pub(super) fn observer(disk: &Arc<Disk>, id: usize) -> Arc<Fs> {
    BreenFs::mount(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}
/// The device blocks of `extents`.
pub(super) fn data_blocks(extents: &[(Key, Extent)]) -> BTreeSet<u64> {
    extents.iter()
        .flat_map(|(_, e)| (0..u64::from(e.num_blocks)).map(|i| e.phys_start + u64::from(e.extent_offset) + i))
        .collect()
}
/// The requests a population of the whole file needs: one per maximal run of
/// blocks adjacent both in the file and on the device, split at RUN_BLOCKS
/// and where a fill window of `readahead_max` pages from page 0 ends, since
/// population fills each window before it claims the next (E3-5, 8.1).
pub(super) fn expected_requests(extents: &[(Key, Extent)]) -> usize {
    let bs = BLOCK_SIZE as u64;
    let window = u64::from(crate::memory::file_map::readahead_max());
    let mut requests = 0;
    let mut run: Option<(u64, u64, usize)> = None;
    for (k, e) in extents {
        for i in 0..u64::from(e.num_blocks) {
            let (logical, phys) = (k.offset / bs + i, e.phys_start + u64::from(e.extent_offset) + i);
            run = match run {
                Some((l, p, len)) if logical == l + 1 && phys == p + 1 && len < RUN_BLOCKS && logical % window != 0 => {
                    Some((logical, phys, len + 1))
                }
                _ => { requests += 1; Some((logical, phys, 1)) }
            };
        }
    }
    requests
}
/// Populate `node`'s first `length` bytes, bind them and read them back
/// through the binding.
pub(super) fn map_bytes(node: &Arc<VNode>, length: u64) -> Result<Vec<u8>, i32> {
    let population = populate(node, 0, length.div_ceil(BLOCK_SIZE as u64)).map_err(|error| error.errno())?;
    let binding = bind_populated(node.clone(), &*population, length);
    Ok((0..length).map(|offset| binding.load(offset).unwrap()).collect())
}

/// Population of a 1,000-page file of four extents issues one device
/// request per run of blocks adjacent in the file and on the device, each at
/// most RUN_BLOCKS and within one of population's fill windows (E3-5), and
/// leaves no data entry in the block cache. Red on the
/// old tree on both counts: population read 16-page windows from the file's
/// start through the block cache, splitting the runs that cross a window.
#[test]
fn population_reads_each_run_once_and_leaves_no_data_in_the_block_cache() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x34, &[(0, 250), (250, 250), (500, 250), (750, 250)]);
    assert_eq!(extents.len(), 4, "the fixture needs four extents");
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_404_001);
    let node = fs.open(ino).unwrap();
    disk.take_reads();
    let mapped = map_bytes(&node, shadow.len() as u64).unwrap();
    let data: Vec<_> = disk.take_reads().into_iter().filter(|(block, _)| blocks.contains(block)).collect();
    assert!(mapped == shadow, "population bytes differ from the writes");
    assert!(data.iter().all(|&(_, count)| count <= RUN_BLOCKS), "a request exceeded RUN_BLOCKS: {data:?}");
    assert_eq!(data.len(), expected_requests(&extents), "1000 pages in 4 extents: requests {data:?}");
    let buffers = fs.inner.cache.buffers();
    let cached = blocks.iter().filter(|&&block| buffers.status(&*fs.inner.data, block).is_some()).count();
    assert_eq!(cached, 0, "population left {cached} file blocks in the block cache");
}

/// A read-only fill reads its tail, adopts a commit that makes the tail a
/// hole, then loses the generation pin before it can fetch that pass's cold
/// run. The next publication names the original tail again: its pass must
/// read the tail from the device again, not reuse the run the hole pass
/// zeroed. Its first pass reads the tail from the device, since the block
/// cache keeps no BreenFS file data after E3-10 (docs/plans/e3-page-cache.md
/// 14). It guards 227120f1c, whose drop of unreached runs in Fills::restart
/// it needs: with that line removed at the #3392 review's head it is red,
/// "the retry reused bytes zeroed by the hole pass". It passes on 75bcc40e3,
/// which has that fix.
#[test]
fn a_read_only_fill_refetches_a_run_overwritten_before_a_pin_retry() {
    use super::super::{btree, txn::Transaction};

    struct PublishDuringFill<'a> {
        fill: FillOp<'a>,
        disk: &'a Disk,
        before_hole: Option<Superblock>,
        saved_root: u64,
        restored: Option<(Superblock, Held)>,
        abandoned: Option<u64>,
    }

    impl PassOp<YieldWait> for PublishDuringFill<'_> {
        type Output = ();

        fn pass(&mut self, fs: &Fs, state: &mut MountState<YieldWait>) -> Result<(), Errno> {
            self.fill.pass(fs, state)?;
            if self.restored.as_ref().is_some_and(|(sb, _)| state.durable.generation + 1 == sb.generation) {
                assert_eq!(self.fill.pages.outcome(3), FillPage::Hole);
                assert!(self.fill.pages.page_mut(3).iter().all(|&byte| byte == 0));
                let [new] = self.fill.fills.runs.wanted.as_slice() else {
                    panic!("the hole pass must need one data run before it can return");
                };
                self.abandoned = Some(new.phys);
                let (sb, held) = self.restored.take().unwrap();
                // The final generation's metadata is already available to the
                // pass, so fetching metadata cannot mask the skipped cleanup.
                assert!(fs.inner.decoded.end_pass().0.is_empty());
                fs.inner.decoded.begin_pass(held);
                *fs.inner.mounted_root.device.published.lock() = Some(sb);
            }
            Ok(())
        }

        fn wants_data(&self) -> bool {
            <FillOp<'_> as PassOp<YieldWait>>::wants_data(&self.fill)
        }

        fn fetch_data(&mut self, fs: &Fs) -> Result<(), Errno> {
            let wanted = self.wants_data();
            self.fill.fetch_data(fs)?;
            if !wanted {
                return Ok(());
            }
            let Some(before) = self.before_hole.take() else { return Ok(()) };
            let bs = BLOCK_SIZE as u64;
            let store = DeviceStore(self.disk);
            let mut committer = Committer::new(before.clone());
            let mut files = Files::new(DeviceStore(self.disk), &before, 1, true).unwrap();
            files.truncate(self.disk, self.fill.ino, bs, at(3)).unwrap();
            files.write(self.disk, self.fill.ino, 2 * bs, &[b'N'; BLOCK_SIZE], at(3)).unwrap();
            files.truncate(self.disk, self.fill.ino, 4 * bs, at(3)).unwrap();
            let hole = files.fsync(self.disk, &mut committer).unwrap();
            *fs.inner.mounted_root.device.published.lock() = Some(hole.clone());

            // Commit the saved tree as the next publication. The snapshot
            // keeps the original extent and its REF alive across the hole.
            let mut root = ops::persisted_root(&store, &hole, 1).unwrap();
            let restored = ops::persisted_root(&store, &hole, self.saved_root).unwrap().root;
            let mut txn = Transaction::new(&store, hole.space_root, hole.generation + 1).unwrap();
            txn.increment(restored.addr, 4).unwrap();
            txn.release(root.root.addr, 4, true).unwrap();
            root.root = restored;
            txn.update_root(1, root).unwrap();
            let sb = committer.commit(self.disk, &mut txn, &BTreeMap::new()).unwrap();
            let mut held = Held::default();
            for ptr in [sb.space_root, restored] {
                assert_eq!(ptr.level, 0, "the fixture requires leaf roots");
                let bytes = store.read_at(ptr.addr, format::NODE_SIZE).unwrap();
                let node = btree::decode_verified_node::<true>(&bytes, ptr).unwrap();
                held.hold(ptr, node).unwrap();
                held.hold_raw(ptr.addr, sb.generation, bytes).unwrap();
            }
            self.restored = Some((sb, held));
            Ok(())
        }
    }

    let disk = Arc::new(Disk::new());
    let bs = BLOCK_SIZE as u64;
    let template = superblock(0x40);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &template).unwrap();
    let ino = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    files.write(disk.as_ref(), ino, 0, &[b'A'; BLOCK_SIZE], at(2)).unwrap();
    files.write(disk.as_ref(), ino, 3 * bs, &[b'R'; BLOCK_SIZE], at(2)).unwrap();
    let saved_root = files.snapshot(b"saved", true).unwrap();
    let first = files.fsync(disk.as_ref(), &mut Committer::format(template)).unwrap();
    let extents = Files::new(DeviceStore(disk.as_ref()), &first, 1, false).unwrap().extents(ino).unwrap();
    let phys = |n: usize| extents[n].1.phys_start + u64::from(extents[n].1.extent_offset);
    let (cold, tail) = (phys(0), phys(1));

    let fs = observer(&disk, 3_405_003);
    disk.take_reads();

    let mut batch = FillBatch::new(0, 4 * bs, 4).unwrap();
    let mut bounce = Vec::new();
    let mut op = PublishDuringFill {
        fill: FillOp { ino, view: None, pages: &mut batch, bounce: &mut bounce, fills: FrameFills::default() },
        disk: &disk,
        before_hole: Some(first),
        saved_root,
        restored: None,
        abandoned: None,
    };
    fs.passes(&mut op).unwrap();
    let abandoned = op.abandoned.expect("the hole pass did not lose its pin");
    assert_eq!(batch.outcome(3), FillPage::Data);
    assert!(batch.page_mut(3).iter().all(|&byte| byte == b'R'), "the retry reused bytes zeroed by the hole pass");
    let requests: Vec<_> = disk.take_reads().into_iter()
        .filter(|&(block, _)| [cold, tail, abandoned].contains(&block)).collect();
    assert_eq!(requests, [(cold, 1), (tail, 1), (tail, 1)], "the abandoned run was read, or the tail was not read again");
}

/// A read-only read records a cold run, then loses the pin to a newer
/// publication that truncated the file to a hole and whose metadata the
/// mount has not read. The pass that opens that publication stops for its
/// metadata before the read runs, so the first pass's run is abandoned: the
/// fetch must not read it under the newer pin. The obsolete block fails, so
/// reading it turns the new view's hole into EIO. Red on 998cee6d.
#[test]
fn a_read_only_read_does_not_fetch_a_run_abandoned_for_cold_metadata() {
    struct PublishCold<'a> {
        read: ReadOp<'a>,
        disk: &'a Disk,
        before: Option<Superblock>,
        abandoned: Option<u64>,
    }

    impl PassOp<YieldWait> for PublishCold<'_> {
        type Output = usize;

        fn pass(&mut self, fs: &Fs, state: &mut MountState<YieldWait>) -> Result<usize, Errno> {
            let read = self.read.pass(fs, state)?;
            let Some(before) = self.before.take() else { return Ok(read) };
            let [run] = self.read.fills.wanted.as_slice() else {
                panic!("the first pass must need one data run");
            };
            let phys = run.phys;
            self.abandoned = Some(phys);
            // A writer truncates the file to a hole and publishes. The
            // fixture writes the new trees straight to the disk, bypassing
            // the mount's caches, so the next pass must read them.
            let bs = BLOCK_SIZE as u64;
            let mut committer = Committer::new(before.clone());
            let mut files = Files::new(DeviceStore(self.disk), &before, 1, true).unwrap();
            files.truncate(self.disk, self.read.ino, 0, at(3)).unwrap();
            files.truncate(self.disk, self.read.ino, bs, at(3)).unwrap();
            let sb = files.fsync(self.disk, &mut committer).unwrap();
            *fs.inner.mounted_root.device.published.lock() = Some(sb);
            *self.disk.fail.lock().unwrap() = Some((phys, BlockError::IoError));
            Ok(read)
        }

        fn wants_data(&self) -> bool {
            <ReadOp<'_> as PassOp<YieldWait>>::wants_data(&self.read)
        }

        fn fetch_data(&mut self, fs: &Fs) -> Result<(), Errno> {
            self.read.fetch_data(fs)
        }
    }

    let disk = Arc::new(Disk::new());
    let template = superblock(0x41);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &template).unwrap();
    let ino = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    files.write(disk.as_ref(), ino, 0, &[b'A'; BLOCK_SIZE], at(2)).unwrap();
    let first = files.fsync(disk.as_ref(), &mut Committer::format(template)).unwrap();

    let fs = observer(&disk, 3_405_004);
    // The file stays open across the passes, as a reader's descriptor holds it.
    let _open = fs.open(ino).unwrap();
    disk.take_reads();
    let mut buf = [0xee; BLOCK_SIZE];
    let mut op = PublishCold {
        read: ReadOp { ino, off: 0, buf: &mut buf, fills: Fills::default() },
        disk: &disk,
        before: Some(first),
        abandoned: None,
    };
    let result = fs.passes(&mut op);
    let abandoned = op.abandoned.expect("the first pass did not defer its run");
    let requests: Vec<_> = disk.take_reads().into_iter().filter(|&(block, _)| block == abandoned).collect();
    assert_eq!(requests, [], "the fetch read a run no pass of the newer view wanted");
    assert_eq!(result, Ok(BLOCK_SIZE));
    assert!(buf.iter().all(|&byte| byte == 0), "the newer view's hole did not read as zeros");
}

/// A sparse file's fill reports its hole pages as Hole and reads no device
/// block for them: pages 0-1 and 6 are data and 2-5 are a hole. Red on the
/// old tree, whose fill reported the hole pages as Data.
#[test]
fn a_sparse_files_hole_pages_fill_as_holes_without_a_device_read() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x35, &[(0, 2), (6, 1)]);
    let fs = observer(&disk, 3_404_002);
    let node = fs.open(ino).unwrap();
    let size = shadow.len() as u64;
    assert_eq!(size, 7 * BLOCK_SIZE as u64);
    let io = fs.mapping_io(&node).unwrap();
    let mut batch = FillBatch::new(0, size, 7).unwrap();
    disk.take_reads();
    node.filesystem.fill(&node, &*io, &mut batch).unwrap();
    let blocks = data_blocks(&extents);
    let reads = disk.take_reads();
    let outcomes: Vec<_> = (0..7).map(|n| batch.outcome(n)).collect();
    use FillPage::{Data, Hole};
    assert_eq!(outcomes, [Data, Data, Hole, Hole, Hole, Hole, Data]);
    assert_eq!(reads.iter().filter(|(block, _)| blocks.contains(block)).count(), 2, "requests {reads:?}");
    for n in [0, 1, 6] {
        assert!(batch.page_mut(n)[..] == shadow[n * BLOCK_SIZE..(n + 1) * BLOCK_SIZE], "page {n}");
    }
}

/// A run that fails, by its CRC or by a device that stops short of its end,
/// makes exactly that run's pages Error(EIO); the runs around it are Data.
/// Population of the file then fails with EIO and leaves no page cached, so
/// no mapping sees the unread bytes as 00. Red on the old tree, where the
/// failed run failed the whole fill.
#[test]
fn a_failed_run_fails_only_its_own_pages() {
    for (case, id) in [("crc", 3_404_003), ("short", 3_404_004)] {
        let disk = Arc::new(Disk::new());
        let (ino, extents, shadow) = layout(&disk, 0x36, &[(0, 8), (8, 8), (16, 8)]);
        assert_eq!(extents.len(), 3, "{case}: the fixture needs three extents");
        let bad = extents[1].1.phys_start + u64::from(extents[1].1.extent_offset) + 3;
        match case {
            "crc" => disk.bytes.lock().unwrap()[bad as usize * BLOCK_SIZE + 17] ^= 0x40,
            _ => *disk.short.lock().unwrap() = Some(bad),
        }
        let fs = observer(&disk, id);
        let node = fs.open(ino).unwrap();
        let io = fs.mapping_io(&node).unwrap();
        let mut batch = FillBatch::new(0, shadow.len() as u64, 24).unwrap();
        node.filesystem.fill(&node, &*io, &mut batch).unwrap_or_else(|error| panic!("{case}: the fill failed whole: {error:?}"));
        for n in 0..24 {
            let want = if (8..16).contains(&n) { FillPage::Error(Errno(EIO)) } else { FillPage::Data };
            assert_eq!(batch.outcome(n), want, "{case}: page {n}");
            if want == FillPage::Data {
                assert!(batch.page_mut(n)[..] == shadow[n * BLOCK_SIZE..(n + 1) * BLOCK_SIZE], "{case}: page {n}");
            }
        }
        drop(io);
        assert_eq!(map_bytes(&node, shadow.len() as u64).err(), Some(EIO), "{case}: population");
        assert_eq!(node.map.cache_counts(), (0, 0, 0), "{case}: a failed population cached pages");
    }
}

/// Two fills of different files on one mount, as a fixed interleaving: fill
/// A checks its first run and pauses before its first copy into a frame,
/// then fill B starts. A copies a run it read with the mount lock released
/// (E2 design 7.2), so B runs there; where A's thread holds a MountLock
/// guard at that point, B would wait for it, and runs after. Either way each mapping
/// holds its own file's bytes: B did not reuse the bytes A was copying.
/// The old tree staged each call's reads in a buffer of its own, so this
/// guards the ownership the bounce pool keeps and is not red there.
#[test]
fn two_fills_on_one_mount_never_share_a_bounce_buffer() {
    let disk = Arc::new(Disk::new());
    let sb = superblock(0x37);
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let (a_bytes, b_bytes) = (pattern(0x37, 0, 32 * BLOCK_SIZE), pattern(0x38, 1, 32 * BLOCK_SIZE));
    let a = files.create(ROOT_DIR, b"a", 0o100644, at(1)).unwrap();
    files.write(disk.as_ref(), a, 0, &a_bytes, at(2)).unwrap();
    commit(&mut files, disk.as_ref(), &mut committer);
    let b = files.create(ROOT_DIR, b"b", 0o100644, at(1)).unwrap();
    files.write(disk.as_ref(), b, 0, &b_bytes, at(2)).unwrap();
    commit(&mut files, disk.as_ref(), &mut committer);
    drop(files);
    let fs = observer(&disk, 3_404_005);
    let (node_a, node_b) = (fs.open(a).unwrap(), fs.open(b).unwrap());
    let early: Rc<RefCell<Option<Vec<u8>>>> = Rc::new(RefCell::new(None));
    let (paused, waited) = (Rc::new(RefCell::new(false)), Rc::new(RefCell::new(false)));
    let (other, seen, pause, wait) = (node_b.clone(), early.clone(), paused.clone(), waited.clone());
    let length = b_bytes.len() as u64;
    fill_window::on_copy(Some(Box::new(move |_| {
        if pause.replace(true) {
            return;
        }
        if super::super::mount_lock::held_by_current_thread() != 0 {
            *wait.borrow_mut() = true;
        } else {
            *seen.borrow_mut() = Some(map_bytes(&other, length).unwrap());
        }
    })));
    let mapped_a = map_bytes(&node_a, a_bytes.len() as u64);
    fill_window::on_copy(None);
    assert!(*paused.borrow(), "fill A made no copy into a frame");
    let mapped_b = match early.borrow_mut().take() {
        Some(bytes) => bytes,
        None => {
            assert!(*waited.borrow(), "fill B neither ran nor waited");
            map_bytes(&node_b, length).unwrap()
        }
    };
    assert!(mapped_a.unwrap() == a_bytes, "file A's mapping holds other bytes");
    assert!(mapped_b == b_bytes, "file B's mapping holds other bytes");
}

/// An image whose root holds `f`: `pages` pages of `byte`, mounted writable.
pub(super) fn writable(tag: u8, id: usize, pages: usize, byte: u8) -> (Arc<Fs>, Arc<VNode>) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(tag);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let f = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    files.write(disk.as_ref(), f, 0, &vec![byte; pages * BLOCK_SIZE], at(2)).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let node = fs.open(f).unwrap();
    (fs, node)
}
pub(super) fn write_at(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).unwrap().bytes, bytes.len());
}
pub(super) fn read_all(fs: &Fs, node: &VNode, length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    assert_eq!(fs.read(node, 0, &mut bytes).unwrap(), length);
    bytes
}

/// DEV-29(3) 0.1's second interleaving, through the production fill: the
/// fill of pages 0-3 returns, then a BreenFS write changes page 0 before the
/// population merges. The fault on page 0 and a `read` both return the
/// write's bytes, and exactly one filled page is discarded. Today's mark
/// already holds this on the old tree (the merge drops the marked page and
/// fills it again), so this is not red there: it guards that the fill keeps
/// the mark.
#[test]
fn a_write_between_a_fill_and_its_merge_reaches_the_mapping() {
    let (fs, node) = writable(0x39, 3_404_006, 4, b'A');
    let (writer, file, mut pending) = (fs.clone(), node.clone(), true);
    fill_window::on_filled(Some(Box::new(move |_| {
        if core::mem::take(&mut pending) {
            write_at(&writer, &file, 0, &[b'N'; BLOCK_SIZE]);
        }
    })));
    let before = fill_window::discarded();
    let mapped = map_bytes(&node, 4 * BLOCK_SIZE as u64);
    fill_window::on_filled(None);
    let mut expected = vec![b'A'; 4 * BLOCK_SIZE];
    expected[..BLOCK_SIZE].fill(b'N');
    assert!(mapped.unwrap() == expected, "the mapping kept the fill's stale page 0");
    assert!(read_all(&fs, &node, 4 * BLOCK_SIZE) == expected, "read returned a stale page 0");
    assert_eq!(fill_window::discarded() - before, 1, "discarded filled pages");
}

/// Publish the open generation and run `during` once on this thread at its
/// first preemption point after the freeze with the mount exclusion free:
/// the frozen generation's pages are not drained yet (frozen_review.rs).
pub(super) fn during_publication<T: 'static>(fs: &Fs, during: impl FnOnce() -> T + 'static) -> T {
    let generation = fs.inner.state.lock().durable.generation + 1;
    let lock_id = &fs.inner.state as *const _ as usize;
    let result = Rc::new(RefCell::new(None));
    let (output, mut during, mut armed, mut held) = (result.clone(), Some(during), false, false);
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => held = true,
        Event::Release(id) if id == lock_id => held = false,
        Event::Phase { op: "commit", phase: "publication", begin: true } => armed = true,
        Event::Point if armed && !held => {
            if let Some(run) = during.take() { *output.borrow_mut() = Some(run()); }
        }
        _ => (),
    })));
    let published = fs.commit_generation_up_to(0, generation, true);
    context::observer(None);
    assert_eq!(published, Ok(true), "the commit did not publish");
    let value = result.borrow_mut().take();
    value.expect("the commit reached no free preemption point after its freeze")
}

/// Before E3-8 a fill reads BreenFS's dirty layers first (6.2): page 0 is
/// written and frozen in G, page 1 is written in G+1, and both are mapped
/// and read before G's drain. The extents still hold the older bytes, so
/// this is red only against an extents-only fill; the old tree read the
/// layers through `read`, so it is not red there.
#[test]
fn population_maps_written_and_frozen_pages_before_the_drain() {
    let (fs, node) = writable(0x3a, 3_404_007, 2, b'A');
    write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]);
    let (live, file) = (fs.clone(), node.clone());
    let (mapped, read) = during_publication(&fs, move || {
        write_at(&live, &file, BLOCK_SIZE as u64, &[b'P'; BLOCK_SIZE]);
        let mapped = map_bytes(&file, 2 * BLOCK_SIZE as u64).unwrap();
        (mapped, read_all(&live, &file, 2 * BLOCK_SIZE))
    });
    let mut expected = vec![b'N'; 2 * BLOCK_SIZE];
    expected[BLOCK_SIZE..].fill(b'P');
    assert!(mapped == expected, "the mapping missed the frozen or the open generation's page");
    assert!(read == expected, "read missed the frozen or the open generation's page");
}

/// A committed image whose root holds `f`: page `n` of byte `b` for each
/// `(n, b)` of `data`, in increasing page order, and holes between them.
pub(super) fn sparse_image(tag: u8, data: &[(usize, u8)]) -> (Arc<Disk>, u64) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(tag);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let f = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    for &(page, byte) in data {
        files.write(disk.as_ref(), f, (page * BLOCK_SIZE) as u64, &vec![byte; BLOCK_SIZE], at(2)).unwrap();
    }
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    (disk, f)
}
/// The first byte offset where `got` differs from `want`.
fn first_difference<T: PartialEq>(got: &[T], want: &[T]) -> Option<usize> {
    got.iter().zip(want).position(|(a, b)| a != b).or((got.len() != want.len()).then_some(got.len().min(want.len())))
}

/// The fill of a sparse file's pages 0-3 reports pages 1-2 as Holes. A write
/// to page 1 then takes the exclusion, and the population merges between its
/// `prepare_write` and its `commit_write` (a fixed interleaving on two
/// threads). The mapping holds the write's page 1. Red on the old tree:
/// `prepare_write` gives frames only to the Holes it knows, the merge added
/// page 1's Hole after it, and `commit_write` dropped that Hole with no
/// frame to copy into, so the bound page was absent and its access SIGBUS.
#[test]
fn a_hole_merged_while_a_write_is_prepared_keeps_the_writes_bytes() {
    use std::{sync::mpsc::channel, thread, time::{Duration, Instant}};
    let (disk, ino) = sparse_image(0x3b, &[(0, b'A'), (3, b'A')]);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 3_404_008, 1).unwrap();
    let node = fs.open(ino).unwrap();
    let length = 4 * BLOCK_SIZE as u64;
    let (filled_tx, filled) = channel::<()>();
    let (go_tx, go) = channel::<()>();
    let (merged_tx, merged) = channel::<()>();
    let (written_tx, written) = channel::<()>();
    let mapper = {
        let node = node.clone();
        thread::spawn(move || {
            let mut pending = true;
            fill_window::on_filled(Some(Box::new(move |_| {
                if core::mem::take(&mut pending) {
                    filled_tx.send(()).unwrap();
                    go.recv().unwrap();
                }
            })));
            let population = populate(&node, 0, 4);
            let _ = merged_tx.send(());
            written.recv().unwrap();
            fill_window::on_filled(None);
            let population = population.map_err(|error| error.errno())?;
            let binding = bind_populated(node.clone(), &*population, length);
            Ok::<_, i32>((0..length).map(|offset| binding.load(offset)).collect::<Vec<_>>())
        })
    };
    filled.recv().unwrap();
    let (state, parks, mut pending) = (fs.clone(), fs.inner.state.parks(), true);
    fill_window::on_commit(Some(Box::new(move |_| {
        if core::mem::take(&mut pending) {
            go_tx.send(()).unwrap();
            // The population merges now, or waits on this write's exclusion
            // to fill again.
            let limit = Instant::now() + Duration::from_secs(10);
            while merged.try_recv().is_err() && state.inner.state.parks() == parks {
                assert!(Instant::now() < limit, "the population neither merged nor waited");
                thread::sleep(Duration::from_millis(1));
            }
        }
    })));
    write_at(&fs, &node, BLOCK_SIZE as u64, &[b'N'; BLOCK_SIZE]);
    fill_window::on_commit(None);
    written_tx.send(()).unwrap();
    let loads = mapper.join().unwrap().expect("population failed");
    let want: Vec<_> = [b'A', b'N', 0, b'A'].iter()
        .flat_map(|&byte| (0..BLOCK_SIZE).map(move |_| Ok(byte))).collect();
    let at = first_difference(&loads, &want);
    assert!(at.is_none(), "the mapping differs at byte {at:?}: {:?}", at.map(|at| &loads[at]));
}

/// A read-only observer's population fills pages 0-2 of generation G (page 1
/// a hole). Before it merges, the writer mount overwrites page 0, writes into
/// page 1 and commits G+1, and a `read` on the observer adopts G+1. The
/// observer's mapping then holds G+1's bytes. Red on the old tree: adoption
/// changed the observer's view without marking its claims, so the merge
/// published G's page 0 and page 1's Hole.
#[test]
fn an_observer_that_adopts_a_generation_during_a_fill_maps_the_new_bytes() {
    let (disk, ino) = sparse_image(0x3c, &[(0, b'A'), (2, b'A')]);
    let writer = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_404_009, 1).unwrap();
    let written = writer.open(ino).unwrap();
    let fs = observer(&disk, 3_404_010);
    let node = fs.open(ino).unwrap();
    let (live, file, mut pending) = (fs.clone(), node.clone(), true);
    fill_window::on_filled(Some(Box::new(move |_| {
        if core::mem::take(&mut pending) {
            write_at(&writer, &written, 0, &[b'B'; 2 * BLOCK_SIZE]);
            writer.fsync(&written, false).unwrap();
            let mut byte = [0; 1];
            assert_eq!(live.read(&file, 0, &mut byte), Ok(1));
            assert_eq!(byte[0], b'B', "the observer's read did not adopt the new generation");
        }
    })));
    let mapped = map_bytes(&node, 3 * BLOCK_SIZE as u64);
    fill_window::on_filled(None);
    let mut want = vec![b'B'; 3 * BLOCK_SIZE];
    want[2 * BLOCK_SIZE..].fill(b'A');
    let mapped = mapped.expect("population failed");
    let at = first_difference(&mapped, &want);
    assert!(at.is_none(), "the mapping differs at byte {at:?}: {:?}", at.map(|at| mapped[at]));
}

/// A fill of three 8-page runs where the first run's device read is refused
/// (EAGAIN) and the third run fails its CRC (EIO). Before the merge a write
/// replaces the first run's pages, which marks only them. The population
/// fails with the third run's EIO, the failure no change explains. Red on
/// the old tree, which kept only the lowest failed page's errno and returned
/// the discarded first run's EAGAIN.
#[test]
fn population_fails_with_the_errno_of_a_run_no_write_marked() {
    use crate::block::read_failure::AhciReadError;
    let disk = Arc::new(Disk::new());
    let (ino, extents, _) = layout(&disk, 0x3d, &[(0, 8), (8, 8), (16, 8)]);
    assert_eq!(extents.len(), 3, "the fixture needs three extents");
    let block = |run: usize, n: u64| extents[run].1.phys_start + u64::from(extents[run].1.extent_offset) + n;
    *disk.fail.lock().unwrap() = Some((block(0, 2), BlockError::AhciRead(AhciReadError::WaitPublication)));
    disk.bytes.lock().unwrap()[block(2, 5) as usize * BLOCK_SIZE + 9] ^= 0x10;
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 3_404_011, 1).unwrap();
    let node = fs.open(ino).unwrap();
    let (writer, file, mut pending) = (fs.clone(), node.clone(), true);
    fill_window::on_filled(Some(Box::new(move |_| {
        if core::mem::take(&mut pending) {
            write_at(&writer, &file, 0, &[b'N'; 8 * BLOCK_SIZE]);
        }
    })));
    let result = map_bytes(&node, 24 * BLOCK_SIZE as u64);
    fill_window::on_filled(None);
    assert_eq!(result.err(), Some(EIO), "population's errno");
}

/// A second population of a sparse range the first one holds hands no
/// page to a fill: its Holes are known, so it takes no temporary frame for
/// them. Red on the old tree, which treated each known Hole as absent and
/// filled the 8 hole pages again, a frame each.
#[test]
fn a_second_population_of_known_holes_fills_no_page() {
    let disk = Arc::new(Disk::new());
    let (ino, _, shadow) = layout(&disk, 0x3e, &[(0, 1), (9, 1)]);
    let fs = observer(&disk, 3_404_012);
    let node = fs.open(ino).unwrap();
    let first = populate(&node, 0, 10).unwrap_or_else(|error| panic!("first population: {:?}", error.errno()));
    let before = fill_window::batch_pages();
    let mapped = map_bytes(&node, shadow.len() as u64).expect("second population failed");
    assert_eq!(fill_window::batch_pages() - before, 0, "pages the second population filled");
    assert!(mapped == shadow, "the second mapping differs from the file");
    drop(first);
}

/// An observer's population records page 1 of generation G as a Hole and
/// ends; the writer then writes page 1 and commits G+1, and a read on the
/// observer adopts it. A new population of the observer maps G+1's page 1.
/// The old tree filled known Holes again, so this is not red there; it
/// guards that population, which no longer fills a known Hole, does not
/// keep one an adoption made stale.
#[test]
fn an_observer_population_after_an_adoption_maps_a_former_holes_new_bytes() {
    let (disk, ino) = sparse_image(0x3f, &[(0, b'A'), (2, b'A')]);
    let writer = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_404_013, 1).unwrap();
    let written = writer.open(ino).unwrap();
    let fs = observer(&disk, 3_404_014);
    let node = fs.open(ino).unwrap();
    let length = 3 * BLOCK_SIZE as u64;
    drop(populate(&node, 0, 3).unwrap_or_else(|error| panic!("first population: {:?}", error.errno())));
    write_at(&writer, &written, BLOCK_SIZE as u64, &[b'B'; BLOCK_SIZE]);
    writer.fsync(&written, false).unwrap();
    let mut byte = [0; 1];
    assert_eq!(fs.read(&node, BLOCK_SIZE as u64, &mut byte), Ok(1));
    assert_eq!(byte[0], b'B', "the observer's read did not adopt the new generation");
    let mapped = map_bytes(&node, length).expect("population failed");
    let mut want = vec![b'A'; 3 * BLOCK_SIZE];
    want[BLOCK_SIZE..2 * BLOCK_SIZE].fill(b'B');
    let at = first_difference(&mapped, &want);
    assert!(at.is_none(), "the mapping differs at byte {at:?}: {:?}", at.map(|at| mapped[at]));
}

/// E3-11, review of #3406: a fault on a readable page fills it even when a
/// later page of its 16-page cluster cannot be read. One extent holds the
/// 32-page file and the device fails page 20's block, so a fill of the
/// cluster [16, 32) fails in the device request that covers it. The faults on
/// pages 16 and 17 map their own bytes; the fault on page 20 is SIGBUS. Red
/// on the old tree, whose retry kept the later neighbours: page 16's fault
/// did not retry and page 17's retried [17, 32), both SIGBUS.
#[test]
fn a_fault_fills_its_page_when_a_later_neighbour_cannot_be_read() {
    use crate::memory::file_map::{populate_for_mmap, HostFault, HostTable, Protection, FAULT_VA};
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, 0x41, &[(0, 32)]);
    assert_eq!(extents.len(), 1, "the fixture needs one extent");
    let bad = extents[0].1.phys_start + u64::from(extents[0].1.extent_offset) + 20;
    let fs = observer(&disk, 3_406_001);
    let node = fs.open(ino).unwrap();
    let length = bytes.len() as u64;
    let Ok(population) = populate_for_mmap(&node, 0, 32, None, false) else { panic!("population failed") };
    let binding = bind_populated(node.clone(), &*population, length);
    drop(population);
    disk.fail_at(Some((bad, BlockError::IoError)));
    let read_only = Protection::from_bits_truncate(1);
    let mut table = HostTable::default();
    for page in [16u64, 17] {
        let offset = page * BLOCK_SIZE as u64;
        assert!(binding.fault(&mut table, offset, read_only, 32).is_ok(), "page {page} was SIGBUS");
        let (frame, _) = table.entries[&(FAULT_VA + offset)];
        // SAFETY: a host frame of the cache, which the binding keeps.
        let mapped = unsafe { core::slice::from_raw_parts(frame.0 as *const u8, BLOCK_SIZE) };
        let at = offset as usize;
        assert!(mapped == &bytes[at..at + BLOCK_SIZE], "page {page} mapped other bytes than the file's");
    }
    assert_eq!(binding.fault(&mut table, 20 * BLOCK_SIZE as u64, read_only, 32), Err(HostFault::Sigbus));
    disk.fail_at(None);
}

/// A fault's fill for which the filesystem finds no memory ends out of memory,
/// so the fault waits for `swapd` (`AddressSpaceCore::resolve_fault_then`),
/// and not SIGBUS (the review of #4674). First, another fill has the mount's
/// bounce buffer: it stops before its first copy into a frame, and the fault
/// finds no memory for a buffer of its own. Then the device has none for the
/// read, neither of the cluster nor of the page alone. With memory, the same
/// faults map the file's bytes. Red when a fill's ENOMEM is an I/O error.
#[test]
fn a_fill_the_filesystem_has_no_memory_for_ends_the_fault_out_of_memory() {
    use super::dirty_heap_bound::refuse_allocation;
    use crate::memory::file_map::{populate_for_mmap, HostBinding, HostFault, HostTable, Protection, FAULT_VA};
    let disk = Arc::new(Disk::new());
    // Page 32 is a cluster of its own, so its fault asks for one buffer.
    let (ino, extents, bytes) = layout(&disk, 0x42, &[(0, 33)]);
    let fs = observer(&disk, 3_406_002);
    let node = fs.open(ino).unwrap();
    let Ok(population) = populate_for_mmap(&node, 0, 33, None, false) else { panic!("population failed") };
    let binding = bind_populated(node.clone(), &*population, bytes.len() as u64);
    drop(population);
    let fault = |binding: &HostBinding, page: usize| {
        let mut table = HostTable::default();
        binding.fault(&mut table, (page * BLOCK_SIZE) as u64, Protection::from_bits_truncate(1), 33)?;
        let (frame, _) = table.entries[&(FAULT_VA + (page * BLOCK_SIZE) as u64)];
        // SAFETY: a host frame of the cache, which the binding keeps.
        Ok::<_, HostFault>(unsafe { core::slice::from_raw_parts(frame.0 as *const u8, BLOCK_SIZE) }.to_vec())
    };

    let beside: Rc<RefCell<Option<(Result<Vec<u8>, HostFault>, bool)>>> = Rc::default();
    let (seen, other) = (beside.clone(), binding.clone());
    fill_window::on_copy(Some(Box::new(move |_| {
        if seen.borrow().is_none() {
            assert_eq!(super::super::mount_lock::held_by_current_thread(), 0, "the fault would wait for the fill's lock");
            *seen.borrow_mut() = Some(refuse_allocation(crate::block::cache::RUN_BYTES, 1, || fault(&other, 32)));
        }
    })));
    let first = fault(&binding, 0);
    fill_window::on_copy(None);
    assert!(first.unwrap() == bytes[..BLOCK_SIZE], "the fill that had the buffer read other bytes");
    let (end, refused) = beside.borrow_mut().take().expect("the first fill made no copy into a frame");
    assert!(refused, "the fault asked for no buffer of its own");
    assert_eq!(end, Err(HostFault::OutOfMemory), "no memory for the buffer");
    assert!(fault(&binding, 32).unwrap() == bytes[32 * BLOCK_SIZE..], "page 32 once there is memory");

    let block = extents[0].1.phys_start + u64::from(extents[0].1.extent_offset) + 20;
    disk.fail_at(Some((block, BlockError::OutOfMemory)));
    assert_eq!(fault(&binding, 20), Err(HostFault::OutOfMemory), "no memory in the device");
    disk.fail_at(None);
    assert!(fault(&binding, 20).unwrap() == bytes[20 * BLOCK_SIZE..21 * BLOCK_SIZE], "page 20 once there is memory");
}
