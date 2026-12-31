//! E3-6 (docs/plans/e3-page-cache.md 4.2-4.4, 12 and section 18): the
//! FileCache. A file's clean pages outlive the bindings that mapped them and
//! the VNodes that opened it: the mount's cache index keeps the cache while
//! it holds pages, and only reclaim, truncation, the inode's last link and
//! an observer's adoption of a newer generation take them out.
use super::*;
use super::fill_interface::{data_blocks, layout, map_bytes, observer, superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;
use crate::memory::oom_score;
use crate::memory::file_map::{
    activate_inactive, advise_dontneed, bind, bind_host, bind_populated, fill_window, hold_lru_lock, lru_waits, own_lru_pool, own_lru_pools,
    is_free, page_daemon_pass, populate, set_lru_pool, walk_for_allocation,
    quarantine_frames, reclaim, MmapFlags, PageDaemon, ProcessId, ProcessPageTable, Protection, RangeEnd, VirtAddr, Vma,
    EVICT_BUDGET, FREED_BYTE, PAGES_PER_HOLD,
};

/// A 16 MiB file, the stand-in for the rustc driver (4,096 pages, 16 MiB).
const DRIVER_PAGES: usize = 4096;

/// The driver fixture on a writable mount: one file of `DRIVER_PAGES`
/// pages. Returns the disk, the mount, the inode and its bytes.
fn driver(tag: u8, id: usize) -> (Arc<Disk>, Arc<BreenFs<YieldWait>>, u64, Vec<u8>, BTreeSet<u64>) {
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, tag, &[(0, DRIVER_PAGES)]);
    let blocks = data_blocks(&extents);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    (disk, fs, ino, bytes, blocks)
}

/// Populate `node`'s first `length` bytes, bind them, and check three bytes
/// of each page through the binding (its first, its eighth and its last)
/// against `bytes`: each page of the fixture differs from the others there,
/// and a page of 00 bytes fails. A full byte-by-byte load of 16 MiB through
/// the host fault model costs about 10 s.
fn map_sampled(node: &Arc<VNode>, bytes: &[u8]) -> bool {
    let length = bytes.len() as u64;
    let population = populate(node, 0, length.div_ceil(BLOCK_SIZE as u64)).unwrap_or_else(|_| panic!("population"));
    let binding = bind_populated(node.clone(), &*population, length);
    (0..length).step_by(BLOCK_SIZE).all(|page| {
        [page, page + 7, page + BLOCK_SIZE as u64 - 1]
            .into_iter()
            .filter(|&offset| offset < length)
            .all(|offset| binding.load(offset) == Ok(bytes[offset as usize]))
    })
}

/// The device reads since the last call that touch the file's data blocks.
fn data_reads(disk: &Disk, blocks: &BTreeSet<u64>) -> usize {
    disk.take_reads()
        .into_iter()
        .filter(|(block, count)| (*block..*block + *count as u64).any(|b| blocks.contains(&b)))
        .count()
}

/// Run the filesystem service's passes, the eviction pass among them,
/// until `node`'s cache asks for none.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs settle, bounded by DRIVER_PAGES / EVICT_BUDGET passes.
fn settle(fs: &BreenFs<YieldWait>, node: &VNode) {
    for _ in 0..=DRIVER_PAGES / EVICT_BUDGET {
        fs.commit_due(0).unwrap();
        if !node.map.eviction_pending() {
            return;
        }
    }
}

/// Map the driver fixture, unmap it, run the production filesystem
/// service's eviction pass (the worker pass #3232's check drives), and map
/// it again with no memory pressure: the second map makes 0 device reads.
/// Red on the old tree, where an unbind requests the pass and the pass
/// retires every unbound clean page, so the second map read the file again;
/// the check runs the pass itself, since without it the old tree would also
/// read 0. This is the bimodal `rustc -vV` mechanism of audit R5.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs a_second_map_after_the_eviction_pass_reads_nothing, red at d64fee3d1 with 256 device requests.
#[test]
fn a_second_map_after_the_eviction_pass_reads_nothing() {
    let (disk, fs, ino, bytes, blocks) = driver(0x61, 3_406_001);
    let node = fs.open(ino).unwrap();
    assert!(map_sampled(&node, &bytes), "the first map differs from the file");
    settle(&fs, &node);
    let _ = data_reads(&disk, &blocks);
    assert!(map_sampled(&node, &bytes), "the second map differs from the file");
    assert_eq!(data_reads(&disk, &blocks), 0, "device reads of the second map");
}

/// Map the driver fixture, close it (its last VNode goes), run the service,
/// and open it again: its pages are still cached, and a map of the new open
/// reads nothing. Red on the old tree, which built a new cache for the new
/// VNode, so the map read the file again.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs a_reopened_file_keeps_its_pages, red at d64fee3d1 with 0 of 4,096 pages cached.
#[test]
fn a_reopened_file_keeps_its_pages() {
    let (disk, fs, ino, bytes, blocks) = driver(0x62, 3_406_002);
    let node = fs.open(ino).unwrap();
    assert!(map_sampled(&node, &bytes), "the first map differs from the file");
    settle(&fs, &node);
    drop(node);
    fs.commit_due(0).unwrap();
    let _ = data_reads(&disk, &blocks);
    let node = fs.open(ino).unwrap();
    assert_eq!(node.map.cache_counts().0, DRIVER_PAGES, "pages cached for the reopened file");
    assert!(map_sampled(&node, &bytes), "the map after reopen differs");
    assert_eq!(data_reads(&disk, &blocks), 0, "device reads of the map after reopen");
}

const ROOT_DIR: u64 = 2;

/// A writable mount whose root holds `names`, file i of `pages[i]` pages,
/// each page filled with its file's and page's own byte. Returns each
/// file's inode and bytes.
fn files(id: usize, names: &[&[u8]], pages: &[usize]) -> (Arc<BreenFs<YieldWait>>, Vec<(u64, Vec<u8>)>) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(id as u8);
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let mut made = Vec::new();
    for (n, (name, count)) in names.iter().zip(pages).enumerate() {
        let ino = fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap();
        let node = fs.open(ino).unwrap();
        let bytes: Vec<u8> = (0..count * BLOCK_SIZE).map(|i| (n * 37 + i / BLOCK_SIZE + 1) as u8).collect();
        write_at(&fs, &node, 0, &bytes);
        fs.fsync(&node, false).unwrap();
        // The pages a write cached stay after it (E3-8): drop them, so each
        // check's first access to the file is the cold one it names.
        advise_dontneed(&node, 0, *count as u64);
        made.push((ino, bytes));
    }
    (fs, made)
}
fn write_at(fs: &BreenFs<YieldWait>, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).unwrap().bytes, bytes.len());
}
#[test]
fn same_second_writes_keep_nanosecond_mtimes() {
    let (fs, entries) = files(3_775_001, &[b"build", b"source"], &[1, 1]);
    for ((ino, _), nanos) in entries.iter().zip([123_456_789, 123_456_790]) {
        let node = fs.open(*ino).unwrap();
        crate::time::with_unix_time_ns(42, nanos, || write_at(&fs, &node, 0, b"x"));
        let mtime = fs.getattr(*ino).unwrap().times.mtime;
        assert_eq!((mtime.sec, mtime.nsec), (42, nanos));
    }
}

