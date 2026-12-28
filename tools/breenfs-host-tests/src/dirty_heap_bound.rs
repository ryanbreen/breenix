//! E24 ledger 309 C3: sustained writes keep BreenFS's dirty pages and transient
//! commit memory well inside the smallest kernel heap, and a durable
//! generation's private buffers are released.
//!
//! The commit path runs on the test thread here (the worker pass and the
//! cfg(test) sync path are driven inline), so a per-thread counting allocator
//! measures the heap it holds: transaction copies, node buffers, the
//! published generation and the buffer cache's own resident charge. Since
//! E3-8 dirty pages are page-cache frames, which the kernel takes from the
//! frame allocator: the allocator can refuse a host frame, but does not
//! charge it to the heap.
use super::*;
use alloc::vec;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex as HostMutex;

const MIB: usize = 1024 * 1024;
// The smallest kernel heap was 64 MiB until E1-9 retired the fixed heap; the
// BreenFS budgets keep its sizes until E3 sizes them from RAM. Three eighths
// of it: one eighth each for dirty data, the buffer cache's own budget
// (design 1.2) and transaction copies and nodes.
const PEAK_BOUND: usize = 3 * 64 * MIB / 8;
// After a durable fsync no generation's private data may stay resident. The
// bound is a third of the 3 MiB the release check commits.
const RETAINED_BOUND: usize = MIB;

