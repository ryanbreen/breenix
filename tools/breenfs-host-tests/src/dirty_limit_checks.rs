//! E3-9 (docs/plans/e3-page-cache.md 11.4, 11.5, 11.5a and section 18): the
//! dirty limit relative to RAM, background freezes, and writers throttled
//! against writeback progress instead of committing inline.
//!
//! The host fixes the frames the limit is relative to (`fix_dirtyable`), so
//! `limit` is a fifth of them and `background` a tenth, and declares that a
//! thread of the check runs the mount's worker passes (`host_worker`), so a
//! throttled writer waits for them instead of standing in for the worker.
use super::*;
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;
use crate::memory::oom_score::Tried;
use alloc::vec;
use std::sync::{atomic::AtomicBool as HostFlag, Mutex as HostMutex};
use std::time::{Duration, Instant};

const ROOT_DIR: u64 = 2;
const BS: usize = BLOCK_SIZE;
const MIB: usize = 1024 * 1024;
type Fs = BreenFs<YieldWait>;

fn formatted(tag: u8, id: usize, blocks: u64) -> (Arc<Disk>, Arc<Fs>) {
    let disk = Arc::new(Disk::with_blocks(blocks));
    let sb = Superblock { total_blocks: blocks, ..superblock(tag) };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    (disk, fs)
}
fn create(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}
fn write_at(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).ok().map(|written| written.bytes), Some(bytes.len()));
}
fn append(fs: &Fs, node: &VNode, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Append, limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).ok().map(|written| written.bytes), Some(bytes.len()));
}
fn read_at(fs: &Fs, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; length];
    assert_eq!(fs.read(node, offset, &mut bytes).unwrap(), length);
    bytes
}
fn durable(fs: &Fs) -> u64 {
    fs.inner.state.lock().durable.generation
}
/// Each page carries its own index, so a lost or misplaced page is visible.
fn page_bytes(index: u64) -> Vec<u8> {
    let mut page = vec![(index % 251) as u8; BS];
    page[..8].copy_from_slice(&index.to_le_bytes());
    page
}
/// Wait until `done` holds, up to `seconds`.
fn until(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    done()
}

/// With RAM fixed in the model at 2048 MiB, a 1 GiB sequential write in
/// 1 MiB calls, then an fsync, makes at most 8 publications: the open
/// generation freezes at `background`, about 205 MiB here. A thread of the
/// check runs the worker's passes. Red on the old tree, whose writers asked
/// for a commit at 4 MiB of dirty data: at least 256 publications.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_limit_checks.rs a_gib_sequential_write_makes_at_most_8_publications, this check's assertions.
#[test]
fn a_gib_sequential_write_makes_at_most_8_publications() {
    const GIB: usize = 1024 * MIB;
    let (_disk, fs) = formatted(0x91, 3_409_001, (GIB + GIB / 2) as u64 / BS as u64);
    measurement::fix_dirtyable(&fs, 2048 * MIB as u64 / BS as u64);
    measurement::host_worker(&fs, true);
    let node = create(&fs, b"sequential");
    let before = durable(&fs);
    let stop = Arc::new(HostFlag::new(false));
    let worker = {
        let (fs, stop) = (fs.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let seen = fs.inner.signal.worker.epoch();
                measurement::service(&fs).unwrap();
                while fs.inner.signal.worker.epoch() == seen && !stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
        })
    };
    let mut chunk = vec![0u8; MIB];
    let pages = (MIB / BS) as u64;
    for n in 0..(GIB / MIB) as u64 {
        for (i, page) in chunk.chunks_exact_mut(BS).enumerate() {
            page.copy_from_slice(&page_bytes(n * pages + i as u64));
        }
        write_at(&fs, &node, n * MIB as u64, &chunk);
    }
    fs.fsync(&node, false).unwrap();
    stop.store(true, Ordering::Release);
    fs.inner.signal.worker.wake();
    worker.join().unwrap();
    let publications = durable(&fs) - before;
    std::println!("E3_9_SEQUENTIAL publications={publications}");
    for index in [0, 1, 50_000, 131_071, 200_000, 262_143] {
        assert!(read_at(&fs, &node, index * BS as u64, BS) == page_bytes(index), "page {index}");
    }
    assert!(publications <= 8, "a 1 GiB write made {publications} publications");
}