fn unlink(fs: &BreenFs<YieldWait>, name: &[u8], ino: u64) {
    fs.remove(ROOT_DIR, name, Remove {
        directory: false, expected: ino, owner: Kuid::ROOT, parent: fs.getattr(ROOT_DIR).unwrap().attrs,
    }).unwrap();
}
/// Run a service pass, which releases the mapping pin a writable mount's
/// published mapping took once its cache needs no service, then open and
/// close `ino` twice, so the mount takes the node notifications a last close
/// queued (`retain_open`).
fn touch_open(fs: &BreenFs<YieldWait>, ino: u64) {
    fs.commit_due(0).unwrap();
    drop(fs.open(ino).unwrap());
    drop(fs.open(ino).unwrap());
}
/// The pages of `node`'s cache.
fn cached(node: &VNode) -> usize {
    node.map.cache_counts().0
}

/// A file unlinked while open keeps its pages until its last close, and the
/// last close drops the cache, its pages with it; a file unlinked while
/// closed loses its kept cache at the unlink. The old tree dropped a closed
/// file's pages at its last close too, so this guards that the cache index
/// the PR adds lets go of them, and is not red there.
#[test]
fn unlink_then_the_last_close_drops_every_page() {
    let (fs, made) = files(3_406_003, &[b"open", b"closed", b"other"], &[32, 32, 1]);
    let (open, closed, other) = (made[0].0, made[1].0, made[2].0);
    let length = 32 * BLOCK_SIZE as u64;
    let node = fs.open(open).unwrap();
    assert!(map_bytes(&node, length).unwrap() == made[0].1);
    let open_cache = node.map.downgrade();
    unlink(&fs, b"open", open);
    touch_open(&fs, other);
    assert_eq!(cached(&node), 32, "an open orphan's pages");
    drop(node);
    touch_open(&fs, other);
    assert!(!open_cache.alive(), "the orphan's cache outlived its last close");

    let node = fs.open(closed).unwrap();
    assert!(map_bytes(&node, length).unwrap() == made[1].1);
    let closed_cache = node.map.downgrade();
    drop(node);
    touch_open(&fs, other);
    assert!(closed_cache.alive(), "a closed file's cache was not kept");
    unlink(&fs, b"closed", closed);
    assert!(!closed_cache.alive(), "a closed file's kept cache outlived its unlink");
}

/// An observer mount maps a file, whose pages then stay cached; a writer
/// commits new bytes, and the observer adopts that generation at its next
/// read. The open file's clean unbound pages go at the adoption, a closed
/// file's kept cache goes whole, and the next map holds the new bytes. The
/// adoption hook is new with the cache index, so this guards it.
#[test]
fn an_observer_adopting_a_newer_generation_drops_its_clean_pages() {
    let disk = Arc::new(Disk::new());
    let (ino, _, old) = layout(&disk, 0x63, &[(0, 8)]);
    let length = old.len() as u64;
    let writer = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_406_004, 1).unwrap();
    let written = writer.open(ino).unwrap();
    let fs = observer(&disk, 3_406_005);
    let node = fs.open(ino).unwrap();
    assert!(map_bytes(&node, length).unwrap() == old);
    assert_eq!(cached(&node), 8, "the observer's kept pages");
    let new = vec![b'N'; old.len()];
    write_at(&writer, &written, 0, &new);
    writer.fsync(&written, false).unwrap();
    let mut byte = [0; 1];
    assert_eq!(fs.read(&node, 0, &mut byte), Ok(1));
    assert_eq!(byte[0], b'N', "the observer's read did not adopt the new generation");
    assert_eq!(cached(&node), 0, "clean pages kept across the adoption");
    assert!(map_bytes(&node, length).unwrap() == new, "the observer's map after the adoption");

    let kept = node.map.downgrade();
    drop(node);
    let newer = vec![b'M'; old.len()];
    write_at(&writer, &written, 0, &newer);
    writer.fsync(&written, false).unwrap();
    // The adoption comes from a read of another file, while no VNode holds f.
    let other = fs.open(fs.lookup(ROOT_DIR, b"g").unwrap()).unwrap();
    assert_eq!(fs.read(&other, 0, &mut byte), Ok(1));
    assert!(!kept.alive(), "a closed file's kept cache survived the adoption");
    let node = fs.open(ino).unwrap();
    assert!(map_bytes(&node, length).unwrap() == newer, "the observer's map after a second adoption");
}

/// Under a page budget, a working set mapped twice survives a pass over a
/// stream mapped once, the stream's pages go first, and reclaim never takes
/// a page a binding covers, a page a population claims or a dirty page.
/// Reclaim is new in this PR, so this guards it and cannot be red on the
/// old tree.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs reclaim_frees_the_stream_first_and_never_a_bound_claimed_or_dirty_page, this check's assertions.
#[test]
fn reclaim_frees_the_stream_first_and_never_a_bound_claimed_or_dirty_page() {
    own_lru_pool();
    let (fs, made) = files(3_406_006, &[b"work", b"stream", b"bound", b"claimed", b"dirty"], &[64, 256, 16, 16, 4]);
    let open = |n: usize| fs.open(made[n].0).unwrap();
    let length = |n: usize| made[n].1.len() as u64;
    let (work, stream, bound, claimed, dirty) = (open(0), open(1), open(2), open(3), open(4));
    assert!(map_bytes(&work, length(0)).unwrap() == made[0].1);
    assert!(map_bytes(&stream, length(1)).unwrap() == made[1].1);
    assert!(map_bytes(&work, length(0)).unwrap() == made[0].1);
    let binding = bind_host(bound.clone(), length(2), false, false, true);
    let population = populate(&claimed, 0, 16).unwrap_or_else(|_| panic!("population"));
    let store = bind_host(dirty.clone(), length(4), true, true, true);
    for page in 0..4 {
        store.store(page * BLOCK_SIZE as u64, 0x5a).unwrap();
    }
    drop(store);
    assert_eq!(dirty.map.cache_counts().1, 4, "the dirty pages");

    let report = page_daemon_pass(256);
    assert_eq!(report.freed, 256, "pages the pass freed: {report:?}");
    assert_eq!((cached(&stream), cached(&work)), (0, 64), "the stream's and the working set's pages");

    let report = page_daemon_pass(100_000);
    assert_eq!(cached(&work), 0, "the working set once the stream was gone: {report:?}");
    assert_eq!((cached(&bound), cached(&claimed), cached(&dirty)), (16, 16, 4), "kept pages: {report:?}");
    assert_eq!(dirty.map.cache_counts().1, 4, "the dirty pages after reclaim");
    drop((binding, population));
}

