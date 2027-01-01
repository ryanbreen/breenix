//! E24 coordinator ledgers 597 and 601: checks for the x11c review findings
//! (ledger 604) on the frozen-generation commit. Each test drives production
//! VFS calls on this thread at one chosen commit preemption point, outside the
//! mount exclusion, and then reads the cold image the commit left.
use super::*;
use alloc::vec;
use super::super::preempt::context::{self, Event};
use std::{cell::RefCell, rc::Rc, sync::Mutex as HostMutex};

const ROOT_DIR: u64 = 2;

struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 { 0 }
    fn wait(&self, _: u64) { std::thread::yield_now(); }
    fn wake_all(&self) {}
}
// 512-byte sectors, as the production-format writer fixtures use.
const SECTOR: usize = 512;
std::thread_local! {
    static BAD_DIR_INDEX_SECTOR: Cell<Option<u64>> = const { Cell::new(None) };
}
struct Disk(HostMutex<Vec<u8>>);
impl Disk {
    fn image(&self) -> Vec<u8> { self.0.lock().unwrap().clone() }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { SECTOR }
    fn num_blocks(&self) -> u64 { self.0.lock().unwrap().len() as u64 / SECTOR as u64 }
    fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = n as usize * SECTOR;
        bytes.copy_from_slice(&self.0.lock().unwrap()[at..at + bytes.len()]);
        BAD_DIR_INDEX_SECTOR.with(|bad| {
            if bad.get() == Some(n) {
                bytes[SECTOR - 1] ^= 1;
                bad.set(None);
            }
        });
        Ok(())
    }
    fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = n as usize * SECTOR;
        self.0.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}
type Fs = BreenFs<YieldWait>;

/// A formatted image whose root holds `files`: (name, pages, fill byte).
fn image(total_blocks: u64, global_reserve: u64, files: &[(&[u8], usize, u8)]) -> Vec<u8> {
    let disk = Disk(HostMutex::new(vec![0; total_blocks as usize * BLOCK_SIZE]));
    let sb = Superblock { fs_uuid: [0x5c; 16], generation: 1, slot: 1, total_blocks, global_reserve,
        next_root_id: 2, dirhash_key: [0x33; 16], ..Superblock::default() };
    let at = Time { seconds: 0, nanos: 0 };
    {
        let mut view = Files::format(super::super::commit::DeviceStore(&disk), &sb).unwrap();
        for &(name, pages, byte) in files {
            let ino = view.create(ROOT_DIR, name, 0o644, at).unwrap();
            if pages != 0 {
                view.write(&disk, ino, 0, &vec![byte; pages * BLOCK_SIZE], at).unwrap();
            }
        }
        view.fsync(&disk, &mut Committer::format(sb)).unwrap();
    }
    disk.0.into_inner().unwrap()
}
fn mount(bytes: Vec<u8>, writable: bool, id: usize) -> (Arc<Disk>, Arc<Fs>) {
    let disk = Arc::new(Disk(HostMutex::new(bytes)));
    let cache = Arc::new(BufferCache::new(YieldWait));
    let fs = if writable { BreenFs::mount_writable(disk.clone(), cache, id, 1) }
        else { BreenFs::mount(disk.clone(), cache, id, 1) };
    (disk, fs.unwrap())
}
fn open(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    fs.open(fs.lookup(ROOT_DIR, name).unwrap()).unwrap()
}
fn write_at(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, WriteError> {
    fs.write(node, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false }, bytes)
        .map(|written| written.bytes)
}
fn read_at(fs: &Fs, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    let read = fs.read(node, offset, &mut bytes).unwrap();
    bytes.truncate(read);
    bytes
}

fn checkpoint_inode(fs: &Fs, ino: u64) -> Result<Inode, ops::Error> {
    let state = fs.inner.state.lock();
    let files = &state.files.files;
    files.namespace_root().inode(files.store(), ino)
}
/// Publish the open generation, running `during` once on this thread at the
/// first commit preemption point after `phase` begins (or ends) at which the
/// mount exclusion is free. The observer is out while `during` runs, so its
/// own calls are not observed.
fn commit_with<T: 'static>(fs: &Fs, phase: &'static str, begin: bool, during: impl FnOnce() -> T + 'static) -> T {
    let generation = fs.inner.state.lock().durable.generation + 1;
    let lock_id = &fs.inner.state as *const _ as usize;
    let result = Rc::new(RefCell::new(None));
    let (output, mut during, mut armed, mut held) = (result.clone(), Some(during), false, false);
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => held = true,
        Event::Release(id) if id == lock_id => held = false,
        Event::Phase { op: "commit", phase: name, begin: edge } if name == phase && edge == begin => armed = true,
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

// x11c C1: a truncation that fails with ENOMEM while N is frozen must leave
// the size and the visible pages as they were. N's bytes stay visible, and a
// partial write over them keeps N's other bytes, in memory and in the cold
// image after fsync.
#[test]
fn failed_truncate_of_frozen_pages_changes_nothing() {
    // The shrink's tail-page allocation: the first page-sized allocation
    // after the admission and reservation reads, which the cache already holds.
    const TAIL_PAGE_ALLOCATION: usize = 1;
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 2, b'A')]), true, 2_415_156_041);
    let node = open(&fs, b"file");
    let ino = node.ino;
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; 2 * BLOCK_SIZE]), Ok(2 * BLOCK_SIZE));
    let (live, handle) = (fs.clone(), node.clone());
    let (failed, edited, size, page, written) = commit_with(&fs, "publication", true, move || {
        let failed = super::dirty_heap_bound::fail_allocation(BLOCK_SIZE, TAIL_PAGE_ALLOCATION,
            || live.resize(&handle, 1, false, &|_| Ok(())));
        // Only the page edit creates the open generation's entry for this file.
        let edited = live.inner.state.lock().dirty.contains_key(&ino);
        let size = live.getattr(ino).unwrap().size;
        let page = read_at(&live, &handle, BLOCK_SIZE as u64, BLOCK_SIZE);
        let written = write_at(&live, &handle, BLOCK_SIZE as u64, b"P");
        (failed, edited, size, page, written)
    });
    assert_eq!(failed, Err(Errno(ENOMEM)), "the forced allocation failure was not the resize's");
    assert!(edited, "the allocation failure came before the page edit");
    assert_eq!(size, 2 * BLOCK_SIZE as u64, "a failed truncation changed the size");
    assert!(page == [b'N'; BLOCK_SIZE], "a failed truncation hid frozen page 1");
    assert_eq!(written, Ok(1));
    let mut expected = vec![b'N'; 2 * BLOCK_SIZE];
    expected[BLOCK_SIZE] = b'P';
    assert!(read_at(&fs, &node, 0, 2 * BLOCK_SIZE) == expected, "live bytes after the partial write");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_042);
    let cold_node = open(&cold, b"file");
    assert!(read_at(&cold, &cold_node, 0, 3 * BLOCK_SIZE) == expected, "cold bytes after fsync");
}

// x11c M4: a touch that read generation N before N froze, and recorded its
// stamp only after N's preparation took N's slot, has still returned before
// the fsync that follows it. That fsync must make the touch's time durable.
#[test]
fn touch_racing_a_freeze_is_durable_at_the_next_fsync() {
    const TOUCHED_AT: u64 = 77;
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_043);
    let node = open(&fs, b"file");
    assert_ne!(fs.getattr(node.ino).unwrap().times.mtime.sec, TOUCHED_AT as i64);
    let generation = fs.inner.state.lock().durable.generation + 1;
    let (live, published) = (fs.clone(), Rc::new(RefCell::new(None)));
    let result = published.clone();
    // N freezes, prepares and installs between touch's load and its record.
    context::observer(Some(Box::new(move |event| if let Event::Touch = event {
        if result.borrow().is_none() {
            *result.borrow_mut() = Some(live.commit_generation_up_to(0, generation, true));
        }
    })));
    crate::time::with_unix_time(TOUCHED_AT, || fs.touch(&node, false));
    context::observer(None);
    assert_eq!(published.borrow_mut().take(), Some(Ok(true)), "N was not published inside the touch");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_044);
    let mtime = cold.getattr(node.ino).unwrap().times.mtime.sec;
    assert_eq!(mtime, TOUCHED_AT as i64, "the fsync after the touch lost its modification time");
}

// E24 ledger 691(e2): the read has returned before N freezes. Getattr must
// see its stamp on the scratch view both before and after N applies touches.
#[test]
fn completed_touches_are_visible_during_publication() {
    let at = |sec| Timestamp { sec, nsec: 0 };
    for (cut, (phase, begin)) in [("publication", true), ("apply-touches", false)]
        .into_iter().enumerate()
    {
        let id = 2_415_156_050 + 2 * cut;
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, id);
        let file = open(&fs, b"file");
        let fifo = fs.create(ROOT_DIR, b"fifo", NewNode::Fifo {
            attrs: InodeAttrs::new(0o10644, 0, 0),
        }).unwrap();
        let fifo = fs.open(fifo).unwrap();
        crate::time::with_unix_time(50, || {
            assert_eq!(write_at(&fs, &file, BLOCK_SIZE as u64, b"B"), Ok(1));
        });
        let before = fs.getattr(file.ino).unwrap();
        assert_eq!(before.times.atime, at(0));
        crate::time::with_unix_time(77, || {
            assert_eq!(read_at(&fs, &file, 0, 1), b"A");
            fs.touch(&fifo, false);
        });
        // Retain the queued notifications without looking up either inode.
        fs.getattr(ROOT_DIR).unwrap();

        let (live, handle, pipe) = (fs.clone(), file.clone(), fifo.clone());
        let (attrs, fifo_attrs, later) = commit_with(&fs, phase, begin, move || {
            let attrs = live.getattr(handle.ino).unwrap();
            let fifo_attrs = live.getattr(pipe.ino).unwrap();
            // A later explicit timestamp can go backwards. The old read
            // must not overwrite it on another getattr or during replay.
            live.setattr(handle.ino, SetAttr { atime: Some(at(12)), ..SetAttr::default() }).unwrap();
            let later = live.getattr(handle.ino).unwrap();
            (attrs, fifo_attrs, later)
        });
        assert_eq!(attrs.times.atime, at(77), "read atime at {phase}");
        assert_eq!(attrs.times.mtime, at(50), "write mtime at {phase}");
        assert_eq!(attrs.times.ctime, at(50), "write ctime at {phase}");
        assert_eq!(attrs.size, BLOCK_SIZE as u64 + 1, "write size at {phase}");
        assert_eq!(fifo_attrs.times.mtime, at(77), "FIFO mtime at {phase}");
        assert_eq!(fifo_attrs.times.ctime, at(77), "FIFO ctime at {phase}");
        assert_eq!(later.times.atime, at(12), "explicit atime at {phase}");
        assert_eq!(fs.getattr(file.ino).unwrap().times.atime, at(12));
        fs.fsync(&file, false).unwrap();
        let (_, cold) = mount(disk.image(), false, id + 1);
        assert_eq!(cold.getattr(file.ino).unwrap().times.atime, at(12));
        assert_eq!(cold.getattr(fifo.ino).unwrap().times.mtime, at(77));
    }
}

// x11c M3: once N is installed its allocations have left free_blocks, while
// its grants are released afterwards, one per preemption point (601(4)). A
// write admitted between install and those releases must not be refused for
// space that only N's spent grants still claim.
#[test]
fn installed_generation_grants_refuse_no_usable_space() {
    const PAGES: usize = 512;
    // Admission room left beyond N's grant before N's write. N allocates at
    // least PAGES blocks, so after install the old accounting has no room.
    const SLACK: u64 = 256;
    let files: &[(&[u8], usize, u8)] = &[(b"big", 0, 0), (b"small", 0, 0)];
    let data = vec![b'N'; PAGES * BLOCK_SIZE];
    // A probe mount measures N's grant and the free count it starts from.
    let (grant, free) = {
        let (_, probe) = mount(image(16384, 64, files), true, 2_415_156_045);
        assert_eq!(write_at(&probe, &open(&probe, b"big"), 0, &data), Ok(data.len()));
        let state = probe.inner.state.lock();
        (state.reservations.outstanding(), state.durable.free_blocks)
    };
    let (disk, fs) = mount(image(16384, free - grant - SLACK, files), true, 2_415_156_046);
    let (big, small) = (open(&fs, b"big"), open(&fs, b"small"));
    assert_eq!(write_at(&fs, &big, 0, &data), Ok(data.len()));
    assert_eq!(fs.inner.state.lock().reservations.outstanding(), grant, "N's grant differs from the probe's");
    let (live, handle) = (fs.clone(), small.clone());
    let (accounting, written) = commit_with(&fs, "completion", false, move || {
        let state = live.inner.state.lock();
        let accounting = (state.durable.free_blocks, state.durable.global_reserve, state.reservations.outstanding());
        drop(state);
        (accounting, write_at(&live, &handle, 0, &[b'W'; BLOCK_SIZE]))
    });
    let (installed_free, reserve, outstanding) = accounting;
    assert!(outstanding == grant && installed_free - reserve <= outstanding,
        "the window does not exercise N's spent grants: {accounting:?}, grant {grant}");
    assert_eq!(written, Ok(BLOCK_SIZE), "a write after N's install was refused for N's spent grants");
    fs.fsync(&small, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_047);
    assert!(read_at(&cold, &open(&cold, b"small"), 0, BLOCK_SIZE) == [b'W'; BLOCK_SIZE]);
    assert!(read_at(&cold, &open(&cold, b"big"), 0, data.len()) == data);
}

// x11c M2: after N installs, N+1's recorded changes still have to reach N's
// published view and N's changed inodes still have to be refreshed. The next
// foreground call that takes the mount exclusion does a bounded share of
// that work: what it does per hold is independent of how many changes
// N+1 made while N was frozen, and it does not drop the scratch view, whose
// node store retires cache entries as it goes, under the exclusion. The
// changes stay visible throughout and reach the cold image at the next fsync.
#[test]
fn install_leaves_bounded_work_to_the_next_foreground_call() {
    const CREATED: usize = 64;
    // The same constant 597 sets for each of the publication's own sections.
    const MAX_TRANSITION_STEPS: u64 = 16;
    let name = |i: usize| alloc::format!("next-{i}").into_bytes();
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_048);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let live = fs.clone();
    commit_with(&fs, "publication", true, move || {
        for i in 0..CREATED {
            live.create(ROOT_DIR, &name(i), NewNode::Regular { attrs: InodeAttrs::new(0o100644, 0, 0) }).unwrap();
        }
    });
    measurement::take_materialized();
    let visits = crate::block::cache::measurement::discard_visits();
    assert_eq!(fs.getattr(node.ino).unwrap().size, BLOCK_SIZE as u64);
    let steps = measurement::take_materialized();
    let retired = crate::block::cache::measurement::discard_visits() - visits;
    assert!(steps <= MAX_TRANSITION_STEPS && retired == 0,
        "the first call after install did {steps} transition steps and {retired} cache retirement visits");
    assert!((0..CREATED).all(|i| fs.lookup(ROOT_DIR, &name(i)).is_ok()), "a change made while N was frozen is missing");
    assert!(read_at(&fs, &node, 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE], "N's bytes are missing after install");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_049);
    assert!((0..CREATED).all(|i| cold.lookup(ROOT_DIR, &name(i)).is_ok()), "a change is missing from the cold image");
    assert!(read_at(&cold, &open(&cold, b"file"), 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE]);
}

// E1-15 (DEV-69): the commit's write group and its pressure callback are
// allocated before the freeze. A refusal there returns ENOMEM with the open
// generation unchanged and the mount writable, and the next commit publishes
// the same bytes. A refusal after the freeze would abandon N and fail the mount.
#[test]
fn refused_write_group_leaves_the_generation_to_retry() {
    // An Arc's allocation is its two counts followed by the value.
    let group = 2 * core::mem::size_of::<usize>() + core::mem::size_of::<crate::block::cache::HoldGroup>();
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_051);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let generation = fs.inner.state.lock().durable.generation + 1;
    let refused = super::dirty_heap_bound::fail_allocation(group, 1,
        || fs.commit_generation_up_to(0, generation, true));
    assert_eq!(refused, Err(Errno(ENOMEM)), "a refused write group did not return ENOMEM");
    {
        let state = fs.inner.state.lock();
        assert!(!state.failed, "a refused write group failed the mount");
        assert_eq!(state.durable.generation + 1, generation, "a refused write group published");
    }
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "the retry did not publish");
    let (_, cold) = mount(disk.image(), false, 2_415_156_052);
    let cold_node = open(&cold, b"file");
    assert!(read_at(&cold, &cold_node, 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE], "cold bytes after the retry");
}

