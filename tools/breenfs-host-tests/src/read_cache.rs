//! E3-7 (docs/plans/e3-page-cache.md 7.1, 7.3, 8 and section 18): `read`
//! through the cache. A writable BreenFS mount's `read` copies each byte from
//! the file's cache, holding the incarnation's I/O lock shared; an absent page
//! is claimed with the rest of its readahead window and filled holding only
//! `io`, so a read of cached pages takes no mount lock, and a reader waiting
//! on the readahead worker's window holds only `io`, which a fill does not
//! take.
use super::*;
use super::fill_interface::{
    data_blocks, during_publication, layout, map_bytes, read_all, superblock, writable, write_at, Disk, YieldWait,
};
use super::super::commit::DeviceStore;
use super::super::preempt::context::{self, Event};
use crate::memory::file_map::{advise_dontneed, advise_willneed, bind_host, fill_window, readahead_max, readahead_pass};
use std::{cell::Cell, rc::Rc, sync::mpsc::channel, thread};

const ROOT_DIR: u64 = 2;
const BS: usize = BLOCK_SIZE;

/// A writable mount of an image whose file holds `chunks` (each its own
/// extent, as `layout` writes them). Returns the disk, the mount, the open
/// file and its bytes, and the file's data blocks.
fn mounted(tag: u8, id: usize, chunks: &[(usize, usize)]) -> (Arc<Disk>, Arc<Fs>, Arc<VNode>, Vec<u8>, BTreeSet<u64>) {
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, tag, chunks);
    let blocks = data_blocks(&extents);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let node = fs.open(ino).unwrap();
    (disk, fs, node, bytes, blocks)
}
type Fs = BreenFs<YieldWait>;

/// The device requests since the last call that touch `blocks`.
fn data_reads(disk: &Disk, blocks: &BTreeSet<u64>) -> usize {
    disk.take_reads()
        .into_iter()
        .filter(|(block, count)| (*block..*block + *count as u64).any(|b| blocks.contains(&b)))
        .count()
}

