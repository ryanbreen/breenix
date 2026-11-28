//! File mappings with shared dirty-page custody.
//!
//! Each VNode carries a cache of resident file pages and a reverse map of
//! the bindings (one per file VMA) that may map them. Page-table entries are
//! installed from the cache, by faults and, for an image exec maps through
//! its cache, by exec into the unpublished table (`ExecImage`). Everything
//! that runs after the disk has changed only removes entries, so no step
//! there can fail for want of memory once the new size is on disk.
//!
//! Running images do not change (docs/plans/e3-page-cache.md 10.3): while an
//! exec binding or an exec load exists (`deny_write`), a write-open, a
//! truncation and a shared mapping with write authority are refused with
//! ETXTBSY, and an exec of a file with writers (`writers`) copies its pages
//! instead of sharing the cache's.
//!
//! Invariant: for every binding and every file page index `i` in its range
//! below the mapped page count, `i` is resident in the cache, or `i` is a
//! Hole (a page an EOF extension made valid and no write has reached since,
//! whose bytes are zero), or `i` is poisoned (its bytes are unknown until
//! re-read). A fault needs no I/O: it maps the resident page, gives a Hole a
//! zero frame of its own and maps it, or raises SIGBUS for a poisoned page.
//! An index in none of the three is absent: its bytes are unknown, so a fault
//! on it is SIGBUS, counted in `absent_bound`, and never a page of zeros
//! (docs/plans/e3-page-cache.md, sections 5.1 and 5.3).
//! claim-lint:ok: normative invariant of docs/plans/e3-page-cache.md 5.3, enforced by MapInner::fault_frame and checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
//!
//! Allocation: the hooks that run after the disk changes (commit, failed
//! write invalidation, the EOF transition and revocation) use capacity the
//! write or resize reserved before them. The cache, the Hole set and the
//! poison set are sorted vectors for that reason: inserting into reserved
//! capacity, draining a range and truncating do not allocate. The one
//! exception is a growth that a filesystem did not prepare (ext2's
//! preallocation): its transition tries to reserve the Hole room itself, and
//! the pages it cannot record stay absent.
//!
//! Lock order: filesystem, PROCESS_MANAGER, VNode table, `MapState`,
//! frame ledger and allocator. Signal-frame delivery also takes `MapState`
//! under PROCESS_MANAGER with interrupts masked. The VNode table may take
//! `MapState` without PM.
//! The exec/mmap binding gate is acquired after a transfer lease and before
//! filesystem/PROCESS_MANAGER guards. It spans the image copy, separately from
//! the page-cache mutex. No disk I/O runs under PROCESS_MANAGER or that mutex. No path
//! takes a filesystem guard with PROCESS_MANAGER held: faults never touch the
//! filesystem, and mmap releases PROCESS_MANAGER before taking the mount guard.
//! claim-lint:ok: Lock and fault contract in docs/fs/breenfs-design.md section 1.1.

#[cfg(not(target_arch = "x86_64"))]
use super::arch_stub::{Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr};
use crate::fs::errno::Errno;
use crate::fs::vfs::{CachePolicy, FileSystem, MappingIo, MappingRead, VNode};
use alloc::{boxed::Box, collections::VecDeque, sync::{Arc, Weak}};
use crate::memory::{
    process_memory::{ProcessPageTable, Revoked, COW_FLAG},
    readahead::{self, Cost, Readahead},
    vma::{MmapFlags, Protection, Vma},
};
use crate::process::{Process, ProcessId, ProcessManager};
use crate::task::thread::ThreadState;
use crate::sync::SpinLock;
use crate::task::waitqueue::WaitQueueHead;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use spin::Mutex;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    VirtAddr,
};

const PAGE_SIZE: u64 = 4096;
/// File pages one PROCESS_MANAGER section revokes, all in one binding. A
/// section also passes over at most this many bindings that miss the range.
const REVOKE_WINDOW: u64 = 64;
/// Unbound cache pages one eviction pass retires.
pub(crate) const EVICT_BUDGET: usize = 64;
/// Pages copied by one writeback batch.
const WRITEBACK_PAGES: usize = 64;
/// The error of a shared write mapping the filesystem refused; mmap and
/// mprotect report it as EBUSY.
pub(crate) const ROOT_FROZEN: &str = "Root volume frozen";

pub(crate) fn writeback_buffer() -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    let capacity = WRITEBACK_PAGES * PAGE_SIZE as usize;
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| "Out of memory for writeback")?;
    bytes.resize(capacity, 0);
    Ok(bytes)
}

/// Synchronous writeback walks the requested range once, reusing a bounded
/// copy buffer and releasing the mount guard between batches. A live writer
/// can keep earlier pages dirty without causing this call to loop over them.
pub(crate) fn sync_range(handle: &VNode, first: u64, last: u64) -> Result<(), Errno> {
    let mut bytes = writeback_buffer().map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
    write_range_with_buffer(handle, first, last, &mut bytes, true)
}

pub(crate) fn sync_range_with_buffer(
    handle: &VNode,
    first: u64,
    last: u64,
    bytes: &mut [u8],
) -> Result<(), &'static str> {
    write_range_with_buffer(handle, first, last, bytes, true).map_err(|_| "Failed mapped sync")
}

/// Global sync stages each inode, then leases those identities across its
/// detached device barrier before completing their clean candidates.
pub(crate) fn stage_range_with_buffer(
    handle: &VNode,
    first: u64,
    last: u64,
    bytes: &mut [u8],
) -> Result<(), Errno> {
    write_range_with_buffer(handle, first, last, bytes, false)
}

fn write_range_with_buffer(
    handle: &VNode,
    mut first: u64,
    last: u64,
    bytes: &mut [u8],
    flush: bool,
) -> Result<(), Errno> {
    let _sync = SyncMaps::new(core::slice::from_ref(&handle));
    let range_first = first;
    loop {
        let (next, _) = handle.map.writeback(handle, first, last, WRITEBACK_PAGES, bytes)?;
        if flush && (next.is_none() || next.is_some_and(|next| next >= last)) {
            let file = handle.filesystem.mapping_io(handle)?;
            let result = file.sync(range_first, last);
            if result.is_err() { handle.map.request_writeback(); }
            result?;
        }
        let Some(next) = next else {
            return Ok(());
        };
        if next >= last {
            return Ok(());
        }
        first = next;
    }
}

/// A foreground traversal keeps the service from taking an intermediate
/// barrier between its bounded batches. The last caller restores its wake.
pub(crate) struct SyncMaps<'a, T: core::ops::Deref<Target = VNode>> {
    handles: &'a [T],
}

impl<'a, T: core::ops::Deref<Target = VNode>> SyncMaps<'a, T> {
    pub(crate) fn new(handles: &'a [T]) -> Self {
        for handle in handles {
            handle.map.state.syncers.fetch_add(1, Ordering::AcqRel);
        }
        Self { handles }
    }
}

impl<T: core::ops::Deref<Target = VNode>> Drop for SyncMaps<'_, T> {
    fn drop(&mut self) {
        for handle in self.handles {
            let map = &handle.map;
            if map.state.syncers.fetch_sub(1, Ordering::AcqRel) == 1
                && (map.writeback_pending() || map.eviction_pending())
            {
                handle.filesystem.request_eviction();
            }
        }
    }
}

const SIGBUS: u32 = crate::signal::constants::SIGBUS;
const SIGSEGV: u32 = crate::signal::constants::SIGSEGV;

static NEXT_BINDING: AtomicU64 = AtomicU64::new(1);

/// Faults refused because a bound page below EOF had no cache entry
/// (`absent_bound` in `/proc/breenix/pagecache`). Any count is a bug report.
static ABSENT_BOUND: AtomicU64 = AtomicU64::new(0);

/// The `absent_bound` count of `/proc/breenix/pagecache`.
pub(crate) fn absent_bound() -> u64 {
    ABSENT_BOUND.load(Ordering::Relaxed)
}

/// Images exec copied into private frames instead of mapping them from the
/// cache: a file with writers, or a layout the cache cannot map
/// (`exec_copy_fallbacks` in `/proc/breenix/pagecache`).
static EXEC_COPY_FALLBACKS: AtomicU64 = AtomicU64::new(0);

/// Write access refused with ETXTBSY because the file is a running image
/// (`etxtbsy_refusals` in `/proc/breenix/pagecache`).
static ETXTBSY_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// The `exec_copy_fallbacks` count of `/proc/breenix/pagecache`.
pub(crate) fn exec_copy_fallbacks() -> u64 {
    EXEC_COPY_FALLBACKS.load(Ordering::Relaxed)
}

/// Count an image exec copies.
pub(crate) fn note_exec_fallback() {
    EXEC_COPY_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

/// The `etxtbsy_refusals` count of `/proc/breenix/pagecache`.
pub(crate) fn etxtbsy_refusals() -> u64 {
    ETXTBSY_REFUSALS.load(Ordering::Relaxed)
}

/// Fill batches population ran (`fills` in `/proc/breenix/pagecache`).
static FILLS: AtomicU64 = AtomicU64::new(0);
/// Pages fills reported Data or Hole (`fill_pages`).
static FILL_PAGES: AtomicU64 = AtomicU64::new(0);
/// Pages fills reported Error (`fill_errors`).
static FILL_ERRORS: AtomicU64 = AtomicU64::new(0);
/// Filled pages a merge dropped because a change marked their claim
/// (`fill_discarded`, docs/plans/e3-page-cache.md 6.1a).
static FILL_DISCARDED: AtomicU64 = AtomicU64::new(0);

/// The fill counts of `/proc/breenix/pagecache`: fills, fill pages, fill
/// errors and discarded fill pages.
pub(crate) fn fill_counts() -> [u64; 4] {
    [&FILLS, &FILL_PAGES, &FILL_ERRORS, &FILL_DISCARDED].map(|count| count.load(Ordering::Relaxed))
}

/// Readahead windows queued to the worker (`readahead_issued`,
/// docs/plans/e3-page-cache.md 8.2 and 16).
static READAHEAD_ISSUED: AtomicU64 = AtomicU64::new(0);
/// Windows the worker filled (`readahead_filled`).
static READAHEAD_FILLED: AtomicU64 = AtomicU64::new(0);
/// Windows dropped unfilled: under a short budget, or because their fill
/// failed (`readahead_dropped`).
static READAHEAD_DROPPED: AtomicU64 = AtomicU64::new(0);
/// Demands that waited on a window's claim (`readahead_waits`).
static READAHEAD_WAITS: AtomicU64 = AtomicU64::new(0);

/// The readahead counts of `/proc/breenix/pagecache`: windows issued, filled
/// and dropped, and the demands that waited on one.
pub(crate) fn readahead_counts() -> [u64; 4] {
    [&READAHEAD_ISSUED, &READAHEAD_FILLED, &READAHEAD_DROPPED, &READAHEAD_WAITS]
        .map(|count| count.load(Ordering::Relaxed))
}

/// The error `bind` returns for a shared mapping with write authority of a
/// running image; mmap reports it as ETXTBSY.
pub(crate) const TEXT_BUSY: &str = "Text file busy";

fn pages(size: u64) -> u64 {
    size.div_ceil(PAGE_SIZE)
}

/// Opens of one incarnation share custody; cloning this state does not copy
/// cached frames, reverse maps or durability generations.
#[derive(Clone)]
pub struct MapState {
    state: Arc<MapShared>,
}

struct MapShared {
    filesystem: Arc<dyn FileSystem>,
    inner: Mutex<MapInner>,
    /// Exec copies exclude new mmap publication without holding the page-map lock.
    binding_gate: spin::RwLock<()>,
    /// Threads sleeping until `binding_gate` is released.
    binding_waiters: WaitQueueHead,
    eviction_pending: AtomicBool,
    resident: AtomicBool,
    dirty: AtomicBool,
    writeback_pending: AtomicBool,
    writeback_requests: AtomicU64,
    disk_epoch: AtomicU64,
    disk_write_seq: AtomicU64,
    syncers: AtomicUsize,
}

enum GateHold<'a> {
    Exclusive(spin::RwLockWriteGuard<'a, ()>),
    Shared(spin::RwLockReadGuard<'a, ()>),
}

/// A held binding gate (`MapState::block_mapping_bindings` and
/// `allow_mapping_binding`). Dropping it releases the gate, then wakes the
/// threads sleeping for it.
pub(crate) struct MapBindingGate<'a> {
    held: Option<GateHold<'a>>,
    binding_waiters: &'a WaitQueueHead,
}

impl Drop for MapBindingGate<'_> {
    fn drop(&mut self) {
        match self.held.take() {
            Some(GateHold::Exclusive(guard)) => drop(guard),
            Some(GateHold::Shared(guard)) => drop(guard),
            None => {}
        }
        self.binding_waiters.wake_up();
    }
}

#[derive(Debug)]
struct MapInner {
    /// The EOF the bindings honour. Equal to the inode's published size
    /// except while a size transition is between publication and this update.
    mapped_size: u64,
    pages: PageVec<CachePage>,
    /// Hole entries: page indices an EOF extension made valid for a binding,
    /// which no write has reached since, so their file bytes read as 00. A
    /// Hole holds no frame; a fault gives it one.
    holes: PageVec<()>,
    /// Bound page indices whose file bytes are unknown after a failed mutation.
    poisoned: PageVec<()>,
    /// Sorted by id: ids are issued under this lock, in increasing order.
    bindings: Vec<BindingRec>,
    /// Claims of populations whose binding is not yet published. Eviction
    /// treats their pages as bound (see `Population`).
    populating: Vec<Claim>,
    writable_shared: usize,
    /// Exec loads between their claim and their bindings (`ExecLoad`); with
    /// the exec bindings they make `deny_write`.
    exec_loads: usize,
    /// Open descriptions with write access (`WriteOpen`); with the shared
    /// bindings that have write authority they make `writers`.
    write_opens: usize,
    writeback_cursor: u64,
    /// The request generation the traversal at `writeback_cursor` began
    /// under. A traversal that ends under a newer one starts over.
    writeback_epoch: u64,
}

/// A population's claim on the pages `[first, last)`.
#[derive(Debug)]
struct Claim {
    id: u64,
    first: u64,
    last: u64,
    /// One range covering the claimed pages whose file bytes a mutation
    /// changed since the population last merged. Population reads them again.
    stale: Option<(u64, u64)>,
    /// A readahead window's claim (docs/plans/e3-page-cache.md 8.2): its
    /// absent pages are Filling, the worker's to fill, and a demand that
    /// reaches one waits for the claim to end (`await_windows`).
    filling: bool,
}

/// Issues claim ids, under which `MapInner::populating` is searched.
static NEXT_CLAIM: AtomicU64 = AtomicU64::new(0);

/// Values keyed by file page index, sorted by index.
#[derive(Debug)]
struct PageVec<T> {
    entries: Vec<(u64, T)>,
}

impl<T> PageVec<T> {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn find(&self, index: u64) -> Result<usize, usize> {
        self.entries.binary_search_by_key(&index, |(key, _)| *key)
    }

    fn contains(&self, index: u64) -> bool {
        self.find(index).is_ok()
    }

    fn get_mut(&mut self, index: u64) -> Option<&mut T> {
        self.find(index).ok().map(|slot| &mut self.entries[slot].1)
    }

    fn get(&self, index: u64) -> Option<&T> {
        self.find(index).ok().map(|slot| &self.entries[slot].1)
    }

    /// Slot of the first entry at or after `index`.
    fn lower_bound(&self, index: u64) -> usize {
        self.entries.partition_point(|(key, _)| *key < index)
    }

    fn try_reserve(&mut self, additional: usize) -> Result<(), &'static str> {
        self.entries
            .try_reserve(additional)
            .map_err(|_| "Out of memory for file mapping")
    }

    fn spare(&self) -> usize {
        self.entries.capacity() - self.entries.len()
    }

    /// Insert, reserving room first; fails with the map unchanged. An index
    /// already present keeps its value.
    fn try_insert(&mut self, index: u64, value: T) -> Result<(), &'static str> {
        if let Err(slot) = self.find(index) {
            self.try_reserve(1)?;
            self.entries.insert(slot, (index, value));
        }
        Ok(())
    }

    fn remove(&mut self, index: u64) -> Option<T> {
        self.find(index)
            .ok()
            .map(|slot| self.entries.remove(slot).1)
    }

    /// Entries with index in `[first, last)`.
    fn range(&self, first: u64, last: u64) -> &[(u64, T)] {
        let low = self.lower_bound(first);
        let high = self.lower_bound(last).max(low);
        &self.entries[low..high]
    }

    /// Drop the entries at and after `index`, in place.
    fn truncate_from(&mut self, index: u64) {
        let slot = self.lower_bound(index);
        self.entries.truncate(slot);
    }

    fn retain(&mut self, mut keep: impl FnMut(u64) -> bool) {
        self.entries.retain(|(index, _)| keep(*index));
    }

    fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.entries.iter().map(|(index, _)| *index)
    }

    /// Merge `new`, sorted and unique, using reserved capacity. Indices
    /// already present keep their value.
    fn merge_reserved(&mut self, mut new: Vec<(u64, T)>) {
        new.retain(|(index, _)| !self.contains(*index));
        debug_assert!(self.spare() >= new.len());
        let (Some(&(low, _)), Some(&(high, _))) = (new.first(), new.last()) else {
            return;
        };
        // A fill batch is one run of absent pages, so no entry lies between
        // its ends: it rotates into place in the time of the entries after it,
        // and population merges each batch (8.1) without sorting the vector.
        let slot = self.lower_bound(low);
        let between = self.entries.get(slot).is_some_and(|(index, _)| *index <= high);
        let count = new.len();
        self.entries.append(&mut new);
        if between {
            self.entries.sort_unstable_by_key(|(index, _)| *index);
        } else {
            self.entries[slot..].rotate_right(count);
        }
    }
}

/// Call `run` for each maximal run `[low, high)` of page indices in
/// `[first, last)` that some binding covers, in increasing order.
fn bound_runs(bindings: &[BindingRec], first: u64, last: u64, run: impl FnMut(u64, u64)) {
    held_runs(bindings, &[], first, last, run);
}