// #3392 review: a mount reads its nodes and data outside the block cache's
// admission, so its first commit allocates the device's admission queue.
// While that allocation is refused, the commit returns ENOMEM with the
// generation open and the mount writable, and once memory returns the
// retry publishes, as after a refused write group. Red on b53da71fc: the
// first node's staging was refused, the submit it retried through was
// refused too, and the commit latched the mount with EIO.
#[test]
fn a_refused_admission_queue_leaves_the_first_commit_to_retry() {
    use crate::block::cache::measurement::{queue_refusals, refuse_queues};
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_301);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let generation = fs.inner.state.lock().durable.generation + 1;
    let before = queue_refusals();
    refuse_queues(true);
    let refused = fs.commit_generation_up_to(0, generation, true);
    refuse_queues(false);
    assert!(queue_refusals() > before, "the commit allocated no admission queue");
    assert_eq!(refused, Err(Errno(ENOMEM)), "a refused admission queue did not return ENOMEM");
    {
        let state = fs.inner.state.lock();
        assert!(!state.failed, "a refused admission queue failed the mount");
        assert_eq!(state.durable.generation + 1, generation, "a refused admission queue published");
    }
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "the retry did not publish");
    let (_, cold) = mount(disk.image(), false, 2_415_156_302);
    let cold_node = open(&cold, b"file");
    assert!(read_at(&cold, &cold_node, 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE], "cold bytes after the retry");
}

// E1-15 review (#3356): each check below refuses one allocation of one
// production call, chosen by its size and its order among same-sized
// allocations, and then reads the live mount and the cold image. A refused
// operation either returns ENOMEM before its first change, or fails the mount
// so that the cold image still holds the state before the operation.

/// Publish what the live mount holds, if it is still writable.
fn publish_open(fs: &Fs) {
    if fs.inner.state.lock().failed { return; }
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "the open generation did not publish");
}

// Review C1: rename removes its source before it copies the destination's
// name into the new entry. A refusal of that copy must not leave the file
// unnamed, live or in the cold image after the next commit.
#[test]
fn refused_rename_destination_keeps_the_source() {
    // A name length no other allocation of this rename has.
    const NAME: &[u8] = &[b'r'; 61];
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_061);
    let refused = super::dirty_heap_bound::fail_allocation(NAME.len(), 1,
        || fs.rename(ROOT_DIR, b"file", ROOT_DIR, NAME, RenameMode::Replace, &|_, _, _, _| Ok(())));
    assert!(refused.is_err(), "the refused name copy did not fail the rename");
    if !fs.inner.state.lock().failed {
        assert_eq!(refused, Err(Errno(ENOMEM)));
        assert!(fs.lookup(ROOT_DIR, b"file").is_ok(), "ENOMEM after the rename removed its source");
    }
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_062);
    let node = open(&cold, b"file");
    assert!(read_at(&cold, &node, 0, BLOCK_SIZE) == [b'A'; BLOCK_SIZE], "cold bytes of the source");
    assert!(cold.lookup(ROOT_DIR, NAME).is_err(), "the failed rename named its destination");
}

fn snapshot(name: &[u8], flags: u32) -> SnapshotRequest {
    let mut request = SnapshotRequest { flags, name_len: name.len() as u32, name: [0; 256] };
    request.name[..name.len()].copy_from_slice(name);
    request
}
fn snapshot_names(fs: &Fs) -> Vec<Vec<u8>> {
    let (mut names, mut cursor) = (Vec::new(), 0);
    loop {
        let next = fs.snapshot_next(cursor).unwrap();
        if next.id == 0 { return names; }
        names.push(next.root.name[..next.root.name_len as usize].to_vec());
        cursor = next.id;
    }
}

const PREFIX: &[u8] = b"acknowledged";
const DESTINATION: &[u8] = &[b'r'; 61];

fn regular() -> NewNode<'static> {
    NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }
}

fn writable_with_acknowledged_bytes(fs: &Fs, node: &VNode, context: impl core::fmt::Debug) {
    assert_eq!(fs.read_only(), Ok(false), "{context:?}: {:?}", fs.failure());
    assert_eq!(read_at(fs, node, 0, PREFIX.len()), PREFIX, "{context:?}");
}

#[test]
fn e1_15b_preparation_refusal_preserves_open_writes() {
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_080);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    // The first INODE copy is in the dirty drain on this fixture.
    let (result, refused) = super::dirty_heap_bound::refuse_allocation(
        Inode::default().encode().len(), 1, || fs.commit_generation_up_to(0, generation, true));
    writable_with_acknowledged_bytes(&fs, &node, (result, refused));
    match result {
        Err(Errno(ENOMEM)) => {
            assert_eq!(fs.inner.state.lock().durable.generation + 1, generation);
            assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
        }
        Ok(true) => {}
        other => panic!("publication returned {other:?}"),
    }
    fs.create(ROOT_DIR, b"after-pressure", regular()).unwrap();
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_081);
    assert_eq!(read_at(&cold, &open(&cold, b"file"), 0, PREFIX.len()), PREFIX);
    assert!(cold.lookup(ROOT_DIR, b"after-pressure").is_ok());
}

// DEV-88(3): a refusal in frozen N's preparation keeps N frozen and
// unchanged, and the mount writable. N's publication runs again only once
// memory became available after the refusal, not on each call.
#[test]
fn e1_15b_refused_preparation_waits_for_memory() {
    use super::dirty_heap_bound::{refuse_allocation, sweep_allocation};
    const NEXT: &[u8] = b"next";
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_094);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    super::memory::hold(true);
    // The first INODE copy is in the dirty drain on this fixture.
    let (refused, _) = refuse_allocation(Inode::default().encode().len(), 1,
        || fs.commit_generation_up_to(0, generation, true));
    assert_eq!(refused, Err(Errno(ENOMEM)), "the refusal was not in preparation");
    writable_with_acknowledged_bytes(&fs, &node, "after the refusal");
    assert!(fs.inner.state.lock().pending.is_some(), "N is no longer frozen");
    // No memory became available: the publication makes no attempt.
    let (retried, attempts) = sweep_allocation(0, || fs.commit_generation_up_to(0, generation, true));
    assert_eq!((retried, attempts), (Err(Errno(ENOMEM)), 0), "N retried before memory freed");
    // A write while N waits joins N+1.
    assert_eq!(write_at(&fs, &node, BLOCK_SIZE as u64, NEXT), Ok(NEXT.len()));
    super::memory::hold(false);
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "N did not publish once memory freed");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_095);
    let cold_node = open(&cold, b"file");
    assert_eq!(read_at(&cold, &cold_node, 0, PREFIX.len()), PREFIX);
    assert_eq!(read_at(&cold, &cold_node, BLOCK_SIZE as u64, NEXT.len()), NEXT);
}

#[test]
fn e1_15b_replay_refusal_preserves_both_generations() {
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 2, b'A')]), true, 2_415_156_082);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let (live, handle) = (fs.clone(), node.clone());
    commit_with(&fs, "publication", true, move || {
        assert_eq!(write_at(&live, &handle, BLOCK_SIZE as u64, b"next"), Ok(4));
        live.create(ROOT_DIR, b"next-file", regular()).unwrap();
    });
    // Replay starts by reading the stored inode for the accepted write.
    let ((), refused) = super::dirty_heap_bound::refuse_allocation(
        Inode::default().encode().len(), 1, || { fs.inner.state.lock().materialize(); });
    writable_with_acknowledged_bytes(&fs, &node, refused);
    assert_eq!(read_at(&fs, &node, BLOCK_SIZE as u64, 4), b"next");
    assert!(fs.lookup(ROOT_DIR, b"next-file").is_ok());
    fs.create(ROOT_DIR, b"after-pressure", regular()).unwrap();
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_083);
    let node = open(&cold, b"file");
    assert_eq!(read_at(&cold, &node, 0, PREFIX.len()), PREFIX);
    assert_eq!(read_at(&cold, &node, BLOCK_SIZE as u64, 4), b"next");
    assert!(cold.lookup(ROOT_DIR, b"next-file").is_ok());
    assert!(cold.lookup(ROOT_DIR, b"after-pressure").is_ok());
}

// Review M11 on #3362: a snapshot delete syncs after its change, and that
// sync retains the queued open, close and touch events. A refusal there
// comes after the snapshot is gone, so the delete must not report ENOMEM.
#[test]
fn e1_15b_refused_sync_after_a_snapshot_delete_reports_the_delete() {
    use super::dirty_heap_bound::sweep_allocation;
    // Ordinal 0 counts the delete's allocations without refusing one.
    let case = |ordinal: usize| -> usize {
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_102);
        fs.snapshot_request(&snapshot(DESTINATION, 0), true).unwrap();
        let node = open(&fs, b"file");
        // A queued touch: the delete's sync moves it into the touch map.
        fs.touch(&node, true);
        let (result, points) = sweep_allocation(ordinal, || NamespaceEdit::DeleteRoot.run(&fs, 0));
        let named = snapshot_names(&fs).iter().any(|name| name == DESTINATION);
        let context = (ordinal, points, result, named, fs.failure());
        match result {
            Ok(()) => assert!(!named, "{context:?}"),
            Err(Errno(ENOMEM)) => assert!(named, "ENOMEM after the delete removed the snapshot: {context:?}"),
            other => panic!("snapshot delete returned {other:?}: {context:?}"),
        }
        assert_eq!(fs.read_only(), Ok(false), "{context:?}");
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_103);
        assert_eq!(snapshot_names(&cold).iter().any(|name| name == DESTINATION), named, "{context:?}");
        points
    };
    let total = case(0);
    assert!(total > 0);
    for ordinal in 1..=total { case(ordinal); }
}

/// Mount with an acknowledged write, then park N under held memory.
fn parked_mount(id: usize) -> (Arc<Disk>, Arc<Fs>, Arc<VNode>, u64) {
    use super::dirty_heap_bound::refuse_allocation;
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, id);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    super::memory::hold(true);
    // The first INODE copy is in the dirty drain on this fixture.
    let (refused, _) = refuse_allocation(Inode::default().encode().len(), 1, || {
        super::measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true))
    });
    assert_eq!(refused, Err(Errno(ENOMEM)), "the refusal was not in preparation");
    assert!(fs.inner.state.lock().parked.is_some(), "N was not parked");
    (disk, fs, node, generation)
}

// Review C7 on #3362: shutdown while N waits for memory. Its sync times out
// because the heap still refuses, which is not a storage failure: the mount
// must not latch, admission must reopen, and N must publish once memory frees.
#[test]
fn e1_15b_shutdown_under_refusal_keeps_the_mount_and_parked_n() {
    let (disk, fs, node, generation) = parked_mount(2_415_156_104);
    let result = fs.shutdown("e1-15b", 0);
    let (failure, closed) = { let state = fs.inner.state.lock(); (state.failure.get().copied(), state.closed) };
    super::memory::hold(false);
    assert_eq!(result, Err(Errno(ENOMEM)), "shutdown did not report the refusal");
    assert_eq!((failure, closed), (None, false), "shutdown latched or kept admission closed");
    writable_with_acknowledged_bytes(&fs, &node, "after the refused shutdown");
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "N did not publish once memory freed");
    let (_, cold) = mount(disk.image(), false, 2_415_156_105);
    assert_eq!(read_at(&cold, &open(&cold, b"file"), 0, PREFIX.len()), PREFIX);
}

// Review C2 on #3362 (second review): N installs just after shutdown's sync
// reaches its deadline, so install clears the memory wait before shutdown
// reads it. The timeout was still spent waiting for memory: shutdown must
// report ENOMEM without latching, and the N+1 write it was waiting for must
// publish afterwards.
#[test]
fn e1_15b_shutdown_whose_n_installs_at_its_deadline_keeps_n_plus_1() {
    const NEXT: &[u8] = b"next";
    let (disk, fs, node, generation) = parked_mount(2_415_156_110);
    assert_eq!(write_at(&fs, &node, BLOCK_SIZE as u64, NEXT), Ok(NEXT.len()));
    let installed = Rc::new(RefCell::new(None));
    let (seen, worker) = (installed.clone(), fs.clone());
    super::measurement::on_sync_timeout(Box::new(move || {
        super::memory::hold(false);
        let published = super::measurement::as_worker(&worker, || worker.commit_generation_up_to(0, generation, true));
        let state = worker.inner.state.lock();
        *seen.borrow_mut() = Some((published, state.parked.is_none(), state.memory_wait.is_none()));
    }));
    let result = fs.shutdown("e1-15b", 0);
    assert_eq!(installed.borrow_mut().take(), Some((Ok(true), true, true)),
        "N did not install, clearing the memory wait, at the sync's deadline");
    let (failure, closed) = { let state = fs.inner.state.lock(); (state.failure.get().copied(), state.closed) };
    assert_eq!(result, Err(Errno(ENOMEM)), "shutdown did not report the memory wait it timed out in");
    assert_eq!((failure, closed), (None, false), "shutdown latched or kept admission closed");
    writable_with_acknowledged_bytes(&fs, &node, "after the refused shutdown");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_111);
    let cold_node = open(&cold, b"file");
    assert_eq!(read_at(&cold, &cold_node, 0, PREFIX.len()), PREFIX);
    assert_eq!(read_at(&cold, &cold_node, BLOCK_SIZE as u64, NEXT.len()), NEXT, "the N+1 write was lost");
}

// Review C7: a mount that fails while N is parked still completes N. Its
// shutdown abandons N, waking N's receipts and releasing N's grants, before
// the worker stops.
#[test]
fn e1_15b_shutdown_of_a_failed_mount_abandons_parked_n() {
    let (_disk, fs, _node, _) = parked_mount(2_415_156_106);
    let waiter = {
        let mut state = fs.inner.state.lock();
        state.fail("host-check", Errno(EIO));
        state.parked.as_ref().map(|parked| parked.grants.blocks)
    };
    super::memory::hold(false);
    assert!(waiter.is_some());
    // A failed mount's teardown reports its loss and returns (M1).
    let _ = fs.shutdown("e1-15b", 0);
    let state = fs.inner.state.lock();
    assert!(state.parked.is_none(), "shutdown left N parked with its receipts waiting");
    assert_eq!(state.reservations.outstanding(), 0, "N's grants were not released");
}

// Review M9 on #3362: a preparation refused on the commit worker parks N.
// Parking must not wake the worker, which would run again at once instead of
// after its retry delay, and under sustained refusal spin through preparation.
#[test]
fn e1_15b_parking_leaves_the_worker_to_its_retry_delay() {
    use super::dirty_heap_bound::refuse_allocation;
    let (_disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_101);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    super::memory::hold(true);
    let observed = fs.inner.signal.worker.epoch();
    // The first INODE copy is in the dirty drain on this fixture.
    let (refused, _) = refuse_allocation(Inode::default().encode().len(), 1, || {
        super::measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true))
    });
    let woke = fs.inner.signal.worker.epoch() != observed;
    let parked = fs.inner.state.lock().parked.is_some();
    super::memory::hold(false);
    assert_eq!(refused, Err(Errno(ENOMEM)), "the refusal was not in preparation");
    assert!(parked, "N was not parked");
    assert!(!woke, "parking woke the commit worker");
    writable_with_acknowledged_bytes(&fs, &node, "after parking");
}

// Review C1 on #3362: after a refused replay step dropped its copy, the copy
// taken again from N's installed view can be refused too, including in its
// space maps. That second refusal must also leave the replay to restart,
// with N+1's record attached and the mount writable.
#[test]
fn e1_15b_refused_replay_copy_restarts_the_replay() {
    refused_replay_copy_restarts(super::measurement::ReplayMode::Shares);
}

// Design 6.1: the same refusals in the worker's replay without the mount
// lock. A refused round parks its segments; the next pass restarts from N's
// installed view and applies the parked segments again, then the log.
#[test]
fn refused_off_lock_replay_restarts_the_replay() {
    refused_replay_copy_restarts(super::measurement::ReplayMode::Deferred);
}

// Defect: only a commit's own refusals asked for a process to end when swap waits for
// the mount. The replay before the next freeze waited for memory that no other gave.
#[test]
fn a_refused_replay_on_the_mount_of_swap_asks_for_a_process_to_end() {
    use super::measurement::ReplayMode;
    super::memory::SERVES_SWAP.set(true);
    for (at, mode) in [ReplayMode::Shares, ReplayMode::Deferred].into_iter().enumerate() {
        let (_disk, fs) = mount(image(16384, 64, &[(b"file", 2, b'A')]), true, 2_415_156_262 + at);
        super::measurement::set_replay_mode(&fs, mode);
        let node = open(&fs, b"file");
        assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
        let (live, handle) = (fs.clone(), node.clone());
        commit_with(&fs, "publication", true, move || {
            assert_eq!(write_at(&live, &handle, BLOCK_SIZE as u64, b"next"), Ok(4));
        });
        let commit = || super::measurement::as_worker(&fs, || fs.commit_generation_up_to(0, u64::MAX, true));
        let asked = || {
            // Replay starts by reading the stored inode for the accepted write.
            let refused = super::dirty_heap_bound::refuse_allocation(Inode::default().encode().len(), 1, commit);
            assert_eq!(refused, (Err(Errno(ENOMEM)), true), "{mode:?}");
            super::memory::ASKED.take().len()
        };
        assert_eq!([asked(), asked(), asked()], [0, 1, 1], "{mode:?}");
        assert_eq!(commit(), Ok(true), "{mode:?}");
        assert_eq!(read_at(&fs, &node, BLOCK_SIZE as u64, 4), b"next");
    }
}

/// One replay step in `mode`: a holder's share, or the worker's replay
/// without the lock. Whether the replay completed.
fn replay_step(fs: &Fs, mode: super::measurement::ReplayMode) -> bool {
    match mode {
        super::measurement::ReplayMode::Shares => fs.inner.state.lock().materialize(),
        _ => super::measurement::replay_away(fs).is_ok() && !fs.inner.state.lock().replaying(),
    }
}