/// Read `length` bytes from `offset` as `read(2)` does: 64 KiB at a time,
/// until a short count.
fn read_chunked(fs: &Fs, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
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

/// The mount locks this thread acquires while `run` runs.
fn mount_locks<T>(run: impl FnOnce() -> T) -> (T, u32) {
    let count = Rc::new(Cell::new(0));
    let seen = count.clone();
    context::observer(Some(Box::new(move |event| {
        if let Event::Acquire(_) = event {
            seen.set(seen.get() + 1);
        }
    })));
    let value = run();
    context::observer(None);
    (value, count.get())
}

/// A writable mount whose root holds one file per entry of `pages`, file i
/// of `pages[i]` pages, each page its file's and page's own byte, committed.
fn two_files(tag: u8, id: usize, pages: [usize; 2]) -> (Arc<Fs>, [(Arc<VNode>, Vec<u8>); 2]) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(tag);
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let made = [0usize, 1].map(|n| {
        let name = [b'a' + n as u8];
        let ino = fs.create(ROOT_DIR, &name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
        let node = fs.open(ino).unwrap();
        let bytes: Vec<u8> = (0..pages[n] * BS).map(|i| (n * 37 + i / BS + 1) as u8).collect();
        write_at(&fs, &node, 0, &bytes);
        fs.fsync(&node, false).unwrap();
        (node, bytes)
    });
    (fs, made)
}

/// A second read of a file the first read cached takes no mount lock (7.3):
/// its pages come from the cache under `io` alone. Red on the old tree,
/// whose `read` ran its passes under the mount lock on each call.
/// DEV-357(3c): the filesystem suite's reread-from-cache on a BreenFS root
/// counts page-cache read hits, as the buffer cache's `hits` row counts its
/// own. A reread of a resident 16-page file copies each page from the cache,
/// with no device read, and counts at least 16 hits. Other tests' reads share
/// the counter, so only the lower bound is deterministic here.
#[test]
fn a_reread_of_resident_pages_counts_page_cache_hits() {
    use crate::memory::file_map::read_hits;
    let (disk, fs, node, bytes, blocks) = mounted(0x70, 3_407_000, &[(0, 16)]);
    assert!(read_all(&fs, &node, bytes.len()) == bytes, "the first read differs from the file");
    data_reads(&disk, &blocks);
    let before = read_hits();
    assert!(read_all(&fs, &node, bytes.len()) == bytes, "the reread differs from the file");
    assert_eq!(data_reads(&disk, &blocks), 0, "the reread read the device");
    let hits = read_hits() - before;
    assert!(hits >= 16, "the reread of 16 resident pages counted {hits} page-cache hits");
}

#[test]
fn a_read_of_a_cached_file_takes_no_mount_lock() {
    let (_disk, fs, node, bytes, _) = mounted(0x71, 3_407_001, &[(0, 16)]);
    assert!(read_all(&fs, &node, bytes.len()) == bytes, "the first read differs from the file");
    let (again, locks) = mount_locks(|| read_all(&fs, &node, bytes.len()));
    assert!(again == bytes, "the cached read differs from the file");
    assert_eq!(locks, 0, "mount locks the cached read took");
}

/// A writer of file B pauses holding the mount lock (inside its
/// `commit_write`), and a reader of cached file A runs on another thread: as a
/// fixed interleaving, the writer waits until the reader has finished or has
/// parked. The reader finishes, with A's bytes, without parking on the mount
/// lock. Red on the old tree, where the reader's passes parked on the lock
/// until the writer released it.
#[test]
fn a_cached_read_runs_while_a_write_of_another_file_holds_the_mount_lock() {
    let (fs, [(a, a_bytes), (b, _)]) = two_files(0x72, 3_407_002, [8, 8]);
    assert!(read_all(&fs, &a, a_bytes.len()) == a_bytes, "the first read of A differs");
    let report = Rc::new(core::cell::RefCell::new(None));
    let (seen, reader_fs, file, length) = (report.clone(), fs.clone(), a.clone(), a_bytes.len());
    let mut pending = true;
    fill_window::on_commit(Some(Box::new(move |_| {
        if !core::mem::take(&mut pending) {
            return;
        }
        let parks = reader_fs.inner.state.parks();
        let (fs, node) = (reader_fs.clone(), file.clone());
        let reader = thread::spawn(move || read_all(&fs, &node, length));
        while !reader.is_finished() && reader_fs.inner.state.parks() == parks {
            thread::yield_now();
        }
        let finished = reader.is_finished();
        let parked = reader_fs.inner.state.parks() - parks;
        // A parked reader finishes once the write releases the lock.
        *seen.borrow_mut() = Some((finished, parked, reader));
    })));
    write_at(&fs, &b, 0, &[b'W'; BS]);
    fill_window::on_commit(None);
    let (finished, parked, reader) = report.borrow_mut().take().expect("the write reached no commit_write");
    let read = reader.join().unwrap();
    assert_eq!(parked, 0, "the reader of A parked on the mount lock");
    assert!(finished, "the reader of A did not finish while the writer of B held the mount lock");
    assert!(read == a_bytes, "the reader of A copied other bytes");
}

/// A read that relatime leaves the access time alone for asks neither the mount
/// nor the device, and leaves nothing to record, also when the inode is in no
/// cache any more: the open file knows its times.
#[test]
fn a_read_that_keeps_the_access_time_leaves_nothing_to_record() {
    use crate::time::with_unix_time;
    const AT: u64 = 4_000_000_000;
    let disk = Arc::new(Disk::new());
    let (ino, _, bytes) = layout(&disk, 0x76, &[(0, 4)]);
    let cache = Arc::new(BufferCache::new(YieldWait));
    let fs = BreenFs::mount_writable(disk.clone(), cache.clone(), 3_407_006, 1).unwrap();
    let node = fs.open(ino).unwrap();
    let read = |at| with_unix_time(at, || assert!(read_all(&fs, &node, bytes.len()) == bytes));
    let accessed = || fs.getattr(ino).unwrap().times.atime.sec as u64;
    read(AT);
    assert_eq!(accessed(), AT);
    fs.fsync(&node, false).unwrap();
    assert!(fs.inner.events.is_empty());
    fs.inner.path_cache.invalidate_attrs(ino);
    fs.inner.decoded.clear();
    cache.shrink(usize::MAX);
    disk.take_reads();
    assert_eq!(mount_locks(|| read(AT + 86_399)).1, 0, "mount locks of the read");
    assert_eq!(disk.take_reads(), [], "the read waited for the device");
    assert!(fs.inner.events.is_empty(), "the read left an access time to record");
    read(AT + 86_400);
    assert!(fs.inner.events.is_empty(), "the read left its access time to a later stat");
    assert_eq!(accessed(), AT + 86_400);
}

/// A stat that meets a FIFO's due time looks twice. A write between the two is
/// not in its answer, so the next stat does not get that answer again.
#[test]
fn a_fifo_write_between_the_two_passes_of_a_stat_is_in_the_next_one() {
    use crate::time::with_unix_time;
    const AT: u64 = 4_000_000_000;
    let (fs, _) = two_files(0x7a, 3_407_011, [1, 1]);
    let fifo = fs.create(ROOT_DIR, b"fifo", NewNode::Fifo { attrs: InodeAttrs::new(0o010600, 0, 0) }).unwrap();
    let fifo = fs.open(fifo).unwrap();
    with_unix_time(AT, || fs.touch(&fifo, true));
    assert_eq!(fs.getattr(fifo.ino).unwrap().times.atime.sec as u64, AT);
    // relatime leaves this one out.
    with_unix_time(AT + 1, || fs.touch(&fifo, true));
    let (writer, node, mut locks) = (fs.clone(), fifo.clone(), 0);
    context::observer(Some(Box::new(move |event| if let Event::Acquire(_) = event {
        locks += 1;
        if locks == 2 { with_unix_time(AT + 2, || writer.touch(&node, false)); }
    })));
    fs.getattr(fifo.ino).unwrap();
    context::observer(None);
    let times = fs.getattr(fifo.ino).unwrap().times;
    assert_eq!((times.mtime.sec as u64, times.ctime.sec as u64), (AT + 2, AT + 2));
}

/// A FIFO's times outlive its last close, with a stat before it, after it, and
/// after the next open by name, as `echo x > f` and `cat f` leave them.
#[test]
fn the_times_of_a_fifo_outlive_its_last_close() {
    use crate::time::with_unix_time;
    const AT: u64 = 4_000_000_000;
    let (fs, _) = two_files(0x7b, 3_407_012, [1, 1]);
    let root = fs.open(ROOT_DIR).unwrap();
    let ino = fs.create(ROOT_DIR, b"fifo", NewNode::Fifo { attrs: InodeAttrs::new(0o010600, 0, 0) }).unwrap();
    let times = || {
        let times = fs.getattr(ino).unwrap().times;
        [times.atime.sec as u64, times.mtime.sec as u64, times.ctime.sec as u64]
    };
    times();
    for (round, (stat_open, reopen)) in [(false, false), (true, false), (false, true), (true, true)].into_iter().enumerate() {
        let at = AT + 10 * round as u64;
        let node = fs.lookup_open(&root, b"fifo").unwrap();
        if stat_open { times(); }
        with_unix_time(at, || fs.touch(&node, false));
        with_unix_time(at + 1, || fs.touch(&node, true));
        drop(node);
        let next = reopen.then(|| fs.lookup_open(&root, b"fifo").unwrap());
        assert_eq!(times(), [at + 1, at, at], "stat while open {stat_open}, opened again {reopen}");
        drop(next);
    }
}

/// The access time of a read is the file's when the read returns: the close and
/// the next open by name do not lose it.
#[test]
fn a_reads_access_time_outlives_the_close() {
    use crate::time::with_unix_time;
    const AT: u64 = 4_000_000_000;
    let (fs, [(node, bytes), _]) = two_files(0x77, 3_407_007, [1, 1]);
    let root = fs.open(ROOT_DIR).unwrap();
    with_unix_time(AT, || assert!(read_all(&fs, &node, bytes.len()) == bytes));
    let ino = node.ino;
    drop(node);
    let node = fs.lookup_open(&root, b"a").unwrap();
    assert_eq!((node.ino, fs.getattr(ino).unwrap().times.atime.sec as u64), (ino, AT));
}

/// A checkpoint that comes between a read and an unmount does not lose the
/// read's access time, however many other closes wait to be settled.
#[test]
fn a_reads_access_time_outlives_a_checkpoint_and_the_unmount() {
    use crate::time::with_unix_time;
    const AT: u64 = 4_000_000_000;
    let disk = Arc::new(Disk::new());
    let (ino, _, bytes) = layout(&disk, 0x79, &[(0, 1)]);
    let mount = |id| BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let fs = mount(3_407_009);
    let create = |name: &str| fs.create(ROOT_DIR, name.as_bytes(), NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    let many: Vec<_> = (0..5 * RETAIN_OPEN_STEPS).map(|at| create(&format!("many-{at}"))).collect();
    let many: Vec<_> = many.into_iter().map(|ino| fs.open(ino).unwrap()).collect();
    let node = fs.open(ino).unwrap();
    with_unix_time(AT, || assert!(read_all(&fs, &node, bytes.len()) == bytes));
    drop(many);
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
    drop(node);
    fs.shutdown("read-time", u64::MAX).unwrap();
    drop(fs);
    assert_eq!(mount(3_407_010).getattr(ino).unwrap().times.atime.sec as u64, AT);
}

/// A file that is only kept for its next open is closed for the edit that takes
/// its last name, however many other closes wait to be settled, and whether or
/// not the cache has let go of it for another file. As an open file it would
/// become an orphan, which a full volume has no room for. One that is open does.
#[test]
fn a_kept_file_is_closed_for_the_edit_that_takes_its_name() {
    use crate::fs::vfs::path_cache::{keep_closed, release_held, shrink, CLOSED_FILES};
    use crate::memory::file_map::readahead_resident;
    let (_disk, fs, node, _, _) = mounted(0x78, 3_407_008, &[(0, 1)]);
    let create = |name: &str| fs.create(ROOT_DIR, name.as_bytes(), NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
    let many: Vec<_> = (0..5 * RETAIN_OPEN_STEPS).map(|at| create(&format!("many-{at}"))).collect();
    let open_many = || many.iter().map(|&ino| fs.open(ino).unwrap()).collect::<Vec<_>>();
    let orphans = || fs.inner.state.lock().files.files.orphans_held();
    // Opens and closes `ino`, and returns whether the cache keeps it.
    let keep = |ino: u64| {
        let node = fs.open(ino).unwrap();
        fs.getattr(ino).unwrap();
        let closed = Arc::downgrade(&node);
        keep_closed(&node);
        drop(node);
        closed
    };
    let edits: [(&str, &dyn Fn(&str)); 2] = [
        ("an unlink", &|name| fs.unlink_file(ROOT_DIR, name.as_bytes(), &|_, _| Ok(())).unwrap().unwrap()),
        ("a rename over it", &|name| {
            create("from");
            fs.rename(ROOT_DIR, b"from", ROOT_DIR, name.as_bytes(), RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        }),
    ];
    for (at, (edit, run)) in edits.into_iter().enumerate() {
        for evicted in [false, true] {
            let name = format!("file-{at}-{evicted}");
            let ino = create(&name);
            // The file that has the same place in the cache.
            let other = (0..CLOSED_FILES).map(|n| create(&format!("other-{name}-{n}"))).find(|other| (other - ino) % CLOSED_FILES as u64 == 0).unwrap();
            let opened = open_many();
            let closed = keep(ino);
            assert!(closed.upgrade().is_some(), "the closed file is not kept");
            if evicted {
                let kept = keep(other);
                assert!(closed.upgrade().is_none() && kept.upgrade().is_some());
            }
            drop(opened);
            let before = orphans();
            run(&name);
            assert!(closed.upgrade().is_none());
            assert_eq!(orphans(), before, "{edit} took a closed file for an open one, evicted: {evicted}");

            let name = format!("open-{at}-{evicted}");
            let held = fs.open(create(&name)).unwrap();
            let before = orphans();
            run(&name);
            assert_eq!(orphans(), before + 1, "{edit} took an open file for a closed one");
            drop(held);
        }
    }

    // One that readahead filled since it was kept goes when memory runs short,
    // with its windows. That takes locks and can wake a thread, so an allocation's
    // own reclaim leaves it to the page daemon.
    fs.getattr(node.ino).unwrap();
    keep_closed(&node);
    assert!(advise_willneed(&node, 0, 1) > 0);
    while readahead_pass() {}
    let closed = Arc::downgrade(&node);
    drop(node);
    let windows = readahead_resident();
    assert_ne!(windows, Default::default(), "no window is left");
    shrink(usize::MAX);
    assert!(closed.upgrade().is_some() && readahead_resident() == windows);
    release_held();
    assert!(closed.upgrade().is_none(), "a file that readahead filled outlives a shortage of memory");
    assert_eq!(readahead_resident(), Default::default());
}

/// What a reader thread reports to the thread that runs the worker.
enum Reader {
    Parked,
    Done { bytes: Vec<u8>, waits: u64 },
}
/// Read `length` bytes of `node` on a new thread, which reports `Parked`
/// when it waits on a readahead window's claim and `Done` at the end.
fn reader(fs: Arc<Fs>, node: Arc<VNode>, length: usize, tx: std::sync::mpsc::Sender<Reader>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let parked = tx.clone();
        fill_window::on_wait(Some(Box::new(move |_| {
            let _ = parked.send(Reader::Parked);
        })));
        let bytes = read_all(&fs, &node, length);
        let _ = tx.send(Reader::Done { bytes, waits: fill_window::waits() });
    })
}

/// A reader reaches the pages of a window the worker is filling and waits
/// on its claim holding only `io` (7.3): a fixed interleaving in which the
/// worker pauses between its fill, which took the mount lock for its
/// snapshot, and its merge until the reader has parked. The reader then
/// copies the worker's bytes, with no device read of its own. Red on the old
/// tree, whose `read` serialized on the mount lock (the foreground
/// exclusion) and read the extents itself without waiting.
#[test]
fn a_reader_waits_on_the_workers_window_holding_only_io() {
    let (disk, fs, node, bytes, blocks) = mounted(0x73, 3_407_003, &[(0, 16)]);
    advise_willneed(&node, 0, 16);
    let (tx, rx) = channel();
    let rx = Rc::new(rx);
    let spawned: Rc<core::cell::RefCell<Option<thread::JoinHandle<()>>>> = Rc::default();
    let first = Rc::new(Cell::new(None));
    let (handle, seen, messages) = (spawned.clone(), first.clone(), rx.clone());
    let (reader_fs, file, length) = (fs.clone(), node.clone(), bytes.len());
    fill_window::on_filled(Some(Box::new(move |_| {
        if handle.borrow().is_some() {
            return;
        }
        *handle.borrow_mut() = Some(reader(reader_fs.clone(), file.clone(), length, tx.clone()));
        seen.set(Some(matches!(messages.recv().unwrap(), Reader::Parked)));
    })));
    disk.take_reads();
    while readahead_pass() {}
    fill_window::on_filled(None);
    let worker_reads = data_reads(&disk, &blocks);
    spawned.borrow_mut().take().expect("the worker filled no window").join().unwrap();
    assert_eq!(first.take(), Some(true), "the reader did not wait on the worker's window");
    let Reader::Done { bytes: read, waits } = rx.recv().unwrap() else { panic!("the reader parked twice") };
    assert!(read == bytes, "the waiting reader copied other bytes");
    assert_eq!(waits, 1, "the reader's waits on windows");
    assert_eq!(worker_reads, 1, "the worker's requests");
    assert_eq!(data_reads(&disk, &blocks), 0, "the waiting reader's requests");
}

/// The variant: a third thread holds the mount lock until the reader has
/// parked, so the reader's wait on the window cannot need that lock. Then the
/// holder releases it, the worker fills its window, and the reader copies its
/// bytes. Red on the old tree, whose reader parked on the mount lock rather
/// than on the window.
#[test]
fn a_reader_parks_on_the_window_while_another_thread_holds_the_mount_lock() {
    let (_disk, fs, node, bytes, _) = mounted(0x74, 3_407_004, &[(0, 16)]);
    advise_willneed(&node, 0, 16);
    let (held_tx, held) = channel();
    let (release_tx, release) = channel::<()>();
    let holder = {
        let fs = fs.clone();
        thread::spawn(move || {
            let guard = fs.inner.state.lock();
            held_tx.send(()).unwrap();
            release.recv().unwrap();
            drop(guard);
        })
    };
    held.recv().unwrap();
    let parks = fs.inner.state.parks();
    let (tx, rx) = channel();
    let waiter = reader(fs.clone(), node.clone(), bytes.len(), tx);
    let mut parked_on_window = false;
    loop {
        if let Ok(message) = rx.try_recv() {
            parked_on_window = matches!(message, Reader::Parked);
            break;
        }
        if fs.inner.state.parks() != parks {
            break;
        }
        thread::yield_now();
    }
    let lock_parks = fs.inner.state.parks() - parks;
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    while readahead_pass() {}
    waiter.join().unwrap();
    assert!(parked_on_window, "the reader did not park on the window");
    assert_eq!(lock_parks, 0, "the reader parked on the mount lock");
    let done = rx.try_iter().find_map(|message| match message {
        Reader::Done { bytes, waits } => Some((bytes, waits)),
        Reader::Parked => None,
    });
    let (read, waits) = done.expect("the reader did not finish");
    assert!(read == bytes, "the reader copied other bytes");
    assert_eq!(waits, 1, "the reader's waits on windows");
}

/// Before E3-8 a read fills from BreenFS's dirty layers (6.2, E3-7's
/// entry): page 0 is written and frozen in G, page 1 is written in G+1, then,
/// before G's drain, both are read, and then mapped. A variant reads page 0
/// (filling it from the extents), writes it, and reads it again. The extents
/// hold older bytes, so this is red only against a fill of the extents
/// alone; the old tree's `read` used the layers, so it is not red there.
#[test]
fn a_read_fills_written_and_frozen_pages_before_the_drain() {
    let (fs, node) = writable(0x75, 3_407_005, 2, b'A');
    write_at(&fs, &node, 0, &[b'N'; BS]);
    let (live, file) = (fs.clone(), node.clone());
    let (read, mapped) = during_publication(&fs, move || {
        write_at(&live, &file, BS as u64, &[b'P'; BS]);
        let read = read_all(&live, &file, 2 * BS);
        (read, map_bytes(&file, 2 * BS as u64).unwrap())
    });
    let mut expected = vec![b'N'; 2 * BS];
    expected[BS..].fill(b'P');
    assert!(read == expected, "read missed the frozen or the open generation's page");
    assert!(mapped == expected, "the mapping missed the frozen or the open generation's page");

    let (fs, node) = writable(0x76, 3_407_006, 2, b'A');
    let (live, file) = (fs.clone(), node.clone());
    let (before, after) = during_publication(&fs, move || {
        let before = read_all(&live, &file, BS);
        write_at(&live, &file, 0, &[b'N'; BS]);
        (before, read_all(&live, &file, BS))
    });
    assert!(before == vec![b'A'; BS], "the first read of page 0 differs");
    assert!(after == vec![b'N'; BS], "the read after the write missed it");
}

/// A 16 MiB file (4,096 pages) read twice, as `read(2)` reads, with no
/// memory pressure: the second pass makes no device request. Red on the old
/// tree, which read through a block cache of 4 MiB on the host (at most
/// 8 MiB on a guest) and read the file again.
#[test]
fn a_second_read_of_a_16_mib_file_reads_nothing() {
    let (disk, fs, node, bytes, blocks) = mounted(0x77, 3_407_007, &[(0, 4096)]);
    assert!(read_chunked(&fs, &node, 0, bytes.len()) == bytes, "the first pass differs from the file");
    let _ = data_reads(&disk, &blocks);
    assert!(read_chunked(&fs, &node, 0, bytes.len()) == bytes, "the second pass differs from the file");
    assert_eq!(data_reads(&disk, &blocks), 0, "device requests of the second pass");
}

/// A sequential loop of 4 KiB reads over a 4 MiB file, with the worker run
/// after each call, issues at most 4 MiB / `max` + log2(`max` / 16 KiB) + 1
/// device requests (8.1, 8.2): the window doubles from 2 pages to `max`, and
/// each window past the first is read ahead. Red on the old tree, which read
/// one block per call. A random loop of 4 KiB reads issues one request per
/// read, on the old tree too.
#[test]
fn sequential_reads_grow_their_window_and_random_reads_issue_one_request_each() {
    const PAGES: usize = 1024;
    let (disk, fs, node, bytes, blocks) = mounted(0x78, 3_407_008, &[(0, PAGES)]);
    let _ = data_reads(&disk, &blocks);
    for page in 0..PAGES {
        let read = read_chunked(&fs, &node, (page * BS) as u64, BS);
        assert!(read == bytes[page * BS..(page + 1) * BS], "page {page} differs");
        while readahead_pass() {}
    }
    let max = readahead_max() as usize * BS;
    let bound = PAGES * BS / max + (max / (16 * 1024)).ilog2() as usize + 1;
    let sequential = data_reads(&disk, &blocks);
    assert!(sequential <= bound, "the sequential loop issued {sequential} requests, more than {bound}");

    let (disk, fs, node, bytes, blocks) = mounted(0x79, 3_407_009, &[(0, PAGES)]);
    let _ = data_reads(&disk, &blocks);
    // Distinct multiples of 16 pages, 368 pages apart in turn: no read is
    // sequential to the one before it, or within its window.
    let pages: Vec<usize> = (0..64).map(|k| 16 * ((k * 23) % 64)).collect();
    for &page in &pages {
        let read = read_chunked(&fs, &node, (page * BS) as u64, BS);
        assert!(read == bytes[page * BS..(page + 1) * BS], "page {page} differs");
    }
    assert_eq!(data_reads(&disk, &blocks), pages.len(), "requests of the random loop");
}

/// A read concurrent with a two-page write sees it whole or not at all (POSIX
/// XSH 2.9.7), as a fixed interleaving through the exclusion: page 0 is cached
/// and page 1 is not, and the writer pauses in its `commit_write`, after the
/// filesystem took both pages' new bytes and before the cache took page 0's,
/// until the reader of both pages has finished or parked. The reader returns
/// the write's two pages. The old tree serialized the read on the mount
/// lock, so this is not red there; without `io` a cached read would copy the
/// old page 0 and fill the new page 1.
#[test]
fn a_read_sees_all_of_a_concurrent_two_page_write_or_none() {
    read_beside_a_write(0x7a, 3_407_010, |fs, node| read_all(fs, node, 2 * BS));
}

/// pread(2), readv(2), and preadv(2) read into several buffers. Defect: another
/// opener's write between two of them.
#[test]
fn a_read_into_pieces_sees_all_of_a_concurrent_write_or_none() {
    read_beside_a_write(0x83, 3_407_019, |fs, node| {
        let mut pieces = vec![vec![0xee; 3000]; 3];
        assert_eq!(fs.read_pieces(node, 0, &mut pieces, true), Ok(2 * BS));
        let mut bytes = pieces.concat();
        assert!(bytes[2 * BS..].iter().all(|&byte| byte == 0xee), "bytes past the count");
        bytes.truncate(2 * BS);
        bytes
    });
}

fn read_beside_a_write(uuid: u8, mount: usize, read: fn(&Fs, &VNode) -> Vec<u8>) {
    let (fs, node) = writable(uuid, mount, 2, b'A');
    assert!(read_all(&fs, &node, 2 * BS) == vec![b'A'; 2 * BS], "the first read differs");
    advise_dontneed(&node, 1, 2);
    let report = Rc::new(core::cell::RefCell::new(None));
    let (seen, reader_fs, file) = (report.clone(), fs.clone(), node.clone());
    let mut pending = true;
    let waiting = Rc::new(core::cell::RefCell::new(None));
    let parked_reader = waiting.clone();
    fill_window::on_commit(Some(Box::new(move |_| {
        if !core::mem::take(&mut pending) {
            return;
        }
        let (lock_parks, io_parks) = (reader_fs.inner.state.parks(), file.map.io_parks());
        let (fs, node) = (reader_fs.clone(), file.clone());
        let reader = thread::spawn(move || read(&fs, &node));
        while !reader.is_finished()
            && reader_fs.inner.state.parks() == lock_parks
            && file.map.io_parks() == io_parks
        {
            thread::yield_now();
        }
        *seen.borrow_mut() = Some(reader.is_finished());
        *parked_reader.borrow_mut() = Some(reader);
    })));
    write_at(&fs, &node, 0, &[b'B'; 2 * BS]);
    fill_window::on_commit(None);
    let finished_early = report.borrow_mut().take().expect("the write reached no commit_write");
    let read = waiting.borrow_mut().take().unwrap().join().unwrap();
    let (old, new) = (vec![b'A'; 2 * BS], vec![b'B'; 2 * BS]);
    assert!(read == old || read == new, "the read saw part of the write (finished during it: {finished_early})");
    assert!(read == new, "the read that waited for the write missed it");
}

/// After a store through a shared writable mapping, `read` returns the
/// stored byte, from the one cache frame that holds it. Today's `read`
/// overlays mapped pages for this, so it is not red on the old tree: it
/// guards that the cached read, with no overlay, still sees the store.
#[test]
fn a_read_returns_a_store_through_a_shared_mapping() {
    let (fs, node) = writable(0x7b, 3_407_011, 1, b'A');
    let binding = bind_host(node.clone(), BS as u64, true, true, true);
    binding.store(5, b'Z').unwrap();
    let mut expected = vec![b'A'; BS];
    expected[5] = b'Z';
    assert!(read_all(&fs, &node, BS) == expected, "read missed the mapped store");
    drop(binding);
}

/// A read whose fill fails for one page returns the bytes before that page,
/// and the next read, which starts at it, returns EIO; once the device reads
/// again, so does the file (the failure is not kept, 5.1). The file is two
/// extents apart on the device, and the second's first block fails. Red on
/// the old tree, whose read failed whole with EIO and returned no prefix.
#[test]
fn a_failed_fill_returns_the_prefix_then_eio() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, 0x7c, &[(0, 2), (2, 2)]);
    assert_eq!(extents.len(), 2, "the fixture needs two extents");
    let bad = extents[1].1.phys_start + u64::from(extents[1].1.extent_offset);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_407_012, 1).unwrap();
    let node = fs.open(ino).unwrap();
    disk.fail_at(Some((bad, BlockError::IoError)));
    let mut buf = vec![0u8; 4 * BS];
    assert_eq!(fs.read(&node, 0, &mut buf), Ok(2 * BS), "the read before the failed page");
    assert!(buf[..2 * BS] == bytes[..2 * BS], "the prefix differs from the file");
    assert_eq!(fs.read(&node, 2 * BS as u64, &mut buf[2 * BS..]), Err(Errno(EIO)), "the read at the failed page");
    disk.fail_at(None);
    assert!(read_all(&fs, &node, 4 * BS) == bytes, "the file after the device recovered");
}

