//! E3-5 (docs/plans/e3-page-cache.md 8.1, 8.2 and section 18): readahead for
//! population and the hints. `POSIX_FADV_WILLNEED` queues the range to the
//! readahead worker as windows of at most `max` pages, each claimed when it
//! is queued, under a budget that is a share of free memory. A population
//! that reaches a queued or running window's page waits for it, and each
//! window, queued or demanded, holds at most `max` frames at a time.
use super::*;
use super::fill_interface::{at, data_blocks, expected_requests, layout, map_bytes, observer, superblock, Disk};
use super::super::commit::DeviceStore;
use crate::memory::file_map::{
    advise_willneed, fill_window, populate, readahead_charged, readahead_cost, readahead_max, readahead_pass, readahead_resident,
    set_readahead_free,
};
use crate::memory::readahead::Cost;
use std::{cell::RefCell, rc::Rc, sync::mpsc::channel, thread};

const ROOT_DIR: u64 = 2;

/// Run the worker until its queue is empty, as its thread does.
fn drain() {
    while readahead_pass() {}
}
/// The data requests in `reads` that touch `blocks`.
fn data_reads(reads: Vec<(u64, usize)>, blocks: &BTreeSet<u64>) -> Vec<(u64, usize)> {
    reads.into_iter().filter(|(block, count)| (*block..*block + *count as u64).any(|b| blocks.contains(&b))).collect()
}

/// `posix_fadvise(WILLNEED)` over 1,024 pages, then a population of them:
/// the population makes no device read, because the worker read the range
/// ahead. Red on the old tree, whose WILLNEED filled at most 16 pages, so
/// the population read the other 1,008.
#[test]
fn willneed_reads_the_range_ahead_so_population_reads_nothing() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x51, &[(0, 1024)]);
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_405_001);
    let node = fs.open(ino).unwrap();
    advise_willneed(&node, 0, 1024);
    drain();
    disk.take_reads();
    let mapped = map_bytes(&node, shadow.len() as u64).unwrap();
    let reads = data_reads(disk.take_reads(), &blocks);
    assert!(mapped == shadow, "the population's bytes differ from the file");
    assert!(reads.is_empty(), "the population read {} requests after WILLNEED: {reads:?}", reads.len());
}

/// WILLNEED queues 64 pages as four windows and makes 0 device reads. When
/// the budget is short the worker drops the 4 queued windows without a read,
/// and a population of the same pages, a demand, still fills the 64 pages
/// under that short budget. Red on the old tree, whose WILLNEED read its
/// pages itself and queued 0 windows.
#[test]
fn a_short_budget_drops_queued_windows_and_never_a_demand() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x52, &[(0, 64)]);
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_405_002);
    let node = fs.open(ino).unwrap();
    let max = u64::from(readahead_max());
    disk.take_reads();
    let queued = advise_willneed(&node, 0, 64);
    let reads = data_reads(disk.take_reads(), &blocks);
    assert_eq!(queued as u64, 64 / max, "windows WILLNEED queued");
    assert!(reads.is_empty(), "WILLNEED read the file itself: {reads:?}");
    set_readahead_free(0, 0);
    let dropped = fill_window::dropped();
    drain();
    assert_eq!(fill_window::dropped() - dropped, 64 / max, "windows the short budget dropped");
    assert_eq!(readahead_charged(), Cost::default(), "the dropped windows' charges");
    assert!(data_reads(disk.take_reads(), &blocks).is_empty(), "a dropped window was read");
    assert_eq!(node.map.cache_counts().0, 0, "a dropped window left pages cached");
    let mapped = map_bytes(&node, shadow.len() as u64).unwrap();
    assert!(mapped == shadow, "the demand under the short budget mapped other bytes");
    assert_eq!(data_reads(disk.take_reads(), &blocks).len(), expected_requests(&extents), "the demand's requests");
}

/// A committed image whose root holds `f`, a sparse file of `pages` pages
/// with no extent, so its fills report Holes without a device read.
fn sparse(tag: u8, pages: u64) -> (Arc<Disk>, u64) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(tag);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let f = files.create(ROOT_DIR, b"f", 0o100644, at(1)).unwrap();
    files.truncate(disk.as_ref(), f, pages * BLOCK_SIZE as u64, at(2)).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    (disk, f)
}