/// `bound_runs` over the pages a binding covers or a population claims. A
/// claimed page is bound once mmap publishes the binding, so the hooks that
/// keep a bound page's state (its Hole entry, the frame a write past EOF
/// fills) keep it for a claimed page too, as eviction does.
fn held_runs(
    bindings: &[BindingRec],
    claims: &[Claim],
    first: u64,
    last: u64,
    mut run: impl FnMut(u64, u64),
) {
    let ranges = || {
        bindings
            .iter()
            .map(|rec| (rec.pgoff, rec.pgoff + rec.pages))
            .chain(claims.iter().map(|claim| (claim.first, claim.last)))
    };
    let mut cursor = first;
    while cursor < last {
        // The run starts at the lowest covered index at or after the cursor
        // and extends while some range overlaps or abuts its end.
        let Some(low) = ranges()
            .filter(|(from, to)| *to > cursor && *from < last)
            .map(|(from, _)| from.max(cursor))
            .min()
        else {
            return;
        };
        let mut high = low;
        loop {
            let reach = ranges()
                .filter(|(from, to)| *from <= high && *to > high)
                .map(|(_, to)| to)
                .max();
            match reach {
                Some(end) => high = end.min(last),
                None => break,
            }
            if high == last {
                break;
            }
        }
        run(low, high);
        cursor = high;
    }
}

#[derive(Debug)]
struct BindingRec {
    id: u64,
    pid: ProcessId,
    /// `ProcessPageTable::address_space` of the table the binding maps into.
    space: u64,
    va: u64,
    pages: u64,
    pgoff: u64,
    prot: Protection,
    shared: bool,
    may_write: bool,
    /// A PT_LOAD of a running image (E3-3): counted in `deny_write`.
    exec: bool,
    /// Private copies whose entries mprotect removed, sorted by page index.
    /// The next fault on that index maps the copy again.
    parked: Vec<(u64, CachePage)>,
}

impl BindingRec {
    fn writable_shared(&self) -> bool {
        self.shared && self.prot.contains(Protection::WRITE)
    }

    fn covers(&self, index: u64) -> bool {
        index >= self.pgoff && index - self.pgoff < self.pages
    }

    fn page(&self, index: u64) -> Page<Size4KiB> {
        Page::containing_address(VirtAddr::new(self.va + (index - self.pgoff) * PAGE_SIZE))
    }

    fn index(&self, address: u64) -> u64 {
        self.pgoff + (address - self.va) / PAGE_SIZE
    }
}

#[derive(Clone, Copy, Debug)]
struct WritebackReceipt {
    version: u64,
    generation: Option<u64>,
}

pub(crate) struct CacheRetention {
    pub bindings: usize,
    pub dirty: usize,
    pub staged: usize,
    pub first_generation: u64,
    pub last_generation: u64,
}

struct WritebackPage {
    index: u64,
    frame: PhysFrame,
    version: u64,
    staged: Option<u64>,
}

/// One frame reference held by the cache or by a parked private copy.
#[derive(Debug)]
struct CachePage {
    frame: PhysFrame,
    dirty: bool,
    gen: u64,
    /// The last snapshot taken without a writable binding. Transactional
    /// backends also record the generation that owns its staged bytes.
    written: Option<WritebackReceipt>,
    /// ICACHE_CLEAN (docs/plans/e3-page-cache.md 10.4): the instruction cache
    /// was made coherent with these bytes when the page was last mapped
    /// executable, and they have not been written since.
    icache_clean: bool,
    /// READAHEAD (docs/plans/e3-page-cache.md 8.2): the first page past a
    /// stream's demand in the window the worker filled; the stream's demand
    /// that reaches it queues the stream's next window.
    readahead: bool,
}

impl CachePage {
    fn retain(frame: PhysFrame) -> Result<Self, &'static str> {
        super::frame_allocator::acquire_leaf_mapping(frame)?;
        Ok(Self {
            frame,
            dirty: false,
            gen: 0,
            written: None,
            icache_clean: false,
            readahead: false,
        })
    }

    fn allocate() -> Result<Self, &'static str> {
        let frame =
            super::frame_allocator::allocate_frame().ok_or("Out of memory for file page")?;
        match Self::retain(frame) {
            Ok(page) => {
                // SAFETY: the frame was just allocated and is reached only here.
                unsafe { core::ptr::write_bytes(page.ptr(), 0, PAGE_SIZE as usize) };
                Ok(page)
            }
            Err(error) => {
                super::frame_allocator::deallocate_frame(frame);
                Err(error)
            }
        }
    }

    fn ptr(&self) -> *mut u8 {
        (super::physical_memory_offset().as_u64() + self.frame.start_address().as_u64()) as *mut u8
    }

    /// Zero the bytes at and after `offset` within the page.
    fn zero_from(&self, offset: u64) {
        // SAFETY: the cache owns a reference to the frame; offset < PAGE_SIZE.
        unsafe {
            core::ptr::write_bytes(
                self.ptr().add(offset as usize),
                0,
                (PAGE_SIZE - offset) as usize,
            )
        };
    }
}

impl Drop for CachePage {
    fn drop(&mut self) {
        if super::frame_metadata::frame_decref(self.frame) {
            super::frame_allocator::deallocate_leaf_frame(self.frame);
        }
    }
}

/// The file side of one file VMA. Exec and exit transfer the VMA to its
/// retired page table. A committed exec releases its old bindings; exit
/// retains them until root retirement. Drop queues work without filesystem I/O.
#[derive(Debug)]
pub struct Binding {
    id: u64,
    handle: Arc<VNode>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        let map = &self.handle.map;
        let (removed, cached) = {
            let mut inner = map.state.inner.lock();
            let removed = inner
                .bindings
                .iter()
                .position(|rec| rec.id == self.id)
                .map(|slot| inner.bindings.remove(slot));
            if removed.as_ref().is_some_and(BindingRec::writable_shared) {
                inner.writable_shared -= 1;
            }
            (
                removed,
                !inner.pages.is_empty() || !inner.holes.is_empty() || !inner.poisoned.is_empty(),
            )
        };
        // Pages this binding covered may now be unbound: ask the filesystem service
        // to retire them. Parked copies release their frames here, outside
        // the map lock.
        if cached {
            map.request_writeback();
            map.state.eviction_pending.store(true, Ordering::Release);
            self.handle.filesystem.request_eviction();
        }
        drop(removed);
    }
}

/// A new binding id. Called under the map lock of the inode the binding
/// joins, so each inode's bindings are pushed in increasing id order.
fn next_binding() -> u64 {
    NEXT_BINDING.fetch_add(1, Ordering::Relaxed)
}

#[cfg(target_arch = "aarch64")]
fn sync_executable(frame: PhysFrame) {
    let address = super::physical_memory_offset().as_u64() + frame.start_address().as_u64();
    // SAFETY: `address` is the HHDM alias of a frame this map holds.
    unsafe { crate::arch_impl::aarch64::cache::sync_user_page(address) };
}

#[cfg(target_arch = "x86_64")]
fn sync_executable(_: PhysFrame) {}

impl MapInner {
    fn bound(&self, index: u64) -> bool {
        self.bindings.iter().any(|rec| rec.covers(index))
    }

    /// Exec bindings and exec loads not yet bound. While this is nonzero the
    /// file is a running image, and its bytes may not change (10.3).
    fn deny_write(&self) -> usize {
        self.exec_loads + self.bindings.iter().filter(|rec| rec.exec).count()
    }

    /// Descriptions open for writing, and shared bindings with write
    /// authority: `mprotect` can make such a binding writable even after its
    /// descriptor is closed (10.3).
    fn writers(&self) -> usize {
        self.write_opens
            + self.bindings.iter().filter(|rec| rec.shared && rec.may_write).count()
    }

    /// Refuse a shared binding with write authority of a running image
    /// (`TEXT_BUSY`, 10.3), counting the refusal.
    fn refuse_text_busy(&self, shared: bool, may_write: bool) -> Result<(), &'static str> {
        if shared && may_write && self.deny_write() != 0 {
            ETXTBSY_REFUSALS.fetch_add(1, Ordering::Relaxed);
            return Err(TEXT_BUSY);
        }
        Ok(())
    }

    /// Make the cache page at `index` coherent for instruction fetch before
    /// it is mapped executable (10.4): once after a fill or a write, and on
    /// each mapping while a shared writable binding can store into it
    /// without a fault.
    fn make_executable(&mut self, index: u64) {
        let stores = self.writable_shared != 0;
        if let Some(page) = self.pages.get_mut(index) {
            if stores || !page.icache_clean {
                sync_executable(page.frame);
                page.icache_clean = !stores;
            }
        }
    }

    /// Count a binding of `handle` gaining shared write authority, unless its
    /// filesystem refuses one (a frozen root, paired generations DEV-44). The
    /// count is raised before the filesystem's flag is read, both under this
    /// map lock, and a root freeze raises its flag before it reads the count
    /// under the same lock: the freeze sees this binding, or this binding
    /// sees the freeze. Nonblocking; PROCESS_MANAGER may be held.
    fn gain_writable_shared(&mut self, handle: &VNode) -> Result<(), &'static str> {
        self.writable_shared += 1;
        if handle.filesystem.refuses_shared_write(handle) {
            self.writable_shared -= 1;
            return Err(ROOT_FROZEN);
        }
        Ok(())
    }

    /// A mutation changed the file bytes of pages `[first, last)`. A
    /// population may have read some of them already, and its copies are not
    /// in the cache, where the mutation hooks update pages, so mark its claim
    /// for a re-read. Does not allocate.
    fn mark_populating(&mut self, first: u64, last: u64) {
        for claim in &mut self.populating {
            let (low, high) = (first.max(claim.first), last.min(claim.last));
            if low < high {
                claim.stale = Some(claim.stale.map_or((low, high), |(from, to)| {
                    (from.min(low), to.max(high))
                }));
            }
        }
    }

    /// Cache bytes changed through the HHDM alias: make them visible to
    /// instruction fetch through any executable binding.
    fn sync_if_executable(&self, index: u64) {
        if let Some(page) = self.pages.get(index) {
            if self
                .bindings
                .iter()
                .any(|rec| rec.prot.contains(Protection::EXEC) && rec.covers(index))
            {
                sync_executable(page.frame);
            }
        }
    }

    /// Visit, in increasing order, the pages of `[first, last)` that a
    /// binding covers or a population claims, that hold no frame and are not poisoned, and whose
    /// bytes are known to read as 00: Holes, and pages past the mapped EOF.
    /// Return how many there are. An absent page below EOF is not visited:
    /// its bytes are unknown, so a cleared frame would be wrong for it.
    fn unbacked(&self, first: u64, last: u64, mut visit: impl FnMut(u64)) -> usize {
        let valid = pages(self.mapped_size);
        let mut count = 0usize;
        held_runs(&self.bindings, &self.populating, first, last, |low, high| {
            for index in low..high {
                if !self.pages.contains(index)
                    && !self.poisoned.contains(index)
                    && (index >= valid || self.holes.contains(index))
                {
                    visit(index);
                    count += 1;
                }
            }
        });
        count
    }

    /// At most the number of Hole entries an extension over `[first, last)`
    /// adds: the bound or claimed pages there that are neither resident,
    /// Holes nor poisoned.
    fn new_holes(&self, first: u64, last: u64) -> usize {
        let mut wanted = 0usize;
        held_runs(&self.bindings, &self.populating, first, last, |low, high| {
            let known = self.pages.range(low, high).len()
                + self.holes.range(low, high).len()
                + self.poisoned.range(low, high).len();
            wanted += ((high - low) as usize).saturating_sub(known);
        });
        wanted
    }

    /// Room in the Hole set for an extension over the pages `[first, last)`,
    /// reserved before the disk changes. Bindings made later without the
    /// filesystem guard come from fork and VMA splits, which cover only pages
    /// already bound. A population may claim pages later without that guard;
    /// `add_holes` reserves room for those itself.
    fn reserve_holes(&mut self, first: u64, last: u64) -> Result<(), &'static str> {
        let wanted = self.new_holes(first, last);
        if wanted > self.holes.spare() {
            self.holes.try_reserve(wanted)?;
        }
        Ok(())
    }

    /// Record the bound or claimed pages of `[first, last)` that an
    /// extension made valid as Holes, in room `reserve_holes` made. Room for
    /// a page claimed after the reservation is reserved here; a page left
    /// without room stays absent, so a fault on it is the counted SIGBUS,
    /// not zeros.
    fn add_holes(&mut self, first: u64, last: u64) {
        let wanted = self.new_holes(first, last);
        if wanted > self.holes.spare() {
            let _ = self.holes.try_reserve(wanted);
        }
        let MapInner { holes, pages, poisoned, bindings, populating, .. } = self;
        let sorted = holes.len();
        held_runs(bindings, populating, first, last, |low, high| {
            for index in low..high {
                let present = holes.entries[..sorted]
                    .binary_search_by_key(&index, |(key, _)| *key)
                    .is_ok();
                if !present
                    && !pages.contains(index)
                    && !poisoned.contains(index)
                    && holes.spare() > 0
                {
                    holes.entries.push((index, ()));
                }
            }
        });
        holes.entries.sort_unstable_by_key(|(index, _)| *index);
    }

    /// Drop the Hole entries of `[first, last)`: their bytes are about to
    /// change, or have changed. Does not allocate.
    fn drop_holes(&mut self, first: u64, last: u64) {
        self.holes.retain(|index| index < first || index >= last);
    }

    /// Room in the poison set for every bound page of `[first, last)` that
    /// is not yet poisoned. Bindings made later without the filesystem guard
    /// come from fork and VMA splits, which cover only pages already bound,
    /// so the room still suffices when `poison` runs after the disk changes.
    fn reserve_poison(&mut self, first: u64, last: u64) -> Result<(), &'static str> {
        let mut wanted = 0usize;
        bound_runs(&self.bindings, first, last, |low, high| {
            wanted += (high - low) as usize - self.poisoned.range(low, high).len();
        });
        if wanted > self.poisoned.spare() {
            self.poisoned.try_reserve(wanted)?;
        }
        Ok(())
    }

    /// Poison the bound pages of `[first, last)`, in room `reserve_poison`
    /// made.
    fn poison(&mut self, first: u64, last: u64) {
        let MapInner {
            poisoned,
            bindings,
            pages,
            ..
        } = self;
        let sorted = poisoned.len();
        bound_runs(bindings, first, last, |low, high| {
            for index in low..high {
                let present = poisoned.entries[..sorted]
                    .binary_search_by_key(&index, |(key, _)| *key)
                    .is_ok();
                if !present
                    && !pages.get(index).is_some_and(|page| page.dirty)
                    && poisoned.spare() > 0
                {
                    poisoned.entries.push((index, ()));
                }
            }
        });
        poisoned.entries.sort_unstable_by_key(|(index, _)| *index);
    }

    /// The cache frame a fault maps for the bound index `index` below EOF.
    /// An error is SIGBUS for the access. Called under the map lock with
    /// PROCESS_MANAGER held, so it does no I/O.
    fn fault_frame(&mut self, index: u64) -> Result<PhysFrame, &'static str> {
        if self.poisoned.contains(index) {
            return Err("Unknown mapped file bytes");
        }
        if let Some(page) = self.pages.get(index) {
            return Ok(page.frame);
        }
        if !self.holes.contains(index) {
            // Absent: the bytes are unknown, and a fault cannot read them
            // (docs/plans/e3-page-cache.md 5.3). It gets no page of 00 bytes.
            ABSENT_BOUND.fetch_add(1, Ordering::Relaxed);
            return Err("Absent bound file page");
        }
        // A Hole: its file bytes read as 00 (see the module invariant). The
        // bindings share the one frame it gets here.
        let page = CachePage::allocate()?;
        let frame = page.frame;
        self.pages.try_insert(index, page)?;
        self.holes.remove(index);
        Ok(frame)
    }

    fn rec_mut(&mut self, id: u64) -> Option<&mut BindingRec> {
        self.bindings.iter_mut().find(|rec| rec.id == id)
    }
}

impl MapState {
    pub fn new(
        size: u64,
        durable_epoch: u64,
        filesystem: Arc<dyn FileSystem>,
    ) -> Result<Self, Errno> {
        Ok(Self {
            state: Arc::try_new(MapShared {
                filesystem,
                inner: Mutex::new(MapInner {
                    mapped_size: size,
                    pages: PageVec::new(),
                    holes: PageVec::new(),
                    poisoned: PageVec::new(),
                    bindings: Vec::new(),
                    populating: Vec::new(),
                    writable_shared: 0,
                    exec_loads: 0,
                    write_opens: 0,
                    writeback_cursor: 0,
                    writeback_epoch: 0,
                }),
                binding_gate: spin::RwLock::new(()),
                binding_waiters: WaitQueueHead::new(),
                eviction_pending: AtomicBool::new(false),
                resident: AtomicBool::new(false),
                dirty: AtomicBool::new(false),
                writeback_pending: AtomicBool::new(false),
                writeback_requests: AtomicU64::new(0),
                disk_epoch: AtomicU64::new(durable_epoch),
                disk_write_seq: AtomicU64::new(0),
                syncers: AtomicUsize::new(0),
            })
            .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?,
        })
    }

    /// Called under the mount write guard before I/O; failures retain custody.
    pub(crate) fn note_disk_write(&self, epoch: u64) -> u64 {
        self.state.disk_write_seq.fetch_add(1, Ordering::AcqRel);
        self.state.disk_epoch.swap(epoch, Ordering::AcqRel)
    }

    pub(crate) fn restore_disk_epoch(&self, epoch: u64) {
        self.state.disk_epoch.store(epoch, Ordering::Release);
    }

    pub(crate) fn disk_epoch(&self) -> u64 { self.state.disk_epoch.load(Ordering::Acquire) }

    pub(crate) fn disk_write_seq(&self) -> u64 { self.state.disk_write_seq.load(Ordering::Acquire) }