/// What a reader thread whose read may fail reports to the thread that runs
/// the worker.
enum Tried {
    Parked,
    Done(Result<usize, Errno>, Vec<u8>),
}
/// Read `length` bytes of `node` from offset 0 on a new thread, which reports
/// `Parked` when it waits on a readahead window's claim and `Done` with the
/// read's result and buffer at the end.
fn try_reader(fs: Arc<Fs>, node: Arc<VNode>, length: usize, tx: std::sync::mpsc::Sender<Tried>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let parked = tx.clone();
        fill_window::on_wait(Some(Box::new(move |_| {
            let _ = parked.send(Tried::Parked);
        })));
        let mut buf = vec![0u8; length];
        let read = fs.read(&node, 0, &mut buf);
        let _ = tx.send(Tried::Done(read, buf));
    })
}

/// Run the worker's passes; at its first fill, after the fill and before its
/// merge, run `before` and then start `try_reader` for `length` bytes, and
/// hold the worker until the reader has parked on the window or finished.
/// Returns the reader's reports in order.
fn read_during_the_workers_merge(
    fs: &Arc<Fs>,
    node: &Arc<VNode>,
    length: usize,
    before: impl FnOnce() + 'static,
) -> Vec<Tried> {
    let (tx, rx) = channel();
    let rx = Rc::new(rx);
    let spawned: Rc<core::cell::RefCell<Option<thread::JoinHandle<()>>>> = Rc::default();
    let first = Rc::new(core::cell::RefCell::new(None));
    let (handle, seen, messages) = (spawned.clone(), first.clone(), rx.clone());
    let (reader_fs, file) = (fs.clone(), node.clone());
    let mut before = Some(before);
    fill_window::on_filled(Some(Box::new(move |_| {
        let Some(before) = before.take() else { return };
        before();
        *handle.borrow_mut() = Some(try_reader(reader_fs.clone(), file.clone(), length, tx.clone()));
        *seen.borrow_mut() = Some(messages.recv().unwrap());
    })));
    while readahead_pass() {}
    fill_window::on_filled(None);
    spawned.borrow_mut().take().expect("the worker filled no window").join().unwrap();
    let mut reports: Vec<Tried> = first.borrow_mut().take().into_iter().collect();
    reports.extend(rx.try_iter());
    reports
}