/// A writer past `limit` parks until a worker pass drains and installs the
/// generation holding its pages, and never publishes a generation itself.
/// The fixed interleaving: the writer writes 12 MiB in 1 MiB calls under a
/// 4 MiB `limit`; each time it parks, the check sees it stay parked with no
/// generation published, then runs one worker pass on its own thread. Red on
/// the old tree, where a writer at its fixed budget committed inline.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_limit_checks.rs a_writer_past_the_limit_parks_until_the_drain_and_never_commits, this check's assertions.
#[test]
fn a_writer_past_the_limit_parks_until_the_drain_and_never_commits() {
    let (_disk, fs) = formatted(0x92, 3_409_002, 16_384);
    // limit 1024 pages (4 MiB), background 512 pages.
    measurement::fix_dirtyable(&fs, 5_120);
    measurement::host_worker(&fs, true);
    let node = create(&fs, b"throttled");
    let start = durable(&fs);
    let done = Arc::new(HostFlag::new(false));
    let writer = {
        let (fs, node, done) = (fs.clone(), node.clone(), done.clone());
        std::thread::spawn(move || {
            measurement::take_work();
            for n in 0..12u64 {
                write_at(&fs, &node, n * MIB as u64, &vec![n as u8 + 1; MIB]);
            }
            let published = measurement::take_work()[2];
            done.store(true, Ordering::Release);
            published
        })
    };
    let mut seen = 0;
    let mut passes = 0;
    loop {
        assert!(
            until(60, || done.load(Ordering::Acquire) || measurement::throttle_waits(&fs) > seen),
            "the writer neither finished nor parked",
        );
        if done.load(Ordering::Acquire) {
            break;
        }
        seen = measurement::throttle_waits(&fs);
        // Parked: a worker pass, which this check runs, releases its charge.
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire), "the writer passed the limit without a drain");
        assert_eq!(durable(&fs), start + passes, "a generation was published with no worker pass");
        assert!(measurement::service(&fs).unwrap(), "the worker pass published nothing");
        passes += 1;
    }
    let published = writer.join().unwrap();
    assert_eq!(published, 0, "the writer published {published} generations itself");
    assert!(passes >= 2, "the writer parked {passes} times for 12 MiB under a 4 MiB limit");
    fs.fsync(&node, false).unwrap();
    for n in 0..12u64 {
        assert!(read_at(&fs, &node, n * MIB as u64, MIB) == vec![n as u8 + 1; MIB], "MiB {n}");
    }
}

/// Four writers of 40% of `limit` each, with 30% of it frozen, as a fixed
/// interleaving: the plan's 40-page writers under a 100-page limit with 30
/// frozen pages, on the default fixture's 2,048-page limit (819 pages each,
/// 614 frozen), so the old tree's fixed budget runs the same case. The
/// charged count never passes `limit`, and it includes the frozen frames and
/// the copies a write gave the frozen generation: writer 1 overwrites the
/// frozen pages and 205 more, so G keeps 614 copies while the cache holds 819
/// new frames; writers 2-4 wait until G installs and the check's passes
/// drain the open generations. Today's admission checks its fixed budget
/// before each part, so this is not red on the old tree: it guards that E3-9
/// keeps the check under the RAM-relative limit and counts frozen and copied
/// frames.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_limit_checks.rs four_writers_never_charge_past_the_limit_with_frozen_pages, this check's assertions.
#[test]
fn four_writers_never_charge_past_the_limit_with_frozen_pages() {
    const LIMIT: u64 = 2_048;
    const FROZEN: usize = 614;
    const WRITER: usize = 819;
    let (_disk, fs) = formatted(0x93, 3_409_003, 16_384);
    measurement::host_worker(&fs, true);
    let nodes: Vec<_> = (0..4).map(|n| create(&fs, &[b'w', b'0' + n])).collect();
    write_at(&fs, &nodes[0], 0, &vec![0xf0; FROZEN * BS]);
    let writers = Arc::new(HostMutex::new(Vec::new()));
    let (live, files, spawned) = (fs.clone(), nodes.clone(), writers.clone());
    let frozen = super::fill_interface::during_publication(&fs, move || {
        // G holds the frozen pages.
        let frozen = measurement::dirty_charged(&live);
        let spawn = |n: usize| {
            let (fs, node) = (live.clone(), files[n].clone());
            std::thread::spawn(move || write_at(&fs, &node, 0, &vec![n as u8 + 1; WRITER * BS]))
        };
        spawn(0).join().unwrap();
        let first = measurement::dirty_charged(&live);
        for n in 1..4 {
            let writer = spawn(n);
            // The throttle count is the rendezvous: writer n parked (#3384 review).
            assert!(until(30, || measurement::throttle_waits(&live) >= n as u64),
                "writer {n} was not throttled while G is frozen");
            assert!(!writer.is_finished(), "writer {n} passed the limit while G is frozen");
            assert!(measurement::dirty_charged(&live) <= LIMIT, "writer {n} passed the limit");
            spawned.lock().unwrap().push(writer);
        }
        (frozen, first)
    });
    assert_eq!(frozen, (FROZEN as u64, (FROZEN + WRITER) as u64), "the frozen pages, then the copies and new frames");
    let mut done = false;
    while !done {
        assert!(measurement::dirty_charged(&fs) <= LIMIT, "the charged count passed the limit");
        measurement::service(&fs).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        done = writers.lock().unwrap().iter().all(|writer| writer.is_finished());
    }
    for writer in writers.lock().unwrap().drain(..) {
        writer.join().unwrap();
    }
    let peak = measurement::dirty_peak(&fs);
    assert!(peak <= LIMIT, "the charged count reached {peak}");
    for (n, node) in nodes.iter().enumerate() {
        assert!(read_at(&fs, node, 0, WRITER * BS) == vec![n as u8 + 1; WRITER * BS], "writer {n}'s pages");
    }
}