fn refused_replay_copy_restarts(mode: super::measurement::ReplayMode) {
    use super::dirty_heap_bound::{refuse_allocation, sweep_allocation};
    // Ordinal 0 counts the second share's allocations without refusing one.
    let case = |ordinal: usize| -> usize {
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 2, b'A')]), true, 2_415_156_096);
        super::measurement::set_replay_mode(&fs, mode);
        let node = open(&fs, b"file");
        assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
        let (live, handle) = (fs.clone(), node.clone());
        commit_with(&fs, "publication", true, move || {
            assert_eq!(write_at(&live, &handle, BLOCK_SIZE as u64, b"next"), Ok(4));
            live.create(ROOT_DIR, b"next-file", regular()).unwrap();
        });
        // Replay starts by reading the stored inode for the accepted write.
        let (done, refused) = refuse_allocation(Inode::default().encode().len(), 1, || replay_step(&fs, mode));
        assert!(refused && !done, "the first replay share was not refused");
        assert!(fs.inner.state.lock().next_files.is_none(), "the refused share kept its copy");
        let (done, points) = sweep_allocation(ordinal, || replay_step(&fs, mode));
        // Read before any foreground call, which helps the replay along.
        let attached = fs.inner.state.lock().files.log.is_some();
        let context = (ordinal, points, done, fs.failure());
        assert!(done || attached, "N+1's record was detached: {context:?}");
        writable_with_acknowledged_bytes(&fs, &node, context);
        assert_eq!(read_at(&fs, &node, BLOCK_SIZE as u64, 4), b"next", "{context:?}");
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_097);
        let cold_node = open(&cold, b"file");
        assert_eq!(read_at(&cold, &cold_node, 0, PREFIX.len()), PREFIX, "{context:?}");
        assert_eq!(read_at(&cold, &cold_node, BLOCK_SIZE as u64, 4), b"next", "{context:?}");
        assert!(cold.lookup(ROOT_DIR, b"next-file").is_ok(), "{context:?}");
        points
    };
    let total = case(0);
    assert!(total > 0);
    for ordinal in 1..=total { case(ordinal); }
}

#[derive(Clone, Copy, Debug)]
enum NamespaceEdit { Create, Rename, Unlink, Snapshot, EmptyRoot, DeleteRoot }

impl NamespaceEdit {
    fn run(self, fs: &Fs, ino: u64) -> Result<(), Errno> {
        match self {
            Self::Create => fs.create(ROOT_DIR, DESTINATION, regular()).map(|_| ()),
            Self::Rename => fs.rename(ROOT_DIR, b"victim", ROOT_DIR, DESTINATION,
                RenameMode::Replace, &|_, _, _, _| Ok(())),
            Self::Unlink => fs.remove(ROOT_DIR, b"victim", Remove {
                directory: false, expected: ino, owner: Kuid::ROOT, parent: fs.getattr(ROOT_DIR)?.attrs,
            }),
            Self::Snapshot => fs.snapshot_request(&snapshot(DESTINATION, 0), true),
            Self::EmptyRoot => fs.snapshot_request(&snapshot(DESTINATION, SNAPSHOT_EMPTY), true),
            Self::DeleteRoot => fs.snapshot_request(&snapshot(DESTINATION, 0), false),
        }
    }

    fn check(self, fs: &Fs, applied: bool) {
        let victim = fs.lookup(ROOT_DIR, b"victim").is_ok();
        let destination = fs.lookup(ROOT_DIR, DESTINATION).is_ok();
        let named = || snapshot_names(fs).iter().any(|name| name == DESTINATION);
        match self {
            Self::Create => assert!(victim && destination == applied),
            Self::Rename => assert!(victim != applied && destination == applied),
            Self::Unlink => assert_eq!(victim, !applied),
            Self::Snapshot | Self::EmptyRoot => assert_eq!(named(), applied),
            Self::DeleteRoot => assert_eq!(named(), !applied),
        }
    }
}

fn namespace_refusals(edit: NamespaceEdit, bytes: usize) {
    let base = image(16384, 64, &[(b"file", 1, b'A'), (b"victim", 0, 0)]);
    for nth in 1.. {
        let (disk, fs) = mount(base.clone(), true, 2_415_156_084);
        if matches!(edit, NamespaceEdit::DeleteRoot) {
            fs.snapshot_request(&snapshot(DESTINATION, 0), true).unwrap();
        }
        let node = open(&fs, b"file");
        assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
        let ino = fs.lookup(ROOT_DIR, b"victim").unwrap();
        let (result, refused) = super::dirty_heap_bound::refuse_allocation(bytes, nth, || edit.run(&fs, ino));
        let context = (edit, bytes, nth, result);
        writable_with_acknowledged_bytes(&fs, &node, context);
        let applied = match result {
            Ok(()) => true,
            Err(Errno(ENOMEM)) if refused => false,
            other => panic!("namespace operation returned {other:?}: {context:?}"),
        };
        edit.check(&fs, applied);
        fs.create(ROOT_DIR, b"after-pressure", regular()).unwrap();
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_085);
        assert_eq!(read_at(&cold, &open(&cold, b"file"), 0, PREFIX.len()), PREFIX, "{context:?}");
        assert!(cold.lookup(ROOT_DIR, b"after-pressure").is_ok(), "{context:?}");
        edit.check(&cold, applied);
        if !refused { break; }
    }
}

#[test]
fn e1_15b_create_refusals_preserve_acknowledged_writes() {
    namespace_refusals(NamespaceEdit::Create, DESTINATION.len());
}

#[test]
fn e1_15b_rename_refusals_preserve_acknowledged_writes() {
    namespace_refusals(NamespaceEdit::Rename, DESTINATION.len());
}

#[test]
fn e1_15b_unlink_refusals_preserve_acknowledged_writes() {
    namespace_refusals(NamespaceEdit::Unlink, Inode::default().encode().len());
}

#[test]
fn e1_15b_snapshot_create_refusals_preserve_acknowledged_writes() {
    namespace_refusals(NamespaceEdit::Snapshot, 65 + DESTINATION.len());
}

#[test]
fn e1_15b_empty_root_refusals_preserve_acknowledged_writes() {
    let decoded_node = 2 * core::mem::size_of::<usize>() + core::mem::size_of::<super::super::btree::Node>();
    namespace_refusals(NamespaceEdit::EmptyRoot, decoded_node);
}

#[test]
fn e1_15b_snapshot_delete_refusals_preserve_acknowledged_writes() {
    namespace_refusals(NamespaceEdit::DeleteRoot, format::NODE_SIZE);
}

// Review M2 on #3362 (second review): open(O_CREAT) and a pathname socket's
// bind create and open the inode in one call (create_open). With no file
// open, the open-inode set takes its first chunk for the new inode. Each
// refused allocation must be ENOMEM with no name made, live or cold.
#[test]
fn e1_15b_create_open_refusals_name_no_file() {
    use super::dirty_heap_bound::sweep_allocation;
    // Ordinal 0 counts the call's allocations without refusing one.
    let case = |ordinal: usize| -> usize {
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_114);
        let mut made = None;
        let (result, points) = sweep_allocation(ordinal, || fs.create_open(ROOT_DIR, DESTINATION,
            NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o600, 0, 0)), &mut |node| { made = Some(node); Ok(()) }));
        let context = (ordinal, points, result);
        assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{context:?}");
        assert_eq!(fs.lookup(ROOT_DIR, DESTINATION).is_ok(), result.is_ok(), "the name and the result disagree: {context:?}");
        assert_eq!(fs.read_only(), Ok(false), "{context:?}");
        drop(made);
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_115);
        assert_eq!(cold.lookup(ROOT_DIR, DESTINATION).is_ok(), result.is_ok(), "cold: {context:?}");
        points
    };
    let total = case(0);
    assert!(total > 0);
    for ordinal in 1..=total { case(ordinal); }
}

// Review M1 on #3362 (second review): N creates a snapshot and the delete runs
// in N+1 while N is frozen. The root's count is then N's, not N+1's own, so
// the release writes a new entry into N+1's count map. Each refused
// allocation of the delete must be ENOMEM with N+1's transaction healthy, and
// the mount must publish whichever outcome it reported.
#[test]
fn e1_15b_snapshot_delete_while_its_creation_is_frozen_keeps_the_mount_writable() {
    use super::dirty_heap_bound::sweep_allocation;
    // Ordinal 0 counts the delete's allocations without refusing one.
    let case = |ordinal: usize| -> usize {
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_112);
        let node = open(&fs, b"file");
        assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
        fs.inner.state.lock().files.snapshot(DESTINATION, false).unwrap();
        let live = fs.clone();
        let (result, points, poisoned) = commit_with(&fs, "publication", true, move || {
            assert!(live.inner.state.lock().pending.is_some(), "N is not frozen");
            // The delete's step under the mount lock (snapshot_request),
            // without its sync, which waits for this publication.
            let (result, points) = sweep_allocation(ordinal, || live.inner.state.lock().files.delete_root(DESTINATION));
            (result, points, live.inner.state.lock().files.files.poisoned())
        });
        let context = (ordinal, points, result);
        assert!(!poisoned, "a refused delete poisoned N+1: {context:?}");
        let applied = match result {
            Ok(()) => true,
            // A refused read is a metadata allocation failure: by errno.
            Err(error) if errno(error) == Errno(ENOMEM) => false,
            Err(_) => panic!("snapshot delete failed: {context:?}"),
        };
        writable_with_acknowledged_bytes(&fs, &node, context);
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_113);
        assert_eq!(read_at(&cold, &open(&cold, b"file"), 0, PREFIX.len()), PREFIX, "{context:?}");
        assert_eq!(snapshot_names(&cold).iter().any(|name| name == DESTINATION), !applied, "{context:?}");
        points
    };
    let total = case(0);
    assert!(total > 0);
    for ordinal in 1..=total { case(ordinal); }
}

// Review C4 on #3362: a snapshot published by an earlier generation has no
// cached reference count until a change of the live tree copies the shared
// root. A delete that comes first reads the count from SPACE. Each refused
// allocation of the delete must be ENOMEM with the ROOT kept and the
// transaction healthy, so the mount takes later writes and publishes them.
#[test]
fn e1_15b_published_snapshot_delete_refusals_keep_the_mount_writable() {
    use super::dirty_heap_bound::sweep_allocation;
    let base = {
        let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A'), (b"victim", 0, 0)]), true, 2_415_156_098);
        fs.snapshot_request(&snapshot(DESTINATION, 0), true).unwrap();
        disk.image()
    };
    // Ordinal 0 counts the delete's allocations without refusing one.
    let case = |ordinal: usize| -> usize {
        let (disk, fs) = mount(base.clone(), true, 2_415_156_100);
        // Mount decoded the SPACE nodes for its FREE index. Drop them, as
        // the cache's own bound can, so the delete decodes the count's leaf.
        fs.inner.decoded.clear();
        let (result, points) = sweep_allocation(ordinal, || NamespaceEdit::DeleteRoot.run(&fs, 0));
        let context = (ordinal, points, result, fs.failure());
        assert!(!fs.inner.state.lock().files.files.poisoned(), "{context:?}");
        assert_eq!(fs.read_only(), Ok(false), "{context:?}");
        let applied = match result {
            Ok(()) => true,
            Err(Errno(ENOMEM)) => false,
            other => panic!("snapshot delete returned {other:?}: {context:?}"),
        };
        NamespaceEdit::DeleteRoot.check(&fs, applied);
        let node = open(&fs, b"file");
        assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()), "{context:?}");
        fs.create(ROOT_DIR, b"after-pressure", regular()).unwrap();
        publish_open(&fs);
        let (_, cold) = mount(disk.image(), false, 2_415_156_099);
        assert_eq!(read_at(&cold, &open(&cold, b"file"), 0, PREFIX.len()), PREFIX, "{context:?}");
        assert!(cold.lookup(ROOT_DIR, b"after-pressure").is_ok(), "{context:?}");
        NamespaceEdit::DeleteRoot.check(&cold, applied);
        points
    };
    let total = case(0);
    assert!(total > 0);
    for ordinal in 1..=total { case(ordinal); }
}

#[derive(Clone, Copy, Debug)]
enum Sweep {
    Publish,
    Replay,
    // Review C6 on #3362: N+1 opens and closes an inode, whose records
    // replay onto N's installed view.
    ReplayOpen,
    // Design 6.1: `Replay` and `ReplayOpen` in the worker's replay without
    // the mount lock (they sweep holders' shares).
    ReplayAway,
    ReplayAwayOpen,
    // Review C6: retention moves a touched inode's times into the open
    // generation's touch map.
    RetainTouch,
    // Review C6: a snapshot create into a catalogue whose ordered-map
    // node is full.
    Catalogue,
    // Review C2 on #3362: a write extends a file whose inode is in a leaf
    // this generation has not copied, after an acknowledged write elsewhere.
    ExtendingWrite,
    // Review C2's shrink path (DEV-93(4)): a resize to a partial block
    // edits a dirty page past the new EOF and trims a published extent.
    Shrink,
    AdmitWrite,
    AdmitEdit(NamespaceEdit),
    Edit(NamespaceEdit),
}

const SWEEPS: &[Sweep] = &[
    Sweep::Publish,
    Sweep::Replay,
    Sweep::ReplayOpen,
    Sweep::ReplayAway,
    Sweep::ReplayAwayOpen,
    Sweep::RetainTouch,
    Sweep::Catalogue,
    Sweep::ExtendingWrite,
    Sweep::Shrink,
    Sweep::AdmitWrite,
    Sweep::AdmitEdit(NamespaceEdit::Create),
    Sweep::AdmitEdit(NamespaceEdit::Rename),
    Sweep::AdmitEdit(NamespaceEdit::Unlink),
    Sweep::Edit(NamespaceEdit::Create),
    Sweep::Edit(NamespaceEdit::Rename),
    Sweep::Edit(NamespaceEdit::Unlink),
    Sweep::Edit(NamespaceEdit::Snapshot),
    Sweep::Edit(NamespaceEdit::EmptyRoot),
    Sweep::Edit(NamespaceEdit::DeleteRoot),
];