/// One cap (8.1): a population of a 1 GiB mapping and WILLNEED over its
/// 262,144 pages each hand at most `max` pages to any one fill (sparse
/// files, so no fill reads the device). The budget counts what a queued
/// window holds besides its frames: with frames for 32,768 windows and heap
/// bytes for exactly 64 windows' records and cache-entry reservations,
/// WILLNEED queues exactly 64, and the worker releases the 64 charges. Red on
/// the old tree at its population half, which filled the whole range as one
/// batch; its WILLNEED half queues 0 windows there. That half alone would not
/// be red, because the old WILLNEED stopped at 16 pages.
#[test]
fn every_window_holds_at_most_max_pages() {
    const PAGES: u64 = 262_144;
    let max = u64::from(readahead_max());
    let (disk, f) = sparse(0x53, PAGES);
    let node = observer(&disk, 3_405_003).open(f).unwrap();
    fill_window::take_largest_batch();
    let _population = populate(&node, 0, PAGES).unwrap_or_else(|_| panic!("the population failed"));
    let demand = fill_window::take_largest_batch();
    assert!(0 < demand && demand <= max, "the population's largest fill held {demand} pages, max {max}");

    let (disk, g) = sparse(0x56, PAGES);
    let node = observer(&disk, 3_405_006).open(g).unwrap();
    let window = readahead_cost(max);
    // A stream's share is a quarter of the budget, which is an eighth of the
    // free heap less the running window's bounce buffer; the frames allow
    // 32,768 windows of 16 pages.
    let bounce = crate::block::cache::RUN_BYTES as u64;
    set_readahead_free(PAGES * 64, 8 * (4 * 64 * window.bytes + bounce));
    assert_eq!(advise_willneed(&node, 0, PAGES), 64, "windows queued under a budget of 64 windows' bytes");
    assert_eq!(readahead_charged(), Cost { frames: 64 * window.frames, bytes: 64 * window.bytes }, "the charge");
    drain();
    assert_eq!(readahead_charged(), Cost::default(), "charges left after the worker ran");
    let worker = fill_window::take_largest_batch();
    assert!(0 < worker && worker <= max, "the worker's largest fill held {worker} pages, max {max}");
}

/// One cap (8.1) for a data-backed population: a population of 1,024 data
/// pages publishes each batch before it fills the next, so its merges hold at
/// most `max` unpublished frames at a time, and it maps the file's bytes. Red
/// on the tree before this check's fix, which capped each fill at `max` but
/// kept the frames of each batch until one merge at the end of the range: 1,024
/// frames here, 262,144 for a cold 1 GiB mapping.
#[test]
fn a_data_population_publishes_each_batch_before_the_next() {
    let disk = Arc::new(Disk::new());
    let (ino, _, shadow) = layout(&disk, 0x57, &[(0, 1024)]);
    let fs = observer(&disk, 3_405_007);
    let node = fs.open(ino).unwrap();
    let max = u64::from(readahead_max());
    fill_window::take_most_held();
    let mapped = map_bytes(&node, shadow.len() as u64).unwrap();
    let held = fill_window::take_most_held();
    assert!(mapped == shadow, "the population's bytes differ from the file");
    assert!(0 < held && held <= max, "the population held {held} unpublished frames at one merge, max {max}");
}