/// ioctl_iflags(2) FS_APPEND_FL: an append-only file takes a whole `O_APPEND`
/// write of more than one part. A write at an offset stays refused, whatever
/// its length.
#[test]
fn an_append_only_file_takes_an_append_of_several_parts() {
    let append_only = crate::fs::attrs::inode_flags::APPEND;
    let (_disk, fs) = formatted(0x9b, 3_409_025, 16_384);
    let node = create(&fs, b"log");
    append(&fs, &node, &[1; BS]);
    fs.set_inode_flags(node.ino, 0, append_only).unwrap();
    let bytes: Vec<u8> = (0..2 * fs.write_part_bytes() + 100).map(|i| ((i / BS) % 251) as u8 + 1).collect();
    append(&fs, &node, &bytes);
    assert!(read_at(&fs, &node, BS as u64, bytes.len()) == bytes, "the appended bytes");
    assert_eq!(fs.getattr(node.ino).unwrap().size, (BS + bytes.len()) as u64);
    for refused in [&bytes[..BS], &bytes[..]] {
        let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
        assert_eq!(fs.write(&node, req, refused).map_err(|error| error.errno()), Err(Errno(crate::syscall::errno::EPERM)));
    }
}

/// fallocate(2): an append-only file refuses every change but allocation. The
/// system call checks that, so BreenFS allocates, with and without KEEP_SIZE.
#[test]
fn an_append_only_file_takes_an_allocation() {
    let append_only = crate::fs::attrs::inode_flags::APPEND;
    let (_disk, fs) = formatted(0x9f, 3_409_026, 16_384);
    let node = create(&fs, b"log");
    append(&fs, &node, &[1; BS]);
    fs.set_inode_flags(node.ino, 0, append_only).unwrap();
    let (size, more) = (BS as u64, 2 * BS as u64);
    assert_eq!(fs.fallocate(&node, crate::fs::vfs::falloc::KEEP_SIZE, size, more, false), Ok(()));
    assert_eq!(fs.getattr(node.ino).unwrap().size, size);
    assert_eq!(fs.fallocate(&node, 0, size, more, false), Ok(()));
    assert_eq!(fs.getattr(node.ino).unwrap().size, size + more);
    assert_eq!(read_at(&fs, &node, 0, BS), [1; BS]);
}