fn sweep_case(case: Sweep, ordinal: usize) -> usize {
    use super::dirty_heap_bound::sweep_allocation;

    const NEXT: &[u8] = b"later write";
    let base = image(16384, 64, &[(b"file", 2, b'A'), (b"victim", 0, 0)]);
    let (disk, fs) = mount(base, true, 2_415_156_090);
    let mode = match case {
        Sweep::Replay | Sweep::ReplayOpen => super::measurement::ReplayMode::Shares,
        Sweep::ReplayAway | Sweep::ReplayAwayOpen => super::measurement::ReplayMode::Deferred,
        _ => super::measurement::ReplayMode::Away,
    };
    super::measurement::set_replay_mode(&fs, mode);
    // std lists a thread-local's destructor at its first use, which allocates
    // and cannot fail: that is before the sweep, not a point of it.
    super::measurement::on_snapshot_sync(None);
    super::measurement::on_snapshot_synced(None);
    super::measurement::on_part_copy(None);
    if matches!(case, Sweep::Edit(NamespaceEdit::DeleteRoot)) {
        fs.snapshot_request(&snapshot(DESTINATION, 0), true).unwrap();
    }
    if matches!(case, Sweep::Catalogue) {
        // Eleven entries fill one node of alloc's ordered map, so the
        // catalogue's next insert must split it.
        for i in 0u8.. {
            if fs.inner.state.lock().roots.len() >= 11 { break; }
            fs.snapshot_request(&snapshot(&[b's', b'0' + i / 10, b'0' + i % 10], 0), true).unwrap();
        }
    }
    if matches!(case, Sweep::ExtendingWrite) {
        // Enough inodes that the last one's item is in another leaf than
        // the acknowledged file's.
        for i in 0..300u32 {
            let name = [b'f', b'0' + (i / 100) as u8, b'0' + (i / 10 % 10) as u8, b'0' + (i % 10) as u8];
            fs.create(ROOT_DIR, &name, regular()).unwrap();
        }
    }
    if matches!(case, Sweep::Shrink) {
        // Three published blocks, so the shrink keeps block 1 as a partial
        // tail and trims block 2's extent.
        fs.create(ROOT_DIR, b"cut", regular()).unwrap();
        let cut = open(&fs, b"cut");
        assert_eq!(write_at(&fs, &cut, 0, &[b'C'; 3 * BLOCK_SIZE]), Ok(3 * BLOCK_SIZE));
    }
    let node = open(&fs, b"file");
    let victim = fs.lookup(ROOT_DIR, b"victim").unwrap();
    // Initialize the host-only publication measurements before injection.
    publish_open(&fs);
    i7::take_publishers(fs.inner.mounted_root.device.identity);
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let next_offset = BLOCK_SIZE as u64;
    let mut next = false;
    let mut edited = None;
    let points = match case {
        Sweep::Publish => {
            let generation = fs.inner.state.lock().durable.generation + 1;
            let (result, points) = sweep_allocation(ordinal, || {
                fs.commit_generation_up_to(0, generation, true)
            });
            writable_with_acknowledged_bytes(&fs, &node, (case, ordinal, result));
            if result == Err(Errno(ENOMEM)) {
                assert_eq!(fs.inner.state.lock().durable.generation, generation - 1);
                assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
            } else {
                assert_eq!(result, Ok(true));
            }
            points
        }
        Sweep::Replay | Sweep::ReplayAway => {
            let (live, handle) = (fs.clone(), node.clone());
            commit_with(&fs, "publication", true, move || {
                assert!(live.inner.state.lock().pending.is_some());
                assert_eq!(write_at(&live, &handle, next_offset, NEXT), Ok(NEXT.len()));
                NamespaceEdit::Create.run(&live, victim).unwrap();
            });
            next = true;
            edited = Some((NamespaceEdit::Create, true));
            let (done, points) = sweep_allocation(ordinal, || replay_step(&fs, mode));
            // A refused share drops its copy; the replay restarts from N's
            // installed view (DEV-88(3)), and the publication below finishes it.
            assert!(done || (1..=points).contains(&ordinal), "the write and create fit in one replay share");
            points
        }
        Sweep::ReplayOpen | Sweep::ReplayAwayOpen => {
            let (live, handle) = (fs.clone(), node.clone());
            commit_with(&fs, "publication", true, move || {
                assert!(live.inner.state.lock().pending.is_some());
                assert_eq!(write_at(&live, &handle, next_offset, NEXT), Ok(NEXT.len()));
                // The open and the final close are N+1's records to replay.
                drop(open(&live, b"victim"));
                live.inner.state.lock().retain_open().unwrap();
                assert!(live.inner.state.lock().files.log.as_ref().is_some_and(|log| !log.is_empty()));
            });
            next = true;
            let (done, points) = sweep_allocation(ordinal, || replay_step(&fs, mode));
            assert!(done || (1..=points).contains(&ordinal), "the write, open and close fit in one replay share");
            points
        }
        Sweep::RetainTouch => {
            fs.touch(&node, true);
            let (result, points) = sweep_allocation(ordinal, || fs.inner.state.lock().retain_open());
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            points
        }
        Sweep::Catalogue => {
            let (result, points) = sweep_allocation(ordinal, || NamespaceEdit::Snapshot.run(&fs, victim));
            writable_with_acknowledged_bytes(&fs, &node, (case, ordinal, result));
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            edited = Some((NamespaceEdit::Snapshot, result.is_ok()));
            points
        }
        Sweep::ExtendingWrite => {
            let far = open(&fs, b"f299");
            let (result, points) = sweep_allocation(ordinal, || write_at(&fs, &far, 0, NEXT)
                .map(|bytes| assert_eq!(bytes, NEXT.len())).map_err(WriteError::errno));
            writable_with_acknowledged_bytes(&fs, &node, (case, ordinal, result));
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            let expected: &[u8] = if result.is_ok() { NEXT } else { &[] };
            assert_eq!(read_at(&fs, &far, 0, NEXT.len()), expected);
            fs.fsync(&far, false).unwrap();
            let (_, cold) = mount(disk.image(), false, 2_415_156_107);
            assert_eq!(read_at(&cold, &open(&cold, b"f299"), 0, NEXT.len()), expected);
            points
        }
        Sweep::Shrink => {
            let cut = open(&fs, b"cut");
            // A dirty page past the new EOF, which the shrink edits.
            let block = BLOCK_SIZE as u64;
            assert_eq!(write_at(&fs, &cut, 2 * block, &[b'D'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
            let before = read_at(&fs, &cut, 0, 3 * BLOCK_SIZE);
            let size = BLOCK_SIZE + 100;
            let (result, points) = sweep_allocation(ordinal, || fs.resize(&cut, size as u64, false, &|_| Ok(())));
            writable_with_acknowledged_bytes(&fs, &node, (case, ordinal, result));
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            // A refusal leaves the pages, the extents and the size as they were.
            let expected = if result.is_ok() { &before[..size] } else { &before[..] };
            assert_eq!(cut.size.load(Ordering::Acquire), expected.len() as u64, "{ordinal}: {result:?}");
            assert!(read_at(&fs, &cut, 0, 3 * BLOCK_SIZE) == expected, "{ordinal}: {result:?}");
            fs.fsync(&cut, false).unwrap();
            let (_, cold) = mount(disk.image(), false, 2_415_156_108);
            assert!(read_at(&cold, &open(&cold, b"cut"), 0, 3 * BLOCK_SIZE) == expected, "{ordinal}: cold {result:?}");
            points
        }
        Sweep::AdmitWrite | Sweep::AdmitEdit(_) => {
            let (live, handle) = (fs.clone(), node.clone());
            let (result, points) = commit_with(&fs, "publication", true, move || {
                assert!(live.inner.state.lock().pending.is_some());
                sweep_allocation(ordinal, || match case {
                    Sweep::AdmitWrite => write_at(&live, &handle, next_offset, NEXT)
                        .map(|bytes| assert_eq!(bytes, NEXT.len())).map_err(WriteError::errno),
                    Sweep::AdmitEdit(edit) => edit.run(&live, victim),
                    _ => unreachable!(),
                })
            });
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            if let Sweep::AdmitEdit(edit) = case {
                edited = Some((edit, result.is_ok()));
            } else {
                next = result.is_ok();
            }
            points
        }
        Sweep::Edit(edit) => {
            let (result, points) = sweep_allocation(ordinal, || edit.run(&fs, victim));
            writable_with_acknowledged_bytes(&fs, &node, (case, ordinal, result));
            assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{result:?}");
            edited = Some((edit, result.is_ok()));
            points
        }
    };
    let check = |view: &Fs, node: &VNode| {
        assert_eq!(read_at(view, node, 0, PREFIX.len()), PREFIX);
        let expected = if next { NEXT } else { &[b'A'; NEXT.len()] };
        assert_eq!(read_at(view, node, next_offset, NEXT.len()), expected);
        if let Some((edit, applied)) = edited {
            edit.check(view, applied);
        }
    };
    writable_with_acknowledged_bytes(&fs, &node, (case, ordinal));
    check(&fs, &node);
    fs.create(ROOT_DIR, b"after-pressure", regular()).unwrap();
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_091);
    check(&cold, &open(&cold, b"file"));
    assert!(cold.lookup(ROOT_DIR, b"after-pressure").is_ok());
    // The parent checks that the run reached `ordinal`.
    points
}

#[test]
fn e1_15b_allocation_point_sweep() {
    const CHILD: &str = "BREENFS_E1_15B_ALLOCATION_SWEEP";
    const POINTS: &str = "BREENFS_ALLOCATION_POINTS=";
    if let Ok(request) = std::env::var(CHILD) {
        let (case, ordinal) = request.split_once('/').unwrap();
        let points = sweep_case(SWEEPS[case.parse::<usize>().unwrap()], ordinal.parse().unwrap());
        println!("{POINTS}{points}");
        return;
    }

    // A refusal in an infallible container can abort. Isolate each ordinal
    // so the failure is reported with its operation and allocation number.
    let executable = std::env::current_exe().unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = alloc::format!("{module}::e1_15b_allocation_point_sweep");
    let child = |case, ordinal| {
        let output = std::process::Command::new(&executable)
            .args(["--exact", &test, "--nocapture"])
            .env(CHILD, alloc::format!("{case}/{ordinal}"))
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let points = stdout.lines().find_map(|line| line.strip_prefix(POINTS))
            .and_then(|points| points.parse::<usize>().ok());
        if output.status.success() {
            if let Some(points) = points { return Ok(points); }
        }
        Err(alloc::format!("{}\n{}\n{}", output.status, stdout,
            String::from_utf8_lossy(&output.stderr)))
    };
    let mut failures = Vec::new();
    for (index, case) in SWEEPS.iter().enumerate() {
        let points = child(index, 0).unwrap_or_else(|error| panic!("{case:?} baseline: {error}"));
        assert!(points != 0 || matches!(case, Sweep::Replay | Sweep::ReplayAway), "{case:?} made no allocations");
        println!("{case:?} has {points} allocation points");
        // Each ordinal is a process launch (about 4,100 across the 17 cases, a
        // minute). The default run refuses a deterministic sample of each
        // case: its first 8 allocations, each multiple of ceil(points / 24) and
        // its last. The pre-merge tier (BREENIX_PREMERGE=1) refuses each of the
        // `points` allocations.
        let stride = points.div_ceil(24).max(1);
        let sampled = |ordinal: usize| {
            cfg!(premerge) || ordinal <= 8 || ordinal % stride == 0 || ordinal == points
        };
        for ordinal in (1..=points).filter(|&ordinal| sampled(ordinal)) {
            match child(index, ordinal) {
                Ok(reached) if reached >= ordinal => {}
                // Edit(EmptyRoot)'s count differs by one between launches
                // (797 and 798 at d71c594e9), so a launch can end one short
                // of the baseline's last ordinal. Any other miss fails.
                Ok(reached) if ordinal == points && reached + 1 == points => {
                    println!("{case:?}: this launch made {reached} allocations, one short of the baseline");
                }
                Ok(reached) => {
                    failures.push(alloc::format!("{case:?} allocation {ordinal}: the run made only {reached}"));
                    break;
                }
                Err(error) => {
                    failures.push(alloc::format!("{case:?} allocation {ordinal}: {error}"));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// Review C2: deleting a snapshot drops its tree's reference before the ROOT
// removal reserves its queue slot. A refused slot must not publish the
// reference drop with the ROOT still naming the tree.
#[test]
fn refused_snapshot_deletion_keeps_the_snapshot_whole() {
    // The ROOT change queue's first reservation: four records.
    let queue = 4 * core::mem::size_of::<super::super::txn::RootChange>();
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_063);
    fs.snapshot_request(&snapshot(b"keep", 0), true).unwrap();
    let refused = super::dirty_heap_bound::fail_allocation(queue, 1,
        || fs.snapshot_request(&snapshot(b"keep", 0), false));
    assert!(refused.is_err(), "the refused ROOT slot did not fail the deletion");
    if !fs.inner.state.lock().failed {
        assert_eq!(refused, Err(Errno(ENOMEM)));
        assert!(snapshot_names(&fs).contains(&b"keep".to_vec()), "ENOMEM after the deletion removed the snapshot");
    }
    publish_open(&fs);
    let (cold_disk, cold) = mount(disk.image(), false, 2_415_156_064);
    assert!(snapshot_names(&cold).contains(&b"keep".to_vec()), "the cold image lost the snapshot");
    // Each tree's root node has one reference per ROOT record naming it.
    let sb = cold.inner.state.lock().durable.clone();
    let items = super::super::recover::space_items(&super::super::commit::DeviceStore(cold_disk.as_ref()), &sb).unwrap();
    let roots: Vec<u64> = items.iter().filter(|(key, _)| key.item_type == format::ROOT)
        .map(|(_, bytes)| Root::decode(bytes).unwrap().root.addr).collect();
    for &addr in &roots {
        let named = roots.iter().filter(|&&other| other == addr).count() as u32;
        let count = items.iter().find(|(key, _)| key.item_type == format::REF && key.object == addr)
            .map(|(_, bytes)| format::Ref::decode(bytes).unwrap().refcount);
        assert_eq!(count, Some(named), "root node {addr} is named by {named} ROOT records");
    }
}

// Review C3: the frozen layer is allocated before any map moves into it. A
// refusal there leaves the generation open, as a refused write group does.
#[test]
fn refused_frozen_layer_leaves_the_generation_to_retry() {
    let layer = 2 * core::mem::size_of::<usize>() + core::mem::size_of::<super::super::txn::Frozen>();
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_065);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let generation = fs.inner.state.lock().durable.generation + 1;
    let refused = super::dirty_heap_bound::fail_allocation(layer, 1,
        || fs.commit_generation_up_to(0, generation, true));
    assert_eq!(refused, Err(Errno(ENOMEM)), "a refused frozen layer did not return ENOMEM");
    assert!(!fs.inner.state.lock().failed, "a refused frozen layer failed the mount");
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "the retry did not publish");
    let (_, cold) = mount(disk.image(), false, 2_415_156_066);
    let cold_node = open(&cold, b"file");
    assert!(read_at(&cold, &cold_node, 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE], "cold bytes after the retry");
}

// Review C4: while N is frozen, an overwrite records N+1's inode change for
// replay. Its copy of the stored INODE item is taken after the page edit. A
// refused copy must not leave the new bytes staged under an ENOMEM.
#[test]
fn refused_replay_inode_copy_leaves_the_overwrite_unstaged() {
    // The stored INODE item's copy: the second 128-byte allocation of the
    // write, after admission's inode read.
    const INODE_COPY: usize = 2;
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_067);
    let node = open(&fs, b"file");
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let (live, handle) = (fs.clone(), node.clone());
    let (refused, failed, page) = commit_with(&fs, "publication", true, move || {
        let refused = super::dirty_heap_bound::fail_allocation(Inode::default().encode().len(), INODE_COPY,
            || write_at(&live, &handle, 0, &[b'X'; BLOCK_SIZE]));
        let failed = live.inner.state.lock().failed;
        (refused, failed, read_at(&live, &handle, 0, BLOCK_SIZE))
    });
    assert!(refused.is_err(), "the refused inode copy did not fail the write");
    if !failed {
        assert_eq!(refused, Err(WriteError::Filesystem(Errno(ENOMEM))));
        assert!(page == [b'N'; BLOCK_SIZE], "ENOMEM after the overwrite staged its bytes");
        fs.fsync(&node, false).unwrap();
    }
    let (_, cold) = mount(disk.image(), false, 2_415_156_068);
    let cold_node = open(&cold, b"file");
    assert!(read_at(&cold, &cold_node, 0, BLOCK_SIZE) == [b'N'; BLOCK_SIZE], "cold bytes after the refused overwrite");
}

// Review M1: a successful resize must leave the VNode at the new size even
// when the refresh after the inode edit cannot read the inode back.
#[test]
fn resize_publishes_its_size_when_the_refresh_is_refused() {
    // The refresh's inode read: the third 128-byte allocation of the resize,
    // after the prepared inode edit's staged copy and planned value, which
    // the edit then uses (review C2 on #3362).
    const REFRESH_COPY: usize = 3;
    let (_, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_069);
    let node = open(&fs, b"file");
    let grown = 3 * BLOCK_SIZE as u64;
    let resized = super::dirty_heap_bound::fail_allocation(Inode::default().encode().len(), REFRESH_COPY,
        || fs.resize(&node, grown, false, &|_| Ok(())));
    assert_eq!(resized, Ok(()), "the refusal was not the refresh's");
    assert_eq!(node.size.load(Ordering::Acquire), grown, "the VNode kept the old size");
    assert!(read_at(&fs, &node, 2 * BLOCK_SIZE as u64, BLOCK_SIZE) == [0; BLOCK_SIZE], "an early EOF after the extension");
}

// Review M4: a snapshot's change is in the open generation before its sync
// asks for a receipt. A refused receipt must not report the snapshot as
// failed when the next commit publishes it.
#[test]
fn refused_receipt_does_not_fail_a_published_snapshot() {
    // The first receipt is the snapshot's own sync, before its change.
    let (disk, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_070);
    measurement::refuse_receipt(2);
    let created = fs.snapshot_request(&snapshot(b"made", 0), true);
    measurement::refuse_receipt(0);
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_071);
    let durable = snapshot_names(&cold).contains(&b"made".to_vec());
    assert_eq!(created.is_ok(), durable, "the snapshot's result {created:?} disagrees with the cold image");
}

// Review M5: snapshot status reads the durable SPACE tree through the node
// cache. A refused node buffer is an allocation failure, not an I/O error.
#[test]
fn refused_status_read_reports_enomem() {
    let (_, fs) = mount(image(16384, 64, &[(b"file", 1, b'A')]), true, 2_415_156_072);
    let status = super::dirty_heap_bound::fail_allocation(format::NODE_SIZE, 1, || fs.snapshot_status());
    assert_eq!(status.err(), Some(Errno(ENOMEM)));
}

// Review M3 on #3362 (DEV-97(3)): a shrink planned the EXTENT deletions of
// its trim into one edit pool, so its temporary heap grew with the file's
// extent count. The heap allowance below holds one trim batch, not the whole
// trim, so these checks need the trim to run in bounded batches.
const FRAGMENTS: u64 = 400;
const TRIM_HEADROOM: usize = 8 * 1024 * 1024;
const FRAGMENT: u8 = b'F';

/// An image whose file "frag" maps FRAGMENTS one-block extents, one per
/// even block, so no two of its extents are adjacent.
fn fragmented_image() -> Vec<u8> {
    let total_blocks = 16384u64;
    let disk = Disk(HostMutex::new(vec![0; total_blocks as usize * BLOCK_SIZE]));
    let sb = Superblock { fs_uuid: [0x5d; 16], generation: 1, slot: 1, total_blocks, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x34; 16], ..Superblock::default() };
    let at = Time { seconds: 0, nanos: 0 };
    {
        let mut view = Files::format(super::super::commit::DeviceStore(&disk), &sb).unwrap();
        let ino = view.create(ROOT_DIR, b"frag", 0o644, at).unwrap();
        for fragment in 0..FRAGMENTS {
            view.write(&disk, ino, 2 * fragment * BLOCK_SIZE as u64, &[FRAGMENT; BLOCK_SIZE], at).unwrap();
        }
        view.fsync(&disk, &mut Committer::format(sb)).unwrap();
    }
    disk.0.into_inner().unwrap()
}
/// 512-byte sectors of one mapped block.
const BLOCK_SECTORS: u64 = BLOCK_SIZE as u64 / 512;
/// `breenfs-check --full` passes `bytes`. This module also builds in
/// vfs-host-tests, so it runs the checker artifact itself.
fn check_image(bytes: &[u8], tag: &str) {
    let path = std::env::temp_dir().join(alloc::format!("breenfs-m3-{}-{tag}.img", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
        .arg("--full").arg(&path).output().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn m3_truncating_a_fragmented_file_under_a_heap_cap_completes() {
    use super::dirty_heap_bound::with_heap_cap;
    let (disk, fs) = mount(fragmented_image(), true, 2_415_156_120);
    let node = open(&fs, b"frag");
    let block = BLOCK_SIZE as u64;
    let (truncated, synced, blocks) = with_heap_cap(TRIM_HEADROOM, || {
        let truncated = fs.resize(&node, block, false, &|_| Ok(()));
        let synced = fs.fsync(&node, false);
        // The commit worker publishes the remaining batches; with no worker
        // thread on the host, this thread runs its passes.
        for _ in 0..FRAGMENTS {
            if fs.getattr(node.ino).unwrap().blocks == BLOCK_SECTORS { break; }
            publish_open(&fs);
        }
        (truncated, synced, fs.getattr(node.ino).unwrap().blocks)
    });
    assert_eq!(truncated, Ok(()), "the shrink was refused under a heap that holds one trim batch");
    assert_eq!(synced, Ok(()));
    assert_eq!(blocks, BLOCK_SECTORS, "the trim did not finish");
    assert_eq!(read_at(&fs, &node, 0, 4 * BLOCK_SIZE), [FRAGMENT; BLOCK_SIZE]);
    let image = disk.image();
    check_image(&image, "m3-trimmed");
    let (_, cold) = mount(image, false, 2_415_156_121);
    let frag = open(&cold, b"frag");
    assert_eq!(cold.getattr(frag.ino).unwrap().blocks, BLOCK_SECTORS);
    assert_eq!(read_at(&cold, &frag, 0, 4 * BLOCK_SIZE), [FRAGMENT; BLOCK_SIZE]);
}

// DEV-97(3): the image a crash leaves between two trim batches holds the new
// size and the extents still to trim. It shows no stale byte, and a writable
// mount continues the trim: a growth finishes it before the file grows.
#[test]
fn m3_a_crash_between_trim_batches_resumes_at_mount() {
    use super::dirty_heap_bound::with_heap_cap;
    let (disk, fs) = mount(fragmented_image(), true, 2_415_156_122);
    let node = open(&fs, b"frag");
    let (block, old_size) = (BLOCK_SIZE as u64, node.size.load(Ordering::Acquire));
    let (truncated, synced) = with_heap_cap(TRIM_HEADROOM, ||
        (fs.resize(&node, block, false, &|_| Ok(())), fs.fsync(&node, false)));
    assert_eq!(truncated, Ok(()), "the shrink was refused under a heap that holds one trim batch");
    assert_eq!(synced, Ok(()));
    // The crash: the image as the shrink's own publication left it.
    let crashed = disk.image();
    drop((node, fs));
    {
        let (_, cold) = mount(crashed.clone(), false, 2_415_156_123);
        let frag = open(&cold, b"frag");
        assert_eq!(frag.size.load(Ordering::Acquire), block);
        assert!(cold.getattr(frag.ino).unwrap().blocks > BLOCK_SECTORS,
            "the shrink's publication left no trim in progress to crash in");
        assert_eq!(read_at(&cold, &frag, 0, 4 * BLOCK_SIZE), [FRAGMENT; BLOCK_SIZE]);
    }
    check_image(&crashed, "m3-crashed");
    let (disk, fs) = mount(crashed, true, 2_415_156_124);
    let frag = open(&fs, b"frag");
    // The mount serves the file with its trim pending (review M6): its
    // size is the recorded one and its bytes are the kept block's.
    assert_eq!(frag.size.load(Ordering::Acquire), block);
    assert_eq!(read_at(&fs, &frag, 0, 4 * BLOCK_SIZE), [FRAGMENT; BLOCK_SIZE]);
    // Growing past the old end finishes the trim first, and shows zeros
    // where the trimmed extents were.
    assert_eq!(fs.resize(&frag, old_size, false, &|_| Ok(())), Ok(()));
    let bytes = read_at(&fs, &frag, 0, old_size as usize);
    assert!(bytes[..BLOCK_SIZE] == [FRAGMENT; BLOCK_SIZE]);
    assert!(bytes[BLOCK_SIZE..].iter().all(|&byte| byte == 0), "a trimmed extent's bytes came back");
    assert_eq!(fs.fsync(&frag, false), Ok(()));
    let image = disk.image();
    check_image(&image, "m3-resumed");
    let (_, cold) = mount(image, false, 2_415_156_125);
    let bytes = read_at(&cold, &open(&cold, b"frag"), 0, old_size as usize);
    assert!(bytes[BLOCK_SIZE..].iter().all(|&byte| byte == 0), "a trimmed extent's bytes came back after remount");
}

#[test]
fn replayed_truncate_keeps_cached_blocks_equal_to_full_lookup() {
    use crate::fs::vfs::path_cache::lookup_attrs;

    let (_, fs) = mount(image(16384, 4096, &[(b"file", 0, 0)]), true, 2_415_156_202);
    let root = fs.open(ROOT_DIR).unwrap();
    let node = open(&fs, b"file");
    // One extent per dirty page after the drain, more than one trim batch.
    for page in 0..40 {
        let offset = 2 * page * BLOCK_SIZE as u64;
        assert_eq!(write_at(&fs, &node, offset, &[FRAGMENT; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    }

    let (live, parent, handle) = (fs.clone(), root.clone(), node.clone());
    commit_with(&fs, "publication", true, move || {
        live.resize(&handle, 0, false, &|_| Ok(())).unwrap();
        let scratch = live.read_attrs(handle.ino).unwrap();
        assert_eq!((scratch.size, scratch.blocks), (0, 0));
        assert_eq!(lookup_attrs(&parent, b"file"), Ok(Some(scratch)));
        assert_eq!(live.getattr(handle.ino), Ok(scratch));
    });

    let full = fs.read_attrs(node.ino).unwrap();
    assert_eq!(full.size, 0);
    assert!(full.blocks > 0, "the replay left no extents for the next trim batch");
    let by_path = lookup_attrs(&root, b"file").unwrap().unwrap();
    let by_inode = fs.getattr(node.ino).unwrap();
    assert_eq!((by_path, by_inode), (full, full));
}

// Review C1 on #3362: N+1 shrinks a file whose pages frozen N still holds,
// then writes past the new end. N's drain maps those pages, so N+1's trim,
// replayed onto N's installed view, leaves extents pending that N+1's view
// did not hold. The write must publish, and the bytes between the new end and
// the write must read as zeros, live and cold.
#[test]
fn c1_growth_after_a_shrink_during_a_freeze_finishes_the_replayed_trim() {
    const PAGES: u64 = 40;
    let block = BLOCK_SIZE as u64;
    let (disk, fs) = mount(image(16384, 4096, &[(b"file", 0, 0)]), true, 2_415_156_200);
    let node = open(&fs, b"file");
    // One page in each even block: N's drain maps each as its own extent,
    // more than one trim batch removes.
    for page in 0..PAGES {
        assert_eq!(write_at(&fs, &node, 2 * page * block, &[FRAGMENT; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    }
    let end = 2 * PAGES * block;
    let (live, handle) = (fs.clone(), node.clone());
    let (shrunk, grown) = commit_with(&fs, "publication", true, move || {
        (live.resize(&handle, 0, false, &|_| Ok(())), write_at(&live, &handle, end, b"Z"))
    });
    assert_eq!(shrunk, Ok(()));
    assert_eq!(grown, Ok(1));
    let mut expected = vec![0; end as usize + 1];
    expected[end as usize] = b'Z';
    assert!(read_at(&fs, &node, 0, expected.len()) == expected, "a truncated byte came back after the replay");
    publish_open(&fs);
    assert_eq!(fs.read_only(), Ok(false), "the replayed growth failed the mount: {:?}", fs.failure());
    assert_eq!(fs.fsync(&node, false), Ok(()));
    assert!(read_at(&fs, &node, 0, expected.len()) == expected, "live bytes after the growth published");
    let image = disk.image();
    check_image(&image, "c1-grown");
    let (_, cold) = mount(image, false, 2_415_156_201);
    assert!(read_at(&cold, &open(&cold, b"file"), 0, expected.len()) == expected, "cold bytes");
}

/// The superblock of the image's newest valid generation.
fn newest_superblock(disk: &Disk) -> Superblock {
    super::super::recover::recover(disk, false).unwrap()
}

// Review C2 on #3362: a kernel built before TRIM ignores the item, so a
// writable mount there could grow the file over the extents still to trim,
// and a later upgrade would replay the old trim over its fsynced writes. The
// format gives unknown ro_compat bits a read-only mount only (format.md,
// offset 72), so an image with a trim pending must set the TRIM bit (bit 0),
// and an image without one must leave it clear.
#[test]
fn c2_a_pending_trim_sets_the_read_only_compatible_bit() {
    const RO_COMPAT_TRIM: u64 = 1;
    let (disk, fs) = mount(fragmented_image(), true, 2_415_156_202);
    let node = open(&fs, b"frag");
    let block = BLOCK_SIZE as u64;
    assert_eq!(newest_superblock(&disk).ro_compat, 0);
    assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
    assert_eq!(fs.fsync(&node, false), Ok(()));
    assert!(fs.getattr(node.ino).unwrap().blocks > BLOCK_SECTORS, "the shrink's publication left no trim pending");
    assert_eq!(newest_superblock(&disk).ro_compat, RO_COMPAT_TRIM, "a pending trim left ro_compat clear");
    {
        // This kernel knows the bit: it mounts the image writable.
        let (_, again) = mount(disk.image(), true, 2_415_156_203);
        assert_eq!(again.read_only(), Ok(false));
    }
    for _ in 0..FRAGMENTS {
        if fs.getattr(node.ino).unwrap().blocks == BLOCK_SECTORS { break; }
        publish_open(&fs);
    }
    assert_eq!(fs.getattr(node.ino).unwrap().blocks, BLOCK_SECTORS, "the trim did not finish");
    assert_eq!(newest_superblock(&disk).ro_compat, 0, "a finished trim left the TRIM bit set");
}

/// An image whose file "frag" maps `fragments` one-block extents, one per
/// even block.
fn fragmented_image_of(fragments: u64, global_reserve: u64) -> Vec<u8> {
    let total_blocks = 16384u64;
    let disk = Disk(HostMutex::new(vec![0; total_blocks as usize * BLOCK_SIZE]));
    let sb = Superblock { fs_uuid: [0x5e; 16], generation: 1, slot: 1, total_blocks, global_reserve,
        next_root_id: 2, dirhash_key: [0x35; 16], ..Superblock::default() };
    let at = Time { seconds: 0, nanos: 0 };
    {
        let mut view = Files::format(super::super::commit::DeviceStore(&disk), &sb).unwrap();
        let ino = view.create(ROOT_DIR, b"frag", 0o644, at).unwrap();
        for fragment in 0..fragments {
            view.write(&disk, ino, 2 * fragment * BLOCK_SIZE as u64, &[FRAGMENT; BLOCK_SIZE], at).unwrap();
        }
        view.fsync(&disk, &mut Committer::format(sb)).unwrap();
    }
    disk.0.into_inner().unwrap()
}

// Review C3 on #3362: a staging-tree attach indexes the draft's ORPHAN and
// TRIM items before it reads the draft's root directory. A refused read of
// that directory must report ENOMEM and leave no staged item indexed and no
// staging tree served, so the next publication runs only the booted tree's
// work, and a later attach succeeds.
#[test]
fn c3_a_refused_staging_attach_leaves_no_staged_work_indexed() {
    use super::dirty_heap_bound::refuse_allocation;
    let (_, fs) = mount(fragmented_image_of(40, 4096), true, 2_415_156_204);
    let node = open(&fs, b"frag");
    assert_eq!(fs.resize(&node, 0, false, &|_| Ok(())), Ok(()));
    // The draft's tree carries the TRIM item; the booted tree's trim then finishes.
    super::staging_tree::clone_root(&fs, b"draft", 0);
    for _ in 0..40 {
        publish_open(&fs);
        if !fs.inner.state.lock().files.files.has_trims() { break; }
    }
    assert!(!fs.inner.state.lock().files.files.has_trims(), "the booted tree's trim did not finish");
    // The draft root directory's INODE copy.
    let (attached, refused) = refuse_allocation(Inode::default().encode().len(), 1,
        || fs.attach_staging(b"draft"));
    assert!(refused, "the attach read no INODE item");
    assert_eq!(attached, Err(Errno(ENOMEM)));
    {
        let state = fs.inner.state.lock();
        assert!(!state.files.files.includes_staging_tree(), "the refused attach still serves the draft");
        assert_eq!(state.files.files.next_trim(), None, "the refused attach left the draft's trim indexed");
    }
    publish_open(&fs);
    assert_eq!(fs.read_only(), Ok(false), "{:?}", fs.failure());
    assert!(fs.attach_staging(b"draft").is_ok(), "a later attach failed");
}

// Review M4 on #3362: an unaligned shrink reads whether a block backs its
// tail page, and its publication writes that page back. Neither may collect
// the file's extent list, whose size grows with the extent count.
#[test]
fn m4_an_unaligned_shrink_collects_no_extent_list() {
    use super::dirty_heap_bound::largest_allocation;
    const EXTENTS: u64 = 2000;
    let (_, fs) = mount(fragmented_image_of(EXTENTS, 4096), true, 2_415_156_205);
    let node = open(&fs, b"frag");
    let list = core::mem::size_of::<(format::Key, format::Extent)>() * EXTENTS as usize;
    let ((shrunk, synced), largest) = largest_allocation(||
        (fs.resize(&node, 100, false, &|_| Ok(())), fs.fsync(&node, false)));
    assert_eq!(shrunk, Ok(()));
    assert_eq!(synced, Ok(()));
    assert!(largest < list, "the shrink took {largest} bytes at once; the file's extent list is {list}");
    assert_eq!(read_at(&fs, &node, 0, BLOCK_SIZE), [FRAGMENT; 100]);
}

/// Grant away the blocks beyond `available` that operations freeing space
/// may use (design 2.8), as another operation's outstanding grant would.
fn hold_all_but(fs: &Fs, available: u64) -> Grant {
    let mut state = fs.inner.state.lock();
    let free = state.durable.free_blocks;
    let take = free - state.reservations.0.lock().charged() - available;
    state.reservations.reserve(free, take, Operation::Truncate).unwrap()
}

// Review M7 on #3362: a nearly full volume admits a shrink but each later
// batch of its trim asked the ledger for a fixed 18-edit worst case, larger
// than the space that admitted the shrink, so the trim did not continue. The
// space the shrink was granted, and one generation's copy-on-write headroom,
// carry the trim to its end, and the file can grow again.
#[test]
fn m7_the_space_that_admits_a_shrink_finishes_its_trim() {
    // One generation's copy-on-write headroom: 1 MiB.
    const HEADROOM: u64 = 256;
    let block = BLOCK_SIZE as u64;
    let granted = {
        let (_, fs) = mount(fragmented_image(), true, 2_415_156_206);
        let node = open(&fs, b"frag");
        assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
        let blocks = fs.inner.state.lock().grants.blocks;
        blocks
    };
    let (_, fs) = mount(fragmented_image(), true, 2_415_156_207);
    let node = open(&fs, b"frag");
    let old_size = node.size.load(Ordering::Acquire);
    // One ROOT: a release spends down to the recovery floor R, so the space
    // that admits the shrink is counted above R (DEV-251(2)).
    let floor = fs.inner.state.lock().files.files.single_root_floor().unwrap().blocks;
    let held = hold_all_but(&fs, granted + HEADROOM + floor);
    assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
    for _ in 0..FRAGMENTS {
        if fs.getattr(node.ino).unwrap().blocks == BLOCK_SECTORS { break; }
        publish_open(&fs);
    }
    let blocks = fs.getattr(node.ino).unwrap().blocks;
    fs.inner.state.lock().reservations.release(held);
    assert_eq!(blocks, BLOCK_SECTORS, "the trim stalled with {granted} + {HEADROOM} blocks above the floor of {floor}");
    assert_eq!(fs.resize(&node, old_size, false, &|_| Ok(())), Ok(()));
    let bytes = read_at(&fs, &node, 0, old_size as usize);
    assert!(bytes[BLOCK_SIZE..].iter().all(|&byte| byte == 0), "a trimmed extent's bytes came back");
}

// Review M8 on #3362: a write that starts at RLIMIT_FSIZE is refused for the
// limit (the caller raises SIGXFSZ), not for the trim it would finish first.
// With the free blocks granted away, a trim batch cannot be admitted.
#[test]
fn m8_a_write_at_the_file_size_limit_reports_the_limit_before_a_pending_trim() {
    let block = BLOCK_SIZE as u64;
    let (_, fs) = mount(fragmented_image(), true, 2_415_156_208);
    let node = open(&fs, b"frag");
    assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
    assert!(fs.inner.state.lock().files.pending_trim(node.ino).is_some(), "the shrink left no trim pending");
    let held = hold_all_but(&fs, 0);
    let at_limit = |at| fs.write(&node, WriteReq { at, limit: block, clear_setid: false }, b"x").map(|w| w.bytes);
    let (appended, written) = (at_limit(WriteAt::Append), at_limit(WriteAt::Offset(block)));
    fs.inner.state.lock().reservations.release(held);
    assert!(matches!(appended, Err(WriteError::FileSizeLimit)), "append: {appended:?}");
    assert!(matches!(written, Err(WriteError::FileSizeLimit)), "write at the limit: {written:?}");
}

// #3384 review (Major): an append past a pending trim finishes the trim
// first. When the trim batch is refused for space, its retry admits again;
// that admission must charge the append's pages, not one page, so the part
// is not copied on a one-page charge that its publication then raises past
// `limit` without the check.
#[test]
fn e3_9_an_append_after_a_trim_retry_copies_under_its_full_charge() {
    use super::super::preempt::context::{self, Event};
    const PAGES: usize = 4;
    let block = BLOCK_SIZE as u64;
    let (_, fs) = mount(fragmented_image(), true, 2_415_384_010);
    let node = open(&fs, b"frag");
    assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
    assert_eq!(fs.fsync(&node, false), Ok(()));
    assert!(fs.inner.state.lock().files.pending_trim(node.ino).is_some(), "the shrink left no trim pending");
    // The first trim batch is refused for space; the publication it asks
    // for releases the held blocks, so its retry is admitted.
    let held = Rc::new(RefCell::new(Some(hold_all_but(&fs, 0))));
    let (release, live, lock_id) = (held.clone(), fs.clone(), &fs.inner.state as *const _ as usize);
    let mut locked = false;
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => locked = true,
        Event::Release(id) if id == lock_id => locked = false,
        Event::Point if !locked => {
            if let Some(grant) = release.borrow_mut().take() { live.inner.state.lock().reservations.release(grant); }
        }
        _ => (),
    })));
    let mount = fs.inner.state.lock().dirty_charge.clone();
    let charged = Rc::new(RefCell::new(None));
    let seen = charged.clone();
    super::measurement::on_part_copy(Some(Box::new(move || { *seen.borrow_mut() = Some(mount.charge.charged()); })));
    let appended = fs.write(&node, WriteReq { at: WriteAt::Append, limit: u64::MAX, clear_setid: false },
        &[b'Q'; PAGES * BLOCK_SIZE]).map(|written| written.bytes);
    super::measurement::on_part_copy(None);
    context::observer(None);
    assert!(held.borrow().is_none(), "the trim batch was never refused and retried");
    assert_eq!(appended, Ok(PAGES * BLOCK_SIZE));
    let at_copy = charged.borrow_mut().take().expect("the append copied no part");
    assert!(at_copy >= PAGES as u64,
        "the append copied {PAGES} pages under a charge of {at_copy}: its trim retry admitted one page");
}

// Review M6 on #3362: writable mount recovery ran trim batches for each
// writable root before it exposed the mount, so a refused batch allocation
// became EIO and the mount failed, and a trim pending in a root other than
// the one mounted could fail that mount. A batch refused for memory parks
// and retries like any publication step (DEV-97(3)), so the mount must come
// up writable, and its publications finish the booted tree's trim.
#[test]
fn m6_a_refused_trim_batch_does_not_fail_a_writable_mount() {
    use super::dirty_heap_bound::refuse_allocation;
    let block = BLOCK_SIZE as u64;
    let image = {
        let (disk, fs) = mount(fragmented_image_of(5000, 4096), true, 2_415_156_209);
        let node = open(&fs, b"frag");
        assert_eq!(fs.resize(&node, block, false, &|_| Ok(())), Ok(()));
        // The writable clone "draft" carries the pending trim too.
        super::staging_tree::clone_root(&fs, b"draft", 0);
        assert_eq!(fs.fsync(&node, false), Ok(()));
        assert!(fs.getattr(node.ino).unwrap().blocks > BLOCK_SECTORS, "no trim pending at the crash");
        disk.image()
    };
    // A trim batch's list: one (Key, Extent) entry more than the batch.
    let batch = core::mem::size_of::<(format::Key, format::Extent)>() * (ops::SERVICE_BATCHES[0] + 1);
    let (mounted, _) = refuse_allocation(batch, 1, || {
        let disk = Arc::new(Disk(HostMutex::new(image.clone())));
        BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 2_415_156_210, 1)
            .map(|fs| (disk, fs))
    });
    let (disk, fs) = mounted.expect("a refused trim batch failed the writable mount");
    assert_eq!(fs.read_only(), Ok(false));
    let node = open(&fs, b"frag");
    for _ in 0..FRAGMENTS {
        if fs.getattr(node.ino).unwrap().blocks == BLOCK_SECTORS { break; }
        publish_open(&fs);
    }
    assert_eq!(fs.getattr(node.ino).unwrap().blocks, BLOCK_SECTORS, "the mount's publications did not finish the trim");
    check_image(&disk.image(), "m6-resumed");
}

/// The blocks that two more commits bring back.
fn pending<W: Wait + 'static>(fs: &BreenFs<W>) -> u64 {
    fs.inner.state.lock().durable_pending.unwrap().returning(u64::MAX)
}

// Installed FREE is contiguous in this empty image. Holding a grant outside
// the create sets the exact amount of allocatable headroom for each leg.
#[test]
fn d8_create_switches_to_the_queue_only_above_pressure() {
    const CREATE_THRESHOLD: u64 = 648;
    for (leg, headroom, queued) in [(0, 128, false), (1, CREATE_THRESHOLD + 1, true)] {
        let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_250 + leg);
        enable_deferred_metadata(&fs);
        let (held, beside) = {
            let mut state = fs.inner.state.lock();
            let free = state.durable.free_blocks;
            let hold = state.reservations.available(free) - headroom;
            (state.reservations.reserve(free, hold, Operation::Allocate).unwrap(), state.room_beside(u64::MAX))
        };
        assert_eq!(fs.statfs().unwrap().available_blocks, headroom + pending(&fs) - beside);
        super::super::btree::measurement::take_tree_edits();
        let ino = fs.create(ROOT_DIR, b"pressure", regular()).unwrap();
        let [fs_edits, _] = super::super::btree::measurement::take_tree_edits();
        assert_eq!(fs_edits == 0, queued, "create with {headroom} blocks of headroom");
        if queued {
            assert_eq!(fs.statfs().unwrap().available_blocks, 0);
            let before = fs.inner.state.lock().durable.generation;
            let following = fs.create(ROOT_DIR, b"after-prefix", regular()).unwrap();
            let state = fs.inner.state.lock();
            assert_eq!(state.durable.generation, before + 1, "the exact edit must drain the queued prefix");
            assert!(fs.inner.overlay.get().unwrap().live.lock().queue.is_empty());
            assert_ne!(following, ino);
        }
        assert_eq!(fs.lookup(ROOT_DIR, b"pressure"), Ok(ino));
        fs.inner.state.lock().reservations.release(held);
    }
}

#[test]
fn d8_accepted_prefix_retries_while_the_normal_heap_is_refusing() {
    use super::dirty_heap_bound::{fail_allocation, refuse_heap};

    let (disk, fs) = mount(image(16384, 4096, &[(b"base", 1, b'a')]), true, 2_415_156_260);
    // The 512 MiB guest's scratch size, and room for the fixtures of tests that run beside this one.
    let workspace = Arc::new(Workspace::new(Deferred::WORKSPACE_FLOOR, 1024 * 1024 * 1024).unwrap());
    fs.inner.state.lock().deferred =
        Some(Deferred { workspace: workspace.clone(), credits: None, installed_retry: false });
    fs.inner.deferred_admission.store(true, Ordering::Release);
    let node = open(&fs, b"base");
    assert_eq!(write_at(&fs, &node, 0, PREFIX), Ok(PREFIX.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    super::memory::hold(true);
    let attempt = fail_allocation(Inode::default().encode().len(), 1, ||
        fs.commit_generation_up_to(0, generation, true));
    assert_eq!(attempt, Err(Errno(ENOMEM)));
    assert!(fs.inner.state.lock().parked.is_some());
    const SUCCESSOR: &[u8] = b"successor";
    assert_eq!(write_at(&fs, &node, BLOCK_SIZE as u64, SUCCESSOR), Ok(SUCCESSOR.len()));
    // Register the host observer's Thread handle before it observes publish.
    // This lazy std allocation is outside the guest allocator contract.
    let _host_thread = std::thread::current();
    let waits = fs.inner.state.lock().memory_waits;
    let (retry, successor) = refuse_heap(|| {
        let retry = fs.commit_generation_up_to(0, generation, true);
        let successor = if retry == Ok(true) {
            assert_eq!(workspace.free(), workspace.capacity(), "first install held scratch");
            let successor = fs.commit_generation_up_to(0, generation + 1, true);
            assert_eq!(workspace.free(), workspace.capacity(), "second install held scratch");
            successor
        } else {
            Ok(false)
        };
        (retry, successor)
    });
    super::memory::hold(false);
    assert_eq!(retry, Ok(true), "the protected retry must publish the same prefix under normal heap refusal");
    assert_eq!(successor, Ok(true), "the already accepted successor must publish under the same refusal");
    assert_eq!(fs.inner.state.lock().memory_waits, waits + 1, "the successor must also pass a refused attempt");
    let (_, cold) = mount(disk.image(), false, 2_415_156_261);
    let cold_node = open(&cold, b"base");
    assert_eq!(read_at(&cold, &cold_node, 0, PREFIX.len()), PREFIX);
    assert_eq!(read_at(&cold, &cold_node, BLOCK_SIZE as u64, SUCCESSOR.len()), SUCCESSOR);
}

pub(super) fn enable_deferred_metadata<W: Wait + 'static>(fs: &BreenFs<W>) {
    // Room for independent host fixtures when libtest runs them in parallel.
    let mut state = fs.inner.state.lock();
    state.deferred = Some(Deferred::new(8 * 1024 * 1024 * 1024).unwrap());
    fs.inner.overlay.call_once(|| BreenFs::new_overlay(&fs.inner, &mut state).unwrap());
    fs.inner.deferred_admission.store(true, Ordering::Release);
}

#[test]
fn d8_tagged_trees_stay_readable_and_writable_during_root_freeze() {
    use super::staging_tree::{clone_root, freeze, persistent, thaw};

    let fs = persistent();
    clone_root(&fs, b"draft", 0);
    let default = fs.default_root_inode();
    let staging = fs.attach_staging(b"draft").unwrap();
    let directory = NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) };
    let default_child = fs.create(default, b"before", directory).unwrap();
    let staging_child = fs.create(staging, b"before", directory).unwrap();
    fs.sync().unwrap();
    enable_deferred_metadata(&fs);

    let frozen = freeze(&fs).unwrap();
    for (dir, child) in [(default, default_child), (staging, staging_child)] {
        assert_eq!(fs.lookup(dir, b"before"), Ok(child));
        assert_eq!(fs.getattr(child).unwrap().kind, NodeKind::Directory);
        assert_eq!(fs.parent(child), Ok(dir));
        let parent = fs.open(dir).unwrap();
        assert_eq!(fs.lookup_open(&parent, b"before").unwrap().ino, child);
        let mut entries = Vec::new();
        fs.readdir(dir, 0, &mut |entry, _| {
            entries.push(entry.ino);
            Ok(true)
        }).unwrap();
        assert_eq!(entries, [child]);
        let mut opened = None;
        fs.create_open(dir, b"after", NodeKind::Regular,
            &|_| Ok(InodeAttrs::new(0o600, 0, 0)), &mut |node| {
                opened = Some(node.ino);
                Ok(())
            }).unwrap();
        let created = opened.unwrap();
        assert_eq!(created & ops::TREE_TAGS, dir & ops::TREE_TAGS);
        assert_eq!(fs.lookup(dir, b"after"), Ok(created));
    }
    fs.sync().unwrap();
    assert_eq!(freeze(&fs), Ok(frozen));
    thaw(&fs);
}

#[test]
fn d8_root_freeze_counts_accepted_creates_and_refuses_a_provisional_open() {
    use super::staging_tree::{epoch, freeze, thaw};

    let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_278);
    enable_deferred_metadata(&fs);
    let before = epoch(&fs);
    let accepted = fs.create(ROOT_DIR, b"accepted", regular()).unwrap();
    assert_eq!(fs.lookup(ROOT_DIR, b"accepted"), Ok(accepted));
    assert_eq!(epoch(&fs), before + 1);
    publish_open(&fs);

    let mut frozen = None;
    let result = fs.create_open(ROOT_DIR, b"provisional", NodeKind::Regular,
        &|_| Ok(InodeAttrs::new(0o600, 0, 0)), &mut |_| {
            frozen = Some(freeze(&fs).unwrap());
            Ok(())
        });
    assert_eq!(result, Err(Errno(EROFS)));
    assert_eq!(fs.lookup(ROOT_DIR, b"provisional"), Err(Errno(ENOENT)));
    assert_eq!(frozen, Some(before + 1));
    assert_eq!(epoch(&fs), before + 1);
    thaw(&fs);
    assert_eq!(fs.create(ROOT_DIR, b"retry", regular()), Ok(accepted + 1));
}

#[test]
fn d8_warm_create_admits_without_mount_holds_or_tree_edits() {
    let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_270);
    enable_deferred_metadata(&fs);
    fs.getattr(ROOT_DIR).unwrap();
    assert_eq!(fs.lookup(ROOT_DIR, b"warm-create"), Err(Errno(ENOENT)));

    let holds = Rc::new(RefCell::new(0));
    let measured = holds.clone();
    let lock = &fs.inner.state as *const _ as usize;
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::Acquire(id) if id == lock) {
            *measured.borrow_mut() += 1;
        }
    })));
    super::super::btree::measurement::take_tree_edits();
    let ino = fs.create(ROOT_DIR, b"warm-create", regular()).unwrap();
    let edits = super::super::btree::measurement::take_tree_edits();
    context::observer(None);
    assert_eq!((*holds.borrow(), edits), (0, [0, 0]));
    assert_eq!(fs.lookup(ROOT_DIR, b"warm-create"), Ok(ino));
}

