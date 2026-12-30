// Pinned host frames for the production file_map writeback entry points.
use crate::{
    errno::Errno,
    memory::{
        lru::{self, PageLinks},
        page_tree::{Entry, Node, NodeList, NodeSource, PageTree, Slot, Tag},
        readahead::{self, Cost, Readahead},
    },
    sync::{Progress, SleepReadGuard, SleepRwLock, SleepWriteGuard},
    vfs::{mount_table::MountPin, CachePolicy, DirectRead, FileSystem, MappingIo, MappingRead, ReadTarget, VNode, WriteBytes},
};
use alloc::{boxed::Box, collections::VecDeque, sync::{Arc, Weak}, vec::Vec};
// The kernel's SpinLock raises the preemption depth, which the host does not model.
use spin::Mutex as SpinLock;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;
const PAGE_SIZE: u64 = 4096;
const WRITEBACK_PAGES: usize = 64;
pub const EVICT_BUDGET: usize = 64;

#[derive(Clone)]
pub struct MapState {
    state: Arc<MapShared>,
    pub mapped_size: HostMappedSize,
}
struct MapShared {
    filesystem: Mutex<Weak<dyn FileSystem>>,
    native: bool,
    /// The production I/O lock (docs/plans/e3-page-cache.md 7.3).
    io: SleepRwLock<()>,
    /// The reads' readahead state (8.1).
    stream: SpinLock<Readahead>,
    inner: Mutex<MapInner>,
    sized: Progress,
    resident: AtomicBool,
    dirty: AtomicBool,
    writeback_pending: AtomicBool,
    eviction_pending: AtomicBool,
    writeback_requests: AtomicU64,
    syncers: AtomicUsize,
    /// The production fsync and writeback-error state (E3-8, 11.6).
    last_change: AtomicU64,
    wb_err: AtomicU64,
    removed: spin::Once<Box<RemovedFrom>>,
}
struct MapInner {
    mapped_size: u64,
    pages: PageMap,
    holes: PageVec<()>,
    poisoned: PageVec<()>,
    bindings: Vec<BindingRec>,
    populating: Vec<Claim>,
    writable_shared: usize,
    exec_loads: usize,
    write_opens: usize,
    disks: usize,
    writeback_cursor: u64,
    writeback_epoch: u64,
    stale_view: bool,
}
// PageVec and mutation algorithms are extracted from production file_map.rs.
struct BindingRec {
    id: u64,
    pgoff: u64,
    pages: u64,
    shared: bool,
    writable: bool,
    /// Shared write authority: mapped from a descriptor open for writing.
    may_write: bool,
    /// One of a running image's PT_LOADs (E3-3).
    exec: bool,
    parked: Vec<(u64, CachePage)>,
    leaves: Vec<(u64, PhysFrame)>,
}
impl BindingRec {
    fn writable_shared(&self) -> bool { self.shared && self.writable }
    fn covers(&self, index: u64) -> bool {
        self.pgoff <= index && index - self.pgoff < self.pages
    }
}
// Keep the existing fixture's EOF observer, reading the real MapInner state.
#[derive(Clone)]
pub struct HostMappedSize(Arc<MapShared>);
impl HostMappedSize {
    pub fn load(&self, _: Ordering) -> u64 { self.0.inner.lock().mapped_size }
}
impl MapInner {
    // Host frames are data only; there is no guest instruction cache to sync.
    fn sync_if_executable(&self, _: u64) {}
}
// Host frames are data only; there is no guest instruction cache to sync.
fn sync_executable(_: PhysFrame) {}
/// A host page's address stands for its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysFrame(pub usize);
impl PhysFrame {
    fn start_address(self) -> Self {
        self
    }
    fn as_u64(self) -> u64 {
        self.0 as u64
    }
}
/// One reference to a host frame (the kernel's leaf reference). Host frames
/// are page-aligned allocations, each with a `HostDesc` standing for its
/// frame metadata entry; the last reference frees the frame.
#[derive(Debug)]
struct CachePage {
    frame: PhysFrame,
}
/// A host frame's descriptor: the page-cache fields of the kernel's
/// `FrameMeta` (docs/plans/e3-page-cache.md 4.4), its two `use` words, its
/// leaf references, and the LRU pool its zone stands for.
#[derive(Debug, Default)]
pub struct HostDesc {
    refs: AtomicU32,
    next: AtomicU64,
    slab: AtomicU64,
    cache: AtomicU64,
    index: AtomicU64,
    pflags: AtomicU32,
    version: AtomicU32,
    dirty_gen: AtomicU64,
    pool: AtomicUsize,
}
impl HostDesc {
    fn link_next(&self) -> u64 { self.next.load(Ordering::Relaxed) }
    fn set_link_next(&self, pfn: u64) { self.next.store(pfn, Ordering::Relaxed) }
    fn link_prev(&self) -> u64 { self.slab.load(Ordering::Relaxed) }
    fn set_link_prev(&self, pfn: u64) { self.slab.store(pfn, Ordering::Relaxed) }
    fn clear_links(&self) {
        self.next.store(u64::MAX, Ordering::Relaxed);
        self.slab.store(0, Ordering::Release);
    }
    fn cache(&self) -> u64 { self.cache.load(Ordering::Acquire) }
    fn set_cache(&self, cache: u64, index: u64) {
        self.index.store(index, Ordering::Relaxed);
        if cache != 0 {
            self.pflags.store(0, Ordering::Relaxed);
        }
        self.cache.store(cache, Ordering::Release);
    }
    fn page_index(&self) -> u64 { self.index.load(Ordering::Relaxed) }
    fn pflags(&self) -> u32 { self.pflags.load(Ordering::Acquire) }
    fn pflags_set(&self, bits: u32) { self.pflags.fetch_or(bits, Ordering::AcqRel); }
    fn pflags_clear(&self, bits: u32) { self.pflags.fetch_and(!bits, Ordering::AcqRel); }
    fn pflags_exchange(&self, current: u32, new: u32) -> Result<u32, u32> {
        self.pflags.compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire)
    }
    fn version(&self) -> u32 { self.version.load(Ordering::Acquire) }
    fn bump_version(&self) { self.version.fetch_add(1, Ordering::AcqRel); }
    fn dirty_gen(&self) -> u64 { self.dirty_gen.load(Ordering::Acquire) }
    fn set_dirty_gen(&self, generation: u64) { self.dirty_gen.store(generation, Ordering::Release) }
}
type Desc = HostDesc;
const HOST_FRAME: core::alloc::Layout = match core::alloc::Layout::from_size_align(4096, 4096) {
    Ok(layout) => layout,
    Err(_) => panic!("host frame layout"),
};
/// Each live host frame's descriptor by pfn. A descriptor outlives its
/// frame, as frame metadata does, and is reused when the address is.
static HOST_FRAMES: std::sync::Mutex<alloc::collections::BTreeMap<u64, &'static HostDesc>> =
    std::sync::Mutex::new(alloc::collections::BTreeMap::new());