    /// Caller holds the mount guard. Metadata changes during the detached
    /// barrier keep their own pending durability requirement.
    pub(crate) fn record_data_durable(&self, before: u64) {
        if self.disk_write_seq() == before {
            self.state.disk_epoch.store(u64::MAX, Ordering::Release);
        }
    }

    fn refresh(&self, inner: &MapInner) {
        self.state.resident.store(
            !inner.pages.is_empty() || !inner.poisoned.is_empty(),
            Ordering::Release,
        );
        self.state.dirty.store(
            inner.pages.entries.iter().any(|(_, page)| page.dirty),
            Ordering::Release,
        );
    }

    pub(crate) fn nonempty(&self) -> bool {
        let inner = self.state.inner.lock();
        !inner.pages.is_empty()
            || !inner.holes.is_empty()
            || !inner.poisoned.is_empty()
            || !inner.bindings.is_empty()
    }

    pub(crate) fn cache_pages(&self) -> usize {
        let inner = self.state.inner.lock();
        inner.pages.len() + inner.bindings.iter().map(|binding| binding.parked.len()).sum::<usize>()
    }

    pub(crate) fn cache_retention(&self) -> CacheRetention {
        let inner = self.state.inner.lock();
        let mut report = CacheRetention {
            bindings: inner.bindings.len(), dirty: 0, staged: 0,
            first_generation: 0, last_generation: 0,
        };
        for (_, page) in inner.pages.entries.iter().filter(|(_, page)| page.dirty) {
            report.dirty += 1;
            if let Some(generation) = page.written.filter(|receipt| receipt.version == page.gen)
                .and_then(|receipt| receipt.generation)
            {
                report.first_generation = if report.staged == 0 { generation }
                    else { report.first_generation.min(generation) };
                report.last_generation = report.last_generation.max(generation);
                report.staged += 1;
            }
        }
        report
    }

    /// Acquire only outside filesystem and PROCESS_MANAGER guards. The caller
    /// retains its transfer lease for mutation exclusion while waiting/copying.
    pub(crate) fn block_mapping_bindings(&self) -> Result<MapBindingGate<'_>, i32> {
        self.take_binding_gate(true)
    }

    /// Population retains its transfer lease, then joins the gate before taking
    /// the filesystem/PROCESS_MANAGER guards that publish the new binding.
    pub(crate) fn allow_mapping_binding(&self) -> Result<MapBindingGate<'_>, i32> {
        self.take_binding_gate(false)
    }

    /// Exec holds the gate as its writer while it copies an image, and can block
    /// on disk reads while holding it; mmap holds it shared while it publishes
    /// a binding. Both take it inside system calls, which run with preemption
    /// disabled, so a retry loop there keeps its CPU from the holder that has
    /// to release the gate. A taker that finds the gate held sleeps on
    /// `binding_waiters` until the release wakes it. The gate is tried again
    /// under the queue's lock before the sleep is published, so a release
    /// between the two attempts still wakes this taker. Only a fatal signal
    /// ends the wait early (EINTR). An uncontended take uses no wait queue, as
    /// boot-time image loads require.
    fn take_binding_gate(&self, exclusive: bool) -> Result<MapBindingGate<'_>, i32> {
        let shared = &*self.state;
        let try_hold = || {
            if exclusive {
                shared.binding_gate.try_write().map(GateHold::Exclusive)
            } else {
                shared.binding_gate.try_read().map(GateHold::Shared)
            }
        };
        let mut held = try_hold();
        while held.is_none() {
            let outcome = shared.binding_waiters.prepare_to_wait_checked(
                ThreadState::BlockedOnIO,
                None,
                || {
                    held = try_hold();
                    held.is_none()
                },
            );
            let waited =
                crate::syscall::blocking_io::wait_prepared_killable(&shared.binding_waiters, outcome);
            if held.is_none() {
                waited?;
            }
        }
        Ok(MapBindingGate { held, binding_waiters: &shared.binding_waiters })
    }

    /// Exec retains a per-inode transfer lease through its image copy. A shared
    /// binding with write authority can fault or gain PROT_WRITE without that
    /// lease, so even a clean/read-only binding must suppress set-ID identity.
    pub(crate) fn may_change_exec_image(&self) -> bool {
        let inner = self.state.inner.lock();
        inner.bindings.iter().any(|rec| rec.shared && rec.may_write)
            || inner.pages.entries.iter().any(|(_, page)| page.dirty)
    }

    /// Write access to this file, for an open with write access or a
    /// truncation: counted in `writers` until the returned `WriteOpen` drops,
    /// or refused with ETXTBSY while the file is a running image (10.3).
    /// Nonblocking; PROCESS_MANAGER may be held.
    pub(crate) fn open_writer(&self) -> Result<WriteOpen, Errno> {
        let mut inner = self.state.inner.lock();
        if inner.deny_write() != 0 {
            drop(inner);
            ETXTBSY_REFUSALS.fetch_add(1, Ordering::Relaxed);
            return Err(Errno(crate::syscall::errno::ETXTBSY));
        }
        inner.write_opens += 1;
        drop(inner);
        Ok(WriteOpen(self.clone()))
    }

    /// mmap's refusal of a shared mapping with write authority of a running
    /// image (`TEXT_BUSY`), made before it replaces anything. Under the
    /// binding gate the answer holds until `bind`: `deny_write` rises from 0
    /// only while an exec holds the gate as its writer (`fs/vfs/exec.rs`).
    pub(crate) fn refuse_text_busy(&self, shared: bool, may_write: bool) -> Result<(), &'static str> {
        self.state.inner.lock().refuse_text_busy(shared, may_write)
    }

    /// Bindings that can store into this file without another fault.
    pub(crate) fn writable_shared(&self) -> usize {
        self.state.inner.lock().writable_shared
    }

    pub(crate) fn has_dirty(&self) -> bool {
        self.state.dirty.load(Ordering::Acquire)
    }

    pub(crate) fn request_writeback(&self) {
        if self.has_dirty() {
            self.requeue_writeback();
            self.state.filesystem.request_eviction();
        }
    }

    /// Record a retry when the caller already owns the worker's next wake.
    fn requeue_writeback(&self) {
        self.state.writeback_requests.fetch_add(1, Ordering::AcqRel);
        self.state.writeback_pending.store(true, Ordering::Release);
    }

    pub(crate) fn writeback_pending(&self) -> bool {
        self.state.writeback_pending.load(Ordering::Acquire)
    }

    /// Overlay under the filesystem guard, which prevents cache removal and
    /// disk transitions. The map lock serializes fault insertion and lookup.
    pub(crate) fn overlay(&self, offset: u64, bytes: &mut [u8]) -> Result<(), &'static str> {
        if bytes.is_empty() || !self.state.resident.load(Ordering::Acquire) {
            return Ok(());
        }
        let end = offset + bytes.len() as u64;
        let inner = self.state.inner.lock();
        if !inner
            .poisoned
            .range(offset / PAGE_SIZE, pages(end))
            .is_empty()
        {
            return Err("Unknown mapped file bytes");
        }
        for (index, page) in inner.pages.range(offset / PAGE_SIZE, pages(end)) {
            let start = offset.max(index * PAGE_SIZE);
            let stop = end.min((index + 1) * PAGE_SIZE);
            // SAFETY: the filesystem guard pins the frame; both slices are in bounds.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    page.ptr().add((start % PAGE_SIZE) as usize),
                    bytes.as_mut_ptr().add((start - offset) as usize),
                    (stop - start) as usize,
                );
            }
        }
        Ok(())
    }

    /// Write one bounded snapshot. The caller flushes the completed traversal
    /// before clearing dirty custody. No PTEs are changed here.
    pub(crate) fn writeback(
        &self,
        handle: &VNode,
        first: u64,
        last: u64,
        limit: usize,
        bytes: &mut [u8],
    ) -> Result<(Option<u64>, Option<u64>), Errno> {
        let limit = limit
            .min(WRITEBACK_PAGES)
            .min(bytes.len() / PAGE_SIZE as usize);
        let result = self.writeback_snapshot(handle, first, last, limit, bytes);
        if result.is_err() {
            self.request_writeback();
        }
        result
    }

    fn writeback_snapshot(
        &self,
        handle: &VNode,
        first: u64,
        last: u64,
        limit: usize,
        bytes: &mut [u8],
    ) -> Result<(Option<u64>, Option<u64>), Errno> {
        let file = handle.filesystem.mapping_io(handle)?;
        let (snapshot, writable) = {
            let mut inner = self.state.inner.lock();
            let writable = inner.writable_shared;
            let low = inner.pages.lower_bound(first);
            let high = inner.pages.lower_bound(last).max(low);
            let pages = &mut inner.pages.entries[low..high];
            let count = pages.iter().filter(|(_, page)| page.dirty).take(limit).count();
            let mut snapshot = Vec::new();
            snapshot
                .try_reserve(count)
                .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
            for (index, page) in pages.iter_mut().filter(|(_, page)| page.dirty).take(limit) {
                let staged = page.written
                    .filter(|receipt| writable == 0 && receipt.version == page.gen)
                    .and_then(|receipt| receipt.generation);
                if staged.is_none() {
                    page.written = None;
                }
                snapshot.push(WritebackPage { index: *index, frame: page.frame, version: page.gen, staged });
            }
            (snapshot, writable)
        };
        let size = file.size();
        let mut latest = None;
        let mut cursor = 0;
        while cursor < snapshot.len() {
            let start = cursor;
            cursor += 1;
            if let Some(staged) = snapshot[start].staged {
                // Retrying completion must not stage an identical snapshot
                // into a later generation.
                latest = latest.max(Some(staged));
                continue;
            }
            while cursor < snapshot.len()
                && snapshot[cursor].index == snapshot[cursor - 1].index + 1
                && snapshot[cursor].staged.is_none()
            {
                cursor += 1;
            }
            let run = &snapshot[start..cursor];
            let offset = run[0].index * PAGE_SIZE;
            let length = (run.len() * PAGE_SIZE as usize).min(size.saturating_sub(offset) as usize);
            let generation = if length == 0 {
                None
            } else {
                let inner = self.state.inner.lock();
                for (slot, page) in run.iter().enumerate() {
                    let at = slot * PAGE_SIZE as usize;
                    if at >= length {
                        break;
                    }
                    let ptr = (super::physical_memory_offset().as_u64()
                        + page.frame.start_address().as_u64()) as *const u8;
                    // SAFETY: the map lock pins the snapshot frames during the copy.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            ptr,
                            bytes.as_mut_ptr().add(at),
                            (PAGE_SIZE as usize).min(length - at),
                        );
                    }
                }
                drop(inner);
                handle.filesystem.writeback_pages(handle, run[0].index, &bytes[..length], file.as_ref())?;
                file.staged_writeback_generation()
            };
            latest = latest.max(generation);
            let mut inner = self.state.inner.lock();
            if writable == 0 && inner.writable_shared == 0 {
                for snapshot in run {
                    if let Some(page) = inner.pages.get_mut(snapshot.index) {
                        if page.frame == snapshot.frame && page.gen == snapshot.version {
                            page.written = Some(WritebackReceipt { version: snapshot.version, generation });
                        }
                    }
                }
            }
        }
        Ok((snapshot.last().map(|page| page.index + 1), latest))
    }

    /// Under the filesystem's mount guard: copy the resident pages from page
    /// `first` over `bytes`, the writeback's private copy. A write that
    /// completed after the snapshot copied its bytes into these pages under
    /// that guard (`commit_write`), so an edit attempt that copies here
    /// before it changes file pages stages bytes at least as new as the
    /// file's. A page no longer resident keeps the snapshot's bytes.
    pub(crate) fn refresh_writeback(&self, first: u64, bytes: &mut [u8]) {
        let inner = self.state.inner.lock();
        for (slot, chunk) in bytes.chunks_mut(PAGE_SIZE as usize).enumerate() {
            let Some(page) = inner.pages.get(first + slot as u64) else { continue; };
            let ptr = (super::physical_memory_offset().as_u64()
                + page.frame.start_address().as_u64()) as *const u8;
            // SAFETY: the map lock pins the cache frame during the copy.
            unsafe {
                core::ptr::copy_nonoverlapping(ptr, chunk.as_mut_ptr(), chunk.len());
            }
        }
    }

    /// Called under the mount guard after a successful barrier or an epoch
    /// check establishing that this snapshot already matches durable bytes.
    /// A new write fault changes gen. Shared writable mappings retain dirty
    /// custody because stores can continue without another fault.
    pub(crate) fn complete_writeback(&self, first: u64, last: u64) {
        self.complete_writeback_through(first, last, u64::MAX);
    }

    /// Return whether a current snapshot still needs its generation installed.
    pub(crate) fn complete_writeback_through(&self, first: u64, last: u64, installed: u64) -> bool {
        let mut inner = self.state.inner.lock();
        let mut deferred = false;
        if inner.writable_shared == 0 {
            let low = inner.pages.lower_bound(first);
            let high = inner.pages.lower_bound(last).max(low);
            for (_, page) in &mut inner.pages.entries[low..high] {
                if let Some(receipt) = page.written.filter(|receipt| receipt.version == page.gen && page.dirty) {
                    if receipt.generation.is_some_and(|generation| generation > installed) {
                        deferred = true;
                    } else {
                        page.dirty = false;
                        page.written = None;
                    }
                }
            }
        }
        if deferred {
            inner.writeback_cursor = inner.writeback_cursor.min(first);
            self.requeue_writeback();
        }
        self.refresh(&inner);
        deferred
    }

    /// The service processes at most the remaining page budget and resumes
    /// after its snapshot, even when a live writer keeps those pages dirty.
    /// A request that arrives mid-traversal may concern pages already
    /// passed, so the traversal that ends under it is followed by a full one.
    pub(crate) fn service_writeback(
        &self,
        handle: &VNode,
        budget: &mut usize,
    ) -> Result<bool, &'static str> {
        self.service_writeback_with(handle, budget, |first, end, _| {
            // The transfer serializes its durable-epoch check with writes; an
            // identical durable snapshot need not flush another inode.
            let file = handle.filesystem.mapping_io(handle)?;
            if file.needs_flush() {
                file.sync(first, end)?;
            } else {
                self.complete_writeback(first, end);
            }
            Ok(())
        }).map_err(|_| "Failed mapped service writeback")
    }

    /// Transactional commit workers publish their own generation here rather
    /// than waiting on a transfer barrier serviced by that same worker.
    pub(crate) fn service_writeback_with(
        &self,
        handle: &VNode,
        budget: &mut usize,
        sync: impl FnOnce(u64, u64, Option<u64>) -> Result<(), Errno>,
    ) -> Result<bool, Errno> {
        if !self.writeback_pending() || self.state.syncers.load(Ordering::Acquire) != 0 {
            return Ok(false);
        }
        if *budget == 0 {
            return Ok(true);
        }
        let request = self.state.writeback_requests.load(Ordering::Acquire);
        let (first, count) = {
            let mut inner = self.state.inner.lock();
            let first = inner.writeback_cursor;
            if first == 0 {
                inner.writeback_epoch = request;
            }
            let count = inner
                .pages
                .range(first, u64::MAX)
                .iter()
                .filter(|(_, page)| page.dirty)
                .take(*budget)
                .count();
            (first, count)
        };
        let mut bytes = writeback_buffer().map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
        let (next, generation) = self.writeback(handle, first, u64::MAX, *budget, &mut bytes)?;
        if let Some(end) = next {
            sync(first, end, generation)?;
        }
        *budget -= count;
        let mut inner = self.state.inner.lock();
        let next = next.unwrap_or(u64::MAX);
        let more = inner
            .pages
            .range(next, u64::MAX)
            .iter()
            .any(|(_, page)| page.dirty);
        inner.writeback_cursor = if more { next } else { 0 };
        let epoch = inner.writeback_epoch;
        drop(inner);
        self.state.writeback_pending.store(more, Ordering::Release);
        // Publish idle before checking the request generation. A request on
        // either side of this check either changes the generation or sets the
        // flag after it; neither wake can be lost.
        if self.state.writeback_requests.load(Ordering::Acquire) != epoch {
            self.state.writeback_pending.store(true, Ordering::Release);
            return Ok(true);
        }
        Ok(more)
    }

    /// The caller observed `size` under the filesystem guard. While neither a
    /// binding nor a population about to publish one exists, the cache is
    /// unmapped, so a size this state did not see only discards cached pages.
    pub(crate) fn resync_unbound(&self, size: u64) {
        let stale = {
            let mut inner = self.state.inner.lock();
            if inner.mapped_size == size
                || !inner.bindings.is_empty()
                || !inner.populating.is_empty()
                || inner.pages.entries.iter().any(|(_, page)| page.dirty)
            {
                return;
            }
            inner.mapped_size = size;
            self.state.resident.store(false, Ordering::Release);
            inner.poisoned = PageVec::new();
            inner.holes = PageVec::new();
            core::mem::replace(&mut inner.pages, PageVec::new())
        };
        drop(stale);
    }

    /// mmap failed after `populate`: pages it read, and Holes a growth
    /// recorded for its claim, that no binding covers are left for the
    /// filesystem service to retire.
    pub(crate) fn abandon_population(&self) {
        let unbound = {
            let inner = self.state.inner.lock();
            let unbound = inner.pages.keys().chain(inner.holes.keys())
                .any(|index| !inner.bound(index));
            unbound
        };
        if unbound {
            self.state.eviction_pending.store(true, Ordering::Release);
            self.state.filesystem.request_eviction();
        }
    }

    pub(crate) fn eviction_pending(&self) -> bool {
        self.state.eviction_pending.load(Ordering::Acquire)
    }

    /// An unlinked inode with no external handle has no reader or writer left.
    /// Retire its cache independently of disk detachment, including dirty pages
    /// whose contents no observer can recover. The caller holds the mount write
    /// guard and has established that the orphan has no external handles.
    pub(crate) fn discard_unobserved(&self, budget: &mut usize) -> bool {
        let mut inner = self.state.inner.lock();
        if !inner.bindings.is_empty() { return true; }
        let count = inner.pages.len().min(*budget);
        let keep = inner.pages.len() - count;
        inner.pages.entries.truncate(keep);
        *budget -= count;
        if inner.pages.is_empty() {
            inner.poisoned = PageVec::new();
            inner.holes = PageVec::new();
        }
        self.refresh(&inner);
        !inner.pages.is_empty()
    }

    /// Retire cache pages no binding covers. The filesystem write guard
    /// excludes the mutation hooks. Population reads and publishes without
    /// that guard, so a page a population still has to bind counts as bound
    /// here; its eviction stays pending until the population ends.
    pub(crate) fn evict(&self, budget: &mut usize) -> bool {
        let mut inner = self.state.inner.lock();
        let MapInner {
            pages,
            holes,
            poisoned,
            bindings,
            populating,
            ..
        } = &mut *inner;
        let unmapped = |index: u64| !bindings.iter().any(|rec| rec.covers(index));
        let unbound = |index: u64| {
            unmapped(index)
                && !populating
                    .iter()
                    .any(|claim| claim.first <= index && index < claim.last)
        };
        poisoned.retain(|index| !unbound(index));
        holes.retain(|index| !unbound(index));
        // Retired frames are released in place: the frame allocator follows
        // the map lock in the lock order.
        pages.entries.retain(|(index, page)| {
            if *budget == 0 || !unbound(*index) || page.dirty {
                return true;
            }
            *budget -= 1;
            false
        });
        let more = pages
            .entries
            .iter()
            .any(|(index, page)| unbound(*index) && !page.dirty);
        self.state.resident
            .store(!pages.is_empty() || !poisoned.is_empty(), Ordering::Release);
        // Dirty unbound pages still owe eviction after writeback. Preserve
        // that request even when this pass has no clean page left to retire;
        // writeback owns rescheduling until those pages become clean. Pages
        // and Holes only a population holds stay pending; its drop requests
        // the pass.
        let pending = pages.entries.iter().any(|(index, _)| unmapped(*index))
            || holes.keys().any(|index| unmapped(index));
        self.state.eviction_pending.store(pending, Ordering::Release);
        more
    }

    /// Before a write of `len` bytes at `offset`, while the disk is
    /// unchanged: put cleared frames in the cache for the bound or claimed
    /// Holes and pages past EOF that the write reaches, so `commit_write`
    /// only copies bytes; reserve the Hole room the EOF transition needs for
    /// the pages the write's extension makes valid; and reserve the poison
    /// room `invalidate` needs if the write fails. A Hole's file bytes read
    /// as 00 (see the module invariant), so its cleared frame is already
    /// correct; past EOF no fault maps it.
    ///
    /// It also marks the populations' claims on the write's pages
    /// (`mark_populating`): a population that merges a Hole for one of them
    /// after this point would hold no frame for `commit_write` to copy
    /// into, and `commit_write`'s own mark would come after that merge.
    /// The marked population fills those pages again, under the
    /// filesystem's exclusion for BreenFS, so after the write.
    pub(crate) fn prepare_write(&self, offset: u64, len: usize) -> Result<(), &'static str> {
        let end = offset.checked_add(len as u64).ok_or("File too large")?;
        let (first, last) = (offset / PAGE_SIZE, pages(end));
        let mut prepared: Vec<(u64, CachePage)> = Vec::new();
        loop {
            let mut inner = self.state.inner.lock();
            if inner.bindings.is_empty() && inner.populating.is_empty() {
                return Ok(());
            }
            inner.mark_populating(first, last);
            inner.reserve_poison(first, last)?;
            let valid = pages(inner.mapped_size);
            if last > valid {
                inner.reserve_holes(valid, last)?;
            }
            let wanted = inner.unbacked(first, last, |_| {});
            if wanted == 0 {
                return Ok(());
            }
            if prepared.len() >= wanted {
                inner.pages.try_reserve(wanted)?;
                // Faults may have given Holes frames while the lock was
                // released, so the frames left over are released.
                let mut filled = 0;
                inner.unbacked(first, last, |index| {
                    if let Some(slot) = prepared.get_mut(filled) {
                        slot.0 = index;
                        filled += 1;
                    }
                });
                prepared.truncate(filled);
                for (index, _) in &prepared {
                    inner.holes.remove(*index);
                }
                inner.pages.merge_reserved(prepared);
                self.state.resident.store(
                    !inner.pages.is_empty() || !inner.poisoned.is_empty(),
                    Ordering::Release,
                );
                return Ok(());
            }
            // Frames are allocated without the lock. A population may claim
            // more of the range meanwhile (it needs no filesystem guard), so
            // the count is taken again under the lock before the frames go in.
            drop(inner);
            prepared
                .try_reserve(wanted - prepared.len())
                .map_err(|_| "Out of memory for file mapping")?;
            while prepared.len() < wanted {
                prepared.push((0, CachePage::allocate()?));
            }
        }
    }

    /// The file's bytes may have changed anywhere without a mutation of this
    /// mount (an observer mount adopted a newer generation): mark each
    /// population's claim on the file whole, so it fills its pages again
    /// from the new view (docs/plans/e3-page-cache.md 6.1a). Does not
    /// allocate.
    ///
    /// Population fills no known Hole, so the Holes that no binding covers
    /// and no claim holds, recorded from the old view, are dropped too: a
    /// later population fills those pages from the new view. A bound or
    /// claimed Hole stays, as a bound resident page does, until E3-6 drops
    /// an observer's clean pages on adoption (4.2).
    pub(crate) fn mark_populations(&self) {
        let mut inner = self.state.inner.lock();
        inner.mark_populating(0, u64::MAX);
        let MapInner { holes, bindings, populating, .. } = &mut *inner;
        holes.retain(|index| {
            bindings.iter().any(|rec| rec.covers(index))
                || populating.iter().any(|claim| claim.first <= index && index < claim.last)
        });
    }

    /// After a successful write of `bytes` at `offset`: the cache takes the
    /// written bytes, so the bindings that map a cache page see them.
    /// Copies into pages already in the cache, drops the Hole entries the
    /// write reached (`prepare_write` gave the bound ones frames), and marks
    /// populations' claims on the others; does not allocate.
    pub(crate) fn commit_write(&self, offset: u64, bytes: &[u8]) {
        let end = offset + bytes.len() as u64;
        #[cfg(test)]
        fill_window::committing(offset / PAGE_SIZE);
        let mut inner = self.state.inner.lock();
        inner.mark_populating(offset / PAGE_SIZE, pages(end));
        inner.drop_holes(offset / PAGE_SIZE, pages(end));
        let low = inner.pages.lower_bound(offset / PAGE_SIZE);
        let high = inner.pages.lower_bound(pages(end)).max(low);
        for (_, page) in &mut inner.pages.entries[low..high] {
            page.icache_clean = false;
        }
        for (index, page) in inner.pages.range(offset / PAGE_SIZE, pages(end)) {
            let start = offset.max(index * PAGE_SIZE);
            let stop = end.min((index + 1) * PAGE_SIZE);
            // SAFETY: the cache holds the frame; the range lies within the
            // page and within `bytes`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    bytes.as_ptr().add((start - offset) as usize),
                    page.ptr().add((start % PAGE_SIZE) as usize),
                    (stop - start) as usize,
                );
            }
            inner.sync_if_executable(*index);
        }
    }

    /// Before a resize from `before` to `length`: reserve the poison room
    /// `invalidate` needs for the boundary page if the resize fails, and for
    /// a growth the Hole room the EOF transition needs.
    pub(crate) fn prepare_resize(&self, before: u64, length: u64) -> Result<(), &'static str> {
        let boundary = before.min(length);
        let mut inner = self.state.inner.lock();
        inner.reserve_poison(boundary / PAGE_SIZE, pages(boundary.saturating_add(1)))?;
        if length > before {
            inner.reserve_holes(pages(before), pages(length))?;
        }
        Ok(())
    }

    /// A mutation failed after it may have changed the bytes of `[offset,
    /// offset + len)`. Poison and revoke clean pages whose disk bytes are
    /// unknown. Dirty pages hold mapping stores in custody and remain mapped
    /// for retry. Private copies stay. Uses reserved room; allocates nothing.
    pub(crate) fn invalidate(&self, offset: u64, len: u64) {
        let first = offset / PAGE_SIZE;
        let last = pages(offset.saturating_add(len));
        let cached = {
            let mut inner = self.state.inner.lock();
            // Dirty cache pages are authoritative even if the disk mutation
            // failed; poison only pages that lack dirty custody. A Hole's
            // bytes are unknown now too: it is poisoned like any clean page.
            inner.poison(first, last);
            inner.drop_holes(first, last);
            inner.mark_populating(first, last);
            self.state.resident.store(
                !inner.pages.is_empty() || !inner.poisoned.is_empty(),
                Ordering::Release,
            );
            !inner.pages.range(first, last).is_empty()
        };
        if cached {
            self.revoke(first, last, true);
            let mut inner = self.state.inner.lock();
            inner
                .pages
                .entries
                .retain(|(index, page)| *index < first || *index >= last || page.dirty);
            self.refresh(&inner);
        }
    }

    /// Bring the cache to `size`, the EOF the filesystem published, on success or
    /// failure of the mutation. Growth moves the EOF and records the bound
    /// pages it makes valid as Holes, in the room `prepare_write` or
    /// `prepare_resize` reserved, so a fault gives each a zero frame. A shrink
    /// drops the cache, Holes, poison and parked copies past the new EOF, in
    /// place, and removes every entry there. Allocates nothing when prepared.
    /// claim-lint:ok: kernel/src/memory/file_map.rs transition retains the reserved-capacity PageVec and revocation algorithm.
    pub(crate) fn transition(&self, size: u64) {
        let old = {
            let mut inner = self.state.inner.lock();
            let old = inner.mapped_size;
            if size == old {
                return;
            }
            inner.mapped_size = size;
            let boundary = old.min(size);
            if boundary % PAGE_SIZE != 0 {
                if let Some(page) = inner.pages.get_mut(boundary / PAGE_SIZE) {
                    page.zero_from(boundary % PAGE_SIZE);
                    page.icache_clean = false;
                }
                inner.sync_if_executable(boundary / PAGE_SIZE);
            }
            if size > old {
                inner.add_holes(pages(old), pages(size));
                return;
            }
            // A population's copy of the boundary page or a page past the new
            // EOF holds bytes the file no longer has.
            inner.mark_populating(boundary / PAGE_SIZE, u64::MAX);
            let keep = pages(size);
            for rec in inner.bindings.iter_mut() {
                let cut = rec.parked.partition_point(|(index, _)| *index < keep);
                rec.parked.truncate(cut);
            }
            // Entries hold their own frame references, so the cache's may go
            // first. Bytes past EOF read as zero once the file grows again.
            inner.pages.truncate_from(keep);
            inner.holes.truncate_from(keep);
            inner.poisoned.truncate_from(keep);
            self.refresh(&inner);
            old
        };
        self.revoke(pages(size), pages(old), false);
    }

    /// Re-read poisoned pages that a binding covers and that lie within EOF.
    /// Runs under the filesystem write guard, after a mutation. A page that
    /// still cannot be read, or for which no memory is left, stays poisoned
    /// and faults on it raise SIGBUS.
    pub(crate) fn repair(&self, fs: &impl MappingRead, ino: u64) {
        {
            let mut inner = self.state.inner.lock();
            if inner.poisoned.is_empty() {
                return;
            }
            let MapInner {
                poisoned, bindings, ..
            } = &mut *inner;
            poisoned.retain(|index| bindings.iter().any(|rec| rec.covers(index)));
            if poisoned.is_empty() {
                return;
            }
        }
        let mut cursor = 0;
        loop {
            let next = {
                let inner = self.state.inner.lock();
                let valid = pages(inner.mapped_size);
                inner
                    .poisoned
                    .range(cursor, valid)
                    .first()
                    .map(|(index, _)| *index)
            };
            let Some(index) = next else {
                return;
            };
            cursor = index + 1;
            let Ok(page) = CachePage::allocate() else {
                return;
            };
            let Ok(bytes) = fs.read_mapping_page(ino, index * PAGE_SIZE, PAGE_SIZE as usize)
            else {
                continue;
            };
            // SAFETY: a fresh cache frame; `bytes` is at most one page.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), page.ptr(), bytes.len()) };
            let mut inner = self.state.inner.lock();
            if inner.poisoned.contains(index)
                && !inner.pages.contains(index)
                && inner.pages.try_insert(index, page).is_ok()
            {
                self.state.resident.store(true, Ordering::Release);
                inner.poisoned.remove(index);
            }
        }
    }

    /// Remove the entries for file pages `[first, last)` in every binding
    /// whose address space is live. With `aliases`, only entries that map
    /// the cache page at their index. Bindings are visited in id order, one
    /// at a time: a PROCESS_MANAGER section revokes at most `REVOKE_WINDOW`
    /// pages of one binding and passes over at most `REVOKE_WINDOW` bindings
    /// that miss the range. A binding created between sections has a larger
    /// id than the cursor, so a later section covers it. Allocates nothing.
    fn revoke(&self, first: u64, last: u64, aliases: bool) {
        // The next section resumes at binding `id`, file page `resume`.
        let (mut id, mut resume) = (0u64, first);
        loop {
            let mut guard = crate::process::manager();
            let Some(manager) = guard.as_mut() else {
                return;
            };
            let inner = self.state.inner.lock();
            let mut slot = inner.bindings.partition_point(|rec| rec.id < id);
            let mut passed = 0;
            let (rec, low, high) = loop {
                let Some(rec) = inner.bindings.get(slot) else {
                    return;
                };
                let from = if rec.id == id { resume } else { first };
                let (low, high) = (from.max(rec.pgoff), last.min(rec.pgoff + rec.pages));
                if low < high {
                    break (rec, low, high);
                }
                slot += 1;
                passed += 1;
                if passed == REVOKE_WINDOW {
                    break (rec, high, high);
                }
            };
            let stop = high.min(low + REVOKE_WINDOW);
            if low < stop {
                // A fork copying the binding's address space keeps it
                // unchanged until it is done (`fork_copy`): wait for the copy
                // with both locks released, then run this section again.
                let copied_root = live_table(manager, rec)
                    .map(|pt| pt.level_4_frame().start_address().as_u64())
                    .filter(|&root| super::fork_copy::copying(root));
                if let Some(root) = copied_root {
                    drop(inner);
                    drop(guard);
                    super::fork_copy::wait(root);
                    continue;
                }
                // A binding with no live table may be a fork's child, copied
                // but not yet published: wait, with both locks released, for
                // the fork to publish or abandon it, then run this section
                // again, so a child that appears keeps no revoked page.
                if live_table(manager, rec).is_none() && super::fork_copy::forming(rec.space) {
                    let space = rec.space;
                    drop(inner);
                    drop(guard);
                    while super::fork_copy::forming(space) {
                        core::hint::spin_loop();
                    }
                    continue;
                }
                if let Some(pt) = live_table(manager, rec) {
                    let end = rec.page(stop - 1).start_address().as_u64() + PAGE_SIZE;
                    let mut from = rec.page(low).start_address().as_u64();
                    let mut leaves = super::process_memory::LeafBatch::new();
                    while let Some(page) = pt.next_mapped_page(from, end) {
                        from = page.start_address().as_u64() + PAGE_SIZE;
                        if aliases {
                            let index = rec.index(page.start_address().as_u64());
                            if inner.pages.get(index).is_some_and(|page| page.dirty) {
                                continue;
                            }
                            let mapped = pt.get_page_info(page).map(|(frame, _)| frame);
                            let cached = inner.pages.get(index).map(|page| page.frame);
                            if mapped.is_none() || cached != mapped {
                                continue;
                            }
                        }
                        revoke_entry(pt, page, &mut leaves);
                    }
                }
            }
            if stop < high {
                (id, resume) = (rec.id, stop);
            } else {
                (id, resume) = (rec.id + 1, first);
            }
        }
    }
}