#[test]
fn d8_duplicate_create_keeps_the_queued_name_and_inode_reserved() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_276);
    enable_deferred_metadata(&fs);
    let before = disk.image();
    let first = fs.create(ROOT_DIR, b"reserved", regular()).unwrap();
    assert_eq!(fs.create(ROOT_DIR, b"reserved", regular()), Err(Errno(EEXIST)));
    assert!(disk.image() == before, "the duplicate drained the accepted prefix");
    assert_eq!(fs.lookup(ROOT_DIR, b"reserved"), Ok(first));
    publish_open(&fs);
    let next = fs.create(ROOT_DIR, b"next", regular()).unwrap();
    assert_eq!(next, first + 1, "the refused create consumed an inode ID");
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_277);
    assert_eq!(cold.lookup(ROOT_DIR, b"reserved"), Ok(first));
    assert_eq!(cold.lookup(ROOT_DIR, b"next"), Ok(next));
}

#[test]
fn d8_refused_create_open_leaves_no_name_or_inode_ticket() {
    let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_271);
    enable_deferred_metadata(&fs);
    let check = |_: NodeAttrs| Ok(InodeAttrs::new(0o600, 0, 0));
    let mut provisional = None;
    let mut held_mount = false;
    let result = fs.create_open(ROOT_DIR, b"refused-open", NodeKind::Regular, &check, &mut |node| {
        provisional = Some(node.ino);
        held_mount = super::measurement::mount_excluded();
        Err(Errno(ENOMEM))
    });
    assert_eq!(result, Err(Errno(ENOMEM)));
    let candidate = provisional.expect("the call did not reach descriptor preparation");
    assert_eq!(fs.lookup(ROOT_DIR, b"refused-open"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(candidate), Err(Errno(ENOENT)));
    assert_eq!(fs.create(ROOT_DIR, b"following-open", regular()), Ok(candidate));
    assert!(!held_mount, "deferred descriptor preparation held MountLock");
}