fn desc(frame: PhysFrame) -> &'static Desc {
    *HOST_FRAMES.lock().unwrap().get(&frame_pfn(frame)).expect("a cache frame has a host descriptor")
}
fn frame_ptr(frame: PhysFrame) -> *mut u8 { frame.0 as *mut u8 }
fn frame_pfn(frame: PhysFrame) -> u64 { frame.0 as u64 / PAGE_SIZE }
fn frame_of(pfn: u64) -> PhysFrame { PhysFrame((pfn * PAGE_SIZE) as usize) }
fn frame_refs(frame: PhysFrame) -> u32 { desc(frame).refs.load(Ordering::Acquire) }
std::thread_local! {
    /// The LRU pool this thread's new cache pages join: each stands for the
    /// zones of one test, so a test's reclaim scans only its own pages.
    static LRU_POOL: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}
static NEXT_POOL: AtomicUsize = AtomicUsize::new(1);
/// Put this thread's new cache pages, and its reclaim scans, on a pool of
/// LRU lists of their own, so a test's reclaim meets only its own pages.
pub fn own_lru_pool() {
    let pool = NEXT_POOL.fetch_add(1, Ordering::Relaxed);
    LRU_POOL.with(|slot| slot.set(pool));
}
/// Put this thread on `count` consecutive pools of its own, standing for
/// that many zones (DMA32 first), with new cache pages joining the first.
/// Returns the first pool; `set_lru_pool` moves new pages to another.
pub fn own_lru_pools(count: usize) -> usize {
    let pool = NEXT_POOL.fetch_add(count, Ordering::Relaxed);
    LRU_POOL.with(|slot| slot.set(pool));
    pool
}
/// New cache pages on this thread join `pool` from now on.
pub fn set_lru_pool(pool: usize) { LRU_POOL.with(|slot| slot.set(pool)); }
fn page_zone(desc: &Desc) -> usize { desc.pool.load(Ordering::Relaxed) }
static HOST_LRUS: std::sync::Mutex<alloc::collections::BTreeMap<usize, Arc<Mutex<lru::Lru>>>> =
    std::sync::Mutex::new(alloc::collections::BTreeMap::new());