/// The table a binding maps into, if it is still its process's live table.
/// A binding whose process exec'd or exited no longer matches: nothing runs
/// in its old table, and the table holds its own frame references.
fn live_table<'a>(
    manager: &'a mut ProcessManager,
    rec: &BindingRec,
) -> Option<&'a mut ProcessPageTable> {
    manager
        .get_process_mut(rec.pid)?
        .page_table
        .as_deref_mut()
        .filter(|pt| pt.address_space() == rec.space)
}

/// Remove one entry. Returns false when its descriptor and custody record
/// disagreed. Valid leaves join the caller's batch; an inconsistent descriptor
/// is cleared and flushed immediately by `revoke_page`.
fn revoke_entry(
    pt: &mut ProcessPageTable,
    page: Page<Size4KiB>,
    leaves: &mut super::process_memory::LeafBatch,
) -> bool {
    match pt.revoke_page(page) {
        Ok(Revoked::Absent) => true,
        Ok(Revoked::Leaf(leaf)) => {
            leaves.push(leaf);
            true
        }
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// mmap, munmap, mprotect, fork
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapError {
    NoMemory,
    /// The backend refused the transfer or a read, with its errno; a read
    /// shorter than the size it was sampled against is EIO.
    Io(Errno),
}

impl MapError {
    /// The errno mmap reports for this population failure.
    pub(crate) fn errno(self) -> i32 {
        use crate::syscall::errno::ENOMEM;
        match self {
            MapError::NoMemory => ENOMEM,
            MapError::Io(errno) => errno.0,
        }
    }
}

/// A population's claim on the pages it populates. Until it is dropped,
/// after mmap or exec has published the binding or given up, eviction keeps
/// the claimed pages: the binding is published later, and a fault on a bound
/// page the cache lacks is SIGBUS (`MapInner::fault_frame`).
pub(crate) struct PageClaim {
    map: MapState,
    id: u64,
}

impl Drop for PageClaim {
    fn drop(&mut self) {
        let filling = {
            let mut inner = self.map.state.inner.lock();
            inner
                .populating
                .iter()
                .position(|claim| claim.id == self.id)
                .is_some_and(|slot| inner.populating.swap_remove(slot).filling)
        };
        // A window's claim ends with a wake: its pages are published or
        // Absent now, and a demand waiting on them rechecks (9.2a).
        if filling {
            wake_window_waiters();
        }
        // An eviction deferred for these pages may proceed now.
        if self.map.eviction_pending() {
            self.map.state.filesystem.request_eviction();
        }
    }
}

/// One page's outcome in a fill (docs/plans/e3-page-cache.md 6.1). A page
/// the backend did not reach is `Error(EIO)`: no outcome reads as success
/// unless the backend gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillPage {
    /// The frame holds the file's verified bytes, then 00 past EOF.
    Data,
    /// No extent covers the page, and it is below EOF: its bytes are 00.
    Hole,
    Error(Errno),
}

/// The frame-vector type of docs/plans/e1-kernel-memory.md section 8: an
/// ordered list of leased frames, each with the byte range of it in use.
/// E3-4 builds it over the page cache's frame leases (`CachePage`); E4's
/// vectored requests serve it from the same frames.
pub struct FrameVec {
    segments: Vec<FrameSegment>,
}

struct FrameSegment {
    page: CachePage,
    offset: usize,
    len: usize,
}

impl FrameVec {
    /// `count` fresh cleared frames, each used whole; a failed allocation
    /// frees the ones already taken.
    fn whole_pages(count: usize) -> Result<Self, &'static str> {
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(count)
            .map_err(|_| "Out of memory for file mapping")?;
        for _ in 0..count {
            let page = CachePage::allocate()?;
            segments.push(FrameSegment { page, offset: 0, len: PAGE_SIZE as usize });
        }
        Ok(Self { segments })
    }

    fn len(&self) -> usize {
        self.segments.len()
    }

    /// The bytes of segment `n`.
    fn bytes_mut(&mut self, n: usize) -> &mut [u8] {
        let segment = &self.segments[n];
        // SAFETY: the segment's frame is leased to this vector, which is
        // reached only through `&mut self`; `offset + len` is within the page.
        unsafe {
            core::slice::from_raw_parts_mut(segment.page.ptr().add(segment.offset), segment.len)
        }
    }
}