/// A two-part `O_APPEND` write and a second appender. A freeze requested
/// during the first part's copy waits for the part, and freezes between the
/// parts; the second appender waits for the whole first write. A crash image
/// taken after that generation, while the second part and the second
/// appender's bytes are dirty, recovers the first part whole and none of the
/// second; after the fsync the second appender's bytes follow all of the
/// first's. Today's split rule holds this on the old tree, so it is not red:
/// it guards the rule under parts sized from `limit`.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_limit_checks.rs a_two_part_append_is_whole_at_the_crash_boundary, this check's assertions.
#[test]
fn a_two_part_append_is_whole_at_the_crash_boundary() {
    let (disk, fs) = formatted(0x94, 3_409_004, 16_384);
    // The default fixture: `limit` 8 MiB, parts of 4 MiB.
    measurement::host_worker(&fs, true);
    let node = create(&fs, b"log");
    let start = durable(&fs);
    let part = 4 * MIB;
    let first: Vec<u8> = (0..2 * part).map(|i| ((i / BS) % 251) as u8 + 1).collect();
    let freeze = Arc::new(HostMutex::new(None));
    let second = Arc::new(HostMutex::new(None));
    let (live, file, worker, appender) = (fs.clone(), node.clone(), freeze.clone(), second.clone());
    let mut fired = false;
    measurement::on_part_copy(Some(Box::new(move || {
        // The hook runs at both parts' copies. The first part's requests the
        // freeze and starts the second appender; a pass requested at the
        // second part's copy would publish a later generation, racing the
        // check below, unjoined.
        if core::mem::replace(&mut fired, true) {
            return;
        }
        // During the first part's copy, under its exclusion: request a
        // freeze. It waits for the part.
        let parks = live.inner.state.parks();
        let fs = live.clone();
        let pass = std::thread::spawn(move || {
            fs.inner.signal.requested.store(true, Ordering::Release);
            measurement::service(&fs).unwrap()
        });
        assert!(until(30, || live.inner.state.parks() > parks), "the freeze did not wait for the part");
        assert!(!pass.is_finished(), "a generation froze during the part's copy");
        *worker.lock().unwrap() = Some(pass);
        let (fs, node) = (live.clone(), file.clone());
        *appender.lock().unwrap() = Some(std::thread::spawn(move || append(&fs, &node, &[0xbb; BS])));
    })));
    let (live, worker) = (fs.clone(), freeze.clone());
    measurement::on_write_part(Some(Box::new(move || {
        // Between the parts: the freeze takes the first part.
        let pass = worker.lock().unwrap().take().expect("no freeze was requested");
        assert!(pass.join().unwrap(), "the requested freeze published nothing");
        assert_eq!(durable(&live), start + 1);
    })));
    append(&fs, &node, &first);
    measurement::on_part_copy(None);
    measurement::on_write_part(None);
    second.lock().unwrap().take().expect("no second appender").join().unwrap();
    assert_eq!(durable(&fs), start + 1, "a later generation was published");
    // The crash image after G.
    let image = Arc::new(disk.copy());
    let sb = super::super::recover::recover(image.as_ref(), false).unwrap();
    let view = Files::new(DeviceStore(image.as_ref()), &sb, 1, false).unwrap();
    let mut recovered = vec![0u8; 3 * part];
    let length = view.read(image.as_ref(), node.ino, 0, &mut recovered).unwrap();
    assert_eq!(length, part, "the crash image holds {length} bytes, not the first part");
    assert!(recovered[..part] == first[..part], "the first part is not whole in the crash image");
    fs.fsync(&node, false).unwrap();
    let mut expected = first.clone();
    expected.extend_from_slice(&[0xbb; BS]);
    assert!(read_at(&fs, &node, 0, expected.len()) == expected, "the second appender's bytes");
}