/// An eager mapping's pages before their first touch: a population whose
/// binding is not published yet, then the published binding that nothing
/// has faulted. The shrinker and the page daemon under a page budget keep
/// them, so each fault maps the file's bytes and none is the absent-page
/// SIGBUS (5.3). A covered page stands for an `mlock`ed one: before E3-11
/// reclaim keeps each page a binding covers (12.2). Direct reclaim while
/// another CPU holds the lists' lock reports no progress without waiting.
/// Reclaim is new in this PR, so this guards it and is not red on the old
/// tree.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs reclaim_keeps_an_eager_mapping_before_its_first_touch, this check's assertions.
#[test]
fn reclaim_keeps_an_eager_mapping_before_its_first_touch() {
    own_lru_pool();
    let (fs, made) = files(3_406_007, &[b"eager"], &[128]);
    let (ino, bytes) = (made[0].0, made[0].1.clone());
    let length = bytes.len() as u64;
    let node = fs.open(ino).unwrap();
    let population = populate(&node, 0, 128).unwrap_or_else(|_| panic!("population"));
    assert_eq!(reclaim(1000, false).freed, 0, "the shrinker freed a claimed page");
    assert_eq!(page_daemon_pass(1000).freed, 0, "the daemon freed a claimed page");
    let binding = bind_populated(node.clone(), &*population, length);
    drop(population);
    assert_eq!(reclaim(1000, false).freed, 0, "the shrinker freed a bound page");
    assert_eq!(page_daemon_pass(1000).freed, 0, "the daemon freed a bound page");
    let seen: Vec<u8> = (0..length).map(|offset| binding.load(offset).expect("a fault on an eager page")).collect();
    assert!(seen == bytes, "the eager mapping's bytes");

    drop(binding);
    hold_lru_lock(true);
    let waits = lru_waits();
    let report = reclaim(64, false);
    hold_lru_lock(false);
    assert!(report.busy && report.freed == 0 && report.scanned == 0, "direct reclaim under a held lock: {report:?}");
    assert_eq!(lru_waits(), waits, "direct reclaim waited for the lists' lock");
}

/// A page of a running program that no entry maps goes under pressure, and
/// the program's next fault reads the same bytes again: its exec binding
/// alone does not keep it (docs/plans/e3-page-cache.md 12.2). A page a fault
/// holds while it takes its other frames stays until the fault ends.
#[test]
fn reclaim_takes_an_unmapped_page_of_a_running_program_and_a_fault_brings_it_back() {
    let pool = own_lru_pools(1);
    let (fs, made) = files(3_406_013, &[b"program"], &[64]);
    let bytes = &made[0].1;
    let node = fs.open(made[0].0).unwrap();
    let (va, prot) = (0x40_0000, Protection::from_bits_truncate(5));
    let mut table = ProcessPageTable::default();
    let vma = Vma::new(VirtAddr::new(va), RangeEnd::new(va + bytes.len() as u64), prot, MmapFlags::PRIVATE);
    let program = bind(node.clone(), ProcessId::new(1), &table, &vma, 0, false, None, true).unwrap();
    drop(populate(&node, 0, 64).unwrap_or_else(|_| panic!("population")));
    assert_eq!(cached(&node), 64);
    let held = program.hold_page(40);
    assert_eq!(page_daemon_pass(1000).freed, 63, "a running program's unmapped pages were kept");
    assert!(node.map.cached_page(40).is_some(), "reclaim took the page a fault holds");
    drop(held);
    assert_eq!(walk_for_allocation(pool..pool + 1, 1).freed, 1, "the page stayed after the fault let it go");
    program.fault_at(&mut table, va, 40 * BLOCK_SIZE as u64, prot, 64).unwrap();
    assert_eq!(cached(&node), 16, "the fault read more than the pages around it");
    let page = 40 * BLOCK_SIZE;
    assert!(node.map.cached_page(40).unwrap() == bytes[page..page + BLOCK_SIZE], "the page came back with other bytes");
    assert!(node.map.open_writer().is_err(), "the program no longer runs");

    // Reclaim takes the page as soon as the fault's fill lets it go, before the
    // access runs again. The access faults once more, and is not SIGBUS.
    page_daemon_pass(1000);
    assert_eq!(cached(&node), 0);
    let mut once = true;
    fill_window::on_unclaimed(Some(Box::new(move |_| {
        if core::mem::take(&mut once) {
            assert_eq!(page_daemon_pass(1000).freed, 16, "reclaim left the pages of the fill");
        }
    })));
    let mut table = ProcessPageTable::default();
    let end = program.fault_at(&mut table, va, page as u64, prot, 64);
    fill_window::on_unclaimed(None);
    assert_eq!(end, Ok(15), "a fault whose page was reclaimed before the access ran again");
    assert!(node.map.cached_page(40).unwrap() == bytes[page..page + BLOCK_SIZE]);

    // Page 44 is cached, so the cluster of page 40 is read in two batches. The
    // first brings page 40, and the disk has no memory for the second. Once a
    // look has found page 40, the fault is not out of memory, even if reclaim
    // takes the page before another look.
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, 0x64, &[(0, 64)]);
    let fs = observer(&disk, 3_406_014);
    let node = fs.open(ino).unwrap();
    let program = bind(node.clone(), ProcessId::new(1), &table, &vma, 0, false, None, true).unwrap();
    drop(populate(&node, 44, 1).unwrap_or_else(|_| panic!("population")));
    let block = extents[0].1.phys_start + u64::from(extents[0].1.extent_offset) + 46;
    disk.fail_at(Some((block, BlockError::OutOfMemory)));
    let (mut looks, cache) = (0, node.clone());
    fill_window::on_unclaimed(Some(Box::new(move |_| {
        looks += 1;
        match looks {
            1 => assert!(cache.map.cached_page(40).is_some() && cache.map.cached_page(45).is_none(), "the batches"),
            _ => {
                page_daemon_pass(1000);
                assert_eq!(cached(&cache), 0, "reclaim left the pages of the fill");
            }
        }
    })));
    let end = program.fault_at(&mut ProcessPageTable::default(), va, page as u64, prot, 64);
    fill_window::on_unclaimed(None);
    disk.fail_at(None);
    assert!(end.is_ok(), "a neighbor's error ended a fault whose page was read: {end:?}");
    assert!(node.map.cached_page(40).unwrap() == bytes[page..page + BLOCK_SIZE]);
}