std::thread_local! {
    /// Make the next `with_lru` on this thread find its lists busy.
    static LRU_BUSY: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
/// While `busy` is set, this thread's `try_lock` of its pool's lists fails,
/// as if another CPU held them.
pub fn hold_lru_lock(busy: bool) { LRU_BUSY.with(|slot| slot.set(busy)); }
/// Move the pages on this thread's inactive list to its active list, as
/// earlier scans that promoted a working set leave it: a fixed list state
/// for a reclaim pass to meet.
pub fn activate_inactive() {
    let zone = lru_zones().start;
    with_lru(zone, true, |lists| {
        let mut batch = [0u64; 64];
        while lists.inactive_len() > 0 {
            let count = lists.examine_inactive(&mut DescLinks, batch.len(), &mut batch);
            for &pfn in &batch[..count] {
                lists.give_back(&mut DescLinks, pfn, true).unwrap();
            }
        }
    });
}
std::thread_local! {
    static LRU_WAITS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}
/// This thread's waiting acquisitions of the lists' locks.
pub fn lru_waits() -> usize { LRU_WAITS.with(core::cell::Cell::get) }
fn with_lru<R>(zone: usize, wait: bool, f: impl FnOnce(&mut lru::Lru) -> R) -> Option<R> {
    let lists = HOST_LRUS.lock().unwrap().entry(zone).or_insert_with(|| Arc::new(Mutex::new(lru::Lru::new()))).clone();
    if !wait && LRU_BUSY.with(core::cell::Cell::get) {
        return None;
    }
    if wait {
        LRU_WAITS.with(|count| count.set(count.get() + 1));
    }
    let mut lists = if wait { lists.lock() } else { lists.try_lock()? };
    Some(f(&mut lists))
}
fn lru_zones() -> core::ops::Range<usize> {
    let pool = LRU_POOL.with(core::cell::Cell::get);
    pool..pool + 1
}
// The readahead worker's queue, its free-memory reading and its waits
// (docs/plans/e3-page-cache.md 8.2). The queue and the budget it charges are
// production (`ReadaheadQueue`); each test thread has its own, and a test
// runs the worker's passes itself (`readahead_pass`). A host frame budget
// stands for free memory. A demand's wait on a window's claim yields until
// the claim ends, since the worker runs on another thread or later on this
// one; host claims end without a wake.
std::thread_local! {
    static READAHEAD: core::cell::RefCell<ReadaheadQueue> =
        const { core::cell::RefCell::new(ReadaheadQueue::new()) };
    static READAHEAD_FREE: core::cell::Cell<(u64, u64)> = const { core::cell::Cell::new((1 << 20, 1 << 30)) };
}
fn with_readahead<R>(f: impl FnOnce(&mut ReadaheadQueue) -> R) -> R {
    READAHEAD.with(|queue| f(&mut queue.borrow_mut()))
}
pub(crate) fn readahead_list_is_free() -> bool {
    READAHEAD.with(|queue| queue.try_borrow_mut().is_ok())
}
/// Run `f` as an allocation runs that was asked for under the list's lock.
pub fn in_readahead_list(f: impl FnOnce()) {
    with_readahead(|_| f());
}
/// Free frames and free heap bytes this thread's worker passes and hints see.
pub fn set_readahead_free(frames: u64, bytes: u64) {
    READAHEAD_FREE.with(|free| free.set((frames, bytes)));
}
fn readahead_free() -> (u64, u64) {
    READAHEAD_FREE.with(core::cell::Cell::get)
}
fn start_readahead_worker() -> bool { true }
fn readahead_pressure() -> bool { false }
fn wake_readahead_worker() {}
fn wake_window_waiters() {}
fn wait_for_windows(held: impl Fn() -> bool) -> Result<bool, Errno> {
    while held() {
        // A window this thread queued (a read's next window, E3-7) is run
        // here, as the kernel's worker thread would run it meanwhile; one
        // another thread queued is that thread's to run.
        if !readahead_pass() {
            std::thread::yield_now();
        }
    }
    Ok(true)
}
std::thread_local! {
    static ALLOCATION_HOOK: core::cell::RefCell<(usize, Option<Box<dyn FnMut(usize)>>)> =
        core::cell::RefCell::new((0, None));
}
/// Run `hook(n)` before this thread's nth cache-frame allocation from now on,
/// so a test can mutate a file between population's page reads. An empty
/// option clears the hook.
pub fn on_cache_allocation(hook: Option<Box<dyn FnMut(usize)>>) {
    ALLOCATION_HOOK.with(|slot| *slot.borrow_mut() = (0, hook));
}
impl CachePage {
    fn allocate() -> Result<Self, &'static str> {
        let hook = ALLOCATION_HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            slot.0 += 1;
            let count = slot.0;
            slot.1.take().map(|hook| (count, hook))
        });
        if let Some((count, mut hook)) = hook {
            hook(count);
            ALLOCATION_HOOK.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.1.is_none() {
                    slot.1 = Some(hook);
                }
            });
        }
        // SAFETY: the layout has a nonzero size.
        let storage = host_frame_scope(HostFrameScope::Frame, || unsafe { alloc::alloc::alloc_zeroed(HOST_FRAME) });
        if storage.is_null() {
            // As the production frame allocator refuses: a host test that
            // refuses this request refuses the frame.
            return Err("Out of memory for file page");
        }
        let frame = PhysFrame(storage as usize);
        let _ = LIVE_FRAMES.try_with(|count| count.set(count.get() + 1));
        // The descriptor stands for frame metadata, which the kernel does not
        // take from the heap.
        let desc = host_frame_scope(HostFrameScope::Metadata, || *HOST_FRAMES.lock().unwrap().entry(frame_pfn(frame))
            .or_insert_with(|| Box::leak(Box::new(HostDesc::default()))));
        desc.refs.store(1, Ordering::Release);
        desc.clear_links();
        desc.pool.store(LRU_POOL.with(core::cell::Cell::get), Ordering::Relaxed);
        Ok(Self { frame })
    }
    fn retain(frame: PhysFrame) -> Result<Self, &'static str> {
        desc(frame).refs.fetch_add(1, Ordering::AcqRel);
        Ok(Self { frame })
    }
    /// # Safety
    /// The caller owns the tree's reference to `frame`.
    unsafe fn adopt(frame: PhysFrame) -> Self { Self { frame } }
    fn ptr(&self) -> *mut u8 { frame_ptr(self.frame) }
}
std::thread_local! {
    static QUARANTINE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static FRAME_SCOPE: core::cell::Cell<HostFrameScope> = const { core::cell::Cell::new(HostFrameScope::Heap) };
}
/// What a host allocation stands for (E3-8: dirty pages are frames). The
/// host tests' counting allocator charges only the heap, refuses the heap and
/// frames (as the kernel's frame allocator can refuse), and never refuses or
/// counts the host stand-in for frame metadata.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_heap_bound.rs Counting, which reads frame_scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFrameScope {
    Heap,
    Frame,
    Metadata,
}
/// The scope of this thread's allocations now.
pub fn frame_scope() -> HostFrameScope {
    FRAME_SCOPE.try_with(core::cell::Cell::get).unwrap_or(HostFrameScope::Heap)
}
std::thread_local! {
    static LIVE_FRAMES: core::cell::Cell<isize> = const { core::cell::Cell::new(0) };
}
/// The host frames this thread holds: allocated and not yet freed.
pub fn live_host_frames() -> isize {
    LIVE_FRAMES.with(core::cell::Cell::get)
}
fn host_frame_scope<T>(scope: HostFrameScope, run: impl FnOnce() -> T) -> T {
    let previous = FRAME_SCOPE.with(|slot| slot.replace(scope));
    let result = run();
    FRAME_SCOPE.with(|slot| slot.set(previous));
    result
}
/// The byte a quarantined freed frame holds.
pub const FREED_BYTE: u8 = 0xf5;
/// While set, this thread's freed host frames are filled with `FREED_BYTE`
/// and kept instead of returned, so a copy from a freed frame reads that
/// byte rather than memory the host may have reused.
pub fn quarantine_frames(on: bool) { QUARANTINE.with(|slot| slot.set(on)); }
/// How often reclaim woke who waits for the pages of a scan.
pub static SETTLED: AtomicU64 = AtomicU64::new(0);
/// Stands for the kernel's, which has `oom::note_settled` wake them.
fn note_settled() { SETTLED.fetch_add(1, Ordering::SeqCst); }
/// Whether host frame `pfn` is free. Its thread quarantines what it frees, so no
/// other owner has it since.
pub fn is_free(pfn: u64) -> bool { frame_refs(frame_of(pfn)) == 0 }
impl Drop for CachePage {
    fn drop(&mut self) {
        let desc = desc(self.frame);
        if desc.refs.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The allocator's free lists share the descriptor's link words
            // with the LRU lists, so a frame is freed only once it is off them.
            assert_eq!(desc.pflags() as u8 & (lru::LISTED | lru::HELD), 0, "a frame freed while the LRU links it");
            if QUARANTINE.with(core::cell::Cell::get) {
                // SAFETY: the last reference to a host frame; it is kept and not reused while quarantined.
                unsafe { core::ptr::write_bytes(self.ptr(), FREED_BYTE, PAGE_SIZE as usize) };
                return;
            }
            // SAFETY: the last reference to a frame `allocate` made.
            host_frame_scope(HostFrameScope::Frame, || unsafe { alloc::alloc::dealloc(self.frame.0 as *mut u8, HOST_FRAME) });
            let _ = LIVE_FRAMES.try_with(|count| count.set(count.get() - 1));
        }
    }
}
impl MapState {
    pub fn new(size: u64, _epoch: u64, filesystem: Arc<dyn FileSystem>) -> Result<Self, Errno> {
        // Fallible, as production `MapState::new` is, so an allocation sweep
        // can refuse it.
        let state = Arc::try_new(MapShared {
                native: matches!(filesystem.cache_policy(), CachePolicy::Native),
                filesystem: Mutex::new(Arc::downgrade(&filesystem)),
                io: SleepRwLock::new(()),
                stream: SpinLock::new(Readahead::new()),
                inner: Mutex::new(MapInner {
                    mapped_size: size,
                    pages: PageMap::new(),
                    holes: PageVec {
                        entries: Vec::new(),
                    },
                    poisoned: PageVec {
                        entries: Vec::new(),
                    },
                    bindings: Vec::new(),
                    populating: Vec::new(),
                    writable_shared: 0,
                    exec_loads: 0,
                    write_opens: 0,
                    disks: 0,
                    writeback_cursor: 0,
                    writeback_epoch: 0,
                    stale_view: false,
                }),
                resident: AtomicBool::new(false),
                dirty: AtomicBool::new(false),
                writeback_pending: AtomicBool::new(false),
                eviction_pending: AtomicBool::new(false),
                writeback_requests: AtomicU64::new(0),
                sized: Progress::new(),
                syncers: AtomicUsize::new(0),
                last_change: AtomicU64::new(0),
                removed: spin::Once::new(),
                wb_err: AtomicU64::new(0),
            }).map_err(|_| Errno(crate::syscall_errno::ENOMEM))?;
        // As production `MapState::new` does: the pages' descriptors name the
        // cache through this weak reference (docs/plans/e3-page-cache.md 12.3).
        state.inner.lock().pages.owner = Weak::into_raw(Arc::downgrade(&state)) as u64;
        Ok(Self { mapped_size: HostMappedSize(state.clone()), state })
    }
    pub fn cache_counts(&self) -> (usize, usize, usize) {
        let inner = self.state.inner.lock();
        (inner.pages.len(), inner.pages.dirty(0, u64::MAX).count(), inner.bindings.len())
    }
    /// A weak reference to the cache, to see when it is freed.
    pub fn downgrade(&self) -> HostWeakMap {
        HostWeakMap(Arc::downgrade(&self.state))
    }
    /// The pages the cache's tree holds.
    pub fn resident_indices(&self) -> Vec<u64> {
        self.state.inner.lock().pages.keys().collect()
    }
    pub fn may_change_exec_image(&self) -> bool {
        self.has_dirty()
    }
    /// Model stores into a shared writable binding; snapshotting and copying
    /// these frames below is done by file_map.rs, not by the test's caller.
    pub fn shared_stores(&self, bytes: &[u8], writable: bool) {
        self.shared_stores_at(0, bytes, writable);
    }
    /// Take back the stores to the pages with an odd index.
    pub fn clean_odd_pages(&self) {
        let mut inner = self.state.inner.lock();
        let odd: Vec<_> = inner.pages.keys().filter(|index| index % 2 == 1).collect();
        for index in odd {
            inner.pages.set_dirty(index, false);
        }
    }
    /// `shared_stores` to the pages from `first` on. The cache holds no
    /// other page afterwards.
    pub fn shared_stores_at(&self, first: u64, bytes: &[u8], writable: bool) {
        let mut inner = self.state.inner.lock();
        inner.pages.truncate_from(0);
        for (index, bytes) in (first..).zip(bytes.chunks(4096)) {
            let page = CachePage::allocate().unwrap();
            // SAFETY: a fresh host frame; `bytes` is at most one page.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), page.ptr(), bytes.len()) };
            let frame = page.frame;
            inner.pages.try_insert(index, page).unwrap();
            desc(frame).bump_version();
            inner.pages.set_dirty(index, true);
        }
        inner.writable_shared = usize::from(writable);
        inner.bindings = if writable {
            alloc::vec![BindingRec {
                id: 1,
                pgoff: 0,
                pages: first + bytes.len().div_ceil(4096) as u64,
                shared: true,
                writable: true,
                may_write: true,
                exec: false,
                parked: Vec::new(),
                leaves: Vec::new(),
            }]
        } else {
            Vec::new()
        };
        self.state
            .eviction_pending
            .store(!writable, Ordering::Release);
        self.refresh(&inner);
    }
}
include!(concat!(env!("OUT_DIR"), "/mapping_entries.rs"));