/// A latched mount does not throttle a writer to another mount: two mounts
/// share one dirty limit of 100 pages; A holds 60 dirty pages and B 30, A's
/// mount latches read-only, and B's next 30 pages are admitted with no wait,
/// as A's pages left the count. A's pages keep their bytes. On the old tree
/// each mount had its own fixed budget, so no mount could throttle another
/// and this is not red there. It guards the latch's release of the charge
/// (`MountState::fail` settles it to 0): with that settle removed, it is red
/// at B's write (#3384 review).
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_limit_checks.rs a_latched_mount_does_not_throttle_another_mount, this check's assertions.
#[test]
fn a_latched_mount_does_not_throttle_another_mount() {
    let (_a_disk, a) = formatted(0x95, 3_409_005, 16_384);
    let (_b_disk, b) = formatted(0x96, 3_409_006, 16_384);
    measurement::share_dirty_pool(&a, &b);
    measurement::fix_dirtyable(&a, 500);
    measurement::host_worker(&a, true);
    measurement::host_worker(&b, true);
    let (a_node, b_node) = (create(&a, b"a"), create(&b, b"b"));
    write_at(&a, &a_node, 0, &vec![0xaa; 60 * BS]);
    write_at(&b, &b_node, 0, &vec![0xb1; 30 * BS]);
    assert_eq!(measurement::dirty_charged(&b), 90);
    a.inner.state.lock().fail("e3-9-check", Errno(EIO));
    let done = Arc::new(HostFlag::new(false));
    let writer = {
        let (b, node, done) = (b.clone(), b_node.clone(), done.clone());
        std::thread::spawn(move || {
            write_at(&b, &node, 30 * BS as u64, &vec![0xb2; 30 * BS]);
            done.store(true, Ordering::Release);
        })
    };
    assert!(until(30, || done.load(Ordering::Acquire)), "B's writer waited on A's latched pages");
    writer.join().unwrap();
    assert_eq!(measurement::throttle_waits(&b), 0);
    assert_eq!(measurement::dirty_charged(&b), 60);
    assert!(read_at(&a, &a_node, 0, 60 * BS) == vec![0xaa; 60 * BS], "A's pages lost their bytes");
}

/// #3384 review (Major): an unmount the mount table refuses as busy restarts
/// the mount's worker (`breenfs/mount.rs`). When the worker cannot start, no
/// thread publishes the mount's generations, and a writer does not commit
/// (11.4), so admission stays closed: a write is refused with EROFS rather
/// than admitted to wait for a publisher. A restart that succeeds reopens it.
#[test]
fn a_failed_worker_restart_leaves_admission_closed() {
    let (_disk, fs) = formatted(0x97, 3_409_020, 16_384);
    fs.init_service().unwrap();
    let node = create(&fs, b"restarted");
    write_at(&fs, &node, 0, b"before");
    assert_eq!(fs.shutdown("e3-9", u64::MAX), Ok(()));
    measurement::refuse_worker_start(true);
    let restarted = fs.init_service();
    measurement::refuse_worker_start(false);
    assert_eq!(restarted, Err(Errno(ENOMEM)));
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    let refused = fs.write(&node, req, b"after").map(|written| written.bytes);
    assert!(matches!(refused, Err(WriteError::Filesystem(Errno(EROFS)))),
        "a mount with no worker admitted a write: {refused:?}");
    assert_eq!(fs.init_service(), Ok(()));
    write_at(&fs, &node, 0, b"after");
    assert_eq!(read_at(&fs, &node, 0, 5), b"after");
}

/// A swap area can be a file here, through a loop device. Its worker syncs the
/// file now and then, and `swapd` waits for that, and with it each fault that
/// needs a page. A commit that waited for ordinary memory then would wait for
/// good, and so would they.
#[test]
fn a_commit_goes_on_with_the_memory_set_aside_for_swap() {
    super::memory::SERVES_SWAP.set(true);
    let (disk, fs) = formatted(0x99, 3_409_022, 16_384);
    let node = create(&fs, b"area");
    write_at(&fs, &node, 0, &[0x5a; 4 * BS]);
    let generation = durable(&fs) + 1;
    let committed = super::dirty_heap_bound::with_the_reserve_only(|| {
        measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true))
    });
    assert_eq!((committed, durable(&fs)), (Ok(true), generation));
    drop((node, fs));
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 3_409_023, 1).unwrap();
    let node = fs.open(fs.lookup(ROOT_DIR, b"area").unwrap()).unwrap();
    assert_eq!(read_at(&fs, &node, 0, 4 * BS), [0x5a; 4 * BS]);
}

/// A disk that starts writes, or not. The bytes are there at the call.
struct Starting(Arc<Disk>, bool);
impl BlockDevice for Starting {
    fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(n, bytes) }
    fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> { self.0.write_block(n, bytes) }
    fn block_size(&self) -> usize { BS }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
    fn max_started_write_bytes(&self) -> usize { if self.1 { 16 * BS } else { 0 } }
    fn start_write(&self, start: u64, bytes: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        for (i, block) in bytes.chunks_exact(BS).enumerate() {
            self.0.write_block(start + i as u64, block)?;
        }
        Ok(Some(crate::block::WriteTicket { slot: 0, token: 0, record: 0, bytes: bytes.len() }))
    }
    fn finish_write(&self, _: crate::block::WriteTicket) -> Result<(), BlockError> { Ok(()) }
}