/// A reader waits on the worker's window, and the worker's fill of it fails
/// once: the reader returns that fill's EIO, the outcome of the fill it
/// waited for (5.1, 7.1 step 3), and the next read fills the pages again and
/// returns the file (the failure is not kept). A fixed interleaving: the
/// worker's fill fails, then, before its merge, the device recovers and the
/// reader parks on the window. Red on the old tree, whose reader filled the
/// pages again once the failed window's claim ended, and returned the file.
#[test]
fn a_reader_that_waited_on_a_failed_window_returns_its_errno() {
    let (disk, fs, node, bytes, blocks) = mounted(0x7d, 3_407_013, &[(0, 16)]);
    let first = *blocks.first().expect("the file has data blocks");
    advise_willneed(&node, 0, 16);
    disk.fail_at(Some((first, BlockError::IoError)));
    let device = disk.clone();
    let reports = read_during_the_workers_merge(&fs, &node, bytes.len(), move || device.fail_at(None));
    assert!(matches!(reports.first(), Some(Tried::Parked)), "the reader did not wait on the worker's window");
    let Some(Tried::Done(read, _)) = reports.get(1) else { panic!("the reader did not finish once") };
    assert_eq!(*read, Err(Errno(EIO)), "the read that waited on the failed window");
    assert!(read_all(&fs, &node, bytes.len()) == bytes, "the next read, after the device recovered");

    // A window that found no memory is only canceled (8.2): the reader that
    // waited on it reads its pages itself.
    let (disk, fs, node, bytes, blocks) = mounted(0x7f, 3_407_015, &[(0, 16)]);
    advise_willneed(&node, 0, 16);
    disk.fail_at(Some((*blocks.first().unwrap(), BlockError::OutOfMemory)));
    let device = disk.clone();
    let reports = read_during_the_workers_merge(&fs, &node, bytes.len(), move || device.fail_at(None));
    assert!(matches!(reports.first(), Some(Tried::Parked)), "the reader did not wait on the worker's window");
    let Some(Tried::Done(read, buf)) = reports.get(1) else { panic!("the reader did not finish once") };
    assert_eq!(*read, Ok(bytes.len()), "the read that waited on a window without memory");
    assert!(*buf == bytes, "the reader copied other bytes");
}