/// A cache that loses its last owner while a reclaim scan holds its pages
/// isolated is freed only once the scan lets them go. The isolation is new
/// in this PR, so this guards it and is not red on the old tree.
#[test]
fn a_cache_dropped_during_an_isolation_is_freed_after_it() {
    own_lru_pool();
    let (fs, made) = files(3_406_008, &[b"gone", b"other"], &[64, 1]);
    let (gone, other) = (made[0].0, made[1].0);
    let node = fs.open(gone).unwrap();
    assert!(map_bytes(&node, made[0].1.len() as u64).unwrap() == made[0].1);
    let cache = node.map.downgrade();
    drop(node);
    touch_open(&fs, other);
    assert!(cache.alive(), "the closed file's cache was not kept");
    let (remover, probe, during) = (fs.clone(), cache.clone(), Arc::new(std::sync::Mutex::new(None)));
    let seen = during.clone();
    fill_window::on_isolated(Some(Box::new(move |_| {
        if seen.lock().unwrap().is_none() {
            // The unlink drops the index's reference, the cache's last but
            // the scan's.
            unlink(&remover, b"gone", gone);
            *seen.lock().unwrap() = Some(probe.alive());
        }
    })));
    let report = reclaim(8, true);
    fill_window::on_isolated(None);
    assert_eq!(*during.lock().unwrap(), Some(true), "the cache was freed while its pages were isolated: {report:?}");
    assert!(!cache.alive(), "the cache outlived the isolation");
}

/// Memory that is short, for `oom_score::turn`: only the frames `wanted` can come
/// free.
struct Short<'a> {
    wanted: &'a [u64],
    began: std::time::Instant,
    /// How long the turn waits at most, in place of `SOON_NS`.
    patience: std::time::Duration,
    /// Says when a wait begins, or that a process was ended.
    says: &'a std::sync::mpsc::Sender<bool>,
    found: bool,
    ended: bool,
}
impl oom_score::Turn for Short<'_> {
    fn finds_a_frame(&mut self) -> bool {
        self.found = self.wanted.iter().any(|&pfn| is_free(pfn));
        self.found
    }
    fn free(&mut self) -> u64 { 0 }
    fn endings(&mut self) -> u64 { 0 }
    fn is_coming(&mut self) -> bool { oom_score::LEAVING.any() }
    fn came_free(&mut self) -> bool { false }
    fn now(&mut self) -> u64 {
        (self.began.elapsed().as_secs_f64() / self.patience.as_secs_f64() * oom_score::SOON_NS as f64) as u64
    }
    fn pause(&mut self) {
        let _ = self.says.send(false);
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
    fn end_one(&mut self) -> bool {
        self.ended = true;
        let _ = self.says.send(true);
        true
    }
}

/// Reclaim a file's four pages, `dirty` or not, and have another thread run
/// production's turn for a fault that finds no frame, from when the scan has
/// judged the pages and let go of the lists' lock. The scan goes on when that thread waits, or, if it is `stuck`, when
/// it ended a process. Returns whether the thread ended one, and found a frame.
fn short_during_a_scan(id: usize, dirty: bool, stuck: bool) -> (bool, bool) {
    let (fs, made) = files(id, &[b"last"], &[4]);
    let node = fs.open(made[0].0).unwrap();
    let store = bind_host(node.clone(), made[0].1.len() as u64, true, true, true);
    for page in 0..4 { store.store(page * BLOCK_SIZE as u64, 0x5a).unwrap(); }
    drop(store);
    if !dirty { fs.fsync(&node, false).unwrap(); }
    let wanted: Vec<u64> = (0..4).map(|page| node.map.cached_frame(page).unwrap()).collect();
    let patience = std::time::Duration::from_millis(if dirty || stuck { 50 } else { 20_000 });
    let (go, begin) = std::sync::mpsc::channel::<()>();
    let (says, heard) = std::sync::mpsc::channel();
    let asker = std::thread::spawn(move || {
        begin.recv().unwrap();
        let mut short = Short { wanted: &wanted, began: std::time::Instant::now(), patience, says: &says, found: false, ended: false };
        oom_score::turn(&mut short, None);
        (short.ended, short.found)
    });
    let judged = node.clone();
    let mut begun = false;
    fill_window::on_judged(Some(Box::new(move |_| {
        // The first batch can keep the pages, for their references.
        if begun || !dirty && cached(&judged) != 0 { return; }
        begun = true;
        go.send(()).unwrap();
        while !heard.recv().unwrap() && stuck {}
    })));
    quarantine_frames(true);
    let report = reclaim(64, true);
    quarantine_frames(false);
    fill_window::on_judged(None);
    assert_eq!(report.freed, if dirty { 0 } else { 4 }, "{report:?}");
    asker.join().unwrap()
}

/// Defect: a scan took the last pages off the lists and lost its CPU before their
/// frames were free. A fault found no frame, no list showed a page, and nothing said
/// that memory was coming, so a process was ended although memory was about to
/// be free.
#[test]
fn a_fault_waits_for_the_pages_that_a_scan_holds() {
    own_lru_pool();
    assert_eq!(short_during_a_scan(3_406_031, false, false), (false, true));
}

/// Pages that a scan puts back, and those of a scan that does not go on, put the
/// end of a process off by one short wait.
#[test]
fn a_fault_does_not_wait_forever_for_the_pages_that_a_scan_holds() {
    own_lru_pool();
    assert_eq!(short_during_a_scan(3_406_032, true, false), (true, false));
    assert_eq!(short_during_a_scan(3_406_033, false, true), (true, false));
    // Each scan counts its pages back.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while oom_score::LEAVING.any() {
        assert!(std::time::Instant::now() < end, "pages are still counted as leaving");
    }
}