/// The frames of consecutive file pages from `first` that a population
/// claimed, handed to `FileSystem::fill`, and each page's outcome
/// (docs/plans/e3-page-cache.md 6.1). `new` clears each frame.
pub struct FillBatch {
    first: u64,
    size: u64,
    frames: FrameVec,
    outcomes: Vec<Option<FillPage>>,
}

impl FillBatch {
    /// Cleared frames for pages `[first, first + count)` of a file whose
    /// mapped size, as the cache sampled it, is `size`.
    pub fn new(first: u64, size: u64, count: usize) -> Result<Self, &'static str> {
        let mut outcomes = Vec::new();
        outcomes
            .try_reserve_exact(count)
            .map_err(|_| "Out of memory for file mapping")?;
        outcomes.resize(count, None);
        Ok(Self { first, size, frames: FrameVec::whole_pages(count)?, outcomes })
    }

    /// The file page of the batch's first frame.
    pub fn first(&self) -> u64 {
        self.first
    }

    /// The number of pages.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// The file size the cache clipped the batch at.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The frame of page `n` of the batch, for a backend that reads into it
    /// in place. Its outcome is the backend's to `report`.
    pub fn page_mut(&mut self, n: usize) -> &mut [u8] {
        self.frames.bytes_mut(n)
    }

    /// Copy `bytes` into page `n` of the batch at `offset`.
    pub fn copy_in(&mut self, n: usize, offset: usize, bytes: &[u8]) {
        #[cfg(test)]
        fill_window::copying(self.first + n as u64);
        self.frames.bytes_mut(n)[offset..offset + bytes.len()].copy_from_slice(bytes);
    }

    /// Record `outcome` for page `n`. A page whose bytes came from several
    /// places keeps the strongest outcome told: an error over data, and data
    /// over a hole, so a page that is part hole and part data is `Data`.
    pub fn report(&mut self, n: usize, outcome: FillPage) {
        let slot = &mut self.outcomes[n];
        *slot = Some(match (*slot, outcome) {
            (Some(FillPage::Error(errno)), _) => FillPage::Error(errno),
            (Some(FillPage::Data), FillPage::Hole) => FillPage::Data,
            (_, outcome) => outcome,
        });
    }

    /// Forget the pages' outcomes, for a backend that fills the batch again
    /// from the start (BreenFS's no-wait passes): each page reads as
    /// `Error(EIO)` until reported again.
    pub fn forget_outcomes(&mut self) {
        self.outcomes.fill(None);
    }

    /// Page `n`'s outcome; `Error(EIO)` while the backend has not reported it.
    pub fn outcome(&self, n: usize) -> FillPage {
        self.outcomes[n].unwrap_or(FillPage::Error(Errno(crate::syscall::errno::EIO)))
    }

    /// Each page's index, frame and outcome, in order.
    fn into_pages(self) -> impl Iterator<Item = (u64, CachePage, FillPage)> {
        let first = self.first;
        let unreached = FillPage::Error(Errno(crate::syscall::errno::EIO));
        self.frames.segments.into_iter().zip(self.outcomes).enumerate().map(move |(n, (segment, outcome))| {
            (first + n as u64, segment.page, outcome.unwrap_or(unreached))
        })
    }
}

/// `FileSystem::fill` for a backend with no fill of its own
/// (`CachePolicy::MappedOnly`, docs/plans/e3-page-cache.md 6.5): read the
/// pages through the transfer `file`, at most one block-layer request
/// (`RUN_BYTES`) per call, as population read them before E3-4. A page
/// whose bytes the read did not reach, below the size the cache sampled,
/// is `Error(EIO)` rather than 00 bytes.
pub fn fill_by_reads(file: &dyn MappingIo, pages: &mut FillBatch) -> Result<(), Errno> {
    const PAGE: usize = PAGE_SIZE as usize;
    const RUN_PAGES: usize = crate::block::cache::RUN_BYTES / PAGE;
    let no_memory = || Errno(crate::syscall::errno::ENOMEM);
    let mut staging: Vec<u8> = Vec::new();
    let mut n = 0;
    while n < pages.len() {
        let count = (pages.len() - n).min(RUN_PAGES);
        let first = pages.first() + n as u64;
        let offset = first.checked_mul(PAGE_SIZE).ok_or(Errno(crate::syscall::errno::EINVAL))?;
        let length = if count == 1 {
            file.read_into(offset, pages.page_mut(n))?
        } else {
            let bytes = count * PAGE;
            if staging.len() < bytes {
                staging.try_reserve_exact(bytes - staging.len()).map_err(|_| no_memory())?;
                staging.resize(bytes, 0);
            }
            let length = file.read_into(offset, &mut staging[..bytes])?;
            for k in 0..count {
                let from = k * PAGE;
                let take = length.saturating_sub(from).min(PAGE);
                pages.copy_in(n + k, 0, &staging[from..from + take]);
            }
            length
        };
        for k in 0..count {
            let page = first + k as u64;
            let have = length.saturating_sub(k * PAGE).min(PAGE) as u64;
            let want = pages.size().saturating_sub(page * PAGE_SIZE).min(PAGE_SIZE);
            let outcome = if have < want { FillPage::Error(Errno(crate::syscall::errno::EIO)) } else { FillPage::Data };
            pages.report(n + k, outcome);
        }
        n += count;
    }
    Ok(())
}

/// Host checks step into a population's fill (docs/plans/e3-page-cache.md
/// 19.2): `on_copy` runs before each copy into a batch's frame, and
/// `on_filled` between a fill's report and the merge that publishes it, the
/// window a claim's mark covers (6.1a). `on_commit` runs when a write that
/// `prepare_write` prepared reaches `commit_write`, before its map lock.
/// `discarded` counts this thread's filled pages that a merge dropped
/// because a change marked their claim, `data_pages` the pages its fills
/// reported Data, and `batch_pages` the pages it handed to fills.
#[cfg(test)]
pub mod fill_window {
    extern crate std;
    use alloc::boxed::Box;
    use core::cell::{Cell, RefCell};
    type Hook = Option<Box<dyn FnMut(u64)>>;
    std::thread_local! {
        static COPY: RefCell<Hook> = const { RefCell::new(None) };
        static FILLED: RefCell<Hook> = const { RefCell::new(None) };
        static COMMIT: RefCell<Hook> = const { RefCell::new(None) };
        static DISCARDED: Cell<u64> = const { Cell::new(0) };
        static DATA: Cell<u64> = const { Cell::new(0) };
        static BATCH: Cell<u64> = const { Cell::new(0) };
        static LARGEST: Cell<u64> = const { Cell::new(0) };
        static WAIT: RefCell<Hook> = const { RefCell::new(None) };
        static WAITS: Cell<u64> = const { Cell::new(0) };
        static DROPPED: Cell<u64> = const { Cell::new(0) };
        static HELD: Cell<u64> = const { Cell::new(0) };
        static SCANNED: Cell<u64> = const { Cell::new(0) };
    }
    /// The pages this thread's WILLNEED hints examined since the last call.
    pub fn take_scanned() -> u64 {
        SCANNED.with(|scanned| scanned.replace(0))
    }
    pub(super) fn scan(pages: u64) {
        SCANNED.with(|scanned| scanned.set(scanned.get() + pages));
    }
    /// The most Data frames this thread's fills held unpublished at one merge
    /// since the last call.
    pub fn take_most_held() -> u64 {
        HELD.with(|held| held.replace(0))
    }
    pub(super) fn held(frames: u64) {
        HELD.with(|held| held.set(held.get().max(frames)));
    }
    /// Run `hook(page)` when this thread's demand starts to wait on a
    /// readahead window's claim on file page `page`.
    pub fn on_wait(hook: Hook) {
        WAIT.with(|slot| *slot.borrow_mut() = hook);
    }
    /// The waits this thread's demands made on windows' claims.
    pub fn waits() -> u64 {
        WAITS.with(Cell::get)
    }
    /// The queued windows this thread's worker passes dropped.
    pub fn dropped() -> u64 {
        DROPPED.with(Cell::get)
    }
    /// The most pages this thread handed to one fill since the last call.
    pub fn take_largest_batch() -> u64 {
        LARGEST.with(|largest| largest.replace(0))
    }
    pub(super) fn waiting(page: u64) {
        WAITS.with(|count| count.set(count.get() + 1));
        run(&WAIT, page);
    }
    pub(super) fn drop_window() {
        DROPPED.with(|count| count.set(count.get() + 1));
    }
    /// Run `hook(page)` before each copy into the frame of file page `page`.
    pub fn on_copy(hook: Hook) {
        COPY.with(|slot| *slot.borrow_mut() = hook);
    }
    /// Run `hook(first)` after each fill of a batch from file page `first`.
    pub fn on_filled(hook: Hook) {
        FILLED.with(|slot| *slot.borrow_mut() = hook);
    }
    /// Run `hook(first)` when this thread's write reaches `commit_write` for
    /// file page `first`.
    pub fn on_commit(hook: Hook) {
        COMMIT.with(|slot| *slot.borrow_mut() = hook);
    }
    pub fn discarded() -> u64 {
        DISCARDED.with(Cell::get)
    }
    pub fn data_pages() -> u64 {
        DATA.with(Cell::get)
    }
    pub fn batch_pages() -> u64 {
        BATCH.with(Cell::get)
    }
    /// The hook runs out of its slot, so a fill it starts runs no hook.
    fn run(slot: &'static std::thread::LocalKey<RefCell<Hook>>, page: u64) {
        let hook = slot.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(page);
            slot.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }
    pub(super) fn copying(page: u64) {
        run(&COPY, page);
    }
    pub(super) fn filled(first: u64) {
        run(&FILLED, first);
    }
    pub(super) fn committing(first: u64) {
        run(&COMMIT, first);
    }
    pub(super) fn batch(pages: u64) {
        BATCH.with(|count| count.set(count.get() + pages));
        LARGEST.with(|largest| largest.set(largest.get().max(pages)));
    }
    pub(super) fn discard(pages: u64) {
        DISCARDED.with(|count| count.set(count.get() + pages));
    }
    pub(super) fn data() {
        DATA.with(|count| count.set(count.get() + 1));
    }
}

/// A population's transfer lease and its claim (`PageClaim`).
pub(crate) struct Population {
    file: Box<dyn MappingIo>,
    _claim: PageClaim,
}

impl core::ops::Deref for Population {
    type Target = dyn MappingIo;

    fn deref(&self) -> &Self::Target {
        &*self.file
    }
}

/// Populate absent pages through a new per-inode transfer lease
/// (`populate_through`). The returned population holds the pages against
/// eviction until dropped.
pub(crate) fn populate(
    handle: &VNode,
    first: u64,
    count: u64,
) -> Result<Population, MapError> {
    let file = handle.filesystem.mapping_io(handle).map_err(MapError::Io)?;
    let claim = populate_through(handle, &*file, first, count)?;
    Ok(Population { file, _claim: claim })
}

/// `populate` for a reader with readahead state `stream`, mmap's descriptor
/// (docs/plans/e3-page-cache.md 8.1-8.2). A demand that misses sizes the
/// stream's window from the first page it misses, and the part of that
/// window past the demand is queued to the worker, its first page the
/// window's trigger. A demand whose pages are resident or known Holes, and
/// which reaches the stream's trigger page, queues the stream's next window.
pub(crate) fn populate_stream(
    handle: &Arc<VNode>,
    first: u64,
    count: u64,
    stream: &SpinLock<Readahead>,
) -> Result<Population, MapError> {
    if !matches!(handle.filesystem.cache_policy(), CachePolicy::Native) {
        return populate(handle, first, count);
    }
    let end = first.saturating_add(count);
    let at = stream.lock().async_at();
    let (miss, hit) = {
        let inner = handle.map.state.inner.lock();
        let last = end.min(pages(inner.mapped_size));
        let miss = (first..last).find(|&index| !inner.pages.contains(index) && !inner.holes.contains(index));
        let hit = (first..last).contains(&at) && inner.pages.get(at).is_some_and(|page| page.readahead);
        (miss, hit)
    };
    let population = populate(handle, first, count)?;
    read_ahead(handle, end, miss, hit.then_some(at), stream);
    Ok(population)
}

/// The readahead a stream's demand ending at `end` asks for (`populate_stream`).
fn read_ahead(node: &Arc<VNode>, end: u64, miss: Option<u64>, hit: Option<u64>, stream: &SpinLock<Readahead>) {
    let max = readahead_max();
    let window = {
        let mut stream = stream.lock();
        match (miss, hit) {
            (Some(index), _) => {
                let window = stream.on_miss(index, end - index, max);
                (window.trigger != readahead::NO_TRIGGER).then(|| readahead::Window {
                    start: window.trigger,
                    size: (window.end() - window.trigger) as u32,
                    trigger: window.trigger,
                })
            }
            (None, Some(at)) => {
                if let Some(page) = node.map.state.inner.lock().pages.get_mut(at) {
                    page.readahead = false;
                }
                stream.on_async_hit(at, max)
            }
            (None, None) => None,
        }
    };
    let Some(window) = window else { return };
    if !start_readahead_worker() {
        return;
    }
    let limit = readahead_limit();
    let mut used = Cost::default();
    let share = readahead::stream_share(limit);
    if let Queued::Window = queue_window(node, window.start, window.end(), window.trigger, &mut used, share, limit) {
        wake_readahead_worker();
    }
}

/// Claim pages `[first, first + count)` and fill the absent ones through the
/// file's `FileSystem::fill`, with the transfer `file`, which the caller
/// holds (exec holds its image's). Each run of absent pages, neither
/// resident nor a known Hole, is filled in batches of fresh frames of at most
/// `readahead_max` pages, each completed before the next is claimed (8.1,
/// "one cap"); the fill holds no map lock, and the map lock publishes its
/// Data pages as cache pages and its Hole pages as Holes
/// (docs/plans/e3-page-cache.md 6.1-6.2).
///
/// A mutation can change a page after its fill read it and before the
/// merge, and the mutation hooks update only cached pages. They mark the
/// claim instead (`mark_populating`, 6.1a), and population drops what the
/// fill gave for the marked pages and fills them again, until a round merges
/// with no mark. A page the fill reports as an error, outside a mark, fails
/// the population with its errno rather than leaving 00 bytes in the cache.
///
/// A page a readahead window's claim holds is the window's to fill: the
/// population waits for that claim to end and then fills what it left
/// absent (`await_windows`, 8.2).
pub(crate) fn populate_through(
    handle: &VNode,
    file: &dyn MappingIo,
    first: u64,
    count: u64,
) -> Result<PageClaim, MapError> {
    let end = first.saturating_add(count);
    // Claim the range before looking at the cache, so a page found resident
    // here is still resident when the binding is published.
    let claim = claim_pages(&handle.map, first, end, false)?;
    fill_claimed(handle, file, claim.id, first, end, Others::Wait)?;
    Ok(claim)
}

/// Push a claim on pages `[first, last)`: a readahead window's when `filling`.
fn claim_pages(map: &MapState, first: u64, last: u64, filling: bool) -> Result<PageClaim, MapError> {
    let id = NEXT_CLAIM.fetch_add(1, Ordering::Relaxed);
    let mut inner = map.state.inner.lock();
    inner
        .populating
        .try_reserve(1)
        .map_err(|_| MapError::NoMemory)?;
    inner.populating.push(Claim { id, first, last, stale: None, filling });
    drop(inner);
    Ok(PageClaim { map: map.clone(), id })
}

/// What a fill does with a page that another readahead window's claim holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Others {
    /// A demand: wait for the window, then fill what it left absent.
    Wait,
    /// The worker: leave it to its own window.
    Skip,
    /// A demand in a context that may not wait: fill it as well.
    Fill,
}