std::thread_local! {
    static FAIL: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    // The first refused request, how many are refused, and the requests so far.
    static ALLOCATION_SWEEP: Cell<Option<(usize, usize, usize)>> = const { Cell::new(None) };
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
    static VMAP_SIZED: Cell<Option<usize>> = const { Cell::new(None) };
    // Refuse this thread's nth next extent-map cache allocation (0 turns it off).
    static FAIL_NTH: Cell<usize> = const { Cell::new(0) };
    // Refuse a request that would take this thread's live bytes past the cap.
    static CAP: Cell<Option<isize>> = const { Cell::new(None) };
    // Refuse all normal heap requests, including after a deallocation lowers LIVE.
    static REFUSE: Cell<bool> = const { Cell::new(false) };
    // Refuse them, but not to a thread that holds the kernel's `Paging` guard.
    static RESERVE_ONLY: Cell<bool> = const { Cell::new(false) };
}
fn over_cap(growth: usize) -> bool {
    CAP.try_with(|cap| cap.get().is_some_and(|cap| live() + growth as isize > cap)).unwrap_or(false)
}
/// Run `run` with this thread's heap capped at its live bytes now plus
/// `headroom`: a request that would pass the cap is refused.
pub(super) fn with_heap_cap<T>(headroom: usize, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { CAP.with(|cap| cap.set(None)); } }
    let cap = live() + headroom as isize;
    CAP.with(|slot| assert!(slot.replace(Some(cap)).is_none()));
    let _reset = Reset;
    run()
}
pub(super) fn refuse_heap<T>(run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { REFUSE.with(|refuse| refuse.set(false)); } }
    REFUSE.with(|refuse| assert!(!refuse.replace(true)));
    let _reset = Reset;
    run()
}
/// Run `run` with no memory left but what is set aside for swap
/// (`task::park::Paging`).
pub(super) fn with_the_reserve_only<T>(run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { RESERVE_ONLY.with(|only| only.set(false)); } }
    RESERVE_ONLY.with(|only| assert!(!only.replace(true)));
    let _reset = Reset;
    run()
}
/// The test's own measurement bookkeeping (btree::measurement): left out of
/// the refusal decisions for the code under test, and still charged.
fn harness() -> bool {
    super::super::btree::measurement::recording()
}
fn heap_refusing() -> bool {
    REFUSE.try_with(Cell::get).unwrap_or(false)
        || RESERVE_ONLY.try_with(Cell::get).unwrap_or(false) && !crate::task::park::paging()
}
fn note_size(size: usize) {
    let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(size)));
    // E1-9 sends layouts larger than its 512 KiB span limit to vmap.
    if size > 512 * 1024 {
        let _ = VMAP_SIZED.try_with(|count| count.set(count.get().map(|n| n + 1)));
    }
}
pub(super) fn allocation_peak() -> usize {
    LARGEST.with(Cell::get)
}
pub(super) fn reset_allocation_peak() -> usize {
    LARGEST.with(|largest| largest.replace(0))
}
pub(super) fn restore_allocation_peak(previous: usize) -> usize {
    LARGEST.with(|largest| largest.replace(previous.max(largest.get())))
}
/// The largest single block `run` asked this thread's heap for.
pub(super) fn largest_allocation<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let previous = reset_allocation_peak();
    let result = run();
    (result, restore_allocation_peak(previous))
}
fn reject(size: usize) -> bool {
    if ALLOCATION_SWEEP.try_with(|sweep| {
        let Some((first, length, seen)) = sweep.get() else { return false; };
        let next = seen + 1;
        sweep.set(Some((first, length, next)));
        first != 0 && next >= first && next - first < length
    }).unwrap_or(false) {
        return true;
    }
    FAIL.try_with(|fail| match fail.get() {
        Some((target, 1)) if target == size => { fail.set(None); true }
        Some((target, nth)) if target == size => { fail.set(Some((target, nth - 1))); false }
        _ => false,
    }).unwrap_or(false)
}
/// Count the heap requests in `run`, refusing the selected one. An ordinal of 0 counts
/// without refusing. Use a child test process for paths with infallible sites.
pub(crate) fn sweep_allocation<T>(refuse: usize, run: impl FnOnce() -> T) -> (T, usize) {
    sweep_window(refuse, 1, run)
}
/// Run `run` with no request counted or refused, inside a sweep: a disk's or
/// a check's own memory.
pub(super) fn unswept<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(Option<(usize, usize, usize)>);
    impl Drop for Restore { fn drop(&mut self) { ALLOCATION_SWEEP.with(|sweep| sweep.set(self.0)); } }
    let _restore = Restore(ALLOCATION_SWEEP.with(Cell::take));
    run()
}
/// `sweep_allocation`, refusing `length` requests from the `refuse`th on:
/// memory that stays full for a while.
pub(super) fn sweep_window<T>(refuse: usize, length: usize, run: impl FnOnce() -> T) -> (T, usize) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { ALLOCATION_SWEEP.with(|sweep| sweep.set(None)); }
    }
    ALLOCATION_SWEEP.with(|sweep| assert!(sweep.replace(Some((refuse, length, 0))).is_none()));
    let _reset = Reset;
    let result = run();
    (result, ALLOCATION_SWEEP.with(|sweep| sweep.get().unwrap().2))
}
fn reject_nth() -> bool {
    if !super::super::ops::cache_allocations::active() {
        return false;
    }
    FAIL_NTH.try_with(|fail| match fail.get() {
        0 => false,
        1 => { fail.set(0); true }
        nth => { fail.set(nth - 1); false }
    }).unwrap_or(false)
}
/// Run `run` with this thread's `nth` next allocation inside an extent-map
/// cache scope (ops.rs cache_allocations) refused; also whether `run`
/// reached it.
pub(super) fn fail_nth_cache_allocation<T>(nth: usize, run: impl FnOnce() -> T) -> (T, bool) {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { FAIL_NTH.with(|fail| fail.set(0)); } }
    assert!(nth > 0);
    FAIL_NTH.with(|fail| { assert_eq!(fail.get(), 0); fail.set(nth); });
    let _reset = Reset;
    let result = run();
    (result, FAIL_NTH.with(Cell::get) == 0)
}
pub(super) fn fail_allocation<T>(size: usize, nth: usize, run: impl FnOnce() -> T) -> T {
    let (result, refused) = refuse_allocation(size, nth, run);
    assert!(refused, "allocation failure was not reached");
    result
}
pub(super) fn refuse_allocation<T>(size: usize, nth: usize, run: impl FnOnce() -> T) -> (T, bool) {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { FAIL.with(|fail| fail.set(None)); } }
    FAIL.with(|fail| { assert!(fail.get().is_none()); fail.set(Some((size, nth))); });
    let _reset = Reset;
    let result = run();
    (result, FAIL.with(|fail| fail.get().is_none()))
}
fn charge(delta: isize) {
    let _ = LIVE.try_with(|live| {
        let now = live.get() + delta;
        live.set(now);
        let _ = PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}
pub(super) fn live() -> isize {
    LIVE.with(Cell::get)
}

#[test]
fn inode_budget_is_freed_after_its_last_charge_outlives_the_thread() {
    let charge = std::thread::spawn(|| super::charge_inode_heap(1, 1).unwrap())
        .join()
        .unwrap();
    let before_drop = live();
    drop(charge);
    assert!(live() < before_drop, "the last charge did not free its thread's budget");
}

pub(super) fn reset_peak() -> isize {
    let now = live();
    PEAK.with(|peak| peak.set(now));
    now
}
pub(super) fn peak() -> isize {
    PEAK.with(Cell::get)
}
struct Counting;
// SAFETY: each method forwards to the system allocator with the caller's
// layout; the accounting touches only const-initialized thread-locals.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        use crate::memory::file_map::{frame_scope, HostFrameScope};
        match frame_scope() {
            HostFrameScope::Metadata => return unsafe { System.alloc(layout) },
            HostFrameScope::Frame => {
                if reject(layout.size()) { return core::ptr::null_mut(); }
                return unsafe { System.alloc(layout) };
            }
            HostFrameScope::Heap => {}
        }
        if let Some(ptr) = crate::checkpoint::allocate(layout) { return ptr; }
        note_size(layout.size());
        if !harness() && (heap_refusing() || reject(layout.size()) || reject_nth() || over_cap(layout.size())) { return core::ptr::null_mut(); }
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            charge(layout.size() as isize);
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        use crate::memory::file_map::{frame_scope, HostFrameScope};
        match frame_scope() {
            HostFrameScope::Metadata => return unsafe { System.alloc_zeroed(layout) },
            HostFrameScope::Frame => {
                if reject(layout.size()) { return core::ptr::null_mut(); }
                return unsafe { System.alloc_zeroed(layout) };
            }
            HostFrameScope::Heap => {}
        }
        if let Some(ptr) = crate::checkpoint::allocate(layout) {
            if !ptr.is_null() { unsafe { ptr.write_bytes(0, layout.size()) }; }
            return ptr;
        }
        note_size(layout.size());
        if !harness() && (heap_refusing() || reject(layout.size()) || reject_nth() || over_cap(layout.size())) { return core::ptr::null_mut(); }
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            charge(layout.size() as isize);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if unsafe { crate::checkpoint::release(ptr) } { return; }
        unsafe { System.dealloc(ptr, layout) };
        if crate::memory::file_map::frame_scope() == crate::memory::file_map::HostFrameScope::Heap {
            charge(-(layout.size() as isize));
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if crate::checkpoint::scoped() || crate::checkpoint::owns(ptr) {
            let new_layout = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
            let new = unsafe { self.alloc(new_layout) };
            if !new.is_null() {
                unsafe {
                    core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(size));
                    self.dealloc(ptr, layout);
                }
            }
            return new;
        }
        note_size(size);
        if !harness() && (heap_refusing() || reject(size) || reject_nth() || over_cap(size.saturating_sub(layout.size()))) { return core::ptr::null_mut(); }
        let new = unsafe { System.realloc(ptr, layout, size) };
        if !new.is_null() {
            charge(size as isize - layout.size() as isize);
        }
        new
    }
}
#[global_allocator]
static HEAP: Counting = Counting;