/// The shrinker's work is bounded by its target plus one batch (E1 7.3):
/// over 200 pages a binding covers, a target of 10 looks at no more than 10
/// pages plus one batch and frees none. Its lock is taken with `try_lock`
/// before anything is isolated, and a held lock stops it
/// (`reclaim_keeps_an_eager_mapping_before_its_first_touch`). Reclaim is new
/// in this PR, so this guards it and is not red on the old tree.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs the_shrinker_is_bounded_by_its_target_and_one_batch, this check's assertions.
#[test]
fn the_shrinker_is_bounded_by_its_target_and_one_batch() {
    own_lru_pool();
    let (fs, made) = files(3_406_009, &[b"held"], &[200]);
    let node = fs.open(made[0].0).unwrap();
    let binding = bind_host(node.clone(), made[0].1.len() as u64, false, false, true);
    let report = reclaim(10, false);
    assert!(report.scanned <= 10 + PAGES_PER_HOLD, "pages looked at: {report:?}");
    assert_eq!(report.freed, 0, "a bound page was freed: {report:?}");
    assert_eq!(cached(&node), 200);
    drop(binding);
}

/// A page reclaim keeps for its state (here dirty bytes) and that a
/// truncation takes out of its cache between the scan's verdict and its
/// putback must leave the lists for good: the scan's reference is then the
/// frame's last, and the allocator's free lists share the descriptor's link
/// words with the LRU lists. Red at 4ddbaf390, where the putback put the
/// frame back on the active list and the scan's drop then freed it.
#[test]
fn a_page_truncated_while_isolated_is_freed_off_the_lists() {
    own_lru_pool();
    let (fs, made) = files(3_406_010, &[b"cut"], &[4]);
    let node = fs.open(made[0].0).unwrap();
    let store = bind_host(node.clone(), made[0].1.len() as u64, true, true, true);
    for page in 0..4 {
        store.store(page * BLOCK_SIZE as u64, 0x5a).unwrap();
    }
    drop(store);
    assert_eq!(node.map.cache_counts().1, 4, "the dirty pages");
    let (cutter, cut) = (fs.clone(), node.clone());
    fill_window::on_judged(Some(Box::new(move |_| {
        cutter.resize(&cut, 0, false, &|_| Ok(())).unwrap();
    })));
    let report = reclaim(8, true);
    fill_window::on_judged(None);
    assert_eq!((report.isolated, report.freed), (4, 0), "the dirty pages' scan: {report:?}");
    assert_eq!(cached(&node), 0, "pages left after the truncation");
    assert_eq!(page_daemon_pass(64).isolated, 0, "the lists still hold the truncated pages");
}

/// A mapped file of two pages is cut to one and extended again. Its second
/// page is then a Hole, and the tree node that held both pages is spare. A
/// fault on the Hole stores its frame with that node, so it needs no other.
#[test]
fn a_fault_on_a_hole_uses_the_node_a_truncation_left() {
    use super::dirty_heap_bound::refuse_allocation;
    let (fs, made) = files(3_406_023, &[b"again"], &[2]);
    let node = fs.open(made[0].0).unwrap();
    let page = BLOCK_SIZE as u64;
    let map = bind_host(node.clone(), 2 * page, true, false, true);
    fs.resize(&node, page, false, &|_| Ok(())).unwrap();
    fs.resize(&node, 2 * page, false, &|_| Ok(())).unwrap();
    assert_eq!(cached(&node), 1, "the second page is not a Hole");
    let size = size_of::<crate::memory::page_tree::Node>();
    let (byte, refused) = refuse_allocation(size, 1, || map.load(page));
    assert_eq!((byte, refused), (Ok(0), false), "the fault asked for a node");
    assert_eq!(cached(&node), 2);
}

/// A writeback snapshot names its pages' frames, then copies them after a
/// gap with the map lock released. A second fsync in that gap writes the
/// pages and makes them clean, and reclaim frees them; the first fsync's
/// copy must then not read those frames. Freed frames are quarantined and
/// filled with `FREED_BYTE`, so a copy from one writes that byte into the
/// file. Red at 4ddbaf390, where the file read back `FREED_BYTE`.
#[test]
fn a_writeback_copies_no_frame_freed_after_its_snapshot() {
    own_lru_pool();
    let (fs, made) = files(3_406_011, &[b"sync"], &[4]);
    let node = fs.open(made[0].0).unwrap();
    let length = made[0].1.len() as u64;
    let store = bind_host(node.clone(), length, true, true, true);
    for page in 0..4 {
        store.store(page * BLOCK_SIZE as u64, 0x5a).unwrap();
    }
    drop(store);
    let (second, synced) = (fs.clone(), node.clone());
    let freed = Arc::new(std::sync::Mutex::new(None));
    let seen = freed.clone();
    fill_window::on_snapshot(Some(Box::new(move |_| {
        if seen.lock().unwrap().is_some() {
            return;
        }
        second.fsync(&synced, false).unwrap();
        quarantine_frames(true);
        *seen.lock().unwrap() = Some(reclaim(64, true).freed);
    })));
    let result = fs.fsync(&node, false);
    fill_window::on_snapshot(None);
    quarantine_frames(false);
    result.unwrap();
    assert_eq!(*freed.lock().unwrap(), Some(4), "reclaim in the gap freed the snapshot's pages");
    let mut bytes = vec![0; length as usize];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(bytes.len()));
    for page in 0..4 {
        let at = page * BLOCK_SIZE;
        assert_ne!(bytes[at], FREED_BYTE, "page {page} was written from a freed frame");
        assert_eq!(bytes[at], 0x5a, "page {page}'s store");
        assert!(bytes[at + 1..at + BLOCK_SIZE] == made[0].1[at + 1..at + BLOCK_SIZE], "page {page}'s other bytes");
    }
}