/// Fill the absent pages of `[first, end)` that the claim `id` holds, as
/// `populate_through` describes.
fn fill_claimed(
    handle: &VNode,
    file: &dyn MappingIo,
    id: u64,
    first: u64,
    end: u64,
    mut others: Others,
) -> Result<(), MapError> {
    let map = &handle.map;
    let max = u64::from(readahead_max());
    // A resident page or a known Hole needs no fill: a Hole's bytes read as
    // 00, and the mutations that change them drop it and mark the claim.
    let known = |inner: &MapInner, index: u64| inner.pages.contains(index) || inner.holes.contains(index);
    // Another window's claim holds `index`: it is that window's to fill.
    let windowed = |inner: &MapInner, index: u64, others: Others| {
        others != Others::Fill
            && inner
                .populating
                .iter()
                .any(|claim| claim.filling && claim.id != id && claim.first <= index && index < claim.last)
    };
    let mut range = (first, end);
    loop {
        let (size, last) = {
            let inner = map.state.inner.lock();
            let size = inner.mapped_size;
            (size, range.1.min(pages(size)))
        };
        // The span of the pages left to other windows, for a demand to wait on.
        let mut deferred: Option<(u64, u64)> = None;
        // The union of the marks this round's merges took.
        let mut stale: Option<(u64, u64)> = None;
        let join = |stale: &mut Option<(u64, u64)>, mark: Option<(u64, u64)>| {
            if let Some((a, b)) = mark {
                *stale = Some(stale.map_or((a, b), |(c, d)| (a.min(c), b.max(d))));
            }
        };
        let mut index = range.0;
        while index < last {
            // A run of absent pages, at most `max` of them: one fill batch.
            let (low, high) = {
                let inner = map.state.inner.lock();
                let mut low = index;
                while low < last && (known(&inner, low) || windowed(&inner, low, others)) {
                    if others == Others::Wait && !known(&inner, low) {
                        deferred = Some(deferred.map_or((low, low + 1), |(a, _)| (a, low + 1)));
                    }
                    low += 1;
                }
                let mut high = low;
                while high < last && high - low < max && !known(&inner, high) && !windowed(&inner, high, others) {
                    high += 1;
                }
                (low, high)
            };
            if low == high {
                break;
            }
            let mut batch =
                FillBatch::new(low, size, (high - low) as usize).map_err(|_| MapError::NoMemory)?;
            #[cfg(test)]
            fill_window::batch(high - low);
            handle.filesystem.fill(handle, file, &mut batch).map_err(MapError::Io)?;
            FILLS.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            fill_window::filled(low);
            // This batch's pages, published by its own merge before the next
            // batch is claimed (8.1, "one cap").
            let mut read = Vec::new();
            read.try_reserve(batch.len()).map_err(|_| MapError::NoMemory)?;
            let mut holes: Vec<(u64, ())> = Vec::new();
            // Each run of consecutive pages the fill failed with one errno,
            // as `[low, high)`, in increasing order.
            let mut failed: Vec<(u64, u64, Errno)> = Vec::new();
            for (page, frame, outcome) in batch.into_pages() {
                match outcome {
                    FillPage::Data => {
                        #[cfg(test)]
                        fill_window::data();
                        read.push((page, frame));
                    }
                    // A Hole holds no frame (E3-2's Hole set).
                    FillPage::Hole => {
                        holes.try_reserve(1).map_err(|_| MapError::NoMemory)?;
                        holes.push((page, ()));
                    }
                    FillPage::Error(errno) => {
                        FILL_ERRORS.fetch_add(1, Ordering::Relaxed);
                        match failed.last_mut() {
                            Some((_, high, last)) if *high == page && *last == errno => *high = page + 1,
                            _ => {
                                failed.try_reserve(1).map_err(|_| MapError::NoMemory)?;
                                failed.push((page, page + 1, errno));
                            }
                        }
                        continue;
                    }
                }
                FILL_PAGES.fetch_add(1, Ordering::Relaxed);
            }
            join(&mut stale, merge_batch(map, id, read, holes, &failed)?);
            index = high;
        }
        // A mutation after the last merge (a Hole it dropped) marks the claim
        // too; this round's last look takes that mark.
        join(&mut stale, merge_batch(map, id, Vec::new(), Vec::new(), &[])?);
        range = match (stale, deferred) {
            (None, None) => return Ok(()),
            (Some(marked), None) => marked,
            (None, Some(span)) => span,
            (Some((a, b)), Some((c, d))) => (a.min(c), b.max(d)),
        };
        if let Some(span) = deferred {
            match await_windows(map, id, span) {
                Ok(true) => {}
                // The context may not park: it fills those pages itself.
                Ok(false) => others = Others::Fill,
                Err(errno) => return Err(MapError::Io(errno)),
            }
        }
    }
}

/// Publish one fill batch of the claim `id` (`fill_claimed`): its Data pages
/// `read` as cache pages, its `holes` as Holes, under the map lock. Takes and
/// returns the claim's mark: a mutation changed the marked pages since the
/// last merge, so this batch's copies of them are discarded and the caller
/// fills them again. A `failed` run the mark does not cover fails the
/// population with its errno.
fn merge_batch(
    map: &MapState,
    id: u64,
    mut read: Vec<(u64, CachePage)>,
    mut holes: Vec<(u64, ())>,
    failed: &[(u64, u64, Errno)],
) -> Result<Option<(u64, u64)>, MapError> {
    #[cfg(test)]
    fill_window::held(read.len() as u64);
    let mut inner = map.state.inner.lock();
    let stale = inner
        .populating
        .iter_mut()
        .find(|claim| claim.id == id)
        .and_then(|claim| claim.stale.take());
    let marked = |index: u64| stale.is_some_and(|(low, high)| low <= index && index < high);
    // A failed run the mark does not cover fails the population with its
    // own errno; the lowest such run's, when several are. The mark is one
    // range, so it covers a run exactly when it covers both its ends.
    if let Some(&(_, _, errno)) = failed.iter().find(|(low, high, _)| !(marked(*low) && marked(*high - 1))) {
        return Err(MapError::Io(errno));
    }
    let valid = pages(inner.mapped_size);
    let discarded = read.iter().map(|(index, _)| *index).chain(holes.iter().map(|(index, _)| *index))
        .filter(|index| marked(*index))
        .count() as u64;
    FILL_DISCARDED.fetch_add(discarded, Ordering::Relaxed);
    #[cfg(test)]
    fill_window::discard(discarded);
    // A page that became resident while this batch filled (a fault on a
    // Hole, or `prepare_write`'s frame for a claimed page) is the cache's
    // own: the mutation hooks keep it, so this batch's copy is dropped.
    read.retain(|(index, _)| {
        !marked(*index) && *index < valid && !inner.pages.contains(*index)
    });
    holes.retain(|(index, _)| {
        !marked(*index) && *index < valid && !inner.pages.contains(*index) && !inner.holes.contains(*index)
    });
    inner
        .pages
        .try_reserve(read.len())
        .map_err(|_| MapError::NoMemory)?;
    inner
        .holes
        .try_reserve(holes.len())
        .map_err(|_| MapError::NoMemory)?;
    for (index, _) in &read {
        inner.poisoned.remove(*index);
        inner.holes.remove(*index);
    }
    for (index, _) in &holes {
        inner.poisoned.remove(*index);
    }
    inner.pages.merge_reserved(read);
    inner.holes.merge_reserved(holes);
    map.state.resident.store(
        !inner.pages.is_empty() || !inner.poisoned.is_empty(),
        Ordering::Release,
    );
    Ok(stale)
}

/// Wait until no other readahead window's claim holds a page of
/// `[span.0, span.1)` (8.2): the claims end with a wake when their window
/// is published or dropped (`PageClaim`'s drop). A window still queued
/// moves to the head of the worker's queue first, so a demand waits for its
/// own pages and not for the windows queued before them.
fn await_windows(map: &MapState, own: u64, span: (u64, u64)) -> Result<bool, Errno> {
    let held = || {
        map.state.inner.lock().populating.iter().any(|claim| {
            claim.filling && claim.id != own && claim.first < span.1 && span.0 < claim.last
        })
    };
    with_readahead(|queue| queue.promote(map, span));
    wake_readahead_worker();
    READAHEAD_WAITS.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    fill_window::waiting(span.0);
    wait_for_windows(held)
}

/// A readahead window queued to the worker (docs/plans/e3-page-cache.md
/// 8.2): pages `[first, last)` of `node`, claimed as it was queued.
/// Dropping a job retires its claim, which wakes the demands waiting on it
/// (9.2a). `trigger` is the page its fill marks READAHEAD, or `NO_TRIGGER`.
pub(crate) struct ReadaheadJob {
    node: Arc<VNode>,
    claim: PageClaim,
    first: u64,
    last: u64,
    trigger: u64,
    cost: Cost,
}

/// The worker's queue, and the budget its queued and running windows are
/// charged to.
pub(crate) struct ReadaheadQueue {
    jobs: VecDeque<ReadaheadJob>,
    budget: readahead::Budget,
    /// The filled windows whose pages may still be cached, oldest first.
    /// Each holds its share of the budget's resident charge until the worker
    /// retires it to fit later windows (`readahead_pass`).
    resident: VecDeque<ResidentWindow>,
}

/// Pages `[first, last)` of `node` a filled window left in the cache, which
/// hold `kept` of the budget until they are retired.
pub(crate) struct ResidentWindow {
    node: Weak<VNode>,
    first: u64,
    last: u64,
    kept: Cost,
}

impl ReadaheadQueue {
    pub(crate) const fn new() -> Self {
        Self { jobs: VecDeque::new(), budget: readahead::Budget::new(), resident: VecDeque::new() }
    }

    /// Move the queued windows of `map` that overlap `span` to the head.
    fn promote(&mut self, map: &MapState, span: (u64, u64)) {
        let mut head = 0;
        for slot in 0..self.jobs.len() {
            let job = &self.jobs[slot];
            if Arc::ptr_eq(&job.node.map.state, &map.state) && job.first < span.1 && span.0 < job.last {
                if let Some(job) = self.jobs.remove(slot) {
                    self.jobs.insert(head, job);
                }
                head += 1;
            }
        }
    }
}

/// The largest window, in pages (8.1): the device's maximum transfer times
/// its queue depth. Before E4 the block layer's one request (`RUN_BYTES`) is
/// the transfer and the depth is 1. It halves while a zone's pressure flag
/// is set (E1 5.3).
pub(crate) fn readahead_max() -> u32 {
    readahead::max_window((crate::block::cache::RUN_BYTES as u64 / PAGE_SIZE) as u32, 1, readahead_pressure())
}

/// What a window of `pages` pages holds while queued or running: its frames,
/// and the heap bytes of its job, its claim and the cache entries its merge
/// reserves.
pub(crate) fn readahead_cost(pages: u64) -> Cost {
    let record = core::mem::size_of::<ReadaheadJob>() + core::mem::size_of::<Claim>();
    let entry = core::mem::size_of::<(u64, CachePage)>() as u64;
    Cost { frames: pages, bytes: record as u64 + pages.saturating_mul(entry) }
}

/// The budget free memory allows now, less the bounce buffer the running
/// window's fill holds (6.4).
fn readahead_limit() -> Cost {
    let (frames, bytes) = readahead_free();
    readahead::limit(frames, bytes, crate::block::cache::RUN_BYTES as u64)
}

/// What the queued and running windows hold.
pub(crate) fn readahead_charged() -> Cost {
    with_readahead(|queue| queue.budget.charged())
}

/// The outcome of offering one window to the queue.
enum Queued {
    Window,
    /// Its pages are resident, known Holes or another window's.
    Nothing,
    /// It does not fit the call's share or the budget, or memory ran out.
    Full,
}

/// Queue the absent pages of `[first, last)` of `node`, at most
/// `readahead_max` of them, to the worker as one window claimed now (8.2,
/// from E2.5), when its cost fits the call's `share` beside what it has
/// queued (`used`) and the budget's `limit`.
fn queue_window(
    node: &Arc<VNode>,
    first: u64,
    last: u64,
    trigger: u64,
    used: &mut Cost,
    share: Cost,
    limit: Cost,
) -> Queued {
    let map = &node.map;
    let (first, last) = {
        let inner = map.state.inner.lock();
        let held = |index: u64| {
            inner.pages.contains(index)
                || inner.holes.contains(index)
                || inner.populating.iter().any(|claim| claim.filling && claim.first <= index && index < claim.last)
        };
        let last = last.min(pages(inner.mapped_size));
        let mut first = first;
        while first < last && held(first) {
            first += 1;
        }
        let mut last = last;
        while last > first && held(last - 1) {
            last -= 1;
        }
        (first, last)
    };
    if first >= last {
        return Queued::Nothing;
    }
    let cost = readahead_cost(last - first);
    if !readahead::fits_share(*used, cost, share) || !with_readahead(|queue| queue.budget.try_charge(cost, limit)) {
        return Queued::Full;
    }
    let claim = match claim_pages(map, first, last, true) {
        Ok(claim) => claim,
        Err(_) => {
            with_readahead(|queue| queue.budget.release(cost));
            return Queued::Full;
        }
    };
    let job = ReadaheadJob { node: node.clone(), claim, first, last, trigger, cost };
    // A job the queue cannot take is dropped outside its lock: the drop
    // retires the claim and may release the node.
    let refused = with_readahead(|queue| match queue.jobs.try_reserve(1) {
        Ok(()) => {
            queue.jobs.push_back(job);
            None
        }
        Err(_) => {
            queue.budget.release(cost);
            Some(job)
        }
    });
    if refused.is_some() {
        return Queued::Full;
    }
    *used = readahead::add(*used, cost);
    READAHEAD_ISSUED.fetch_add(1, Ordering::Relaxed);
    Queued::Window
}

/// `POSIX_FADV_WILLNEED` over pages `[first, first + count)` of `node`
/// (8.1): queue the range to the readahead worker as windows of at most
/// `readahead_max` pages, up to one stream's share of the budget, and drop
/// the rest of it, as a hint may be. The share bounds the pages examined as
/// well as those queued. Returns the windows queued. A
/// MappedOnly file (6.5) keeps the synchronous population of at most
/// `readahead_max` pages it had before.
pub(crate) fn advise_willneed(node: &Arc<VNode>, first: u64, count: u64) -> usize {
    let max = readahead_max();
    if !matches!(node.filesystem.cache_policy(), CachePolicy::Native) || !start_readahead_worker() {
        // Readahead is advisory. A cache miss or pressure cannot change the
        // outcome of ordinary reads from the descriptor.
        let _ = populate(node, first, count.min(u64::from(max)));
        return 0;
    }
    let limit = readahead_limit();
    let share = readahead::stream_share(limit);
    let size = node.map.state.inner.lock().mapped_size;
    let end = first.saturating_add(count).min(pages(size));
    let mut used = Cost::default();
    // What the windows examined would cost, queued or not: a window whose
    // pages are resident, Holes or another window's counts against the share
    // too, so the scan stops at the share and not at EOF.
    let mut examined = Cost::default();
    let mut queued = 0;
    for window in readahead::windows(first, end.saturating_sub(first), max) {
        let cost = readahead_cost(u64::from(window.size));
        if !readahead::fits_share(examined, cost, share) {
            break;
        }
        examined = readahead::add(examined, cost);
        #[cfg(test)]
        fill_window::scan(u64::from(window.size));
        match queue_window(node, window.start, window.end(), readahead::NO_TRIGGER, &mut used, share, limit) {
            Queued::Window => queued += 1,
            Queued::Nothing => {}
            Queued::Full => break,
        }
    }
    if queued != 0 {
        wake_readahead_worker();
    }
    queued
}

/// `POSIX_FADV_DONTNEED` over pages `[first, last)` of `node` (8.1): drop
/// the clean pages, Holes and poisoned pages of the range that no binding
/// covers and no claim holds. Retired frames are released in place, as
/// `evict` releases them.
pub(crate) fn advise_dontneed(node: &VNode, first: u64, last: u64) {
    let map = &node.map;
    let mut inner = map.state.inner.lock();
    let MapInner { pages, holes, poisoned, bindings, populating, .. } = &mut *inner;
    let unbound = |index: u64| {
        first <= index
            && index < last
            && !bindings.iter().any(|rec| rec.covers(index))
            && !populating.iter().any(|claim| claim.first <= index && index < claim.last)
    };
    holes.retain(|index| !unbound(index));
    poisoned.retain(|index| !unbound(index));
    pages.entries.retain(|(index, page)| page.dirty || !unbound(*index));
    map.refresh(&inner);
}