#[test]
fn d8_vnode_custody_crosses_ordered_exact_admission() {
    let (_, fs) = mount(image(16384, 4096, &[(b"base", 0, b'a')]), true, 2_415_156_279);
    enable_deferred_metadata(&fs);
    let held = open(&fs, b"base");
    let queued = fs.create(ROOT_DIR, b"queued", regular()).unwrap();
    // The second create drains the singleton queue and enters ordered exact
    // admission while the original deferred VNode is still held.
    fs.create(ROOT_DIR, b"exact", regular()).unwrap();
    let overlay = fs.inner.overlay.get().unwrap();
    assert!(overlay.live.lock().legacy);
    assert!(overlay.live.lock().queue.is_empty());
    assert_eq!(fs.lookup(ROOT_DIR, b"queued"), Ok(queued));
    let exact = fs.open(held.ino).unwrap();
    assert_eq!(held.incarnation, exact.incarnation);
    assert!(Arc::ptr_eq(&held, &exact), "the exact open split the VNode and its cache");
    drop(held);
    assert_eq!(overlay.pins.lock().len(), 1, "a nonfinal close discarded the entry");
    let ino = exact.ino;
    drop(exact);
    assert!(overlay.pins.lock().is_empty(), "the exact last close retained a weak entry");
    fs.release_path_pins().unwrap();
    assert!(fs.inner.state.lock().nodes.get(&ino).is_none(), "the locked open did not settle");
}