/// Direct reclaim over clean, unbound pages (each of them referenced): its
/// first batch promotes them to the active list, which leaves the inactive
/// list empty, and the call still has a batch of scan budget for aging
/// them back. It frees pages with that budget. Red at 4ddbaf390, where the
/// call stopped at the empty inactive list and freed 0.
#[test]
fn direct_reclaim_ages_promoted_pages_within_its_budget() {
    own_lru_pool();
    let (fs, made) = files(3_406_012, &[b"hot"], &[PAGES_PER_HOLD]);
    let node = fs.open(made[0].0).unwrap();
    let length = made[0].1.len() as u64;
    assert!(map_bytes(&node, length).unwrap() == made[0].1);
    assert!(map_bytes(&node, length).unwrap() == made[0].1);
    let report = reclaim(PAGES_PER_HOLD, false);
    assert!(report.freed > 0, "direct reclaim freed nothing: {report:?}");
    assert!(report.scanned <= 2 * PAGES_PER_HOLD, "pages looked at: {report:?}");
}

/// The bbench sequential row after the compile rows (DEV-275(3)): a working
/// set read again and again (the toolchain those rows run) sits at the
/// inactive tail with each page referenced, and the clean pages of a file
/// just written and synced sit behind it. An allocation's waiting pass
/// (`walk_for_allocation`) frees the clean pages and gives the working set
/// its second chance on the active list.
/// Red at 9b3a8ebd8, where the pass stopped at its first call that only
/// promoted referenced pages and freed 0: a write that needed a frame then
/// failed with ENOMEM with the rest of the cache clean.
#[test]
fn a_waiting_pass_frees_the_clean_pages_behind_a_referenced_run() {
    const WORKING: usize = 8 * PAGES_PER_HOLD;
    const STREAM: usize = 8 * PAGES_PER_HOLD;
    let pool = own_lru_pools(1);
    let (fs, made) = files(3_406_018, &[b"tools", b"stream"], &[WORKING, 1]);
    let tools = fs.open(made[0].0).unwrap();
    let mut bytes = vec![0; made[0].1.len()];
    for _ in 0..2 {
        assert_eq!(fs.read(&tools, 0, &mut bytes), Ok(bytes.len()));
        assert!(bytes == made[0].1, "the working set's bytes");
    }
    let stream = fs.open(made[1].0).unwrap();
    let written: Vec<u8> = (0..STREAM * BLOCK_SIZE).map(|i| (i / BLOCK_SIZE) as u8 ^ 0xa5).collect();
    write_at(&fs, &stream, 0, &written);
    fs.fsync(&stream, false).unwrap();
    assert_eq!((cached(&tools), cached(&stream)), (WORKING, STREAM), "the pages cached before the pass");

    let report = walk_for_allocation(pool..pool + 1, PAGES_PER_HOLD);
    assert_eq!(report.freed, PAGES_PER_HOLD, "pages the pass freed: {report:?}");
    assert_eq!(cached(&tools), WORKING, "the working set lost pages to its second chance: {report:?}");
    assert_eq!(cached(&stream), STREAM - PAGES_PER_HOLD, "the stream's pages after the pass: {report:?}");
}

/// The inactive list's tail holds a run of pages reclaim must keep, longer
/// than one call's budget: a write not yet committed, whose pages are its
/// generation's. Behind it are the clean pages of a file read once. A
/// waiting pass sets the kept pages aside and frees the clean ones. Red at
/// 7bc02bd97, where a call that kept each page it isolated freed 0 and
/// promoted 0, so the pass stopped there: a sequential write's allocation
/// then failed with ENOMEM while its own generation's pages sat at the tail
/// with the rest of the cache clean.
#[test]
fn a_waiting_pass_frees_the_clean_pages_behind_a_run_it_must_keep() {
    const PENDING: usize = 4 * PAGES_PER_HOLD;
    const STREAM: usize = 8 * PAGES_PER_HOLD;
    let pool = own_lru_pools(1);
    let (fs, made) = files(3_406_019, &[b"pending", b"stream"], &[1, STREAM]);
    let pending = fs.open(made[0].0).unwrap();
    let written: Vec<u8> = (0..PENDING * BLOCK_SIZE).map(|i| (i / BLOCK_SIZE) as u8 ^ 0x5a).collect();
    write_at(&fs, &pending, 0, &written);
    let stream = fs.open(made[1].0).unwrap();
    let mut bytes = vec![0; made[1].1.len()];
    assert_eq!(fs.read(&stream, 0, &mut bytes), Ok(bytes.len()));
    assert!(bytes == made[1].1, "the stream's bytes");
    assert_eq!((cached(&pending), cached(&stream)), (PENDING, STREAM), "the pages cached before the pass");

    let report = walk_for_allocation(pool..pool + 1, PAGES_PER_HOLD);
    assert_eq!(report.freed, PAGES_PER_HOLD, "pages the pass freed: {report:?}");
    assert_eq!(cached(&pending), PENDING, "the uncommitted write's pages after the pass: {report:?}");
    assert_eq!(cached(&stream), STREAM - PAGES_PER_HOLD, "the stream's pages after the pass: {report:?}");
}

/// A working set read again after earlier scans promoted it: the active
/// list holds more than one call's budget of referenced, clean pages, and
/// the inactive list is empty. A waiting pass walks the active list too,
/// judging each page whatever its reference bit, and frees from it. Red at ddc908c0a,
/// where a call that only aged pages counted as no progress, so the pass
/// freed 0 and an allocation waiting on it was refused with the cache clean.
#[test]
fn a_waiting_pass_frees_the_clean_pages_it_ages_off_the_active_list() {
    const WORKING: usize = 8 * PAGES_PER_HOLD;
    let pool = own_lru_pools(1);
    let (fs, made) = files(3_406_020, &[b"tools"], &[WORKING]);
    let tools = fs.open(made[0].0).unwrap();
    let mut bytes = vec![0; made[0].1.len()];
    assert_eq!(fs.read(&tools, 0, &mut bytes), Ok(bytes.len()));
    activate_inactive();
    assert_eq!(fs.read(&tools, 0, &mut bytes), Ok(bytes.len()));
    assert!(bytes == made[0].1, "the working set's bytes");
    assert_eq!(cached(&tools), WORKING, "the pages cached before the pass");

    let report = walk_for_allocation(pool..pool + 1, PAGES_PER_HOLD);
    assert_eq!(report.freed, PAGES_PER_HOLD, "pages the pass freed: {report:?}");
    assert_eq!(cached(&tools), WORKING - PAGES_PER_HOLD, "the working set's pages after the pass: {report:?}");
}