struct NoWait;
impl Wait for NoWait {
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _: u64) {
        panic!("a synchronous host disk never waits on cache I/O")
    }
    fn wake_all(&self) {}
}
struct Disk(HostMutex<Vec<u8>>);
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let start = block as usize * BLOCK_SIZE;
        bytes.copy_from_slice(&self.0.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let start = block as usize * BLOCK_SIZE;
        self.0.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        (self.0.lock().unwrap().len() / BLOCK_SIZE) as u64
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}
const ATTRS: InodeAttrs = InodeAttrs::new(0o100644, 0, 0);

// A 128 MiB disk holds the 48 MiB stream with room for copy-on-write.
fn fixture(name: &[u8]) -> (Arc<BreenFs<NoWait>>, Arc<BufferCache<NoWait>>, Arc<VNode>) {
    let blocks = 32768u64;
    let disk = Arc::new(Disk(HostMutex::new(vec![0; blocks as usize * BLOCK_SIZE])));
    let sb = Superblock {
        fs_uuid: [0x33; 16],
        generation: 1,
        slot: 1,
        total_blocks: blocks,
        next_root_id: 2,
        ..Superblock::default()
    };
    let mut files = Files::format(super::super::commit::DeviceStore(disk.as_ref()), &sb).unwrap();
    files
        .fsync(disk.as_ref(), &mut Committer::format(sb))
        .unwrap();
    drop(files);
    let cache = Arc::new(BufferCache::new(NoWait));
    let fs = BreenFs::mount_writable(disk, cache.clone(), 73, 1).unwrap();
    fs.init_service().unwrap();
    let ino = fs
        .create(2, name, NewNode::Regular { attrs: ATTRS })
        .unwrap();
    let node = fs.open(ino).unwrap();
    (fs, cache, node)
}
// Each page carries its own index, so a lost or misplaced page is visible.
fn fill(chunk: &mut [u8], first_page: u64) {
    for (i, page) in chunk.chunks_exact_mut(BLOCK_SIZE).enumerate() {
        let index = first_page + i as u64;
        page.fill((index % 251) as u8);
        page[..8].copy_from_slice(&index.to_le_bytes());
    }
}
fn write(fs: &BreenFs<NoWait>, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq {
        at: WriteAt::Offset(offset),
        limit: u64::MAX,
        clear_setid: false,
    };
    let written = fs.write(node, req, bytes).ok().expect("write");
    assert_eq!(written.bytes, bytes.len());
}