// Only page-table publication/revocation and user accesses are modeled here.
// Overlay, prepare/commit, EOF transition and writeback above are production.
impl MapState {
    #[cfg(test)]
    pub fn population_claims(&self) -> usize {
        self.state.inner.lock().populating.len()
    }

    fn revoke(&self, first: u64, last: u64, of: Entries) {
        let mut inner = self.state.inner.lock();
        let MapInner { pages, bindings, .. } = &mut *inner;
        for rec in bindings {
            let stores = rec.shared && rec.writable;
            rec.leaves.retain(|(index, frame)| {
                if *index < first || *index >= last { return true; }
                match of {
                    Entries::All => false,
                    Entries::Clean => pages.get(*index).is_some_and(|p| p.dirty() || p.frame != *frame),
                    Entries::Stores => !stores,
                }
            });
        }
    }
}
/// A weak reference to a `MapState`'s shared cache (`MapState::downgrade`).
#[derive(Clone)]
pub struct HostWeakMap(Weak<MapShared>);
impl HostWeakMap {
    /// Whether the cache has not been freed.
    pub fn alive(&self) -> bool { self.0.strong_count() != 0 }
    /// Whether the cache is still alive and holds dirty pages.
    pub fn alive_dirty(&self) -> bool { self.0.upgrade().is_some_and(|state| state.dirty.load(Ordering::Acquire)) }
    /// The cache, while it is alive (production `MapWeak::upgrade`).
    pub fn upgrade(&self) -> Option<MapState> {
        self.0.upgrade().map(|state| MapState { mapped_size: HostMappedSize(state.clone()), state })
    }
}
/// The kernel's weak cache reference is this host one.
pub type MapWeak = HostWeakMap;
#[derive(Clone)]
pub struct HostBinding(Arc<HostBindingOwner>, #[allow(dead_code)] Option<MountPin>);
struct HostBindingOwner { node: Arc<VNode>, id: u64 }
impl HostBinding {
    /// The binding, as one that uses `mount`.
    pub fn through(self, mount: Option<MountPin>) -> Self {
        Self(self.0, mount)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum HostFault { Sigbus, OutOfMemory }
const SIGBUS: u32 = 7;
pub fn bind_host(node: Arc<VNode>, length: u64, shared: bool, writable: bool, populate: bool) -> HostBinding {
    try_bind_host(node, length, shared, writable, populate).unwrap()
}
/// mmap of the file, which the filesystem may refuse for shared write
/// authority (paired generations DEV-44).
pub fn try_bind_host(
    node: Arc<VNode>, length: u64, shared: bool, writable: bool, populate: bool,
) -> Result<HostBinding, Errno> {
    let io = node.filesystem.mapping_io(&node).unwrap();
    let bytes = io.read(0, length.min(io.size()) as usize).unwrap();
    let mut inner = node.map.state.inner.lock();
    for (index, bytes) in bytes.chunks(4096).enumerate() {
        let index = index as u64;
        if populate {
            let page = CachePage::allocate().unwrap();
            // SAFETY: a fresh host frame; `bytes` is at most one page.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), page.ptr(), bytes.len()) };
            inner.pages.try_insert(index, page).unwrap();
            inner.holes.remove(index);
        } else if !inner.pages.contains(index) && bytes.iter().all(|byte| *byte == 0) {
            // An unpopulated fixture binding stands for the sparse pages of
            // a file: the pages that read as 00 are recorded as Holes, as a
            // fill reports them (E3-4), and the others stay absent.
            if !inner.holes.contains(index) {
                inner.holes.try_reserve(1).unwrap();
                let slot = inner.holes.lower_bound(index);
                inner.holes.entries.insert(slot, (index, ()));
            }
        }
    }
    node.map.refresh(&inner);
    drop(inner);
    let id = publish_host(&node, &*io, length, shared, writable)?;
    Ok(HostBinding(Arc::new(HostBindingOwner { node, id }), None))
}
/// Publish a read-only private binding through the transfer that production
/// `populate` returned, as mmap's `map_file` does after population.
pub fn bind_populated(node: Arc<VNode>, io: &dyn MappingIo, length: u64) -> HostBinding {
    let id = publish_host(&node, io, length, false, false).unwrap();
    HostBinding(Arc::new(HostBindingOwner { node, id }), None)
}
/// A read-only private binding of the first `length` bytes, registered in the
/// map directly, for a filesystem whose host build has no mapping transfer
/// (ext2). It covers no cached page; use it for pages past EOF.
pub fn bind_unpopulated(node: Arc<VNode>, length: u64) -> HostBinding {
    let mut inner = node.map.state.inner.lock();
    let id = inner.bindings.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    inner.bindings.push(BindingRec { id, pgoff: 0, pages: pages(length), shared: false,
        writable: false, may_write: false, exec: false, parked: Vec::new(), leaves: Vec::new() });
    drop(inner);
    HostBinding(Arc::new(HostBindingOwner { node, id }), None)
}
/// A shared read-only binding of the first `length` bytes mapped from a
/// descriptor open for writing: it keeps write authority, so mprotect can
/// make it writable after the descriptor closes (E3-3, design 10.3).
pub fn bind_shared_authority(node: Arc<VNode>, length: u64) -> HostBinding {
    // mmap populates the range before it binds (production `populate`), and
    // refuses a running image before it replaces anything.
    let _population = populate(&node, 0, pages(length)).unwrap_or_else(|_| panic!("population failed"));
    node.map.refuse_text_busy(true, true).unwrap();
    let mut inner = node.map.state.inner.lock();
    let id = inner.bindings.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    inner.bindings.push(BindingRec { id, pgoff: 0, pages: pages(length), shared: true,
        writable: false, may_write: true, exec: false, parked: Vec::new(), leaves: Vec::new() });
    drop(inner);
    HostBinding(Arc::new(HostBindingOwner { node, id }), None)
}
// Page-table and VMA stand-ins for the production `ExecImage::map` and
// `entry_flags`. The host table records the entries exec installs; the flag
// bits are the x86-64 ones the kernel's names stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageTableFlags(u64);
impl PageTableFlags {
    pub const PRESENT: Self = Self(1);
    pub const WRITABLE: Self = Self(1 << 1);
    pub const USER_ACCESSIBLE: Self = Self(1 << 2);
    pub const BIT_9: Self = Self(1 << 9);
    pub const NO_EXECUTE: Self = Self(1 << 63);
    pub fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
    pub fn insert(&mut self, other: Self) { self.0 |= other.0; }
    pub fn remove(&mut self, other: Self) { self.0 &= !other.0; }
}
impl core::ops::BitOr for PageTableFlags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self { Self(self.0 | other.0) }
}
impl core::ops::BitOrAssign for PageTableFlags {
    fn bitor_assign(&mut self, other: Self) { self.0 |= other.0; }
}
/// The kernel's copy-on-write marker (`process_memory::COW_FLAG`).
pub const COW_FLAG: PageTableFlags = PageTableFlags::BIT_9;
/// mmap protection bits (PROT_READ 1, PROT_WRITE 2, PROT_EXEC 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection(u32);
impl Protection {
    pub const WRITE: Self = Self(2);
    pub const EXEC: Self = Self(4);
    pub fn from_bits_truncate(bits: u32) -> Self { Self(bits & 7) }
    pub fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
}
#[derive(Clone, Copy)]
pub struct MmapFlags(u32);
impl MmapFlags {
    pub const PRIVATE: Self = Self(2);
    pub fn bits(self) -> u32 { self.0 }
}
#[derive(Clone, Copy)]
pub struct VirtAddr(u64);
impl VirtAddr {
    pub fn new(address: u64) -> Self { Self(address) }
    pub fn as_u64(self) -> u64 { self.0 }
}
pub struct Page(u64);
impl Page {
    pub fn containing_address(address: VirtAddr) -> Self { Self(address.0 & !(PAGE_SIZE - 1)) }
}
pub struct ProcessId;
impl ProcessId {
    pub fn new(_: u64) -> Self { Self }
}
/// The first byte after a range, as `memory/vma.rs` has it.
#[derive(Clone, Copy)]
pub struct RangeEnd(u64);
impl RangeEnd {
    pub fn new(end: u64) -> Self { Self(end) }
}
/// A VMA, and the binding that maps its file pages.
pub struct Vma {
    pub start: VirtAddr,
    pub end: RangeEnd,
    pub prot: Protection,
    pub flags: MmapFlags,
    pub backing: Option<HostBinding>,
}
impl Vma {
    pub fn new(start: VirtAddr, end: RangeEnd, prot: Protection, flags: MmapFlags) -> Self {
        Self { start, end, prot, flags, backing: None }
    }
    pub fn size(&self) -> u64 { self.end.0 - self.start.0 }
}
/// The entries installed into an unpublished table, by virtual page.
#[derive(Default)]
pub struct ProcessPageTable {
    pub entries: alloc::collections::BTreeMap<u64, (PhysFrame, PageTableFlags)>,
}
impl ProcessPageTable {
    pub fn map_page(&mut self, page: Page, frame: PhysFrame, flags: PageTableFlags) -> Result<(), &'static str> {
        match self.entries.insert(page.0, (frame, flags)) {
            None => Ok(()),
            Some(_) => Err("Page already mapped"),
        }
    }
}
impl AroundTable for ProcessPageTable {
    fn mapped(&self, address: u64) -> bool { self.entries.contains_key(&address) }
    fn map(&mut self, address: u64, frame: PhysFrame, flags: PageTableFlags) -> bool {
        self.map_page(Page(address), frame, flags).is_ok()
    }
}
/// The kernel `bind`'s binding record for `vma`, after the production
/// running-image refusal (`MapInner::refuse_text_busy`). Shared write claims
/// (DEV-44) are not modeled, because `ExecImage::map` makes private bindings.
#[allow(clippy::too_many_arguments)]
pub fn bind(
    handle: Arc<VNode>,
    _: ProcessId,
    _: &ProcessPageTable,
    vma: &Vma,
    pgoff: u64,
    may_write: bool,
    _: Option<core::convert::Infallible>,
    exec: bool,
) -> Result<HostBinding, &'static str> {
    let shared = vma.flags.bits() & 3 != 2;
    let mut inner = handle.map.state.inner.lock();
    inner.refuse_text_busy(shared, may_write)?;
    let id = inner.bindings.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    inner.bindings.push(BindingRec { id, pgoff, pages: vma.size() / PAGE_SIZE, shared,
        writable: shared && vma.prot.contains(Protection::WRITE), may_write, exec,
        parked: Vec::new(), leaves: Vec::new() });
    drop(inner);
    Ok(HostBinding(Arc::new(HostBindingOwner { node: handle, id }), None))
}
fn publish_host(node: &VNode, io: &dyn MappingIo, length: u64, shared: bool, writable: bool) -> Result<u64, Errno> {
    let mut id = 0;
    io.publish(&mut |_| {
        let mut inner = node.map.state.inner.lock();
        if shared && writable {
            inner.gain_writable_shared(node).map_err(|_| Errno(crate::syscall_errno::EBUSY))?;
        }
        id = inner.bindings.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        inner.bindings.push(BindingRec { id, pgoff: 0, pages: pages(length), shared, writable,
            may_write: writable, exec: false, parked: Vec::new(), leaves: Vec::new() });
        Ok(())
    })?;
    Ok(id)
}
/// A fault's frame for the Hole at `index`, if it is one, and its nodes, as
/// `FileFrames::take_blank` takes them. Production stores it (`fill_hole`).
fn fill_host_hole(inner: &mut MapInner, index: u64) {
    if !inner.holes.contains(index) {
        return;
    }
    let mut blank = Blank { page: CachePage::allocate().ok(), nodes: NodeList::new() };
    blank.nodes.fill_from(&mut CacheNodes, inner.pages.nodes_short(index)).unwrap();
    inner.fill_hole(index, &mut blank);
    assert!(blank.page.is_none() && inner.pages.contains(index) && !inner.holes.contains(index));
}
impl HostBinding {
    /// A reference to the cache page `index`, as a fault holds the page it will map.
    pub fn hold_page(&self, index: u64) -> impl Sized + use<> {
        CachePage::retain(self.0.node.map.state.inner.lock().pages.get(index).unwrap().frame).unwrap()
    }
    /// mprotect adding PROT_WRITE to this binding.
    pub fn protect_write(&self) -> Result<(), Errno> {
        let mut inner = self.0.node.map.state.inner.lock();
        let slot = inner.bindings.iter().position(|r| r.id == self.0.id).unwrap();
        if inner.bindings[slot].writable {
            return Ok(());
        }
        if inner.bindings[slot].shared {
            inner.gain_writable_shared(&self.0.node).map_err(|_| Errno(crate::syscall_errno::EBUSY))?;
        }
        inner.bindings[slot].writable = true;
        Ok(())
    }
    pub fn load(&self, offset: u64) -> Result<u8, HostFault> {
        self.access(offset, None)
    }
    pub fn store(&self, offset: u64, byte: u8) -> Result<(), HostFault> {
        self.access(offset, Some(byte)).map(|_| ())
    }
    /// A copy of the kernel's that may not wait: whether it stored.
    pub fn store_unwaited(&self, offset: u64, bytes: &[u8]) -> bool {
        let node = &self.0.node;
        node.map.state.inner.lock()
            .store_unwaited(node, offset / PAGE_SIZE, (offset % PAGE_SIZE) as usize, bytes)
    }
    pub fn has_leaf(&self, index: u64) -> bool {
        let inner = self.0.node.map.state.inner.lock();
        inner.bindings.iter().find(|rec| rec.id == self.0.id).unwrap()
            .leaves.iter().any(|(i, _)| *i == index)
    }
    fn access(&self, offset: u64, store: Option<u8>) -> Result<u8, HostFault> {
        let map = &self.0.node.map;
        let mut inner = map.state.inner.lock();
        let index = offset / PAGE_SIZE;
        if index >= pages(inner.mapped_size) {
            return Err(HostFault::Sigbus);
        }
        let slot = inner.bindings.iter().position(|r| r.id == self.0.id).unwrap();
        assert!(inner.bindings[slot].covers(index));
        assert!(store.is_none() || inner.bindings[slot].writable);
        // The page a fault maps is production's choice (`fault_frame`, which
        // `resolve_page` calls); only the page-table install is modeled.
        fill_host_hole(&mut inner, index);
        let frame = inner.fault_frame(index).map_err(|_| HostFault::Sigbus)?;
        let shared = inner.bindings[slot].shared;
        if store.is_some() && shared {
            match inner.stores(&self.0.node, index, true) {
                Stores::Taken => {}
                Stores::NotYet => panic!("a store is none"),
                Stores::Refused => return Err(HostFault::Sigbus),
                Stores::Unreserved => {
                    // The fault leaves this, and the access runs again.
                    drop(inner);
                    return match (FaultFill { handle: self.0.node.clone(), index, cluster: None }).run() {
                        FaultOutcome::Resolved => self.access(offset, store),
                        FaultOutcome::OutOfMemory => Err(HostFault::OutOfMemory),
                        _ => Err(HostFault::Sigbus),
                    };
                }
            }
        }
        let rec = &mut inner.bindings[slot];
        let frame = if shared || store.is_none() && !rec.parked.iter().any(|(i, _)| *i == index) {
            frame
        } else {
            if !rec.parked.iter().any(|(i, _)| *i == index) {
                let page = CachePage::allocate().unwrap();
                unsafe { core::ptr::copy_nonoverlapping(frame.0 as *const u8, page.ptr(), 4096) };
                rec.parked.push((index, page));
            }
            rec.parked.iter().find(|(i, _)| *i == index).unwrap().1.frame
        };
        if !rec.leaves.iter().any(|(i, _)| *i == index) { rec.leaves.push((index, frame)); }
        let ptr = (frame.0 as *mut u8).wrapping_add((offset % PAGE_SIZE) as usize);
        if let Some(byte) = store { unsafe { ptr.write(byte) }; }
        let byte = unsafe { ptr.read() };
        map.refresh(&inner);
        Ok(byte)
    }
    /// The kernel's file fault for a fault that may park (`file_map::resolve_file_page`
    /// with a fill slot, then `memory::fault::mapping_fault`), on a VMA that
    /// maps the binding's pages from `FAULT_VA` with `prot` and is `vma_pages`
    /// long. Production chooses the frame (`absent`, `fault_frame`), the fill and its
    /// cluster (`fault_cluster`, `FaultFill::run`), the entry flags
    /// (`entry_flags`) and fault-around (`neighbor_window`, `map_around`);
    /// `table` stands for the process's page table. Returns the entries
    /// fault-around added.
    pub fn fault(&self, table: &mut HostTable, offset: u64, prot: Protection, vma_pages: u64) -> Result<u64, HostFault> {
        self.fault_at(table, FAULT_VA, offset, prot, vma_pages)
    }
    /// `fault` in a VMA that maps the binding's pages from `va`.
    pub fn fault_at<T: AroundTable>(&self, table: &mut T, va: u64, offset: u64, prot: Protection, vma_pages: u64)
        -> Result<u64, HostFault>
    {
        let node = &self.0.node;
        let address = va + offset;
        let page = address - address % PAGE_SIZE;
        // A fill runs, then the access runs again and faults once more. Reclaim
        // can take the page in between, and then the page is filled again.
        for _ in 0..3 {
            let mut inner = node.map.state.inner.lock();
            let rec = inner.bindings.iter().find(|r| r.id == self.0.id).unwrap();
            let (shared, pgoff, bound) = (rec.shared, rec.pgoff, rec.pages);
            let index = pgoff + offset / PAGE_SIZE;
            let valid = pages(inner.mapped_size);
            if index >= valid {
                return Err(HostFault::Sigbus);
            }
            if table.mapped(page) {
                return Ok(0);
            }
            if inner.absent(index) {
                let (first, last) = fault_cluster(index, pgoff, pgoff + bound, valid);
                drop(inner);
                match (FaultFill { handle: node.clone(), index, cluster: Some((first, last)) }).run() {
                    FaultOutcome::Resolved => continue,
                    FaultOutcome::OutOfMemory => return Err(HostFault::OutOfMemory),
                    FaultOutcome::Signal(SIGBUS) => return Err(HostFault::Sigbus),
                    other => panic!("a fill ended {other:?}"),
                }
            }
            fill_host_hole(&mut inner, index);
            match inner.fault_frame(index) {
                Ok(frame) => {
                    let flags = entry_flags(prot, shared);
                    assert!(table.map(page, frame, flags));
                    if shared && prot.contains(Protection::WRITE) {
                        return Ok(0);
                    }
                    let window = neighbor_window(address, (va, va + vma_pages * PAGE_SIZE), (va, pgoff), valid);
                    let exec = prot.contains(Protection::EXEC);
                    return Ok(map_around(&mut inner, table, self.0.id, address, window, (va, pgoff), flags, exec));
                }
                Err(_) => return Err(HostFault::Sigbus),
            }
        }
        panic!("a fault filled its page and the access faulted on it again");
    }
}
/// Where `HostBinding::fault`'s VMA starts.
pub const FAULT_VA: u64 = 0x4000_0000;
/// A process page table for `HostBinding::fault`: entries by virtual address.
#[derive(Default)]
pub struct HostTable {
    pub entries: alloc::collections::BTreeMap<u64, (PhysFrame, PageTableFlags)>,
}
impl AroundTable for HostTable {
    fn mapped(&self, address: u64) -> bool { self.entries.contains_key(&address) }
    fn map(&mut self, address: u64, frame: PhysFrame, flags: PageTableFlags) -> bool {
        self.entries.insert(address, (frame, flags)).is_none()
    }
}