/// One step of the readahead worker (8.2). When the queued, running and
/// resident windows hold more than free memory now allows, retire the
/// oldest resident window, whose clean unmapped pages leave the cache, or,
/// when the resident list is empty, drop the newest queued window, which
/// retires its claim and wakes its waiters; otherwise fill the oldest queued
/// window, whose pages then stay charged as resident. Returns whether there
/// was a window to retire, drop or fill.
pub(crate) fn readahead_pass() -> bool {
    enum Short {
        Retire(ResidentWindow),
        Drop(ReadaheadJob),
    }
    let limit = readahead_limit();
    let short = with_readahead(|queue| {
        if !queue.budget.over(limit) {
            return None;
        }
        if let Some(window) = queue.resident.pop_front() {
            queue.budget.retire(window.kept);
            return Some(Short::Retire(window));
        }
        let job = queue.jobs.pop_back()?;
        queue.budget.release(job.cost);
        Some(Short::Drop(job))
    });
    match short {
        Some(Short::Retire(window)) => {
            retire_window(window);
            return true;
        }
        Some(Short::Drop(job)) => {
            drop(job);
            READAHEAD_DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            fill_window::drop_window();
            return true;
        }
        None => {}
    }
    let Some(job) = with_readahead(|queue| queue.jobs.pop_front()) else {
        return false;
    };
    let node = job.node.clone();
    let filled = node
        .filesystem
        .mapping_io(&node)
        .map_err(MapError::Io)
        .and_then(|file| fill_claimed(&node, &*file, job.claim.id, job.first, job.last, Others::Skip));
    if filled.is_ok() {
        if job.trigger != readahead::NO_TRIGGER {
            if let Some(page) = node.map.state.inner.lock().pages.get_mut(job.trigger) {
                page.readahead = true;
            }
        }
        READAHEAD_FILLED.fetch_add(1, Ordering::Relaxed);
    } else {
        // A failed window is dropped: the hint ends, and a demand of its
        // pages fills them and meets the error itself.
        READAHEAD_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    // What the window left cached, a failed one included, since each batch
    // publishes before the next: it stays charged until it is retired.
    let kept = resident_cost(&node.map, job.first, job.last);
    let window = ResidentWindow { node: Arc::downgrade(&node), first: job.first, last: job.last, kept };
    let cost = job.cost;
    drop(job);
    if kept == Cost::default() {
        with_readahead(|queue| queue.budget.release(cost));
        return true;
    }
    // A window the list cannot take is retired at once rather than left
    // cached uncharged.
    let refused = with_readahead(|queue| match queue.resident.try_reserve(1) {
        Ok(()) => {
            queue.budget.keep(cost, kept);
            queue.resident.push_back(window);
            None
        }
        Err(_) => {
            queue.budget.release(cost);
            Some(window)
        }
    });
    if let Some(window) = refused {
        retire_window(window);
    }
    true
}

/// What pages `[first, last)` of `map` hold in the cache: a frame and an
/// entry per resident page, an entry per Hole.
fn resident_cost(map: &MapState, first: u64, last: u64) -> Cost {
    let inner = map.state.inner.lock();
    let pages = (first..last).filter(|index| inner.pages.contains(*index)).count() as u64;
    let holes = (first..last).filter(|index| inner.holes.contains(*index)).count() as u64;
    let page = core::mem::size_of::<(u64, CachePage)>() as u64;
    let hole = core::mem::size_of::<(u64, ())>() as u64;
    Cost { frames: pages, bytes: pages * page + holes * hole }
}

/// Retire a filled window: its clean pages and Holes that no binding covers
/// and no claim holds leave the cache, as `POSIX_FADV_DONTNEED` drops them.
/// Pages a mapping bound since stay, the mapping's now.
fn retire_window(window: ResidentWindow) {
    if let Some(node) = window.node.upgrade() {
        advise_dontneed(&node, window.first, window.last);
    }
}

/// The readahead worker's queue (docs/plans/e3-page-cache.md 8.2).
static READAHEAD: SpinLock<ReadaheadQueue> = SpinLock::new(ReadaheadQueue::new());

fn with_readahead<R>(f: impl FnOnce(&mut ReadaheadQueue) -> R) -> R {
    f(&mut READAHEAD.lock())
}

/// The worker parks here while its queue is empty.
static READAHEAD_WORK: WaitQueueHead = WaitQueueHead::new();
/// Demands waiting on windows' claims park here: one channel for the pages
/// until E3-6 hashes pages to channels (4.5). Each waiter rechecks its own
/// claims, so a wake for another page costs a spurious wakeup only.
static WINDOW_WAITERS: WaitQueueHead = WaitQueueHead::new();

const WORKER_ABSENT: u8 = 0;
const WORKER_STARTING: u8 = 1;
const WORKER_RUNNING: u8 = 2;
const WORKER_FAILED: u8 = 3;
static READAHEAD_WORKER: AtomicU8 = AtomicU8::new(WORKER_ABSENT);

/// Start the readahead worker thread once, at the first window offered.
/// False when it could not start, or while another caller is starting it:
/// the caller then queues no window and takes the synchronous path, rather
/// than spin on a starter that may be preempted on its own CPU.
fn start_readahead_worker() -> bool {
    match READAHEAD_WORKER.compare_exchange(WORKER_ABSENT, WORKER_STARTING, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            let started = crate::task::kthread::kthread_run(readahead_worker, "readahead").is_ok();
            let state = if started { WORKER_RUNNING } else { WORKER_FAILED };
            READAHEAD_WORKER.store(state, Ordering::Release);
            started
        }
        Err(state) => state == WORKER_RUNNING,
    }
}

/// The worker: fill and drop windows until the queue is empty, then park.
fn readahead_worker() {
    loop {
        let _ = crate::task::park::wait(
            &READAHEAD_WORK,
            || with_readahead(|queue| !queue.jobs.is_empty()),
            None,
            crate::task::park::WaitMode::Uninterruptible,
        );
        while readahead_pass() {}
    }
}

fn wake_readahead_worker() {
    READAHEAD_WORK.wake_up();
}

fn wake_window_waiters() {
    WINDOW_WAITERS.wake_up();
}

/// Free frames and free kernel-heap bytes now, as `/proc/meminfo` counts
/// free memory. The heap has no fixed size (E1-9), so its free bytes are
/// `KernelHeapFree`'s: the managed frames' bytes less the heap's live bytes.
fn readahead_free() -> (u64, u64) {
    let stats = super::frame_allocator::memory_stats();
    let live = super::kmem::heap_stats().live_bytes;
    let heap = (stats.managed_frames * PAGE_SIZE as usize).saturating_sub(live);
    (stats.free_frames as u64, heap as u64)
}

/// A zone's pressure flag is set (E1 5.3): readahead windows halve.
fn readahead_pressure() -> bool {
    super::frame_allocator::zone_stats().iter().any(|zone| zone.pressure)
}

/// Park until `held` is false: `Ok(true)`. A context that may not park, or
/// a wait with no memory for its queue entry, is `Ok(false)`, and the
/// caller fills the pages itself; a kill is `EINTR`.
fn wait_for_windows(held: impl Fn() -> bool) -> Result<bool, Errno> {
    use crate::task::park::{wait, WaitEnd, WaitMode};
    loop {
        if !held() {
            return Ok(true);
        }
        match wait(&WINDOW_WAITERS, || !held(), None, WaitMode::Killable) {
            Ok(WaitEnd::Killed) => return Err(Errno(crate::syscall::errno::EINTR)),
            Ok(WaitEnd::NoMemory) | Err(_) => return Ok(false),
            Ok(_) => {}
        }
    }
}

/// A description open with write access, or a truncation in progress,
/// counted in its file's `writers` until dropped (`MapState::open_writer`).
pub(crate) struct WriteOpen(MapState);

impl Drop for WriteOpen {
    fn drop(&mut self) {
        self.0.state.inner.lock().write_opens -= 1;
    }
}

/// An exec load's share of `deny_write`, from its admission until its
/// bindings are published (each exec binding then counts itself).
struct ExecLoad(MapState);

impl Drop for ExecLoad {
    fn drop(&mut self) {
        self.0.state.inner.lock().exec_loads -= 1;
    }
}

/// An image exec maps through its file cache (docs/plans/e3-page-cache.md
/// 10.1-10.3): its text and rodata as shared read-only cache frames, its
/// data as private copy-on-write mappings of them. The file's bytes cannot
/// change from admission on: no writer exists then, and a new one is refused
/// with ETXTBSY. Dropping it ends the load's own claims; the exec bindings it
/// made keep the image's pages and its `deny_write` until they go.
pub(crate) struct ExecImage<'a> {
    node: &'a Arc<VNode>,
    file: &'a dyn MappingIo,
    _load: ExecLoad,
    /// One claim per populated run of the image's file pages.
    population: Vec<PageClaim>,
}

impl<'a> ExecImage<'a> {
    /// Admit an exec of `node`, read through the transfer `file` the exec
    /// holds. A file with writers is not admitted: exec copies its pages
    /// instead (10.3), and the copy is counted.
    pub(crate) fn new(node: &'a Arc<VNode>, file: &'a dyn MappingIo) -> Option<Self> {
        let mut inner = node.map.state.inner.lock();
        if inner.writers() != 0 {
            drop(inner);
            note_exec_fallback();
            return None;
        }
        inner.exec_loads += 1;
        drop(inner);
        Some(Self { node, file, _load: ExecLoad(node.map.clone()), population: Vec::new() })
    }

    /// Read file pages `[first, first + count)` into the cache and hold them,
    /// with the runs populated before, until this load ends. A second exec
    /// of a resident image finds its pages resident and does not read them.
    pub(crate) fn populate(&mut self, first: u64, count: u64) -> Result<(), MapError> {
        self.population.try_reserve(1).map_err(|_| MapError::NoMemory)?;
        self.population.push(populate_through(self.node, self.file, first, count)?);
        Ok(())
    }

    /// The cache frame exec maps for file page `index`, made coherent for
    /// instruction fetch first when it is `executable` (10.4). The page is
    /// resident from `populate` until the binding covers it.
    pub(crate) fn frame(&self, index: u64, executable: bool) -> Result<PhysFrame, &'static str> {
        let mut inner = self.node.map.state.inner.lock();
        // A Hole a fill reported gets a cleared frame of its own here, as a
        // fault gives one.
        let frame = match inner.pages.get(index) {
            Some(page) => page.frame,
            None if inner.holes.contains(index) => inner.fault_frame(index)?,
            None => return Err("Absent exec image page"),
        };
        if executable {
            inner.make_executable(index);
        }
        Ok(frame)
    }

    /// Copy the first `len` bytes of cached file page `index` to `dst`: the
    /// tail page, which holds a segment's last file bytes and then zeros.
    ///
    /// # Safety
    /// `dst` is writable for `len` bytes, at most a page.
    pub(crate) unsafe fn copy(&self, index: u64, dst: *mut u8, len: usize) -> Result<(), &'static str> {
        let inner = self.node.map.state.inner.lock();
        let len = len.min(PAGE_SIZE as usize);
        match inner.pages.get(index) {
            // SAFETY: the map lock pins the cache frame; the caller supplies `dst`.
            Some(page) => unsafe { core::ptr::copy_nonoverlapping(page.ptr(), dst, len) },
            // SAFETY: the caller supplies `dst`, writable for `len` bytes.
            None if inner.holes.contains(index) => unsafe { core::ptr::write_bytes(dst, 0, len) },
            None => return Err("Absent exec image page"),
        }
        Ok(())
    }
}

impl ExecImage<'_> {
    /// Map `[start, end)` of the unpublished table `pt` from file page
    /// `pgoff` on, with `prot`: an exec binding of a private VMA, and an entry
    /// for each page, installed now as exec's copies were. A writable VMA's
    /// entries are copy-on-write (`entry_flags`), so a store copies the page.
    /// The binding's process is set when the table is published
    /// (`Binding::adopt_pid`).
    pub(crate) fn map(
        &self,
        pt: &mut ProcessPageTable,
        start: u64,
        end: u64,
        pgoff: u64,
        prot: Protection,
    ) -> Result<Vma, &'static str> {
        let mut vma = Vma::new(VirtAddr::new(start), VirtAddr::new(end), prot, MmapFlags::PRIVATE);
        vma.backing = Some(bind(self.node.clone(), ProcessId::new(0), pt, &vma, pgoff, false, None, true)?);
        let flags = entry_flags(prot, false);
        for (slot, address) in (start..end).step_by(PAGE_SIZE as usize).enumerate() {
            let frame = self.frame(pgoff + slot as u64, prot.contains(Protection::EXEC))?;
            pt.map_page(Page::containing_address(VirtAddr::new(address)), frame, flags)?;
        }
        Ok(vma)
    }
}

/// Shared write authority for a binding not yet registered, counted in the
/// file's `writable_shared` (DEV-44). mmap claims it before it clears the
/// target range, so a frozen root refuses a MAP_FIXED request before the
/// mapping it would replace is removed. The binding adopts the count; a claim
/// dropped unadopted returns it. Nonblocking; PROCESS_MANAGER may be held.
pub(crate) struct SharedWriteClaim(Option<Arc<VNode>>);

impl SharedWriteClaim {
    fn adopt(mut self) {
        self.0 = None;
    }
}

impl Drop for SharedWriteClaim {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.map.state.inner.lock().writable_shared -= 1;
        }
    }
}

/// Claim shared write authority over `handle`, or the filesystem's refusal
/// (`ROOT_FROZEN` while the root freeze holds).
pub(crate) fn claim_shared_write(handle: &Arc<VNode>) -> Result<SharedWriteClaim, &'static str> {
    handle.map.state.inner.lock().gain_writable_shared(handle)?;
    Ok(SharedWriteClaim(Some(handle.clone())))
}

/// Register a binding for a new file VMA. PROCESS_MANAGER held, and the
/// population (its lease and its claim on the range) and the mount read guard
/// held through publication, so no content mutation or eviction has removed
/// the populated pages. A shared writable VMA brings its `SharedWriteClaim`.
/// A shared binding with write authority of a running image is refused
/// (`TEXT_BUSY`, 10.3); an `exec` binding is one of an image's PT_LOADs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind(
    handle: Arc<VNode>,
    pid: ProcessId,
    pt: &ProcessPageTable,
    vma: &Vma,
    pgoff: u64,
    may_write: bool,
    claim: Option<SharedWriteClaim>,
    exec: bool,
) -> Result<Binding, &'static str> {
    let shared = vma.flags.bits() & 3 != 2;
    let claim = if shared && vma.prot.contains(Protection::WRITE) {
        Some(claim.ok_or("Shared write mapping without its claim")?)
    } else {
        None
    };
    let id = {
        let mut inner = handle.map.state.inner.lock();
        // On an error return, `claim` drops after this guard and returns its count.
        inner.refuse_text_busy(shared, may_write)?;
        inner
            .bindings
            .try_reserve(1)
            .map_err(|_| "Out of memory for file binding")?;
        let id = next_binding();
        if let Some(claim) = claim {
            claim.adopt();
        }
        inner.bindings.push(BindingRec {
            id,
            pid,
            space: pt.address_space(),
            va: vma.start.as_u64(),
            pages: vma.size() / PAGE_SIZE,
            pgoff,
            prot: vma.prot,
            shared: vma.flags.bits() & 3 != 2,
            may_write,
            exec,
            parked: Vec::new(),
        });
        id
    };
    Ok(Binding { id, handle })
}

fn is_window_vma(vma: &Vma) -> bool {
    vma.shm
        .as_ref()
        .is_some_and(|m| m.origin() == crate::ipc::shmem::MappingOrigin::Window)
}

/// The ranges of `vmas` a fork leaves out of the child: window mappings, which the
/// kernel marks do-not-copy.
pub(crate) fn dontcopy_ranges(vmas: &[Vma]) -> Result<Vec<(u64, u64)>, &'static str> {
    let mut ranges = Vec::new();
    for vma in vmas.iter().filter(|v| is_window_vma(v)) {
        ranges
            .try_reserve(1)
            .map_err(|_| "Out of memory for child VMAs")?;
        ranges.push((vma.start.as_u64(), vma.end.as_u64()));
    }
    Ok(ranges)
}

/// Children's VMAs for fork. Each file VMA gets its own binding in the child's
/// address space, sharing the parent's parked copies.
pub(crate) fn fork_vmas(
    vmas: &[Vma],
    pid: ProcessId,
    pt: &ProcessPageTable,
) -> Result<Vec<Vma>, &'static str> {
    let mut result: Vec<Vma> = Vec::new();
    result
        .try_reserve(vmas.len())
        .map_err(|_| "Out of memory for child VMAs")?;
    for parent in vmas {
        // Window mappings are not inherited: the child gets neither the mapping nor its
        // pages (`dontcopy_ranges`).
        if is_window_vma(parent) {
            continue;
        }
        // Another thread is still installing this shared mapping's pages, and
        // the child would not share the ones installed after the fork. A
        // private mapping's pages not yet installed are zero, as the child's
        // first touch of them makes them.
        if parent.reservation != 0 && !parent.flags.contains(MmapFlags::PRIVATE) {
            return Err("Shared mapping still being installed");
        }
        let mut child = Vma::new(parent.start, parent.end, parent.prot, parent.flags);
        child.shm = parent.shm.as_ref().map(|mapping| mapping.fork(pid.as_u64() as i32));
        child.shm_offset = parent.shm_offset;
        if let Some(binding) = &parent.backing {
            child.backing = Some(binding.fork(pid, pt)?);
        }
        result.push(child);
    }
    Ok(result)
}

impl Binding {
    /// An exec binding made in an unpublished table belongs to `pid` once the
    /// table is published as that process's (`ProcessImage::into_loaded`).
    pub(crate) fn adopt_pid(&self, pid: ProcessId) {
        if let Some(rec) = self.handle.map.state.inner.lock().rec_mut(self.id) {
            rec.pid = pid;
        }
    }

    /// mincore includes cached file pages even before this VA faults them in.
    pub(crate) fn resident(&self, address: u64) -> bool {
        let inner = self.handle.map.state.inner.lock();
        let Some(rec) = inner.bindings.iter().find(|rec| rec.id == self.id) else {
            return false;
        };
        let index = rec.index(address);
        inner.pages.get(index).is_some()
            || rec.parked.binary_search_by_key(&index, |(index, _)| *index).is_ok()
    }

    /// VMAs bound this virtual range before msync's filesystem work begins.
    pub(crate) fn sync_range(
        &self,
        start: u64,
        end: u64,
    ) -> Result<(Arc<VNode>, u64, u64), &'static str> {
        let inner = self.handle.map.state.inner.lock();
        let rec = inner
            .bindings
            .iter()
            .find(|rec| rec.id == self.id)
            .ok_or("Missing file binding")?;
        Ok((self.handle.clone(), rec.index(start), rec.index(end)))
    }

    fn fork(&self, pid: ProcessId, pt: &ProcessPageTable) -> Result<Binding, &'static str> {
        let mut inner = self.handle.map.state.inner.lock();
        inner
            .bindings
            .try_reserve(1)
            .map_err(|_| "Out of memory for file binding")?;
        let parent = inner
            .bindings
            .iter()
            .find(|rec| rec.id == self.id)
            .ok_or("File binding missing from its reverse map")?;
        let mut parked = Vec::new();
        parked
            .try_reserve(parent.parked.len())
            .map_err(|_| "Out of memory for file binding")?;
        for (index, page) in &parent.parked {
            parked.push((*index, CachePage::retain(page.frame)?));
        }
        let id = next_binding();
        let rec = BindingRec {
            id,
            pid,
            space: pt.address_space(),
            va: parent.va,
            pages: parent.pages,
            pgoff: parent.pgoff,
            prot: parent.prot,
            shared: parent.shared,
            may_write: parent.may_write,
            exec: parent.exec,
            parked,
        };
        if rec.writable_shared() {
            inner.writable_shared += 1;
        }
        inner.bindings.push(rec);
        drop(inner);
        Ok(Binding {
            id,
            handle: self.handle.clone(),
        })
    }
}