#[test]
fn small_file_creates_need_no_vmap_sized_writeback_buffers() {
    let (fs, _cache, first) = fixture(b"created-0");
    let mut nodes = vec![first];
    for index in 1..8 {
        let name = std::format!("created-{index}");
        let ino = fs.create(2, name.as_bytes(), NewNode::Regular { attrs: ATTRS }).unwrap();
        nodes.push(fs.open(ino).unwrap());
    }
    for (index, node) in nodes.iter().enumerate() {
        write(&fs, node, 0, &[index as u8 + 1; 128]);
    }
    let inos: Vec<_> = nodes.iter().map(|node| node.ino).collect();
    drop(nodes);

    VMAP_SIZED.with(|count| count.set(Some(0)));
    let result = fs.sync();
    let allocations = VMAP_SIZED.with(|count| count.replace(None).unwrap());
    result.unwrap();
    assert_eq!(allocations, 0, "{allocations} vmap-sized allocations for {} creates", inos.len());
    assert_eq!(fs.dirty_bytes(), 0);
    for (index, ino) in inos.into_iter().enumerate() {
        let mut bytes = [0; 129];
        assert_eq!(fs.read(&fs.open(ino).unwrap(), 0, &mut bytes).unwrap(), 128);
        assert_eq!(bytes[..128], [index as u8 + 1; 128]);
    }
}

#[test]
fn multi_page_writeback_reserves_only_the_dirty_run() {
    let mut pages = super::super::dirty::DirtyPages::default();
    let mut bytes = [0; 2 * BLOCK_SIZE];
    fill(&mut bytes, 0);
    pages.write(0, &bytes, |_, _| unreachable!()).unwrap();

    let mut writes = 0;
    let (result, largest) = largest_allocation(|| {
        pages.write_runs(bytes.len() as u64, |offset, run| {
            assert_eq!(offset, 0);
            assert_eq!(run, &bytes);
            writes += 1;
            Ok(())
        })
    });

    result.unwrap();
    assert_eq!(writes, 1);
    assert_eq!(pages.bytes(), 0);
    assert_eq!(largest, bytes.len(), "writeback scratch allocation in bytes");
}