/// The worker fills page 0 of a two-page file whose pages are two extents
/// apart, and the device fails page 1's block. A 4 KiB read at offset 0
/// claims a window of both pages (a first read at offset 0 takes twice its
/// request, 8.1): page 0 is the worker's to fill, and the read's own fill of
/// page 1, past its demand, fails. A fixed interleaving: the worker holds its
/// merge until the reader has parked or finished. The read waits for page 0
/// and returns its bytes. Red on the old tree, which returned page 1's EIO
/// before it waited for page 0.
#[test]
fn a_failed_page_past_the_demand_does_not_fail_a_read_of_a_windowed_page() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, 0x7e, &[(0, 1), (1, 1)]);
    assert_eq!(extents.len(), 2, "the fixture needs two extents");
    let bad = extents[1].1.phys_start + u64::from(extents[1].1.extent_offset);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_407_014, 1).unwrap();
    let node = fs.open(ino).unwrap();
    advise_willneed(&node, 0, 1);
    disk.fail_at(Some((bad, BlockError::IoError)));
    let reports = read_during_the_workers_merge(&fs, &node, BS, || {});
    let done = reports.iter().find_map(|report| match report {
        Tried::Done(read, buf) => Some((*read, buf)),
        Tried::Parked => None,
    });
    let (read, buf) = done.expect("the reader did not finish");
    assert_eq!(read, Ok(BS), "the read of page 0, whose window's page 1 failed");
    assert!(buf[..] == bytes[..BS], "the read's page 0 differs from the file");
}

