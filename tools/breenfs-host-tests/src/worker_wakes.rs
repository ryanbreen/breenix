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