/// Index of the file VMA that is exactly `[start, end)`, after splitting the
/// VMA containing it at `start`, at `end`, or at both. The range must lie
/// within one file VMA; ranges that span VMAs return EINVAL, as for anonymous
/// memory. The isolated VMA's binding gets room to park `extra_parked` more
/// private copies. Everything that can fail runs before the first change, so
/// on error the VMAs and bindings are as they were. PROCESS_MANAGER held.
pub(crate) fn isolate(
    vmas: &mut Vec<Vma>,
    start: u64,
    end: u64,
    extra_parked: usize,
) -> Result<Option<usize>, &'static str> {
    let Some(index) = vmas
        .iter()
        .position(|vma| vma.start.as_u64() <= start && start < vma.end.as_u64())
    else {
        return Ok(None);
    };
    let (vma_start, vma_end, prot, flags) = {
        let vma = &vmas[index];
        (vma.start.as_u64(), vma.end.as_u64(), vma.prot, vma.flags)
    };
    let Some(binding) = vmas[index].backing.as_ref() else {
        return Ok(None);
    };
    if end > vma_end {
        return Err("Range spans more than one VMA");
    }
    if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
        return Err("Split point outside the VMA");
    }
    // The new VMAs, in address order, each starting at a split point.
    let cuts: &[u64] = match (start > vma_start, end < vma_end) {
        (false, false) => &[],
        (true, false) => &[start],
        (false, true) => &[end],
        (true, true) => &[start, end],
    };
    let (head_id, handle) = (binding.id, binding.handle.clone());
    vmas.try_reserve(cuts.len())
        .map_err(|_| "Out of memory for VMA split")?;
    let mut inner = handle.map.state.inner.lock();
    inner
        .bindings
        .try_reserve(cuts.len())
        .map_err(|_| "Out of memory for VMA split")?;
    let head = inner
        .rec_mut(head_id)
        .ok_or("File binding missing from its reverse map")?;
    let index_of = |at: u64| head.pgoff + (at - head.va) / PAGE_SIZE;
    // Room for each new binding's parked copies, and for the isolated one's
    // extra copies: the first new binding when the range starts after the
    // VMA, else the head.
    let mut parked: [Vec<(u64, CachePage)>; 2] = [Vec::new(), Vec::new()];
    for (slot, &at) in cuts.iter().enumerate() {
        let low = index_of(at);
        let high = cuts.get(slot + 1).map_or(u64::MAX, |&next| index_of(next));
        let mut count = head
            .parked
            .iter()
            .filter(|(page, _)| (low..high).contains(page))
            .count();
        if slot == 0 && at == start {
            count += extra_parked;
        }
        parked[slot]
            .try_reserve(count)
            .map_err(|_| "Out of memory for VMA split")?;
    }
    if start == vma_start {
        head.parked
            .try_reserve(extra_parked)
            .map_err(|_| "Out of memory for VMA split")?;
    }
    // Commit: nothing below allocates or fails. The last split is made first,
    // so each one moves a suffix of the head's parked copies.
    let mut tails: [Option<BindingRec>; 2] = [None, None];
    for (slot, &at) in cuts.iter().enumerate().rev() {
        let pages = (at - head.va) / PAGE_SIZE;
        let cut = head
            .parked
            .partition_point(|(page, _)| *page < head.pgoff + pages);
        let mut moved = core::mem::take(&mut parked[slot]);
        moved.extend(head.parked.drain(cut..));
        tails[slot] = Some(BindingRec {
            id: 0,
            pid: head.pid,
            space: head.space,
            va: at,
            pages: head.pages - pages,
            pgoff: head.pgoff + pages,
            prot: head.prot,
            shared: head.shared,
            may_write: head.may_write,
            exec: head.exec,
            parked: moved,
        });
        head.pages = pages;
    }
    if let Some(&first) = cuts.first() {
        vmas[index].end = VirtAddr::new(first);
    }
    for (slot, &at) in cuts.iter().enumerate() {
        let Some(mut rec) = tails[slot].take() else {
            continue;
        };
        rec.id = next_binding();
        let next = cuts.get(slot + 1).copied().unwrap_or(vma_end);
        let mut vma = Vma::new(VirtAddr::new(at), VirtAddr::new(next), prot, flags);
        vma.backing = Some(Binding {
            id: rec.id,
            handle: handle.clone(),
        });
        if rec.writable_shared() {
            inner.writable_shared += 1;
        }
        inner.bindings.push(rec);
        // Each successive cut starts higher than the preceding one.
        vmas.insert(index, vma);
    }
    drop(inner);
    // The range is the VMA that starts at `start`.
    Ok(Some(index + cuts.len() - usize::from(start > vma_start)))
}

/// Remove the leaves of file VMA `vmas[index]`. The caller keeps its binding
/// alive until the shared leaf batch is flushed, then removes the VMA.
pub(crate) fn unmap(
    vmas: &[Vma],
    index: usize,
    pt: &mut ProcessPageTable,
    leaves: &mut super::process_memory::LeafBatch,
) -> Result<(), &'static str> {
    let vma = &vmas[index];
    let (start, end) = (vma.start.as_u64(), vma.end.as_u64());
    let mut clean = true;
    let mut from = start;
    while let Some(page) = pt.next_mapped_page(from, end) {
        from = page.start_address().as_u64() + PAGE_SIZE;
        match pt.revoke_page(page) {
            Ok(Revoked::Absent) => {}
            Ok(Revoked::Leaf(leaf)) => leaves.push(leaf),
            Err(_) => clean = false,
        }
    }
    if !clean {
        return Err("File mapping entry custody disagreed");
    }
    Ok(())
}

/// The file of `vma` when it is a shared mapping that may be made writable.
/// PROCESS_MANAGER held.
pub(crate) fn shared_writer(vma: &Vma) -> Option<Arc<VNode>> {
    let binding = vma.backing.as_ref()?;
    let inner = binding.handle.map.state.inner.lock();
    let rec = inner.bindings.iter().find(|rec| rec.id == binding.id)?;
    (rec.shared && rec.may_write).then(|| binding.handle.clone())
}

/// mprotect of `[start, end)`, which must lie within one file VMA; returns
/// `Ok(false)` when `start` is not in a file VMA. The range is split out and
/// every entry in it removed, and faults install them again under the new
/// protection; a private copy is parked in its binding instead of being
/// lost. Everything that can fail, the private copies' references and the
/// split with room to park them, runs before the first change, so on error
/// the PTEs, bindings and VMAs are as they were. If an entry's custody
/// disagrees, its descriptor is still cleared, the old protection is kept and
/// the error is returned, as munmap does. PROCESS_MANAGER held.
pub(crate) fn protect(
    vmas: &mut Vec<Vma>,
    pt: &mut ProcessPageTable,
    start: u64,
    end: u64,
    prot: Protection,
) -> Result<bool, &'static str> {
    let Some(binding) = vmas
        .iter()
        .find(|vma| vma.start.as_u64() <= start && start < vma.end.as_u64())
        .and_then(|vma| vma.backing.as_ref())
    else {
        return Ok(false);
    };
    let handle = binding.handle.clone();
    // Private copies are the entries that do not map their cache page.
    let mut copies = Vec::new();
    let gains = {
        let mut inner = handle.map.state.inner.lock();
        let rec = inner
            .bindings
            .iter()
            .find(|rec| rec.id == binding.id)
            .ok_or("File binding missing from its reverse map")?;
        if rec.shared && prot.contains(Protection::WRITE) && !rec.may_write {
            return Err("Permission denied");
        }
        let mut from = start;
        while let Some(page) = pt.next_mapped_page(from, end) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            let index = rec.index(page.start_address().as_u64());
            if let Some((frame, _)) = pt.get_page_info(page) {
                if inner.pages.get(index).map(|page| page.frame) != Some(frame) {
                    copies
                        .try_reserve(1)
                        .map_err(|_| "Out of memory for mprotect")?;
                    copies.push((index, CachePage::retain(frame)?));
                }
            }
        }
        // Shared write authority this call adds is counted now, before any
        // change, so a root freeze either sees it or refuses it (DEV-44).
        let gains = rec.shared && prot.contains(Protection::WRITE) && !rec.writable_shared();
        if gains {
            inner.gain_writable_shared(&handle)?;
        }
        gains
    };
    let undo = |error: &'static str| {
        if gains {
            handle.map.state.inner.lock().writable_shared -= 1;
        }
        error
    };
    let index = isolate(vmas, start, end, copies.len()).map_err(|error| undo(error))?
        .ok_or_else(|| undo("Not a file VMA"))?;
    let binding = vmas[index].backing.as_ref().ok_or_else(|| undo("Not a file VMA"))?;
    // Commit: nothing below allocates. PROCESS_MANAGER is held throughout,
    // so no fault observes the binding and the VMA apart.
    let mut inner = binding.handle.map.state.inner.lock();
    let valid = pages(inner.mapped_size);
    let Some(rec) = inner.rec_mut(binding.id) else {
        if gains {
            inner.writable_shared -= 1;
        }
        return Err("File binding missing from its reverse map");
    };
    let mut clean = true;
    let mut leaves = super::process_memory::LeafBatch::new();
    let mut from = start;
    while let Some(page) = pt.next_mapped_page(from, end) {
        from = page.start_address().as_u64() + PAGE_SIZE;
        clean &= revoke_entry(pt, page, &mut leaves);
    }
    leaves.finish();
    // Every entry is gone either way, so the copies are parked for the next
    // fault to map again. A shrink may have dropped the parked copies past
    // its EOF since they were taken; those are released.
    for (index, page) in copies {
        if index < valid {
            let slot = rec.parked.partition_point(|(parked, _)| *parked < index);
            rec.parked.insert(slot, (index, page));
        }
    }
    if !clean {
        if gains {
            inner.writable_shared -= 1;
        }
        return Err("File mapping entry custody disagreed");
    }
    let was_writable = rec.writable_shared();
    rec.prot = prot;
    let now_writable = rec.writable_shared();
    // A gain was counted before the first change.
    if now_writable && !was_writable && !gains {
        inner.writable_shared += 1;
    }
    if was_writable && !now_writable {
        inner.writable_shared -= 1;
    }
    drop(inner);
    binding.handle.map.request_writeback();
    vmas[index].prot = prot;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Faults
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
    Execute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultOutcome {
    /// Not a file mapping, or an entry the copy-on-write path owns.
    NotFile,
    /// The access can be retried.
    Resolved,
    /// The access cannot complete; a user access raises this signal.
    Signal(u32),
    /// No frame could back the page. Until E3 chooses a victim by size, the
    /// faulting process gets SIGKILL, as before (E1 plan, 7.4).
    OutOfMemory,
}

impl FaultOutcome {
    /// The signal a user access raises for this outcome, if any.
    pub(crate) fn raised(self) -> Option<u32> {
        match self {
            FaultOutcome::Signal(signal) => Some(signal),
            FaultOutcome::OutOfMemory => Some(crate::signal::constants::SIGKILL),
            FaultOutcome::NotFile | FaultOutcome::Resolved => None,
        }
    }

    /// The outcome the fault handlers act on: `OutOfMemory` is SIGKILL.
    pub(crate) fn delivered(self) -> Self {
        match self {
            FaultOutcome::OutOfMemory => FaultOutcome::Signal(crate::signal::constants::SIGKILL),
            other => other,
        }
    }
}

/// As on Linux, a writable mapping is also readable.
fn permits(prot: Protection, access: Access) -> bool {
    match access {
        Access::Read => prot.contains(Protection::READ) || prot.contains(Protection::WRITE),
        Access::Write => prot.contains(Protection::WRITE),
        Access::Execute => prot.contains(Protection::EXEC),
    }
}

fn entry_permits(flags: PageTableFlags, access: Access) -> bool {
    flags.contains(PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE)
        && match access {
            Access::Read => true,
            Access::Write => flags.contains(PageTableFlags::WRITABLE),
            Access::Execute => !flags.contains(PageTableFlags::NO_EXECUTE),
        }
}

/// Entry flags for a private file page. The cache's frame is never writable;
/// a writable mapping of it is copy-on-write.
fn entry_flags(prot: Protection, writable: bool) -> PageTableFlags {
    let mut flags = crate::syscall::memory_common::prot_to_page_flags(prot);
    if !prot.contains(Protection::EXEC) {
        flags.insert(PageTableFlags::NO_EXECUTE);
    }
    if !writable {
        flags.remove(PageTableFlags::WRITABLE);
        if prot.contains(Protection::WRITE) {
            flags.insert(COW_FLAG);
        }
    }
    flags
}

/// Resolve a fault at `address` in `process`'s address space. PROCESS_MANAGER
/// held. The access is classified against the VMA's protection before EOF.
pub(crate) fn resolve_fault(process: &mut Process, address: u64, access: Access) -> FaultOutcome {
    let Some(table) = process.page_table.as_deref_mut() else {
        return FaultOutcome::NotFile;
    };
    resolve_page(table, &process.vmas, address, access)
}

/// Resolve through the owned table and VMA bindings without acquiring PM or
/// accessing a user virtual address. Signal-frame installation also uses this
/// for CLONE_VM threads, whose table and bindings belong to another row.
/// PROCESS_MANAGER is held; the file cache supplies the page without disk I/O.
pub(crate) fn resolve_page(
    pt: &mut ProcessPageTable,
    vmas: &[Vma],
    address: u64,
    access: Access,
) -> FaultOutcome {
    let Some(vma) = vmas
        .iter()
        .find(|vma| vma.start.as_u64() <= address && address < vma.end.as_u64())
    else {
        return FaultOutcome::NotFile;
    };
    let Some(binding) = vma.backing.as_ref() else {
        return FaultOutcome::NotFile;
    };
    if !permits(vma.prot, access) {
        return FaultOutcome::Signal(SIGSEGV);
    }
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    if let Some((_, flags)) = pt.get_page_info(page) {
        if entry_permits(flags, access) {
            // Installed by a racing fault after this one was taken.
            crate::memory::tlb::flush_user_page(
                pt.level_4_frame().start_address().as_u64(),
                page.start_address(),
            );
            return FaultOutcome::Resolved;
        }
        return FaultOutcome::NotFile;
    }
    let object = &binding.handle;
    let Some(mut inner) = object.map.state.inner.try_lock() else {
        // Delivery runs with interrupts masked. A contended cache requests a
        // retry, just like the in-progress size transition below.
        return FaultOutcome::Resolved;
    };
    let mapped_size = inner.mapped_size;
    let Some(rec) = inner.rec_mut(binding.id) else {
        return FaultOutcome::NotFile;
    };
    // The live VMA and binding must belong to this table, including when
    // delivery reached it through a CLONE_VM sibling. Never publish a leaf
    // from a retired or differently protected binding.
    if rec.space != pt.address_space()
        || address < rec.va
        || (address - rec.va) / PAGE_SIZE >= rec.pages
        || !permits(rec.prot, access)
    {
        return FaultOutcome::Signal(SIGSEGV);
    }
    let index = rec.index(address);
    if index >= pages(mapped_size) {
        // The filesystem has published a larger size that the transition has not yet
        // applied: retry until it has.
        if index < pages(object.size.load(Ordering::Acquire)) {
            return FaultOutcome::Resolved;
        }
        return FaultOutcome::Signal(SIGBUS);
    }
    let prot = rec.prot;
    let shared = rec.shared;
    if let Ok(slot) = rec.parked.binary_search_by_key(&index, |(index, _)| *index) {
        let frame = rec.parked[slot].1.frame;
        let exclusive = !super::frame_metadata::frame_is_shared(frame);
        if prot.contains(Protection::EXEC) {
            sync_executable(frame);
        }
        if pt
            .map_page(page, frame, entry_flags(prot, exclusive))
            .is_err()
        {
            return FaultOutcome::Signal(SIGBUS);
        }
        // The entry now holds its own reference.
        let parked = rec.parked.remove(slot);
        drop(inner);
        drop(parked);
        return FaultOutcome::Resolved;
    }
    let Ok(frame) = inner.fault_frame(index) else {
        return FaultOutcome::Signal(SIGBUS);
    };
    object.map.state.resident.store(true, Ordering::Release);
    if prot.contains(Protection::EXEC) {
        inner.make_executable(index);
    }
    if shared && prot.contains(Protection::WRITE) {
        let cached = inner.pages.get_mut(index).expect("resident file page");
        cached.dirty = true;
        cached.gen = cached.gen.wrapping_add(1);
        // Stores through this entry change the bytes without a fault.
        cached.icache_clean = false;
        object.map.state.dirty.store(true, Ordering::Release);
    }
    if pt.map_page(page, frame, entry_flags(prot, shared)).is_err() {
        return FaultOutcome::Signal(SIGBUS);
    }
    FaultOutcome::Resolved
}

/// Resolve a user-address fault taken under the page table rooted at `root`,
/// and raise the signal of an unresolvable user-mode access in the faulting
/// thread's process. PROCESS_MANAGER held.
pub(crate) fn handle_fault(
    manager: &mut ProcessManager,
    root: u64,
    address: u64,
    access: Access,
    user_thread: Option<u64>,
) -> FaultOutcome {
    // A fork copying this address space keeps it unchanged until it is done
    // (`fork_copy`): the access runs again and faults again.
    if super::fork_copy::copying(root) {
        return FaultOutcome::Resolved;
    }
    let outcome = match manager.find_process_by_cr3_mut(root) {
        Some((_, owner)) => resolve_fault(owner, address, access),
        None => return FaultOutcome::NotFile,
    };
    if let (FaultOutcome::Signal(signal), Some(tid)) = (outcome, user_thread) {
        let target = match manager.find_process_by_thread_mut(tid) {
            Some((_, process)) => Some(process),
            None => manager
                .find_process_by_cr3_mut(root)
                .map(|(_, owner)| owner),
        };
        if let Some(process) = target {
            // A mapping that forbids the access, or a page past the file's end.
            let code = if signal == SIGSEGV {
                crate::signal::constants::SEGV_ACCERR
            } else {
                crate::signal::constants::BUS_ADRERR
            };
            process
                .signals
                .force_signal(signal, crate::signal::types::SigInfo::fault(code, address));
        }
    }
    outcome
}