/// A read target (docs/plans/seq-read-zero-copy-20261207.md) that checks the
/// cache's hook order (its `ready`, `put` and 00-filling calls inside a run,
/// runs not nested) and refuses the bytes from `refuse_from` on in each run
/// after run `refuse_after_run`, as a page the caller unmapped would be.
struct Probe {
    bytes: Vec<u8>,
    runs: usize,
    open: bool,
    refuse_from: usize,
    refuse_after_run: usize,
}

impl Probe {
    fn new(length: usize, refuse_from: usize, refuse_after_run: usize) -> Self {
        Self { bytes: vec![0xee; length], runs: 0, open: false, refuse_from, refuse_after_run }
    }
}

impl crate::vfs::ReadTarget for Probe {
    fn wanted(&self) -> usize {
        self.bytes.len()
    }
    fn begin(&mut self) {
        assert!(!self.open, "a run began inside a run");
        self.open = true;
        self.runs += 1;
    }
    fn end(&mut self) {
        assert!(self.open, "a run ended that never began");
        self.open = false;
    }
    fn ready(&mut self, at: usize, count: usize) -> bool {
        assert!(self.open, "ready outside a run");
        self.runs <= self.refuse_after_run || at + count <= self.refuse_from
    }
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        assert!(self.open, "a copy outside a run");
        // SAFETY: the cache passes a readable source of `count` bytes.
        self.bytes[at..at + count].copy_from_slice(unsafe { core::slice::from_raw_parts(src, count) });
    }
    fn zero(&mut self, at: usize, count: usize) {
        assert!(self.open, "a copy outside a run");
        self.bytes[at..at + count].fill(0);
    }
}