/// Two zones: DMA32 (the first pool) holds a mapped file's bound pages,
/// more than a call's budget, and NORMAL (the second) holds a clean file
/// read once. A waiting pass over both zones, as a `Want::Any` allocation
/// runs, frees NORMAL's clean pages, the zone that request takes first,
/// and does not spend itself on DMA32's bound run. Red at 5cddcf8b3, where
/// each call of the pass started at DMA32 with one budget for both zones,
/// put the bound pages back until the pass's bound, and freed 0.
#[test]
fn a_waiting_pass_over_both_zones_frees_the_preferred_zones_clean_pages() {
    const BOUND: usize = 8 * PAGES_PER_HOLD;
    const CLEAN: usize = 8 * PAGES_PER_HOLD;
    let dma32 = own_lru_pools(2);
    let (fs, made) = files(3_406_021, &[b"bound", b"clean"], &[BOUND, CLEAN]);
    let bound = fs.open(made[0].0).unwrap();
    let binding = bind_host(bound.clone(), made[0].1.len() as u64, false, false, true);
    set_lru_pool(dma32 + 1);
    let clean = fs.open(made[1].0).unwrap();
    let mut bytes = vec![0; made[1].1.len()];
    assert_eq!(fs.read(&clean, 0, &mut bytes), Ok(bytes.len()));
    assert!(bytes == made[1].1, "the clean file's bytes");
    assert_eq!((cached(&bound), cached(&clean)), (BOUND, CLEAN), "the pages cached before the pass");

    let report = walk_for_allocation(dma32..dma32 + 2, PAGES_PER_HOLD);
    assert_eq!(report.freed, PAGES_PER_HOLD, "pages the pass freed: {report:?}");
    assert_eq!(report.kept, 0, "the pass put DMA32's bound pages back before reaching NORMAL: {report:?}");
    assert_eq!(cached(&bound), BOUND, "the bound pages after the pass: {report:?}");
    assert_eq!(cached(&clean), CLEAN - PAGES_PER_HOLD, "the clean file's pages after the pass: {report:?}");
    drop(binding);
}

/// The review of #3582's active-list trace (DEV-280 (B)): the inactive
/// list is empty, and in active scan order 255 unreferenced bound pages
/// come before one referenced clean page. After the direct scan for nine
/// frames that an allocation's slow path runs, a waiting pass for one frame
/// frees the clean page and keeps the 255 bound ones. Red at d3d570440, where
/// the pass counted each aging and each putback of a bound page as progress,
/// spent its bound of three moves per listed page circling them, and freed 0
/// before the clean page got its second turn, so the allocation was refused.
#[test]
fn a_waiting_pass_frees_the_clean_page_behind_a_bound_run_on_the_active_list() {
    const BOUND: usize = 255;
    let pool = own_lru_pools(1);
    let (fs, made) = files(3_406_022, &[b"bound", b"clean"], &[BOUND, 1]);
    let bound = fs.open(made[0].0).unwrap();
    let binding = bind_host(bound.clone(), made[0].1.len() as u64, false, false, true);
    let clean = fs.open(made[1].0).unwrap();
    let mut bytes = vec![0; made[1].1.len()];
    assert_eq!(fs.read(&clean, 0, &mut bytes), Ok(bytes.len()));
    activate_inactive();
    assert_eq!(fs.read(&clean, 0, &mut bytes), Ok(bytes.len()));
    assert!(bytes == made[1].1, "the clean file's bytes");
    assert_eq!((cached(&bound), cached(&clean)), (BOUND, 1), "the pages cached before the pass");

    let direct = reclaim(1 + 8, false);
    assert_eq!(direct.freed, 0, "the direct scan freed a page: {direct:?}");
    let report = walk_for_allocation(pool..pool + 1, 1 + PAGES_PER_HOLD);
    assert_eq!(report.freed, 1, "pages the pass freed: {report:?}");
    assert_eq!(cached(&clean), 0, "the clean page after the pass: {report:?}");
    assert_eq!(cached(&bound), BOUND, "the bound pages after the pass: {report:?}");
    drop(binding);
}

/// Under sustained pressure with 0 reclaimable pages, each pass frees 0.
/// The round after such a pass waits its full period: its wait's early
/// condition is false, so the daemon does not run pass after pass. Red at
/// 4ddbaf390, where the early condition was the pressure itself, already
/// true, and the daemon spun.
#[test]
fn the_page_daemon_waits_a_period_after_a_pass_that_frees_nothing() {
    let mut daemon = PageDaemon::new();
    let wants = || [PAGES_PER_HOLD, 0];
    let mut waits = Vec::new();
    for _ in 0..2 {
        let ran = daemon.round(wants, || false, |ready, period| waits.push((ready(), period)), |_, _| 0, || {});
        assert_eq!(ran, Some(0), "the round's pass");
    }
    assert_eq!(waits, [(true, false), (false, true)], "the rounds' early wake conditions, and whether they wait a period");
}

/// Defect: the daemon slept 200 ms after each pass, whatever the pass freed, and
/// a writer fills the frames it freed in 10. Only a look with nothing to free, or
/// one that a refused request alone called for, is followed by a period's wait.
#[test]
fn the_page_daemon_waits_no_period_after_a_pass_that_freed_pages() {
    let mut daemon = PageDaemon::new();
    let mut waits = Vec::new();
    for (want, refused) in [(64, false), (0, false), (64, true), (0, true), (64, false), (0, false)] {
        daemon.round(|| [want], || refused, |_, period| waits.push(period), |_, want| want, || {});
    }
    assert_eq!(waits, [false, false, false, false, true, false]);
}

/// Defect: with no page to free, the frames of the path cache counted as pages that a
/// pass had freed. Lookups on another CPU filled the cache again at once, so the daemon
/// emptied it round after round without a rest, and said that memory was coming.
#[test]
fn the_page_daemon_rests_while_only_the_path_cache_gives_memory_back() {
    const PERIOD: u64 = 200;
    let mut daemon = PageDaemon::new();
    let clock = std::cell::Cell::new(0);
    let (mut looks, mut released) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        let ran = daemon.round(
            || [PAGES_PER_HOLD, PAGES_PER_HOLD],
            || true,
            |early, stalled| {
                if stalled && !early() {
                    clock.set(clock.get() + PERIOD);
                }
                looks.push(clock.get());
            },
            |_, _| 0,
            // It holds as much again each time.
            || released.push(clock.get()),
        );
        // What `page_daemon_looks` and `may_reclaim` answer from.
        assert_eq!(ran, Some(0), "the round says that it freed pages");
    }
    assert_eq!(looks, [0, PERIOD, 2 * PERIOD, 3 * PERIOD]);
    assert_eq!(released, looks);
}

