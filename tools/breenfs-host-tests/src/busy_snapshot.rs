//! #3544: making a snapshot, attaching a staging tree, and deleting the last
//! snapshot each end even while another program changes the volume each time the
//! request has written it out.
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::{abi::{SNAPSHOT_CREATE, SNAPSHOT_DELETE}, commit::DeviceStore};
use super::*;
use std::sync::{atomic::AtomicUsize, mpsc};

/// The writer gives up after this many rounds, and so ends a request that has no bound.
const ENDLESS: usize = 64;

fn control(fs: &BreenFs<YieldWait>, op: u64) -> Result<u64, Errno> {
    let mut request = SnapshotRequest { flags: 0, name_len: 4, name: [0; 256] };
    request.name[..4].copy_from_slice(b"snap");
    fs.ioctl(&fs.open(2).unwrap(), op, &request as *const _ as u64)
}
fn write(fs: &BreenFs<YieldWait>, ino: u64) {
    let at = WriteAt::Offset(0);
    fs.write(&fs.open(ino).unwrap(), WriteReq { at, limit: u64::MAX, clear_setid: false }, b"x").unwrap();
}

fn mount(id: usize) -> Arc<BreenFs<YieldWait>> {
    let disk = Arc::new(Disk::new());
    let sb = superblock(0x44);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}