/// A WILLNEED over a warm file examines no more pages than the call's share
/// could queue: windows that need no fill count against the share as well,
/// so a budget of 0 frames examines 0 pages and a share of 64 frames at most 64, of
/// a 1,024-page file the cache holds. Red on the tree before this check's fix,
/// where only queued windows counted, so both hints scanned the 1,024 pages
/// to EOF.
#[test]
fn willneed_over_a_warm_file_scans_at_most_its_share() {
    let disk = Arc::new(Disk::new());
    let (ino, _, _) = layout(&disk, 0x58, &[(0, 1024)]);
    let fs = observer(&disk, 3_405_008);
    let node = fs.open(ino).unwrap();
    let _warm = populate(&node, 0, 1024).unwrap_or_else(|_| panic!("the population failed"));
    set_readahead_free(0, 0);
    fill_window::take_scanned();
    assert_eq!(advise_willneed(&node, 0, 1024), 0, "windows queued under a zero budget");
    assert_eq!(fill_window::take_scanned(), 0, "pages a zero budget's WILLNEED examined");
    // An eighth of the free frames, a quarter of that per call: 64 frames.
    set_readahead_free(8 * 4 * 64, 1 << 30);
    assert_eq!(advise_willneed(&node, 0, 1024), 0, "windows queued over a warm file");
    let scanned = fill_window::take_scanned();
    assert!(scanned <= 64, "a share of 64 frames examined {scanned} warm pages");
}

/// Successive WILLNEED hints hold at most the budget's limit resident: the
/// pages a filled window left in the cache stay charged until the worker
/// retires them, oldest first, to fit a later window. Eight hints of 64 pages
/// each over a 512-page file, under a limit of 256 frames, leave at most 256
/// pages cached after each one, and the newest hint's pages are still cached,
/// so its population makes 0 device reads. Red on the tree before this check's fix,
/// where a filled window released its whole charge while its clean,
/// unmapped pages stayed cached, and no eviction pass was asked to retire them:
/// the cached pages grew 64 at a time, to 320 after the fifth hint.
#[test]
fn successive_willneed_hints_hold_at_most_the_limit_resident() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x59, &[(0, 512)]);
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_405_009);
    let node = fs.open(ino).unwrap();
    // An eighth of the free frames is the limit: 256 frames. A quarter of
    // that, 64, is one call's share.
    set_readahead_free(8 * 256, 1 << 30);
    for call in 0..8u64 {
        assert_eq!(advise_willneed(&node, call * 64, 64) as u64, 64 / u64::from(readahead_max()), "hint {call}'s windows");
        drain();
        let cached = node.map.cache_counts().0;
        assert!(cached <= 256, "after hint {call}, {cached} readahead pages are cached under a limit of 256");
    }
    disk.take_reads();
    let population = populate(&node, 448, 64).unwrap_or_else(|_| panic!("the population failed"));
    drop(population);
    assert!(data_reads(disk.take_reads(), &blocks).is_empty(), "the newest hint's pages were retired");
    let mapped = map_bytes(&node, shadow.len() as u64).unwrap();
    assert!(mapped == shadow, "the file's bytes after the hints differ");
}

/// DEV-357(4)(c): a filled window names its node weakly, and only a budget
/// short of room retired it. So a closed file's windows kept the node's
/// allocation (168 bytes in the kernel, the 192-byte slab class, which the
/// filesystem suite grew by 457 objects on ARM64 and 623 on the R240) and
/// their resident charge, until a later window needed the room. When the node
/// goes, its windows go with it, with their references and their charge. Red
/// on the old tree: after the drop the windows' charge stayed.
#[test]
fn a_closed_files_resident_windows_leave_with_its_node() {
    let disk = Arc::new(Disk::new());
    let (ino, _extents, _shadow) = layout(&disk, 0x5a, &[(0, 64)]);
    let fs = observer(&disk, 3_405_010);
    let node = fs.open(ino).unwrap();
    assert_eq!(readahead_resident(), Cost::default(), "resident windows before the hint");
    let others = Arc::weak_count(&node);
    let windows = advise_willneed(&node, 0, 64);
    assert!(windows > 0, "the hint queued no window");
    drain();
    assert_eq!(node.map.cache_counts().0, 64, "the windows' pages are not cached");
    assert_ne!(readahead_resident(), Cost::default(), "the filled windows hold no resident charge");
    assert_eq!(Arc::weak_count(&node) - others, windows, "each resident window names the node");
    let gone = Arc::downgrade(&node);
    drop(node);
    assert_eq!(gone.strong_count(), 0, "the filesystem still holds the node");
    assert_eq!(readahead_resident(), Cost::default(), "the closed file's windows stayed resident");
}