#[test]
fn c3_sustained_writes_stay_inside_a_heap_share() {
    let (fs, _cache, node) = fixture(b"stream");
    let mut chunk = vec![0u8; MIB];
    let mut page = vec![0u8; BLOCK_SIZE];
    let mut expect = vec![0u8; BLOCK_SIZE];
    let pages = (MIB / BLOCK_SIZE) as u64;
    let base = reset_peak();
    // Phase A: the commit worker runs after each write, as a woken kthread
    // would. Phase B: writers outrun a worker that is not scheduled, so
    // admission itself must hold the bound.
    for n in 0..48u64 {
        fill(&mut chunk, n * pages);
        write(&fs, &node, n * MIB as u64, &chunk);
        if n < 24 {
            fs.commit_due(monotonic_ns()).unwrap();
        }
    }
    fs.fsync(&node, false).unwrap();
    let transient = (peak() - base) as usize;
    for index in [0, 255, 256, 3000, 6143, 6144, 9000, 12287] {
        fs.read(&node, index * BLOCK_SIZE as u64, &mut page).unwrap();
        fill(&mut expect, index);
        assert_eq!(page, expect, "page {index} after the stream");
    }
    assert!(
        transient <= PEAK_BOUND,
        "48 MiB of sustained writes held {} KiB of heap at peak; bound {} KiB",
        transient / 1024,
        PEAK_BOUND / 1024
    );
}

#[test]
fn c3_durable_generation_releases_private_buffers() {
    let (fs, cache, node) = fixture(b"released");
    let mut chunk = vec![0u8; 3 * MIB];
    fill(&mut chunk, 0);
    let base = live();
    write(&fs, &node, 0, &chunk);
    fs.fsync(&node, false).unwrap();
    assert_eq!(fs.dirty_bytes(), 0);
    // Clean buffers stay in the cache under its own budget; everything else
    // the durable generation allocated must be gone.
    let retained = live() - base - cache.resident_bytes() as isize;
    assert!(
        retained <= RETAINED_BOUND as isize,
        "a durable 3 MiB generation left {} KiB resident outside the buffer cache; bound {} KiB",
        retained / 1024,
        RETAINED_BOUND / 1024
    );
}

#[test]
fn n2_one_large_write_stays_inside_a_heap_share() {
    // Round-2 landing review N2: one write(2) four times the dirty budget,
    // with no worker pass. The caller's buffer stands for the syscall layer's
    // snapshot and is allocated before the measurement starts; only the heap
    // BreenFS itself holds for the call and its commit is measured.
    let (fs, _cache, node) = fixture(b"large");
    let mut bytes = vec![0u8; 32 * MIB];
    fill(&mut bytes, 0);
    let mut page = vec![0u8; BLOCK_SIZE];
    let mut expect = vec![0u8; BLOCK_SIZE];
    let base = reset_peak();
    write(&fs, &node, 0, &bytes);
    fs.fsync(&node, false).unwrap();
    let transient = (peak() - base) as usize;
    for index in [0, 1023, 1024, 4095, 6000, 8191] {
        fs.read(&node, index * BLOCK_SIZE as u64, &mut page).unwrap();
        fill(&mut expect, index);
        assert_eq!(page, expect, "page {index} after the large write");
    }
    assert!(
        transient <= PEAK_BOUND,
        "one 32 MiB write held {} KiB of heap at peak; bound {} KiB",
        transient / 1024,
        PEAK_BOUND / 1024
    );
}