/// Defect: a commit holds a copy of all that was written until it is durable.
/// The memory set aside for swap is about 3 MiB, and any writer may have dirtied
/// more than that on the mount of a swap file. Its commit is then refused memory
/// for good, and with it the loop device's sync, `swapd`, and each fault.
#[test]
fn a_commit_needs_no_more_memory_for_more_data() {
    // One file in whole runs, and one in runs of a page.
    const WHOLE: usize = 5 * MIB;
    const PAGES: u64 = 100;
    let whole: Vec<u8> = (0..(WHOLE / BS) as u64).flat_map(page_bytes).collect();
    for starts in [false, true] {
        let (disk, fs) = formatted(0x9a, 3_409_024 + 2 * usize::from(starts), 65_536);
        drop(fs);
        let disk = Arc::new(Starting(disk, starts));
        let mount = |id| BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
        let fs = mount(3_409_124 + 2 * usize::from(starts));
        measurement::fix_dirtyable(&fs, 65_536);
        let (first, second) = (create(&fs, b"whole"), create(&fs, b"pages"));
        for page in 0..PAGES {
            write_at(&fs, &second, 2 * page * BS as u64, &page_bytes(page));
        }
        write_at(&fs, &first, 0, &whole);
        let dirty = fs.inner.state.lock().dirty_bytes as usize;
        assert_eq!(dirty, WHOLE + PAGES as usize * BS, "a commit came before this one");
        let generation = durable(&fs) + 1;
        let committed = super::dirty_heap_bound::with_heap_cap(5 * MIB / 2, || {
            measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true))
        });
        assert_eq!((committed, durable(&fs)), (Ok(true), generation), "starts writes: {starts}");
        drop((first, second, fs));
        let fs = mount(3_409_125 + 2 * usize::from(starts));
        let open = |name| fs.open(fs.lookup(ROOT_DIR, name).unwrap()).unwrap();
        assert!(read_at(&fs, &open(b"whole"), 0, WHOLE) == whole);
        let second = open(b"pages");
        for page in 0..PAGES {
            assert!(read_at(&fs, &second, 2 * page * BS as u64, BS) == page_bytes(page), "page {page}");
        }
    }
}

/// Defect: a commit that needs more than is set aside for swap waited for good,
/// and with it `swapd` and each fault that waits for a pass. Once it was refused,
/// and again after memory could have come free, a process has to end for it
/// (`memory::ran_out`). One refusal alone is no reason, nor is a wait. `oomd` ends
/// none for that if one frame is free, which the refused commit itself can have
/// given back. So from then on the commit insists, but on no second process when
/// one has ended since its last try.
#[test]
fn a_commit_refused_twice_asks_for_a_process_to_end_and_then_insists() {
    super::memory::SERVES_SWAP.set(true);
    let (_disk, fs) = formatted(0x9c, 3_409_040, 16_384);
    let node = create(&fs, b"large");
    write_at(&fs, &node, 0, &[0x5a; MIB]);
    let generation = durable(&fs) + 1;
    let commit = || measurement::as_worker(&fs, || fs.commit_generation_up_to(0, durable(&fs) + 1, true));
    // What a refused commit asked for.
    let short = || {
        assert_eq!(super::dirty_heap_bound::with_heap_cap(MIB / 2, commit), Err(Errno(ENOMEM)));
        super::memory::ASKED.take()
    };
    let tried = |endings, free, insisted| {
        // The most that one failed with since a process ended.
        let most = if insisted < 2 { 0 } else { 500 };
        Some(Tried { endings, free, most: if endings == 0 { 0 } else { most }, insisted })
    };
    assert_eq!(short(), []);
    super::memory::hold(true);
    assert_eq!(short(), []);
    super::memory::hold(false);
    assert_eq!(short(), [None]);
    assert_eq!([short(), short()], [[tried(0, 0, 0)], [tried(0, 0, 1)]]);
    // One ended after the last try. The next request says so by its count.
    super::memory::ENDINGS.set(1);
    assert_eq!([short(), short()], [[tried(0, 0, 2)], [tried(1, 0, 0)]]);
    // So it does with what was free when it was refused, for more to be news.
    super::memory::FREE.set(500);
    assert_eq!([short(), short()], [[tried(1, 0, 1)], [tried(1, 500, 2)]]);
    // Others took some of that. What comes free after this refusal is news.
    super::memory::FREE.set(10);
    assert_eq!([short(), short()], [[tried(1, 10, 3)], [tried(1, 10, 4)]]);
    assert_eq!((commit(), durable(&fs), super::memory::ASKED.take()), (Ok(true), generation, vec![]));
    // A commit went through, so the next one begins again.
    write_at(&fs, &node, 0, &[0xa5; MIB]);
    assert_eq!([short(), short()], [vec![], vec![None]]);
}