/// What a reader thread reports to the thread running the worker.
enum Reader {
    Parked,
    Done { bytes: Vec<u8>, waits: u64 },
}
/// Populate and map `length` bytes of `node` on a new thread, which reports
/// `Parked` when it waits on a window's claim and `Done` at the end.
fn reader(node: Arc<VNode>, length: u64, tx: std::sync::mpsc::Sender<Reader>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let parked = tx.clone();
        fill_window::on_wait(Some(Box::new(move |_| {
            let _ = parked.send(Reader::Parked);
        })));
        let bytes = map_bytes(&node, length).unwrap();
        let _ = tx.send(Reader::Done { bytes, waits: fill_window::waits() });
    })
}

/// A population that reaches a page of a window the worker is filling waits
/// for it and maps its bytes with 0 device reads of its own: a fixed interleaving
/// in which the worker pauses between its fill and its merge until the
/// population has parked. Red on the old tree, where no window was queued
/// and the worker's pass returned at once.
#[test]
fn a_population_waits_on_the_workers_window_and_maps_its_bytes() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x54, &[(0, 16)]);
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_405_004);
    let node = fs.open(ino).unwrap();
    let length = shadow.len() as u64;
    advise_willneed(&node, 0, 16);
    let (tx, rx) = channel();
    let rx = Rc::new(rx);
    let (file, first) = (node.clone(), Rc::new(RefCell::new(None)));
    let (spawned, seen) = (Rc::new(RefCell::new(None)), first.clone());
    let (handle, messages) = (spawned.clone(), rx.clone());
    fill_window::on_filled(Some(Box::new(move |_| {
        if handle.borrow().is_some() {
            return;
        }
        *handle.borrow_mut() = Some(reader(file.clone(), length, tx.clone()));
        *seen.borrow_mut() = Some(messages.recv().unwrap());
    })));
    disk.take_reads();
    drain();
    fill_window::on_filled(None);
    let worker_reads = data_reads(disk.take_reads(), &blocks);
    let reader = spawned.borrow_mut().take().expect("the worker filled no window");
    let first = first.borrow_mut().take().unwrap();
    assert!(matches!(first, Reader::Parked), "the population did not wait on the worker's window");
    reader.join().unwrap();
    let (bytes, waits) = match rx.recv().unwrap() {
        Reader::Done { bytes, waits } => (bytes, waits),
        Reader::Parked => panic!("the population parked twice"),
    };
    assert!(bytes == shadow, "the waiting population mapped other bytes");
    assert_eq!(waits, 1, "the population's waits");
    assert_eq!(worker_reads.len(), expected_requests(&extents), "the worker's requests");
    assert!(data_reads(disk.take_reads(), &blocks).is_empty(), "the waiting population read the file");
}

/// A queued window the worker drops under a short budget retires its claim
/// and wakes the population waiting on it, which fills the pages itself and
/// maps the file's bytes. The old tree has no worker, so this guards the
/// mechanism E3-5 adds: there WILLNEED read the pages itself and the
/// population did not wait.
#[test]
fn a_dropped_window_wakes_its_waiter_which_fills_the_pages_itself() {
    let disk = Arc::new(Disk::new());
    let (ino, extents, shadow) = layout(&disk, 0x55, &[(0, 16)]);
    let blocks = data_blocks(&extents);
    let fs = observer(&disk, 3_405_005);
    let node = fs.open(ino).unwrap();
    let length = shadow.len() as u64;
    disk.take_reads();
    advise_willneed(&node, 0, 16);
    let (tx, rx) = channel();
    let waiter = reader(node.clone(), length, tx);
    assert!(matches!(rx.recv().unwrap(), Reader::Parked), "the population did not wait on the queued window");
    set_readahead_free(0, 0);
    let dropped = fill_window::dropped();
    drain();
    assert_eq!(fill_window::dropped() - dropped, 1, "windows the short budget dropped");
    waiter.join().unwrap();
    let Reader::Done { bytes, waits } = rx.recv().unwrap() else { panic!("the population parked twice") };
    assert!(bytes == shadow, "the woken population mapped other bytes");
    assert_eq!(waits, 1, "the population's waits");
    assert_eq!(data_reads(disk.take_reads(), &blocks).len(), expected_requests(&extents), "the population's requests");
}