#[test]
fn n2_parted_write_holds_other_writers_of_its_file() {
    use std::sync::atomic::AtomicUsize;
    let (fs, _cache, node) = fixture(b"parted");
    // A write admitted in parts clears its file's mark when it returns.
    let mut bytes = vec![0u8; 12 * MIB];
    fill(&mut bytes, 0);
    write(&fs, &node, 0, &bytes);
    assert!(fs.inner.state.lock().nodes.values().all(|entry| !entry.splitting));
    // Between the parts of a write, the file stays held: another write or a
    // resize of it waits, so write(2) stays atomic among them. Other files
    // are not held.
    fs.inner.state.lock().nodes.get_mut(&node.ino).unwrap().splitting = true;
    let other = fs.create(2, b"other", NewNode::Regular { attrs: ATTRS }).unwrap();
    write(&fs, &fs.open(other).unwrap(), 0, &[3u8; 16]);
    let done = Arc::new(AtomicUsize::new(0));
    let waiters: Vec<_> = (0..2)
        .map(|n| {
            let (fs, node, done) = (fs.clone(), node.clone(), done.clone());
            std::thread::spawn(move || {
                if n == 0 {
                    write(&fs, &node, 0, &[7u8; 16]);
                } else {
                    fs.resize(&node, 2 * BLOCK_SIZE as u64, false, &|_| Ok(())).unwrap();
                }
                done.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(done.load(Ordering::SeqCst), 0, "a write or resize entered a held file");
    {
        let mut state = fs.inner.state.lock();
        state.nodes.get_mut(&node.ino).unwrap().splitting = false;
        fs.inner.signal.wake_waiters();
    }
    for waiter in waiters {
        waiter.join().unwrap();
    }
    assert_eq!(done.load(Ordering::SeqCst), 2);
}

// Synchronous host I/O makes this worker pass CPU-bound: NoWait panics if
// anything tries to park. Model the pending reschedule before entering it.
#[test]
fn cpu_bound_commit_yields_at_its_next_point() {
    use super::super::preempt::context;
    let (fs, _cache, node) = fixture(b"preemption");
    write(&fs, &node, 0, &vec![0x51; 32 * BLOCK_SIZE]);
    fs.inner.signal.requested.store(true, Ordering::Release);
    context::request();
    assert_eq!(fs.commit_due(0), Ok(true));
    assert_eq!(context::yields(), 1, "pending reschedule missed the next commit point");
    assert_eq!(context::first_yield(), 1, "yield was deferred past the first point");
    assert_eq!(context::count(), 1, "I/O entry brake was not restored");
    super::super::preempt::preemption_point();
    assert_eq!(context::yields(), 1, "a cleared request caused another yield");
    context::preemption_release();
}

// DEV-357(4)(a): the path cache's sets are `'static`, so an unmount cannot
// free them. The boot allocates them (`path_cache::init`, from `mount_root`),
// so a BreenFS mount and unmount between two readings do not allocate them.
// Left to the first mount, the host's 2,048 sets stayed after it: the mount
// and unmount kept 690,648 bytes, against 2,520 with the boot's allocation. A process of its own: the sets are process-wide, and any earlier
// mount in this process would have allocated them before the reading.
#[test]
fn a_mount_after_the_boot_allocation_keeps_no_path_cache_sets() {
    const CHILD: &str = "BREENFS_PATH_CACHE_BOOT_CHILD";
    // Far below the sets' 690,648 bytes; the mount itself leaves a few
    // kilobytes on the host.
    const BOUND: isize = 64 * 1024;
    if std::env::var_os(CHILD).is_some() {
        crate::fs::vfs::path_cache::init();
        let before = live();
        let (fs, cache, node) = fixture(b"scratch");
        write(&fs, &node, 0, &[0x5a; 128]);
        drop(node);
        crate::fs::vfs::FileSystem::sync(fs.as_ref()).unwrap();
        drop(fs);
        drop(cache);
        let kept = live() - before;
        println!("path-cache boot residue {kept} bytes");
        assert!(kept < BOUND, "the mount and unmount kept {kept} bytes");
        return;
    }
    let test = module_path!().split_once("::").unwrap().1.to_owned()
        + "::a_mount_after_the_boot_allocation_keeps_no_path_cache_sets";
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture", "--test-threads", "1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    assert!(
        output.status.success() && stdout.contains("path-cache boot residue"),
        "child exited {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}