#[test]
fn a_snapshot_or_attach_request_ends_while_others_write() {
    let fs = mount(354_400);
    let ino = fs.create(2, b"busy", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let (go, asked) = mpsc::channel::<()>();
    let writer = {
        let (fs, writes) = (fs.clone(), writes.clone());
        std::thread::spawn(move || {
            while asked.recv().is_ok() {
                write(&fs, ino);
                writes.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    let asks = Arc::new(AtomicUsize::new(0));
    let requests: [&dyn Fn() -> Result<u64, Errno>; 3] = [
        &|| control(&fs, SNAPSHOT_CREATE),
        &|| fs.attach_staging(b"snap").map(|_| 0),
        &|| control(&fs, SNAPSHOT_DELETE),
    ];
    for (n, request) in requests.into_iter().enumerate() {
        if n == 2 { fs.detach_staging().unwrap(); }
        // A write that the last pause held is not one of this request's.
        while writes.load(Ordering::SeqCst) != asks.load(Ordering::SeqCst) { std::thread::yield_now(); }
        // The delete's first look finds something to write out.
        write(&fs, ino);
        let rounds = Arc::new(AtomicUsize::new(0));
        let (round, busy, writes, go) = (rounds.clone(), fs.clone(), writes.clone(), go.clone());
        let asks = asks.clone();
        // Between the request's sync and its look at the volume, the writer
        // writes once, or is seen to wait for the request.
        measurement::on_snapshot_synced(Some(Box::new(move || {
            if round.fetch_add(1, Ordering::SeqCst) >= ENDLESS { return; }
            let before = writes.load(Ordering::SeqCst);
            asks.fetch_add(1, Ordering::SeqCst);
            go.send(()).unwrap();
            while writes.load(Ordering::SeqCst) == before && busy.inner.freeze.waiting_for_thaw() == 0 {
                std::thread::yield_now();
            }
        })));
        let done = request();
        measurement::on_snapshot_synced(None);
        assert_eq!(done, Ok(0));
        let rounds = rounds.load(Ordering::SeqCst);
        assert!((2..ENDLESS).contains(&rounds), "request {n} ended after {rounds} rounds");
    }
    // Each writer that was held goes on.
    drop(go);
    writer.join().unwrap();
    write(&fs, ino);
    fs.sync().unwrap();
    fs.shutdown("busy-snapshot", u64::MAX).unwrap();
}

/// msync of a mapping with nothing to write out asks for a generation too, and
/// a request could lose a round to each. In a pause it waits, as a write does.
#[test]
fn an_msync_of_a_clean_mapping_waits_for_the_end_of_a_pause() {
    let fs = mount(354_401);
    let ino = fs.create(2, b"clean", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    write(&fs, ino);
    let node = fs.open(ino).unwrap();
    let binding = crate::memory::file_map::bind_host(node.clone(), 1, true, true, true);
    fs.sync().unwrap();
    let hold = fs.inner.freeze.enter().unwrap();
    let pause = fs.inner.freeze.pause(&hold).unwrap().unwrap();
    let before = measurement::publication(&fs).0;
    let msync = std::thread::spawn(move || crate::memory::file_map::sync_range(&node, 0, 1));
    while fs.inner.freeze.waiting_for_thaw() == 0 && !msync.is_finished() {
        std::thread::yield_now();
    }
    let during = measurement::publication(&fs).0;
    drop(pause);
    assert_eq!(msync.join().unwrap(), Ok(()));
    assert_eq!(during, before, "an msync published a generation in the pause");
    drop(binding);
}

/// A loop device's worker that flushes its file has entered the gate, so a pause
/// waits for it. It writes the file's mapped stores out without a wait for the
/// end of that pause.
#[test]
fn a_loop_devices_worker_flushes_mapped_stores_as_a_pause_begins() {
    let fs = mount(354_402);
    let ino = fs.create(2, b"backing", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    write(&fs, ino);
    fs.sync().unwrap();
    let node = fs.open(ino).unwrap();
    let binding = crate::memory::file_map::bind_host(node.clone(), 1, true, true, true);
    binding.store(0, b'!').unwrap();
    let (inside, entered) = mpsc::channel();
    let (flushed, ended) = mpsc::channel();
    let worker = fs.clone();
    std::thread::spawn(move || {
        let _worker = crate::block::stacked::Worker::enter(super::super::node_cache::thread_token()).unwrap();
        let _hold = worker.enter_file_change().unwrap();
        inside.send(()).unwrap();
        while !worker.inner.freeze.is_paused() { std::thread::yield_now(); }
        flushed.send(crate::memory::file_map::sync_range(&node, 0, 1)).unwrap();
    });
    entered.recv().unwrap();
    let paused = fs.clone();
    std::thread::spawn(move || {
        let hold = paused.inner.freeze.enter().unwrap();
        drop(paused.inner.freeze.pause(&hold).unwrap().unwrap());
    });
    let ended = ended.recv_timeout(std::time::Duration::from_secs(20));
    assert_eq!(ended.expect("the pause and the worker wait for each other"), Ok(()));
    drop(binding);
}

/// A FIFO write in a pause changes the file's times and the root's epoch, as at
/// any other time, and a stat shows them. Neither changes the tree, which would
/// cost the request its round.
#[test]
fn a_fifo_write_in_a_pause_keeps_its_times() {
    let at = |sec| Timestamp { sec, nsec: 0 };
    let fs = mount(354_403);
    let fifo = fs.create(2, b"fifo", NewNode::Fifo { attrs: InodeAttrs::new(0o010644, 0, 0) }).unwrap();
    let fifo = fs.open(fifo).unwrap();
    // A time set after a published write stays, also when a pause reads it.
    crate::time::with_unix_time(3_000_000_000, || fs.touch(&fifo, false));
    fs.sync().unwrap();
    fs.setattr(fifo.ino, SetAttr { mtime: Some(at(12)), ..SetAttr::default() }).unwrap();
    {
        let hold = fs.inner.freeze.enter().unwrap();
        let _pause = fs.inner.freeze.pause(&hold).unwrap().unwrap();
        assert_eq!(fs.getattr(fifo.ino).unwrap().times.mtime, at(12));
    }
    fs.sync().unwrap();
    let changes = || fs.inner.root_unlocked_changes.load(Ordering::SeqCst);
    let (atime, before) = (fs.getattr(fifo.ino).unwrap().times.atime, changes());
    let hold = fs.inner.freeze.enter().unwrap();
    let pause = fs.inner.freeze.pause(&hold).unwrap().unwrap();
    crate::time::with_unix_time(4_000_000_077, || {
        fs.touch(&fifo, false);
        fs.touch(&fifo, true);
    });
    let shown = fs.getattr(fifo.ino).unwrap().times;
    assert_eq!((shown.mtime, shown.ctime, shown.atime), (at(4_000_000_077), at(4_000_000_077), atime));
    assert_eq!(changes(), before + 1);
    assert!(fs.inner.state.lock().fresh, "a stat changed the tree in the pause");
    drop(pause);
    drop(hold);
    fs.sync().unwrap();
    fs.release_caches().unwrap();
    assert_eq!(fs.getattr(fifo.ino).unwrap().times.mtime, at(4_000_000_077));
}