fn read_direct(fs: &Fs, node: &VNode, offset: u64, probe: &mut Probe) -> crate::vfs::DirectRead {
    fs.read_direct(node, offset, probe).expect("a writable mount reads directly").unwrap()
}

/// A direct read whose target refuses a page part way (a buffer page that is
/// not resident) stops before that file page: the bytes before it are the
/// file's, and the refused page and the pages after it keep their bytes.
/// Defect: a refused page written anyway, or bytes after it delivered past a
/// gap.
#[test]
fn a_direct_read_stops_before_a_page_its_target_refuses() {
    let (_disk, fs, node, bytes, _) = mounted(0x80, 3_407_016, &[(0, 16)]);
    assert!(read_all(&fs, &node, bytes.len()) == bytes, "the first read differs from the file");
    let mut probe = Probe::new(8 * BS, 3 * BS + 10, 0);
    let read = read_direct(&fs, &node, BS as u64, &mut probe);
    assert_eq!(read, crate::vfs::DirectRead { bytes: 3 * BS, blocked: true });
    assert!(probe.bytes[..3 * BS] == bytes[BS..4 * BS], "the bytes before the refused page");
    assert!(probe.bytes[3 * BS..].iter().all(|&byte| byte == 0xee), "bytes reached the refused page or past it");
    assert!(!probe.open, "the read returned inside a run");
}