/// Defect: the more files and names changed, the more memory their commit needs, and
/// it can be more than is set aside for swap, which waits for it. What came free in
/// the meantime went to others, so each try found as little as the one before it.
/// A refused commit has more set aside for its next try, until it is through.
#[test]
fn a_commit_that_needs_more_than_the_reserve_gets_a_larger_one() {
    super::memory::SERVES_SWAP.set(true);
    let (_disk, fs) = formatted(0x9e, 3_409_042, 524_288);
    for file in 0..16_384 {
        drop(create(&fs, std::format!("file{file:05}").as_bytes()));
    }
    let generation = durable(&fs) + 1;
    let tries: Vec<_> = (0..2).map(|_| {
        let aside = super::memory::ASIDE.get();
        let committed = super::dirty_heap_bound::with_heap_cap(aside * MIB, || {
            measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true))
        });
        (aside, committed, super::memory::ASKED.take().len())
    }).collect();
    // And no process had to end.
    assert_eq!(tries, [(4, Err(Errno(ENOMEM)), 0), (8, Ok(true), 0)]);
    assert_eq!((durable(&fs), super::memory::ASIDE.get()), (generation, 4));
}

/// Defect: with swap in a file of one filesystem, the commits of all others took the
/// memory set aside for it, and asked for a process to end when that was not enough.
/// Nothing that frees memory waits for those, so they wait for ordinary memory.
#[test]
fn a_commit_that_swap_does_not_wait_for_leaves_its_memory_and_ends_nothing() {
    let (_disk, fs) = formatted(0x9d, 3_409_041, 16_384);
    let node = create(&fs, b"elsewhere");
    write_at(&fs, &node, 0, &[0x5a; 4 * BS]);
    let generation = durable(&fs) + 1;
    let commit = || measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true));
    for _ in 0..3 {
        assert_eq!(super::dirty_heap_bound::with_the_reserve_only(commit), Err(Errno(ENOMEM)));
    }
    assert_eq!(super::memory::ASKED.take(), []);
    assert_eq!((commit(), durable(&fs)), (Ok(true), generation));
}

/// #3384 review (Major): a throttled writer asks each mount holding dirty
/// pages to freeze (`DirtyPool::ask_all`). A mount below its share of
/// `background` freezes only for that ask, so a pass the heap refuses before
/// the freeze must keep the ask for its memory retry, as it keeps an fsync's
/// request; else the writer waits for the commit interval.
#[test]
fn a_freeze_ask_survives_a_refused_pass() {
    let (_disk, fs) = formatted(0x98, 3_409_021, 16_384);
    let node = create(&fs, b"asked");
    write_at(&fs, &node, 0, &[0x5a; 4 * BS]);
    let generation = durable(&fs);
    {
        let state = fs.inner.state.lock();
        let pool = state.dirty_charge.pool();
        let share = pool.limits().mount_background(pool.writers());
        assert!(state.dirty_bytes.div_ceil(BS as u64) < share, "the mount is not below its background share");
        pool.ask_all(pool.limits().limit);
    }
    // The pass is refused before the freeze, as by a refused write group.
    super::memory::hold(true);
    fs.inner.state.lock().wait_for_memory();
    let refused = measurement::as_worker(&fs, || fs.commit_due(0));
    super::memory::hold(false);
    assert_eq!(refused, Err(Errno(ENOMEM)));
    assert_eq!(durable(&fs), generation);
    // The worker's memory retry, with the interval not yet passed.
    assert_eq!(measurement::as_worker(&fs, || fs.commit_due(0)), Ok(true),
        "the retry did not freeze for the throttled writer's ask");
    assert_eq!(durable(&fs), generation + 1);
}

/// A writer of `pages`, and its place.
fn writer(pages: u64) -> std::pin::Pin<Box<Place<Part>>> {
    Box::pin(Place::new(Part::new(pages)))
}