#[test]
fn d8_vnode_custody_deferred_last_close_removes_the_entry() {
    let (_, fs) = mount(image(16384, 4096, &[(b"base", 0, b'a')]), true, 2_415_156_280);
    enable_deferred_metadata(&fs);
    let held = open(&fs, b"base");
    let reopened = fs.open(held.ino).unwrap();
    let pins = &fs.inner.overlay.get().unwrap().pins;
    assert!(Arc::ptr_eq(&held, &reopened));
    drop(held);
    assert_eq!(pins.lock().len(), 1, "a nonfinal close discarded the entry");
    drop(reopened);
    assert!(pins.lock().is_empty(), "the deferred last close retained a weak entry");
}

#[test]
fn d8_vnode_custody_walk_does_not_accumulate_weak_entries() {
    let names: Vec<_> = (0..24).map(|i| alloc::format!("file-{i:02}")).collect();
    let files: Vec<_> = names.iter().map(|name| (name.as_bytes(), 0, 0)).collect();
    let (_, fs) = mount(image(16384, 4096, &files), true, 2_415_156_281);
    enable_deferred_metadata(&fs);
    let root = fs.open(ROOT_DIR).unwrap();
    let pins = &fs.inner.overlay.get().unwrap().pins;
    let before = pins.lock().len();
    for name in &names {
        drop(fs.lookup_open(&root, name.as_bytes()).unwrap());
    }
    assert_eq!(pins.lock().len(), before, "the walk retained closed VNodes");
}

#[test]
fn d8_lookup_stat_and_open_finish_while_the_worker_holds_mount_exclusion() {
    use std::{panic::{catch_unwind, AssertUnwindSafe}, thread};

    let (_, fs) = mount(image(16384, 4096, &[(b"base", 0, b'a')]), true, 2_415_156_272);
    enable_deferred_metadata(&fs);
    let root = fs.open(ROOT_DIR).unwrap();
    let base = open(&fs, b"base");
    let expected = fs.getattr(base.ino).unwrap();
    let queued = fs.create(ROOT_DIR, b"sealed", regular()).unwrap();
    let live = fs.clone();
    let receipts = Rc::new(RefCell::new(Vec::new()));
    let observed = receipts.clone();
    context::observer(Some(Box::new(move |event| {
        if !matches!(event, Event::DeferredSealed) { return; }
        assert!(super::measurement::mount_excluded());
        for cold in [false, true] {
            for op in ["lookup", "stat", "open"] {
                if cold {
                    live.inner.decoded.clear();
                    live.inner.cache.buffers().release_clean();
                    live.inner.path_cache.invalidate_view();
                }
                // The joined thread must finish before the worker can release
                // the mount. Refuse an attempt at that lock to fail immediately
                // on the legacy path, with no timeout or timing dependency.
                let (finished, counts) = thread::scope(|scope| {
                    scope.spawn(|| {
                        let counts = Rc::new(RefCell::new((0, 0)));
                        let measured = counts.clone();
                        let lock = &live.inner.state as *const _ as usize;
                        context::observer(Some(Box::new(move |event| match event {
                            Event::MountAttempt(id) if id == lock => {
                                measured.borrow_mut().0 += 1;
                                panic!("reader tried the worker's MountLock");
                            }
                            Event::GenerationPin => measured.borrow_mut().1 += 1,
                            _ => (),
                        })));
                        let finished = catch_unwind(AssertUnwindSafe(|| match op {
                            "lookup" => assert_eq!(live.lookup(ROOT_DIR, b"base"), Ok(base.ino)),
                            "stat" => assert_eq!(live.getattr(base.ino), Ok(expected)),
                            "open" => {
                                let opened = live.lookup_open(&root, b"base").unwrap();
                                assert_eq!((opened.ino, opened.incarnation), (base.ino, base.incarnation));
                                assert!(Arc::ptr_eq(&base, &opened), "open did not retain the canonical pin");
                            }
                            _ => unreachable!(),
                        })).is_ok();
                        context::observer(None);
                        let counts = *counts.borrow();
                        (finished, counts)
                    }).join().unwrap()
                });
                observed.borrow_mut().push((op, cold, finished, counts));
            }
        }
    })));
    let published = fs.commit_generation_up_to(0, u64::MAX, true);
    context::observer(None);
    assert_eq!(published, Ok(true));
    assert_eq!(*receipts.borrow(), [
        ("lookup", false, true, (0, 0)),
        ("stat", false, true, (0, 0)),
        ("open", false, true, (0, 0)),
        ("lookup", true, true, (0, 0)),
        ("stat", true, true, (0, 0)),
        ("open", true, true, (0, 0)),
    ]);
    assert_eq!(fs.lookup(ROOT_DIR, b"sealed"), Ok(queued));
}

fn d8_replacement_fixture(id: usize) -> (Arc<Disk>, Arc<Fs>, u64) {
    let (disk, fs) = mount(image(16384, 4096, &[(b"victim", 0, b'a'), (b"following", 0, b'b')]), true, id);
    let victim = fs.lookup(ROOT_DIR, b"victim").unwrap();
    fs.link(victim, ROOT_DIR, b"alias", &|_, _| Ok(())).unwrap();
    publish_open(&fs);
    enable_deferred_metadata(&fs);
    (disk, fs, victim)
}

#[test]
fn d8_racing_open_keeps_its_base_pinned_and_rechecks_before_pinning() {
    use std::{sync::mpsc::sync_channel, thread};

    let (_, fs, old) = d8_replacement_fixture(2_415_156_273);
    let root = fs.open(ROOT_DIR).unwrap();
    let base = fs.inner.state.lock().durable.generation;
    let mounts = fs.inner.mounted_root.device.clone();
    let (ready, pause) = sync_channel(0);
    let (resume, wait) = sync_channel(0);
    thread::scope(move |scope| {
        let live = fs.clone();
        let reader = scope.spawn(move || {
            let mut wait = Some(wait);
            context::observer(Some(Box::new(move |event| {
                if matches!(event, Event::BeforeOpenPin) {
                    if let Some(wait) = wait.take() {
                        let excluded = super::measurement::mount_excluded();
                        ready.send(excluded).unwrap();
                        if !excluded { wait.recv().unwrap(); }
                    }
                }
            })));
            let result = live.lookup_open(&root, b"victim");
            context::observer(None);
            result
        });
        assert!(!pause.recv().unwrap(), "the paused open holds MountLock instead of a view");
        let change = (|| {
            fs.remove_entry(ROOT_DIR, b"victim", false, |_, _, _| Ok(()))?;
            publish_open(&fs);
            let replacement = fs.create(ROOT_DIR, b"victim", regular())?;
            publish_open(&fs);
            fs.create(ROOT_DIR, b"advance-reuse", regular())?;
            publish_open(&fs);
            let current = fs.inner.state.lock().durable.generation;
            Ok::<_, Errno>((replacement, current, mounts.reuse_bound()))
        })();
        resume.send(()).unwrap();
        let opened = reader.join().unwrap().unwrap();
        let (replacement, current, paused_bound) = change.unwrap();
        assert_ne!(replacement, old);
        assert!(current >= base + 3);
        assert_eq!(paused_bound, base, "the paused view lost its checkpoint pin");
        assert_eq!(opened.ino, replacement, "the open pinned the superseded binding");
        assert_eq!(mounts.reuse_bound(), current, "the open kept the retired view after finishing");
    });
}

#[test]
fn d8_install_retires_only_the_prefix_and_preserves_the_directory_cookie() {
    use std::{sync::mpsc::sync_channel, thread};

    let (_, fs, old) = d8_replacement_fixture(2_415_156_274);
    let root = fs.open(ROOT_DIR).unwrap();
    let following = fs.lookup(ROOT_DIR, b"following").unwrap();
    let base = fs.inner.state.lock().durable.generation;
    let (ready, pause) = sync_channel(0);
    let (resume, wait) = sync_channel(0);
    thread::scope(move |scope| {
        let reader_fs = fs.clone();
        let reader = scope.spawn(move || {
            let mut entries = Vec::new();
            reader_fs.readdir(ROOT_DIR, 2, &mut |entry, next| {
                if entries.is_empty() {
                    ready.send(next).unwrap();
                    wait.recv().unwrap();
                }
                entries.push((entry.name, entry.ino, next));
                Ok(true)
            }).unwrap();
            entries
        });
        let saved = pause.recv().unwrap();
        assert_eq!(saved, 3);
        fs.remove_entry(ROOT_DIR, b"victim", false, |_, _, _| Ok(())).unwrap();
        let live = fs.clone();
        let during = move || {
            // Run as a foreground thread, outside the worker's allocator scope.
            thread::scope(|scope| {
                scope.spawn(|| {
                    assert_eq!(live.lookup(ROOT_DIR, b"victim"), Err(Errno(ENOENT)));
                    let replacement = live.create(ROOT_DIR, b"victim", NewNode::Regular {
                        attrs: InodeAttrs::new(0o600, 17, 23),
                    }).unwrap();
                    assert_eq!(live.lookup(ROOT_DIR, b"victim"), Ok(replacement));
                    assert_eq!(live.lookup_open(&root, b"victim").unwrap().ino, replacement);
                    assert_eq!(live.getattr(replacement).unwrap().attrs, InodeAttrs::new(0o100600, 17, 23));
                    let mut rest = Vec::new();
                    live.readdir(ROOT_DIR, saved, &mut |entry, next| {
                        rest.push((entry.name, entry.ino, next));
                        Ok(true)
                    }).unwrap();
                    (replacement, rest)
                }).join().unwrap()
            })
        };
        let (replacement, before) = commit_with(&fs, "apply-touches", true, during);
        let mut after = Vec::new();
        fs.readdir(ROOT_DIR, saved, &mut |entry, next| {
            after.push((entry.name, entry.ino, next));
            Ok(true)
        }).unwrap();
        let pinned = fs.inner.mounted_root.device.reuse_bound();
        resume.send(()).unwrap();
        let earlier = reader.join().unwrap();

        assert_ne!(replacement, old);
        assert_eq!(pinned, base);
        assert_eq!(fs.lookup(ROOT_DIR, b"victim"), Ok(replacement));
        assert_eq!(before, [
            (b"following".to_vec(), following, 4),
            (b"alias".to_vec(), old, 5),
            (b"victim".to_vec(), replacement, 6),
        ]);
        assert_eq!(after, before);
        assert_eq!(earlier, [
            (b"victim".to_vec(), old, 3),
            (b"following".to_vec(), following, 4),
            (b"alias".to_vec(), old, 5),
        ]);
    });
}

#[test]
fn d8_accepted_unlink_stays_visible_after_the_worker_sees_a_bad_dir_index_checksum() {
    let (disk, fs, old) = d8_replacement_fixture(2_415_156_275);
    let node = open(&fs, b"victim");
    let (base, index_sector) = {
        let state = fs.inner.state.lock();
        let root = state.files.root_pointer();
        assert_eq!(root.level, 0, "the fixture puts DIR_INDEX in its root leaf");
        (state.durable.generation, root.addr * 8 + 31)
    };
    let original = disk.image();
    assert_eq!(fs.remove_entry(ROOT_DIR, b"victim", false, |_, _, _| Ok(())), Ok(()));
    assert_eq!(fs.lookup(ROOT_DIR, b"victim"), Err(Errno(ENOENT)));
    let live = fs.clone();
    let saw_cookie = Rc::new(RefCell::new(0));
    let observed = saw_cookie.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::ReadDirectoryCookie) {
            *observed.borrow_mut() += 1;
            live.inner.decoded.clear();
            live.inner.cache.buffers().release_clean();
            BAD_DIR_INDEX_SECTOR.with(|bad| bad.set(Some(index_sector)));
        }
    })));
    let applied = fs.commit_generation_up_to(0, base + 1, true);
    context::observer(None);
    let armed = BAD_DIR_INDEX_SECTOR.with(|bad| bad.replace(None));
    assert_eq!((*saw_cookie.borrow(), armed), (1, None), "the worker must read the checksum-corrupted sector");
    assert_eq!(applied, Err(Errno(EIO)));
    assert_eq!(fs.read_only(), Ok(true));
    assert_eq!(fs.fsync(&node, false), Err(Errno(EIO)));
    assert_eq!(fs.create(ROOT_DIR, b"later", regular()), Err(Errno(EROFS)));
    assert_eq!(fs.lookup(ROOT_DIR, b"victim"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(ROOT_DIR, b"alias"), Ok(old));
    assert!(disk.image() == original, "the failed checkpoint changed the durable image");
}

#[test]
fn d8_deferred_birth_can_publish_a_writable_mapping() {
    let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_290);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"mapped", regular()).unwrap();
    let node = open(&fs, b"mapped");
    assert_eq!(node.ino, ino);
    let transfer = fs.mapping_io(&node).expect("mapping I/O for the deferred inode");
    assert!(transfer.needs_flush());
    let mut bindings = 0;
    transfer.publish(&mut |read_only| {
        assert!(!read_only);
        bindings += 1;
        Ok(())
    }).expect("writable deferred mapping");
    assert_eq!(bindings, 1);
    assert!(Arc::ptr_eq(&node, &open(&fs, b"mapped")));
}

#[test]
fn d8_failed_prefix_fsync_distinguishes_covered_inodes() {
    let (disk, fs, old) = d8_replacement_fixture(2_415_156_291);
    let clean = open(&fs, b"following");
    let affected = open(&fs, b"alias");
    assert_eq!(affected.ino, old);
    let (generation, index_sector) = {
        let state = fs.inner.state.lock();
        (state.durable.generation + 1, state.files.root_pointer().addr * 8 + 31)
    };
    let durable = disk.image();
    assert_eq!(fs.remove_entry(ROOT_DIR, b"victim", false, |_, _, _| Ok(())), Ok(()));
    let live = fs.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::ReadDirectoryCookie) {
            live.inner.decoded.clear();
            live.inner.cache.buffers().release_clean();
            BAD_DIR_INDEX_SECTOR.with(|bad| bad.set(Some(index_sector)));
        }
    })));
    let applied = fs.commit_generation_up_to(0, generation, true);
    context::observer(None);
    assert_eq!(BAD_DIR_INDEX_SECTOR.with(|bad| bad.replace(None)), None);
    assert_eq!(applied, Err(Errno(EIO)));
    assert_eq!(fs.fsync(&affected, false), Err(Errno(EIO)));
    assert_eq!(fs.fsync(&clean, false), Ok(()));
    assert_eq!(fs.sync(), Err(Errno(EIO)));
    assert!(disk.image() == durable);
}

#[test]
fn d8_general_writes_use_the_ordered_exact_path() {
    let (disk, fs) = mount(image(16384, 4096, &[(b"existing", 0, 0)]), true, 2_415_156_292);
    enable_deferred_metadata(&fs);
    let queued = fs.create(ROOT_DIR, b"funded", regular()).unwrap();
    let node = open(&fs, b"existing");
    let bytes = [0xc7; BLOCK_SIZE + 1];
    assert_eq!(write_at(&fs, &node, 0, &bytes), Ok(bytes.len()));
    assert_eq!(write_at(&fs, &node, 0, b"x"), Ok(1));
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_293);
    assert_eq!(cold.lookup(ROOT_DIR, b"funded"), Ok(queued));
    let saved = read_at(&cold, &open(&cold, b"existing"), 0, bytes.len());
    assert_eq!(saved[0], b'x');
    assert_eq!(&saved[1..], &bytes[1..]);
}

#[test]
fn d8_accepted_create_keeps_its_grant_against_a_competing_allocator() {
    const QUEUED: u64 = 648;
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_294);
    enable_deferred_metadata(&fs);
    let (headroom, free, beside) = {
        let state = fs.inner.state.lock();
        (state.reservations.available(state.durable.free_blocks), state.durable.free_blocks, state.room_beside(u64::MAX))
    };
    let ino = fs.create(ROOT_DIR, b"accepted", regular()).unwrap();
    assert_eq!(fs.statfs().unwrap().available_blocks, headroom + pending(&fs) - QUEUED - beside);
    let pressure = {
        let mut state = fs.inner.state.lock();
        assert!(state.reservations.reserve(free, headroom - QUEUED + 1, Operation::Allocate).is_err());
        state.reservations.reserve(free, headroom - QUEUED, Operation::Allocate).unwrap()
    };
    assert_eq!(fs.statfs().unwrap().available_blocks, 0);
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_295);
    assert_eq!(cold.lookup(ROOT_DIR, b"accepted"), Ok(ino));
    fs.inner.state.lock().reservations.release(pressure);
}