/// A fill sleeps, so the run before it ends and the copy after it starts a
/// new run that asks the target again: a page the caller revoked meanwhile
/// (munmap or mprotect while the read slept) is refused, not written through
/// a frame resolved before the fill. Defect: one run across the fill.
#[test]
fn a_direct_read_asks_its_target_again_after_a_fill() {
    let (disk, fs, node, bytes, blocks) = mounted(0x81, 3_407_017, &[(0, 16)]);
    let mut probe = Probe::new(4 * BS, BS, 1);
    let read = read_direct(&fs, &node, 0, &mut probe);
    assert!(data_reads(&disk, &blocks) > 0, "the read filled from the device");
    assert_eq!(probe.runs, 2, "a run before the fill and one after it");
    assert_eq!(read, crate::vfs::DirectRead { bytes: BS, blocked: true });
    assert!(probe.bytes[..BS] == bytes[..BS], "the page before the revoked one");
    assert!(probe.bytes[BS..].iter().all(|&byte| byte == 0xee), "bytes reached the revoked page or past it");
}

/// A direct read past EOF, which falls mid-page, is short, and writes no
/// byte of the target past the count. Defect: a whole last page copied.
#[test]
fn a_direct_read_at_eof_writes_nothing_past_its_count() {
    let (fs, node) = writable(0x82, 3_407_018, 2, b'A');
    write_at(&fs, &node, 2 * BS as u64, &[b'B'; 100]);
    let mut probe = Probe::new(4 * BS, usize::MAX, 0);
    let read = read_direct(&fs, &node, BS as u64, &mut probe);
    assert_eq!(read, crate::vfs::DirectRead { bytes: BS + 100, blocked: false });
    assert!(probe.bytes[..BS].iter().all(|&byte| byte == b'A'));
    assert!(probe.bytes[BS..BS + 100].iter().all(|&byte| byte == b'B'));
    assert!(probe.bytes[BS + 100..].iter().all(|&byte| byte == 0xee), "bytes written past EOF");
}