/// A mount that charges `pool`.
fn mount_of(pool: &Arc<DirtyPool>) -> Arc<DirtyMount> {
    DirtyMount::new(pool.clone(), Arc::new(CommitSignal::new())).unwrap()
}

/// Two writers on one mount under a 100-page limit: a heavy one of 50-page parts
/// that retries first after each release, and a light one of three 1-page parts.
/// Each round the drain cleans one heavy part. The light writer waits one round
/// for each page, behind at most the heavy part that came before it. With
/// unordered retries the heavy one would take each release.
#[test]
fn a_light_writer_waits_only_for_its_own_pages() {
    let pool = DirtyPool::for_mount().unwrap();
    let mount = mount_of(&pool);
    let mut charged = 0;
    let mut attempt = |pages: u64, place: &mut std::pin::Pin<Box<Place<Part>>>| {
        let done = pool.charge(&mount, pages, 100, place.as_ref());
        if done {
            assert!(!place.waits());
            *place = writer(pages);
            charged += pages;
        }
        done
    };
    let (mut heavy, mut light) = (writer(50), writer(1));
    assert!(attempt(50, &mut heavy) && attempt(50, &mut heavy));
    assert!(!attempt(1, &mut light), "the light writer fit at the limit");
    let (mut parts, mut rounds) = (0, 0);
    while parts < 3 {
        rounds += 1;
        assert!(rounds <= 3, "the light writer needed {rounds} drains for {parts} pages");
        mount.settle(mount.charge.charged() - 50);
        attempt(50, &mut heavy);
        parts += u32::from(attempt(1, &mut light));
    }
    assert!(charged > 103, "the heavy writer made no progress");
    [heavy, light].iter().for_each(|place| drop(Turn::new(&pool, place.as_ref())));
}

/// A later writer takes no room that those before it want, all of them and not
/// only the largest. What is free beside that it may have at once. A release
/// wakes the oldest, by name, which wakes the next one when it goes or gives up.
#[test]
fn room_goes_to_the_writer_that_came_first() {
    let pool = DirtyPool::for_mount().unwrap();
    let (mount, other) = (mount_of(&pool), mount_of(&pool));
    let charge = |pages, place: &std::pin::Pin<Box<Place<Part>>>| pool.charge(&mount, pages, 100, place.as_ref());
    let [first, second, killed, late, small] = [40, 30, 90, 25, 5].map(writer);
    assert!(charge(80, &writer(80)) && pool.try_charge(&other, 10, 100));
    assert!(!charge(40, &first) && !charge(30, &second) && !charge(90, &killed));
    let woken = || [&first, &second, &killed].map(|place| place.asks.room.epoch());
    assert_eq!(woken(), [0, 0, 0]);
    // 75 are free, for the 40 and the 30. A 25 fits beside the larger of them, and
    // not beside both.
    mount.settle(15);
    assert_eq!(woken(), [1, 0, 0], "a release wakes the oldest alone");
    drop(Turn::new(&pool, killed.as_ref()));
    assert!(charge(5, &small), "what nobody before it wants was refused");
    assert!(!charge(25, &late), "a later writer took room that two others wait for");
    let before = woken()[1];
    assert!(charge(40, &first));
    assert_eq!(woken()[1], before + 1, "the next one was not woken");
    assert!(charge(30, &second));
    // The last one: nobody is before it, and it does not fit yet.
    assert!(!charge(25, &late));
    mount.settle(0);
    assert!(charge(25, &late));
    assert!(!pool.waited_for.load(Ordering::SeqCst));
}

/// Writers at the limit ask while a generation is on its way to the disk. Once
/// its release has made the room they asked for, the few pages written since
/// are no reason for a generation of their own, with its two flushes.
#[test]
fn an_ask_that_fits_by_now_freezes_nothing() {
    let (_disk, fs) = formatted(0x99, 3_409_022, 16_384);
    let node = create(&fs, b"asked");
    write_at(&fs, &node, 0, &[0x5a; 4 * BS]);
    let generation = durable(&fs);
    fs.inner.state.lock().dirty_charge.pool().ask_all(16);
    assert_eq!(measurement::as_worker(&fs, || fs.commit_due(0)), Ok(false));
    assert_eq!(durable(&fs), generation);
}