#[test]
fn d8_namespace_mutations_publish_identity_attributes_and_cookies_before_apply() {
    use super::super::btree::measurement::take_tree_edits;

    let (disk, fs) = mount(image(16384, 4096, &[(b"source", 1, b'A'), (b"dest", 1, b'B')]),
        true, 2_415_156_296);
    enable_deferred_metadata(&fs);
    let source = open(&fs, b"source");
    let replaced = open(&fs, b"dest");
    let original = disk.image();
    take_tree_edits();
    fs.link(source.ino, ROOT_DIR, b"alias", &|_, _| Ok(())).unwrap();
    assert_eq!(take_tree_edits(), [0, 0], "link applied in the caller");
    assert_eq!(fs.lookup(ROOT_DIR, b"alias"), Ok(source.ino));
    assert_eq!(fs.getattr(source.ino).unwrap().nlink, 2);
    publish_open(&fs);

    let prefix = disk.image();
    assert!(prefix != original);
    take_tree_edits();
    fs.rename(ROOT_DIR, b"source", ROOT_DIR, b"dest", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    assert_eq!(take_tree_edits(), [0, 0], "rename applied in the caller");
    assert_eq!(fs.lookup(ROOT_DIR, b"source"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(ROOT_DIR, b"dest"), Ok(source.ino));
    assert_eq!(fs.getattr(replaced.ino).unwrap().nlink, 0);
    assert_eq!(read_at(&fs, &replaced, 0, 1), b"B");
    assert!(Arc::ptr_eq(&source, &open(&fs, b"dest")));
    let mut cookies = Vec::new();
    fs.readdir(ROOT_DIR, 2, &mut |entry, next| {
        cookies.push((entry.name, entry.ino, next));
        Ok(true)
    }).unwrap();
    assert_eq!(cookies, [(b"alias".to_vec(), source.ino, 5), (b"dest".to_vec(), source.ino, 6)]);
    assert!(disk.image() == prefix, "an asynchronous rename installed early");
    publish_open(&fs);
    {
        let (_, cold) = mount(disk.image(), false, 2_415_156_309);
        assert_eq!(checkpoint_inode(&cold, replaced.ino).unwrap().nlink, 0);
        assert_eq!(cold.lookup(ROOT_DIR, b"dest"), Ok(source.ino));
    }
    let replaced_ino = replaced.ino;
    drop(replaced);
    assert_eq!(fs.commit_due(0), Ok(true), "final close did not ask the worker to settle the orphan");
    {
        let (_, cold) = mount(disk.image(), false, 2_415_156_310);
        assert!(matches!(checkpoint_inode(&cold, replaced_ino), Err(ops::Error::ENOENT)));
    }

    take_tree_edits();
    fs.setattr(source.ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    assert_eq!(take_tree_edits(), [0, 0], "setattr applied in the caller");
    assert_eq!(fs.getattr(source.ino).unwrap().attrs.mode, 0o100600);
    publish_open(&fs);
    fs.remove_entry(ROOT_DIR, b"alias", false, |_, _, _| Ok(())).unwrap();
    publish_open(&fs);
    take_tree_edits();
    fs.remove_entry(ROOT_DIR, b"dest", false, |_, _, _| Ok(())).unwrap();
    assert_eq!(take_tree_edits(), [0, 0], "last unlink applied in the caller");
    assert_eq!(fs.lookup(ROOT_DIR, b"dest"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(source.ino).unwrap().nlink, 0);
    assert_eq!(read_at(&fs, &source, 0, 1), b"A");
    publish_open(&fs);
    let old = source.ino;
    drop(source);
    fs.sync().unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_297);
    assert!(matches!(checkpoint_inode(&cold, old), Err(ops::Error::ENOENT)));

    let dir = fs.create(ROOT_DIR, b"empty-dir", NewNode::Directory {
        attrs: InodeAttrs::new(0o755, 0, 0),
    }).unwrap();
    publish_open(&fs);
    take_tree_edits();
    fs.remove_entry(ROOT_DIR, b"empty-dir", true, |_, _, _| Ok(())).unwrap();
    assert_eq!(take_tree_edits(), [0, 0], "rmdir applied in the caller");
    assert_eq!(fs.lookup(ROOT_DIR, b"empty-dir"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(dir), Err(Errno(ENOENT)));
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_317);
    assert!(matches!(checkpoint_inode(&cold, dir), Err(ops::Error::ENOENT)));
}

#[test]
fn d8_large_overwrite_prefix_and_birth_suffix_return_all_scratch() {
    use super::dirty_heap_bound::refuse_heap;

    let source = [b's'; 255];
    let dest = [b'd'; 255];
    let (disk, fs) = mount(image(16384, 4096, &[(&source, 1, b'S'), (&dest, 1, b'D')]),
        true, 2_415_156_311);
    let replaced = open(&fs, &dest);
    enable_deferred_metadata(&fs);
    // Use the 512 MiB guest's scratch size and the host harness's shared
    // workspace budget.
    let scratch = Workspace::new(Deferred::WORKSPACE_FLOOR, 1024 * 1024 * 1024).unwrap();
    fs.inner.state.lock().deferred.as_mut().unwrap().workspace = Arc::new(scratch);
    fs.rename(ROOT_DIR, &source, ROOT_DIR, &dest, RenameMode::Replace,
        &|_, _, _, _| Ok(())).unwrap();
    let (workspace, generation) = {
        let state = fs.inner.state.lock();
        assert_eq!(fs.inner.overlay.get().unwrap().live.lock().queue.open().count(), 1,
            "the overwrite did not enter the funded queue");
        (state.deferred.as_ref().unwrap().workspace.clone(), state.open_generation())
    };
    let _host_thread = std::thread::current();
    let result = refuse_heap(|| fs.commit_generation_up_to(0, generation, true));
    assert_eq!(result, Err(Errno(ENOMEM)));
    let result = refuse_heap(|| fs.commit_generation_up_to(0, generation, true));
    assert_eq!(result, Ok(true));
    assert_eq!(workspace.free(), workspace.capacity());
    let suffix = [b'n'; 255];
    let born = fs.create(ROOT_DIR, &suffix, regular()).unwrap();
    let node = fs.open(born).unwrap();
    assert_eq!(write_at(&fs, &node, 0, &[b'N'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    let result = refuse_heap(|| fs.commit_generation_up_to(0, generation + 1, true));
    assert_eq!(result, Ok(true));
    assert_eq!(workspace.free(), workspace.capacity());
    let (_, cold) = mount(disk.image(), false, 2_415_156_312);
    assert_eq!(cold.lookup(ROOT_DIR, &source), Err(Errno(ENOENT)));
    assert_eq!(read_at(&cold, &open(&cold, &dest), 0, 1), b"S");
    assert_eq!(read_at(&cold, &cold.open(born).unwrap(), 0, BLOCK_SIZE), [b'N'; BLOCK_SIZE]);
    assert_eq!(checkpoint_inode(&cold, replaced.ino).unwrap().nlink, 0);
}

#[test]
fn d8_first_page_write_joins_the_open_birth_without_draining_it() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_298);
    enable_deferred_metadata(&fs);
    let original = disk.image();
    let ino = fs.create(ROOT_DIR, b"born", regular()).unwrap();
    let node = open(&fs, b"born");
    assert_eq!(write_at(&fs, &node, 7, b"abc"), Ok(3));
    assert!(disk.image() == original, "the write drained its own birth");
    let attrs = fs.getattr(ino).unwrap();
    assert_eq!((attrs.size, attrs.nlink), (10, 1));
    assert_eq!(read_at(&fs, &node, 0, 10), b"\0\0\0\0\0\0\0abc");
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_299);
    let carried = open(&cold, b"born");
    assert_eq!((carried.ino, carried.incarnation), (node.ino, node.incarnation));
    assert_eq!(read_at(&cold, &carried, 0, 11), b"\0\0\0\0\0\0\0abc");
}

#[test]
fn ks2_rmdir_distinguishes_walks_from_held_directories() {
    let (_, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_320);
    enable_deferred_metadata(&fs);
    let dir = fs.create(ROOT_DIR, b"dir",
        NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap();
    publish_open(&fs);
    let walk = fs.lookup_open(&fs.open(ROOT_DIR).unwrap(), b"dir").unwrap();
    let remove = || fs.remove_entry(ROOT_DIR, b"dir", true, |_, _, _| Ok(()));
    remove().unwrap();
    assert_eq!(walk.ino, dir);
    assert_eq!(fs.lookup(ROOT_DIR, b"dir"), Err(Errno(ENOENT)));
    assert!(matches!(fs.hold_directory(walk), Err(Errno(ENOENT))));
    // A held one keeps its last inode until the holder lets go (DEV-675(1)(c)).
    let dir = fs.create(ROOT_DIR, b"dir",
        NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap();
    let held = fs.hold_directory(fs.open(dir).unwrap()).unwrap();
    remove().unwrap();
    assert_eq!(fs.lookup(ROOT_DIR, b"dir"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(dir).unwrap().nlink, 0);
    publish_open(&fs);
    // Its attributes still change once the removal is published.
    fs.setattr(dir, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    assert_eq!(fs.getattr(dir).unwrap().attrs.mode & 0o777, 0o700);
    drop(held);
    publish_open(&fs);
    assert_eq!(fs.getattr(dir), Err(Errno(ENOENT)));
}

#[test]
fn ks2_punch_retires_a_shared_store_before_it_can_reallocate_the_hole() {
    use crate::memory::file_map::bind_host;
    let (_, fs) = mount(image(16384, 4096, &[(b"mapped", 1, 9)]), true, 2_415_156_323);
    enable_deferred_metadata(&fs);
    let node = open(&fs, b"mapped");
    let mapping = bind_host(node.clone(), 4096, true, true, true);
    mapping.store(0, 8).unwrap();
    fs.fallocate(&node, 3, 0, 4096, false).unwrap();
    assert_eq!(mapping.load(0), Ok(0));
    fs.fsync(&node, false).unwrap();
    assert_eq!(fs.getattr(node.ino).unwrap().blocks, 0);
    mapping.store(1, 5).unwrap();
    fs.fsync(&node, false).unwrap();
    assert_eq!(fs.getattr(node.ino).unwrap().blocks, 8);
    assert_eq!(read_at(&fs, &node, 0, 2), [0, 5]);
}

#[test]
fn ks2_keep_size_reserves_a_tail_through_deferred_birth_and_fsync() {
    use crate::syscall::errno::{EINVAL, EOPNOTSUPP};
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_324);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"tail", regular()).unwrap();
    let node = open(&fs, b"tail");
    write_at(&fs, &node, 0, b"abc").unwrap();
    // fallocate(2) requires KEEP_SIZE with PUNCH_HOLE. Neither range
    // relocation operation is supported by BreenFS.
    for (flag, error) in [(2, EINVAL), (8, EOPNOTSUPP), (32, EOPNOTSUPP)] {
        assert_eq!(fs.fallocate(&node, flag, 0, 4096, false), Err(Errno(error)));
    }
    fs.fallocate(&node, 1, 1, 8191, false).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().blocks, 16);
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_325);
    let stat = cold.getattr(ino).unwrap();
    assert_eq!((stat.size, stat.blocks), (3, 16));
    assert_eq!(read_at(&cold, &open(&cold, b"tail"), 0, 4), b"abc");
}

#[test]
fn ks2_fallocate_survives_checkpoint_and_preserves_edges() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_321);
    let ino = fs.create(ROOT_DIR, b"ranges", regular()).unwrap();
    let node = fs.open(ino).unwrap();
    write_at(&fs, &node, 0, &[7; 12288]).unwrap();
    // fallocate(2) KEEP_SIZE, PUNCH_HOLE | KEEP_SIZE, and ZERO_RANGE.
    fs.fallocate(&node, 1, 8192, 8192, false).unwrap();
    assert_eq!(fs.getattr(ino).unwrap().size, 12288);
    assert_eq!(fs.getattr(ino).unwrap().blocks, 32);
    assert_eq!(read_at(&fs, &node, 8192, 1), [7]);
    fs.fallocate(&node, 3, 4095, 4098, false).unwrap();
    assert_eq!(read_at(&fs, &node, 4094, 4100), [&[7][..], &[0; 4098], &[7]].concat());
    assert_eq!(fs.seek_region(&node, 0, false), Ok(4096));
    assert_eq!(fs.getattr(ino).unwrap().blocks, 24);
    fs.fallocate(&node, 0x11, 0, 2, false).unwrap();
    fs.fallocate(&node, 0x10, 16383, 2, false).unwrap();
    fs.sync().unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_322);
    let node = open(&cold, b"ranges");
    assert_eq!(cold.getattr(ino).unwrap().size, 16385);
    assert_eq!(cold.getattr(ino).unwrap().blocks, 32);
    assert_eq!(read_at(&cold, &node, 0, 3), [0, 0, 7]);
    assert_eq!(read_at(&cold, &node, 8192, 2), [0, 7]);
    assert_eq!(read_at(&cold, &node, 12288, 4097), [0; 4097]);
}

#[test]
fn d8_rmdir_sees_a_child_admitted_before_its_emptiness_check() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_300);
    let dir = fs.create(ROOT_DIR, b"dir",
        NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap();
    publish_open(&fs);
    enable_deferred_metadata(&fs);
    let before = disk.image();
    let child = fs.create(dir, b"child", regular()).unwrap();
    assert_eq!(fs.remove_entry(ROOT_DIR, b"dir", true, |_, _, _| Ok(())), Err(Errno(ENOTEMPTY)));
    assert_eq!(fs.lookup(ROOT_DIR, b"dir"), Ok(dir));
    assert_eq!(fs.lookup(dir, b"child"), Ok(child));
    assert!(disk.image() == before, "the losing removal drained the child");
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_301);
    assert_eq!(cold.lookup(dir, b"child"), Ok(child));
}

#[test]
fn d8_exact_rename_resolves_a_queued_source_after_the_prefix() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_305);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"born", regular()).unwrap();
    // An open singleton fills the queue, so this rename needs the ordered
    // exact path even on an otherwise empty image.
    assert_eq!(fs.rename(ROOT_DIR, b"born", ROOT_DIR, b"moved",
        RenameMode::Replace, &|_, _, _, _| Ok(())), Ok(()));
    assert_eq!(fs.lookup(ROOT_DIR, b"born"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(ROOT_DIR, b"moved"), Ok(ino));
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_306);
    assert_eq!(cold.lookup(ROOT_DIR, b"born"), Err(Errno(ENOENT)));
    assert_eq!(cold.lookup(ROOT_DIR, b"moved"), Ok(ino));
}

#[test]
fn d8_exact_resize_orders_a_shrink_after_a_queued_birth_and_write() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_307);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"born", regular()).unwrap();
    let node = open(&fs, b"born");
    assert_eq!(write_at(&fs, &node, 0, b"keep"), Ok(4));
    assert_eq!(fs.resize(&node, 2, false, &|_| Ok(())), Ok(()));
    assert_eq!(read_at(&fs, &node, 0, 4), b"ke");
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_156_308);
    let carried = open(&cold, b"born");
    assert_eq!((carried.ino, carried.incarnation), (ino, node.incarnation));
    assert_eq!(read_at(&cold, &carried, 0, 4), b"ke");
}

#[test]
fn d8_xattr_on_a_queued_birth_is_ordered_and_durable() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_156_315);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"accepted", regular()).unwrap();
    assert_eq!(fs.xattr(ino, Xattr::Set {
        name: b"user.d8", value: b"after the birth", mode: XattrSet::Create,
    }), Ok(0));
    publish_open(&fs);
    let (_, cold) = mount(disk.image(), false, 2_415_156_316);
    assert_eq!(cold.lookup(ROOT_DIR, b"accepted"), Ok(ino));
    let mut value = [0; 15];
    assert_eq!(cold.xattr(ino, Xattr::Get { name: b"user.d8", value: &mut value }), Ok(value.len()));
    assert_eq!(&value, b"after the birth");
}

#[test]
fn ks2_keep_size_excludes_shared_stores_past_eof_on_remount() {
    use crate::memory::file_map::bind_host;
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_171_000);
    enable_deferred_metadata(&fs);
    let ino = fs.create(ROOT_DIR, b"tail", regular()).unwrap();
    let node = open(&fs, b"tail");
    write_at(&fs, &node, 0, b"abc").unwrap();
    fs.fallocate(&node, 1, 4096, 4096, false).unwrap();
    let mapping = bind_host(node.clone(), 4096, true, true, false);
    mapping.store(100, 0x77).unwrap();
    write_at(&fs, &node, 2, b"C").unwrap();
    drop(mapping);
    fs.fsync(&node, false).unwrap();
    publish_open(&fs);
    fs.resize(&node, 8192, false, &|_| Ok(())).unwrap();
    assert_eq!(read_at(&fs, &node, 0, 8192)[100], 0);
    fs.fsync(&node, false).unwrap();
    let (_, cold) = mount(disk.image(), false, 2_415_171_010);
    let bytes = read_at(&cold, &cold.open(ino).unwrap(), 0, 8192);
    assert_eq!(&bytes[..3], b"abC");
    assert_eq!(bytes[100], 0);
}

#[test]
fn ks2_checker_accepts_a_zero_reservation_beyond_eof() {
    let (disk, fs) = mount(image(16384, 4096, &[]), true, 2_415_172_000);
    enable_deferred_metadata(&fs);
    fs.create(ROOT_DIR, b"tail", regular()).unwrap();
    let node = open(&fs, b"tail");
    write_at(&fs, &node, 0, b"abc").unwrap();
    fs.fsync(&node, false).unwrap();
    publish_open(&fs);
    fs.fallocate(&node, 1, 0, 8192, false).unwrap();
    fs.fsync(&node, false).unwrap();
    publish_open(&fs);
    check_image(&disk.image(), "ks2-reservation");
}