/// With only zone 1 (Normal) under pressure, the daemon's pass reclaims
/// from zone 1 alone, by zone 1's own want, and with two zones under
/// pressure each gets a pass of its own: a healthy DMA32 zone keeps its
/// pages. Red at 4ddbaf390, where one pass over both zones took the summed
/// want, starting at DMA32.
#[test]
fn the_page_daemon_reclaims_each_pressured_zone_alone() {
    let mut daemon = PageDaemon::new();
    let mut passes = Vec::new();
    daemon.round(|| [0, 64], || false, |_, _| {}, |zones, want| {
        passes.push((zones, want));
        want
    }, || panic!("the passes freed pages"));
    assert_eq!(passes, [(1..2, 64)], "the passes with only Normal under pressure");
    passes.clear();
    daemon.round(|| [32, 64], || false, |_, _| {}, |zones, want| {
        passes.push((zones, want));
        want
    }, || panic!("the passes freed pages"));
    assert_eq!(passes, [(0..1, 32), (1..2, 64)], "the passes with both zones under pressure");
}

/// An observer adopts a writer's same-size overwrite while it has the file
/// mapped: the bound pages stay for the binding (a fault cannot refill them
/// before E3-11), but they hold the older generation's bytes. Once the last
/// binding goes, a read and a new map see the new bytes. Red at 4ddbaf390,
/// where the kept pages outlived the binding, and the read and the map
/// after the unmap returned the old bytes.
#[test]
fn an_observer_drops_pages_it_kept_for_a_binding_across_an_adoption_at_the_unmap() {
    let disk = Arc::new(Disk::new());
    let (ino, _, old) = layout(&disk, 0x64, &[(0, 8)]);
    let length = old.len() as u64;
    let writer = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 3_406_013, 1).unwrap();
    let written = writer.open(ino).unwrap();
    let fs = observer(&disk, 3_406_014);
    let node = fs.open(ino).unwrap();
    let binding = bind_host(node.clone(), length, false, false, true);
    assert_eq!(cached(&node), 8, "the observer's bound pages");
    let new = vec![b'N'; old.len()];
    write_at(&writer, &written, 0, &new);
    writer.fsync(&written, false).unwrap();
    let mut byte = [0; 1];
    assert_eq!(fs.read(&node, 0, &mut byte), Ok(1));
    assert_eq!(cached(&node), 8, "the bound pages across the adoption");
    drop(binding);
    let mut bytes = vec![0; old.len()];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(bytes.len()));
    assert!(bytes == new, "the observer's read after the unmap returned the older generation's bytes");
    assert!(map_bytes(&node, length).unwrap() == new, "the observer's map after the unmap");
}

/// A linked file mapped shared and writable on a mount that then fails: it
/// is unmapped while still open, the service makes a pass, and then the
/// file is closed. The service's mapping pin must not outlive the close,
/// since the open descriptor, not the pin, kept the VNode once the
/// binding went. Red at 4ddbaf390, where a retaining cache's unbind no
/// longer requested eviction, the failed-mount pass kept its pin, and the
/// closed file's VNode stayed.
#[test]
fn a_failed_mount_lets_go_of_a_file_unmapped_while_open() {
    let (fs, made) = files(3_406_015, &[b"kept"], &[4]);
    let node = fs.open(made[0].0).unwrap();
    let binding = bind_host(node.clone(), made[0].1.len() as u64, true, true, true);
    fs.inner.state.lock().observed::<()>(Err(ops::Error::EIO)).unwrap_err();
    assert_eq!(fs.commit_due(0), Err(Errno(EIO)));
    drop(binding);
    assert_eq!(fs.commit_due(0), Err(Errno(EIO)));
    let weak = Arc::downgrade(&node);
    drop(node);
    for _ in 0..4 {
        assert_eq!(fs.commit_due(0), Err(Errno(EIO)));
    }
    assert!(weak.upgrade().is_none(), "the failed mount's service kept the closed file's VNode");
}

/// A file unlinked while open, whose mapped stores are not written back
/// when its last descriptor closes: no open can reach it again, and its
/// dirty pages are unreclaimable, so the mount's service drains that last
/// close and the cache goes, with no other open on the mount. Red at
/// 4ddbaf390, where only an open, create or inode read drained the close,
/// and the cache stayed through the service's passes.
#[test]
fn the_service_drains_the_last_close_of_a_dirty_orphan() {
    let (fs, made) = files(3_406_016, &[b"orphan"], &[4]);
    let ino = made[0].0;
    let node = fs.open(ino).unwrap();
    unlink(&fs, b"orphan", ino);
    for _ in 0..2 {
        fs.commit_due(0).unwrap();
    }
    let store = bind_host(node.clone(), made[0].1.len() as u64, true, true, true);
    for page in 0..4 {
        store.store(page * BLOCK_SIZE as u64, 0x5a).unwrap();
    }
    drop(store);
    assert_eq!(node.map.cache_counts().1, 4, "the orphan's dirty pages");
    let cache = node.map.downgrade();
    drop(node);
    for _ in 0..2 {
        fs.commit_due(0).unwrap();
    }
    assert!(!cache.alive(), "the dirty orphan's cache outlived its last close");
}

/// With the mount's cache index unable to grow, a create and an open each
/// refuse with ENOMEM, the create before it edits the namespace, and each
/// succeeds once the index can grow. Red at 4ddbaf390, where the index grew
/// by an allocation that cannot fail, and create grew it after its
/// namespace edit.
#[test]
fn create_and_open_refuse_a_cache_index_growth_with_enomem() {
    use super::cache_index_growth::refusing;
    let (_disk, fs, ino, _, _) = driver(0x65, 3_406_017);
    let create = || {
        let mut node = None;
        fs.create_open(ROOT_DIR, b"new", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o600, 0, 0)), &mut |made| {
            node = Some(made);
            Ok(())
        })
        .map(|()| node.expect("the created VNode"))
    };
    assert_eq!(refusing(create).err(), Some(Errno(ENOMEM)), "the refused create");
    assert_eq!(fs.lookup(ROOT_DIR, b"new").err(), Some(Errno(ENOENT)), "the refused create edited the namespace");
    assert_eq!(refusing(|| fs.open(ino)).err(), Some(Errno(ENOMEM)), "the refused open");
    let created = create().unwrap();
    assert_eq!(fs.lookup(ROOT_DIR, b"new"), Ok(created.ino), "the create after the refusal");
    assert!(fs.open(ino).is_ok(), "the open after the refusal");
}
