//! File mappings with shared dirty-page custody.
//!
//! Each VNode carries a cache of resident file pages and a reverse map of
//! the bindings (one per file VMA) that may map them. Page-table entries are
//! installed from the cache, by faults and, for an image exec maps through
//! its cache, by exec into the unpublished table (`ExecImage`). Everything
//! that runs after the disk has changed only removes entries, so no step
//! there can fail for want of memory once the new size is on disk.
//!
//! The FileCache (docs/plans/e3-page-cache.md 4, E3-6): the pages are a radix
//! tree of frames (`PageMap`), each frame's flags and LRU links in its frame
//! metadata (4.4). A `Native` filesystem's cache keeps its clean pages after
//! their bindings and VNodes go (its mount's cache index keeps the cache,
//! 4.2); reclaim takes clean pages that no binding covers and no population
//! claims, from the zones' LRU lists (12), through the page-cache shrinker
//! and the page daemon. A `MappedOnly` filesystem's cache keeps today's
//! eviction of unbound pages at unbind (6.5).
//!
//! Running images do not change (docs/plans/e3-page-cache.md 10.3): while an
//! exec binding or an exec load exists (`deny_write`), a write-open, a
//! truncation and a shared mapping with write authority are refused with
//! ETXTBSY, and an exec of a file with writers (`writers`) copies its pages
//! instead of sharing the cache's.
//!
//! A file that backs a loop device that can be written (`DiskFile`,
//! docs/devices/loop-devices.md) refuses a shared mapping with write authority
//! with ETXTBSY too. Write-opens stay allowed, and BreenFS refuses the write
//! or truncation itself.
//!
//! A binding's pages: for every binding and every file page index `i` in its range
//! below the mapped page count, `i` is resident in the cache, or `i` is a
//! Hole (a page an EOF extension made valid and no write has reached since,
//! whose bytes are zero), or `i` is poisoned (its bytes are unknown until
//! re-read), or `i` is absent. A fault maps the resident page, gives a Hole a
//! zero frame of its own and maps it, or raises SIGBUS for a poisoned page.
//! An absent index's bytes are unknown. A fault that may park (E3-11) reads
//! it from the filesystem with no VM lock held and runs the access again; a
//! fault that may not park is SIGBUS, counted in `absent_bound`, and never a
//! page of zeros (docs/plans/e3-page-cache.md, sections 5.1, 5.3 and 9.2).
//! Before E3-11 mmap populated its whole range, so no bound index was
//! absent; now mmap populates only what it is asked to (9.1, `mmap_populates`).
//! claim-lint:ok: normative invariant of docs/plans/e3-page-cache.md 5.3, enforced by MapInner::fault_frame and checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
//!
//! Allocation: the hooks that run after the disk changes (commit, failed
//! write invalidation, the EOF transition and revocation) use capacity the
//! write or resize reserved before them. The tree stores into nodes reserved
//! before the change, and the Hole set and the poison set are sorted vectors
//! for that reason: inserting into reserved capacity, draining a range and
//! truncating do not allocate. The one
//! exception is a growth that a filesystem did not prepare (ext2's
//! preallocation): its transition tries to reserve the Hole room itself, and
//! the pages it cannot record stay absent.
//!
//! Lock order: filesystem, the address space's mapping lock, its page-table
//! lock, VNode table, `MapState`, zone LRU lists, frame ledger and allocator
//! (`memory::address_space_core`, E2.8); reclaim takes a `MapState` only
//! with `try_lock`, after releasing the lists (12.3). A fault tries
//! `MapState` under the page-table lock. Revocation finds a binding's
//! address space through PROCESS_MANAGER with no cache lock held, then takes
//! the page-table lock before `MapState`. The VNode table may take
//! `MapState` without PM.
//! The exec/mmap binding gate is acquired after a transfer lease and before
//! filesystem/PROCESS_MANAGER guards. It spans the image copy, separately from
//! the page-cache mutex. No disk I/O runs under PROCESS_MANAGER or that mutex. No path
//! takes a filesystem guard with PROCESS_MANAGER held: a fault fills with no
//! VM lock and no PROCESS_MANAGER held (`FaultFill`), and mmap releases
//! PROCESS_MANAGER before taking the mount guard.
//! claim-lint:ok: Lock and fault contract in docs/fs/breenfs-design.md section 1.1.

#[cfg(not(target_arch = "x86_64"))]
use super::arch_stub::{Page, PageTableFlags, PhysAddr, PhysFrame, Size4KiB, VirtAddr};
use crate::fs::errno::Errno;
use crate::fs::vfs::{CachePolicy, DirectRead, FileSystem, MappingIo, MappingRead, ReadTarget, VNode, WriteBytes};
use crate::fs::vfs::mount_table::MountPin;
use alloc::{boxed::Box, collections::VecDeque, sync::{Arc, Weak}};
use crate::memory::{
    lru::{self, PageLinks},
    page_tree::{Entry, Node, NodeList, NodeSource, PageTree, Slot, Tag},
    process_memory::{ProcessPageTable, Revoked, COW_FLAG},
    readahead::{self, Cost, Readahead},
    vma::{MmapFlags, Protection, RangeEnd, Vma},
};
use crate::process::{Process, ProcessId};
use crate::task::first_use::FirstUse;
use crate::task::kthread::{service, KthreadHandle};
use crate::task::thread::ThreadState;
use crate::sync::{Progress, SleepReadGuard, SleepRwLock, SleepWriteGuard, SpinLock};
use crate::task::waitqueue::WaitQueue;
use alloc::vec::Vec;
use super::vma_index::{VmaId, VmaIndex};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;
#[path = "file_map_retire.rs"]
mod file_map_retire;
#[path = "file_map_disk.rs"]
mod file_map_disk;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    PhysAddr, VirtAddr,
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
/// The same of one that writes nothing more, which is EROFS.
pub(crate) const STOPPED: &str = "Read-only filesystem";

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

static WRITING: AtomicU64 = AtomicU64::new(0);

/// Pages currently being staged, proc_vmstat(5) nr_writeback.
pub(crate) fn writeback_pages() -> u64 {
    WRITING.load(core::sync::atomic::Ordering::Relaxed)
}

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

/// Cache pages a read copied that it did not fill itself (`read_hits` in
/// `/proc/breenix/pagecache`): the page cache's counterpart of the buffer
/// cache's `hits` row in `/proc/block/cache` (DEV-357(3c)).
static READ_HITS: AtomicU64 = AtomicU64::new(0);

/// The `read_hits` count of `/proc/breenix/pagecache`.
pub(crate) fn read_hits() -> u64 {
    READ_HITS.load(Ordering::Relaxed)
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
/// running image or of a loop device's file; mmap reports it as ETXTBSY.
pub(crate) const TEXT_BUSY: &str = "Text file busy";

/// The pages a fault on an absent page reads in one request: 64 KiB of the
/// file (docs/plans/e3-page-cache.md 9.4).
pub(crate) const CLUSTER_PAGES: u64 = 64 * 1024 / PAGE_SIZE;

/// The pages of a fault-around block (docs/plans/e3-page-cache.md 9.3).
pub(crate) const AROUND_PAGES: u64 = 16;
// The 512 entries of a last-level page table are whole blocks, so the pages
// around a fault are all in the table that maps the faulted page.
const _: () = assert!(512 % AROUND_PAGES == 0);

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
    /// Weak, so a cache its mount's index keeps does not keep the mount
    /// (docs/plans/e3-page-cache.md 4.2); each VNode holds its filesystem,
    /// and a VNode that takes a kept cache over points it at its own.
    filesystem: Mutex<Weak<dyn FileSystem>>,
    /// The filesystem keeps clean pages after their bindings (`retains`).
    native: bool,
    /// The incarnation's I/O lock (docs/plans/e3-page-cache.md 7.3): a read
    /// through the cache holds it shared, and a write or a truncation holds
    /// it exclusive, so one sees another's effects whole or not at all (POSIX
    /// XSH 2.9.7). It is the outermost lock of those paths (15): a fill does
    /// not take it, and a path holding a VM lock or the map lock does not
    /// take it.
    /// claim-lint:ok: tests/page_cache_lock_order_structure.rs pins its takers and their order.
    io: SleepRwLock<()>,
    /// The readahead state of the reads through this cache (8.1, E3-7).
    stream: SpinLock<Readahead>,
    inner: Mutex<MapInner>,
    /// Exec copies exclude new mmap publication without holding the page-map lock.
    binding_gate: spin::RwLock<()>,
    /// Threads sleeping until `binding_gate` is released.
    binding_waiters: WaitQueue,
    /// Moves when the cache has come to the size that the filesystem published
    /// (`transition`). A fault past the size that the cache still has sleeps here.
    sized: Progress,
    eviction_pending: AtomicBool,
    resident: AtomicBool,
    dirty: AtomicBool,
    writeback_pending: AtomicBool,
    writeback_requests: AtomicU64,
    disk_epoch: AtomicU64,
    disk_write_seq: AtomicU64,
    syncers: AtomicUsize,
    /// A fault is taking a frame for a Hole (`FileFrames::claim_hole`).
    hole_claimed: AtomicBool,
    /// The filesystem generation that last changed a page or the inode
    /// (docs/plans/e3-page-cache.md 11.6, `last_dirty_gen`): an fsync of a
    /// file whose last change is durable joins no generation.
    last_change: AtomicU64,
    /// The writeback error sequence (11.6, `wb_err`): advanced when a
    /// generation that held the file's changes fails. Each open file
    /// description records the sequence it has seen.
    wb_err: AtomicU64,
    /// Where a directory was when rmdir(2) removed it, for a process that is
    /// still in it.
    removed: spin::Once<Box<RemovedFrom>>,
    /// The most removed directories, one in the other, by which one keeps this directory.
    kept_by: AtomicU32,
}

/// How many directories a removed one keeps, each for having been in the last. It bounds
/// the memory that one open directory can hold, and the calls by which they are let go.
const KEPT_ABOVE: u32 = 16;

/// The last place of a removed directory. The filesystem records it under the
/// lock of the removal: later, another directory can have the inode number.
/// `incarnation` tells whether an inode with the parent's number is still the
/// parent.
pub struct RemovedFrom {
    pub parent: u64,
    pub incarnation: u64,
    pub name: Vec<u8>,
    /// Keeps the parent for `..`, also when it is removed as well. It goes with
    /// the removed directory. None where `MapState::keeps_above` says no: then
    /// `..` leads to the parent for as long as that is there.
    _hold: Option<Arc<dyn core::any::Any + Send + Sync>>,
}

impl RemovedFrom {
    /// None without the memory for it.
    pub fn new(
        parent: u64,
        incarnation: u64,
        name: &[u8],
        hold: Option<Arc<dyn core::any::Any + Send + Sync>>,
    ) -> Option<Box<Self>> {
        let mut kept = Vec::new();
        kept.try_reserve_exact(name.len()).ok()?;
        kept.extend_from_slice(name);
        Box::try_new(Self { parent, incarnation, name: kept, _hold: hold }).ok()
    }
}

impl MapShared {
    /// Ask the filesystem service to run an eviction pass, while the
    /// filesystem is still mounted.
    fn request_eviction(&self) {
        let filesystem = self.filesystem.lock().upgrade();
        if let Some(filesystem) = filesystem {
            filesystem.request_eviction();
        }
    }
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
    binding_waiters: &'a WaitQueue,
}

impl Drop for MapBindingGate<'_> {
    fn drop(&mut self) {
        match self.held.take() {
            Some(GateHold::Exclusive(guard)) => drop(guard),
            Some(GateHold::Shared(guard)) => drop(guard),
            None => {}
        }
        self.binding_waiters.notify_all();
    }
}

#[derive(Debug)]
struct MapInner {
    /// The EOF the bindings honour. Equal to the inode's published size
    /// except while a size transition is between publication and this update.
    mapped_size: u64,
    pages: PageMap,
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
    /// Loop devices that write this file (`DiskFile`).
    disks: usize,
    writeback_cursor: u64,
    /// The request generation the traversal at `writeback_cursor` began
    /// under. A traversal that ends under a newer one starts over.
    writeback_epoch: u64,
    /// An observer adopted a newer generation while bindings or claims held
    /// some of these pages, which hold the older one's bytes: they go as
    /// their last binding or claim does (`drop_stale_view`).
    stale_view: bool,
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
    /// The record of a window's fill failure, for the reads that wait on it
    /// (5.1). It is a readahead window's alone: demands wait only on those
    /// claims.
    outcome: Option<Arc<WindowOutcome>>,
}

/// What a readahead window's failed fill leaves for the reads that waited on
/// its claim (docs/plans/e3-page-cache.md 5.1, 7.1 step 3): the first page it
/// did not publish, and the errno. A window that is dropped or retired
/// leaves it empty, because a canceled claim leaves its pages Absent for the
/// demand to fill (5.2). The claim and each waiter hold it, so it outlives
/// the claim for exactly the waiters of that fill.
#[derive(Debug, Default)]
struct WindowOutcome {
    /// The failed page plus one; 0 while no fill of the window has failed.
    failed: AtomicU64,
    errno: AtomicI32,
}

impl WindowOutcome {
    /// The window's first fill failure; later ones are not kept. Its one
    /// writer is the window's own fill, which ends at its first failure.
    fn fail(&self, page: u64, errno: Errno) {
        if self.failed.load(Ordering::Relaxed) != 0 {
            return;
        }
        self.errno.store(errno.0, Ordering::Relaxed);
        let _ = self.failed.compare_exchange(0, page.saturating_add(1), Ordering::Release, Ordering::Relaxed);
    }

    fn failure(&self) -> Option<(u64, Errno)> {
        let failed = self.failed.load(Ordering::Acquire);
        (failed != 0).then(|| (failed - 1, Errno(self.errno.load(Ordering::Relaxed))))
    }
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
    version: u32,
    staged: Option<u64>,
}

/// One frame reference held by the cache's tree, by a parked private copy,
/// by a fill batch or by a reclaim scan's isolation (one leaf reference of
/// the frame's; docs/plans/e3-page-cache.md 4.4).
#[derive(Debug)]
struct CachePage {
    frame: PhysFrame,
}

impl CachePage {
    fn retain(frame: PhysFrame) -> Result<Self, &'static str> {
        super::frame_allocator::acquire_leaf_mapping(frame)?;
        Ok(Self { frame })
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

    /// The reference a tree held to `frame`, given back by its removal.
    ///
    /// # Safety
    ///
    /// The caller owns that reference: a store handed it to the tree
    /// (`PageMap::insert_reserved`) and this removal took the entry out.
    unsafe fn adopt(frame: PhysFrame) -> Self {
        Self { frame }
    }

    fn ptr(&self) -> *mut u8 {
        frame_ptr(self.frame)
    }
}

impl Drop for CachePage {
    fn drop(&mut self) {
        if super::frame_metadata::frame_decref(self.frame) {
            super::frame_allocator::deallocate_leaf_frame(self.frame);
        }
    }
}

/// One filesystem generation's reference to the frame that holds its bytes
/// for one file page (docs/plans/e3-page-cache.md 11.1, E3-8). A write
/// through the cache (`CacheWrite`) gives the open generation the cache's own
/// frame; a mapped admission, or a write while a shared writable binding can
/// store into the cache's frame, gives it a frame of its own.
///
/// The slot lock orders a frozen generation's drain (`copy_to_uninit`) against the
/// write that gives that generation a copy before changing the cache's frame
/// in place (`CacheWrite::give_copy`), so the drain reads the generation's
/// bytes whole. Every other access runs under the filesystem exclusion,
/// which orders every change of a generation's frame and of the bytes of the
/// cache frames it shares.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_write_during_the_drain_leaves_every_crash_image_g_or_g_minus_one.
pub struct GenFrame {
    page: Mutex<CachePage>,
}

impl GenFrame {
    fn of(page: CachePage) -> Self {
        Self { page: Mutex::new(page) }
    }

    /// A zeroed frame of the generation's own.
    pub(crate) fn zeroed() -> Result<Self, Errno> {
        CachePage::allocate().map(Self::of).map_err(|_| Errno(crate::syscall::errno::ENOMEM))
    }

    fn frame(&self) -> PhysFrame {
        self.page.lock().frame
    }

    /// The page's bytes.
    ///
    /// The caller holds the filesystem exclusion: a frame this slot shares is
    /// changed, and the slot's frame replaced, only under it.
    pub(crate) fn bytes(&self) -> &[u8] {
        let ptr = self.page.lock().ptr();
        // SAFETY: the slot keeps a reference to the frame until a
        // `give_copy` under the caller's exclusion replaces it; a page.
        unsafe { core::slice::from_raw_parts(ptr, PAGE_SIZE as usize) }
    }

    /// The page's bytes, to change a frame of the generation's own before
    /// any other holder can see it.
    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        let ptr = self.page.get_mut().ptr();
        // SAFETY: `&mut self` excludes every other access to this slot, and a
        // frame of the generation's own is reached only through it; a page.
        // claim-lint:ok: kernel/src/memory/file_map.rs GenFrame::zeroed and CacheWrite::publish, the holders of a frame of the generation's own.
        unsafe { core::slice::from_raw_parts_mut(ptr, PAGE_SIZE as usize) }
    }

    /// Copy the page's first `out.len()` bytes, at most a page, into `out`
    /// under the slot lock, initializing them: a frozen generation's drain,
    /// which holds no filesystem lock, staging a run in place. Returns the
    /// bytes it initialized.
    pub(crate) fn copy_to_uninit<'o>(&self, out: &'o mut [core::mem::MaybeUninit<u8>]) -> &'o mut [u8] {
        let page = self.page.lock();
        let length = out.len().min(PAGE_SIZE as usize);
        let to = out.as_mut_ptr().cast::<u8>();
        // SAFETY: the slot lock keeps this reference to the frame; `length`
        // is at most a page, and `out` holds at least `length` bytes.
        unsafe { core::ptr::copy_nonoverlapping(page.ptr(), to, length) };
        // SAFETY: the copy above initialized these `length` bytes of `out`.
        unsafe { core::slice::from_raw_parts_mut(to, length) }
    }

    /// Whether this slot holds the cache frame `CacheWrite::frame_of` named.
    pub(crate) fn is(&self, frame: u64) -> bool {
        frame_pfn(self.frame()) == frame
    }
}

/// A write of pages `[first, first + pages.len())` through a `Native`
/// cache, prepared before anything changes (docs/plans/e3-page-cache.md 7.2,
/// step 2; E3-8): the frame each page's bytes go to, the generation's
/// reference to it, the tree nodes the absent pages take, and the copies a
/// frozen generation that shares one of these frames is given. Preparation
/// may fail and changes nothing; `publish` changes the cache and cannot fail.
/// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_write_refused_a_frame_keeps_the_earlier_write.
pub(crate) struct CacheWrite {
    first: u64,
    pages: Vec<WritePage>,
    nodes: NodeList<CacheNodes>,
    /// No binding could store into the cache's frames at preparation, so
    /// the generation shares them; else it keeps frames of its own.
    shared: bool,
}

/// One page of a `CacheWrite`.
struct WritePage {
    /// The frame the bytes go to: a reference to the tree's frame, which
    /// keeps reclaim off it until the write ends, or a new frame.
    frame: CachePage,
    /// For a page absent at preparation, the reference to `frame` the tree
    /// takes when the page enters it.
    insert: Option<CachePage>,
    /// The generation's reference: to `frame` when it is shared, else to a
    /// frame of its own.
    generation: GenFrame,
    /// A frame for the frozen generation that shares `frame`
    /// (`reserve_copy`), which `give_copy` hands it.
    copy: Option<CachePage>,
}

impl CacheWrite {
    /// The cache frame the write changes for page `index`, as `GenFrame::is`
    /// names frames.
    pub(crate) fn frame_at(&self, index: u64) -> Option<u64> {
        let page = self.pages.get(index.checked_sub(self.first)? as usize)?;
        Some(frame_pfn(page.frame.frame))
    }

    /// The number of pages the write publishes.
    pub(crate) fn len(&self) -> usize {
        self.pages.len()
    }

    /// Take a frame now for the frozen generation that shares page
    /// `index`'s frame, so the write can give it a copy (`give_copy`).
    pub(crate) fn reserve_copy(&mut self, index: u64) -> Result<(), Errno> {
        let Some(page) = index.checked_sub(self.first).and_then(|n| self.pages.get_mut(n as usize)) else {
            return Ok(());
        };
        if page.copy.is_none() {
            page.copy = Some(CachePage::allocate().map_err(|_| Errno(crate::syscall::errno::ENOMEM))?);
        }
        Ok(())
    }

    /// Give `frozen`, a frozen generation's slot that shares page `index`'s
    /// frame, the frame `reserve_copy` took, holding that frame's bytes, so
    /// the write can change the cache's frame in place while the frozen
    /// generation keeps its stable copy (11.2; the cache's frame is not
    /// replaced, so no mapping of it needs revoking, 5.4). Allocates nothing.
    /// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_mapping_of_a_writeback_page_sees_the_later_write and a_shrink_during_the_drain_keeps_the_frozen_page_whole.
    pub(crate) fn give_copy(&mut self, index: u64, frozen: &GenFrame) {
        let Some(page) = index.checked_sub(self.first).and_then(|n| self.pages.get_mut(n as usize)) else {
            return;
        };
        let Some(copy) = page.copy.take() else { return };
        let mut slot = frozen.page.lock();
        if slot.frame != page.frame.frame {
            return;
        }
        // SAFETY: both are page frames; the slot lock keeps the drain off
        // the frozen generation's frame while it is replaced.
        unsafe { core::ptr::copy_nonoverlapping(slot.ptr(), copy.ptr(), PAGE_SIZE as usize) };
        let old = core::mem::replace(&mut *slot, copy);
        drop(slot);
        drop(old);
    }

    /// Change the cache's pages: each page takes its bytes from `apply`,
    /// a page absent at preparation enters the tree, and each page the
    /// generation shares is marked as generation `generation`'s (`PAGE_IN_GENERATION`).
    /// Returns each page's reference for the generation's dirty map. Marks
    /// the population claims on the range and drops its Holes, as
    /// `commit_write` does. Allocates nothing.
    /// claim-lint:ok: kernel/src/memory/file_map.rs CacheWrite::publish, which stores with the nodes prepare_cache_write reserved.
    pub(crate) fn publish(
        mut self,
        map: &MapState,
        generation: u64,
        mut apply: impl FnMut(u64, &mut [u8]),
    ) -> impl Iterator<Item = (u64, GenFrame)> {
        let first = self.first;
        let last = first + self.pages.len() as u64;
        let mut nodes = core::mem::take(&mut self.nodes);
        let mut pages = core::mem::take(&mut self.pages);
        #[cfg(test)]
        fill_window::committing(first);
        {
            let mut inner = map.state.inner.lock();
            inner.mark_populating(first, last);
            inner.drop_holes(first, last);
            for (n, page) in pages.iter_mut().enumerate() {
                let index = first + n as u64;
                let ours = page.frame.frame;
                if let Some(insert) = page.insert.take() {
                    // A refused store keeps the page out of the tree, and the
                    // generation then keeps the bytes in `frame` (below).
                    if let Err(refused) = inner.pages.insert_from(index, insert, &mut nodes) {
                        drop(refused);
                    }
                }
                let Some(current) = inner.pages.get(index).map(|cached| cached.frame) else {
                    // SAFETY: the write references `ours`; a page.
                    let bytes = unsafe { core::slice::from_raw_parts_mut(frame_ptr(ours), PAGE_SIZE as usize) };
                    apply(index, bytes);
                    if !self.shared {
                        page.generation.bytes_mut().copy_from_slice(bytes);
                    }
                    continue;
                };
                // SAFETY: the tree references `current`, a page; the map lock
                // orders this change with faults and population merges.
                let bytes = unsafe { core::slice::from_raw_parts_mut(frame_ptr(current), PAGE_SIZE as usize) };
                apply(index, bytes);
                if let Some(cached) = inner.pages.get(index) {
                    cached.set(PAGE_CODE_SYNCED, false);
                }
                inner.sync_if_executable(index);
                if self.shared && current == ours {
                    inner.pages.set_gen(index, generation);
                    continue;
                }
                // The generation keeps a frame of its own with the page's
                // final bytes: a shared writable binding can store into the
                // cache's frame, or the tree took another frame meanwhile.
                page.generation.bytes_mut().copy_from_slice(bytes);
                inner.pages.clear_gen(index);
            }
            map.state.resident.store(!inner.pages.is_empty() || !inner.poisoned.is_empty(), Ordering::Release);
        }
        nodes.release(&mut CacheNodes);
        map.note_change(generation);
        pages.into_iter().enumerate().map(move |(n, page)| (first + n as u64, page.generation))
    }
}

impl Drop for CacheWrite {
    fn drop(&mut self) {
        self.nodes.release(&mut CacheNodes);
    }
}

/// A cache frame's descriptor: its frame metadata entry, whose page-cache
/// fields (docs/plans/e3-page-cache.md 4.4) name its owner and index and hold
/// its page flags and LRU links.
type Desc = super::frame_meta::FrameMeta;

fn desc(frame: PhysFrame) -> &'static Desc {
    super::frame_allocator::frame_desc(frame).expect("a cache frame has frame metadata")
}

fn frame_ptr(frame: PhysFrame) -> *mut u8 {
    (super::physical_memory_offset().as_u64() + frame.start_address().as_u64()) as *mut u8
}

fn frame_pfn(frame: PhysFrame) -> u64 {
    frame.start_address().as_u64() / PAGE_SIZE
}

fn frame_of(pfn: u64) -> PhysFrame {
    PhysFrame::containing_address(PhysAddr::new(pfn * PAGE_SIZE))
}

/// The zone whose LRU lists hold a cache page (12.1).
fn page_zone(desc: &Desc) -> usize {
    usize::from(desc.zone()).min(super::zone::ZONES - 1)
}

/// The zones' LRU lists of file pages, each behind its own lock, taken with
/// interrupts masked (12.1). Nothing allocates, sleeps or takes another lock
/// under one, so a reclaim scan in any allocation context may take it.
/// claim-lint:ok: kernel/src/memory/file_map.rs lru_insert, lru_remove and reclaim, the with_lru callers.
static LRUS: [crate::sync::IrqSpinLock<lru::Lru>; super::zone::ZONES] =
    [crate::sync::IrqSpinLock::new(lru::Lru::new()), crate::sync::IrqSpinLock::new(lru::Lru::new())];
/// Each zone's list lengths as the last lock hold left them, for the
/// shrinker's count and `/proc/breenix/pagecache`.
static LRU_LENGTHS: [[AtomicUsize; 2]; super::zone::ZONES] =
    [[AtomicUsize::new(0), AtomicUsize::new(0)], [AtomicUsize::new(0), AtomicUsize::new(0)]];

/// Run `f` on zone `zone`'s lists under their lock: waiting for it, or with
/// `try_lock` when `wait` is false, returning `None` if it is busy.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs reclaim_keeps_an_eager_mapping_before_its_first_touch.
fn with_lru<R>(zone: usize, wait: bool, f: impl FnOnce(&mut lru::Lru) -> R) -> Option<R> {
    let mut lists = if wait { LRUS[zone].lock() } else { LRUS[zone].try_lock()? };
    let result = f(&mut lists);
    LRU_LENGTHS[zone][0].store(lists.inactive_len(), Ordering::Relaxed);
    LRU_LENGTHS[zone][1].store(lists.active_len(), Ordering::Relaxed);
    Some(result)
}

/// The zones a reclaim pass scans.
fn lru_zones() -> core::ops::Range<usize> {
    0..super::zone::ZONES
}

/// Each zone's inactive and active list lengths.
pub(crate) fn lru_lengths() -> [[usize; 2]; super::zone::ZONES] {
    core::array::from_fn(|zone| core::array::from_fn(|list| LRU_LENGTHS[zone][list].load(Ordering::Relaxed)))
}

/// A cache page's flags in its descriptor's `pflags`, above the LRU
/// bits of `lru.rs`, which hold the low byte (docs/plans/e3-page-cache.md 4.4).
/// Mapped stores not yet written back (the tree's DIRTY tag mirrors it).
const PAGE_DIRTY: u32 = 1 << 8;
/// (10.4) The instruction cache was made coherent with these
/// bytes when the page was last mapped executable, and they have not been
/// written since.
const PAGE_CODE_SYNCED: u32 = 1 << 9;
/// (8.2) The first page past a stream's demand in the window the
/// worker filled; the stream's demand that reaches it queues the next window.
const PAGE_NEXT_WINDOW: u32 = 1 << 10;
/// A writeback snapshot of the page's current version was staged, without a
/// writable binding (the receipt today's mapped writeback keeps).
const PAGE_STAGED: u32 = 1 << 11;
/// The receipt names the generation that holds the staged bytes
/// (`dirty_gen`).
const PAGE_STAGED_GEN: u32 = 1 << 12;
/// (docs/plans/e3-page-cache.md 5.1, 11.1, E3-8) The page holds the
/// bytes a `write()` gave filesystem generation `dirty_gen`, whose dirty map
/// shares this frame: Dirty while that generation is open, Writeback once it
/// froze, until the open view adopts it (`adopt_generation`). The tree's
/// WRITEBACK tag mirrors it. Reclaim and the clean-page drops keep the page.
const PAGE_IN_GENERATION: u32 = 1 << 13;
/// The page's write-back never finds the disk full: the file has all of its
/// blocks (`FileSystem::reserve`). Until then no program stores into it through
/// a mapping. A page that gets more blocks, as the file grows, loses this.
const PAGE_RESERVED: u32 = 1 << 14;

/// Pages the caches hold (`resident_pages` in `/proc/breenix/pagecache`).
static RESIDENT_PAGES: AtomicU64 = AtomicU64::new(0);
/// Reclaim's counts (16): pages its scans looked at, isolated and freed, and
/// passes refused because a zone's lists were busy.
static RECLAIM_SCANNED: AtomicU64 = AtomicU64::new(0);
static RECLAIM_ISOLATED: AtomicU64 = AtomicU64::new(0);
static RECLAIM_FREED: AtomicU64 = AtomicU64::new(0);
static RECLAIM_BUSY: AtomicU64 = AtomicU64::new(0);

/// `resident_pages` and reclaim's scanned, isolated, freed and busy counts.
pub(crate) fn cache_counts() -> [u64; 5] {
    [&RESIDENT_PAGES, &RECLAIM_SCANNED, &RECLAIM_ISOLATED, &RECLAIM_FREED, &RECLAIM_BUSY]
        .map(|count| count.load(Ordering::Relaxed))
}

/// Tree nodes come from the kernel heap, which since E1-9 serves a layout of
/// this size from its slab classes (docs/plans/e3-page-cache.md 4.3).
struct CacheNodes;

// SAFETY: every instance allocates from, and frees to, the one global
// allocator, with the layout of one `Node`.
// claim-lint:ok: kernel/src/memory/file_map.rs CacheNodes::alloc_node and free_node.
unsafe impl NodeSource for CacheNodes {
    fn alloc_node(&mut self) -> Option<core::ptr::NonNull<Node>> {
        // SAFETY: a `Node` has a nonzero size.
        core::ptr::NonNull::new(unsafe { alloc::alloc::alloc(core::alloc::Layout::new::<Node>()) }.cast())
    }

    unsafe fn free_node(&mut self, node: core::ptr::NonNull<Node>) {
        // SAFETY: `alloc_node` allocated it with this layout.
        unsafe { alloc::alloc::dealloc(node.as_ptr().cast(), core::alloc::Layout::new::<Node>()) }
    }
}

/// The LRU links of cache pages, in their descriptors: the `use` words and
/// the low byte of `pflags` (docs/plans/e3-page-cache.md 4.4, 12.1).
struct DescLinks;

impl PageLinks for DescLinks {
    fn links(&self, page: u64) -> lru::Links {
        let desc = desc(frame_of(page));
        lru::Links { prev: desc.link_prev(), next: desc.link_next(), bits: desc.pflags() as u8 }
    }

    fn set_links(&mut self, page: u64, links: lru::Links) {
        let desc = desc(frame_of(page));
        desc.set_link_prev(links.prev);
        desc.set_link_next(links.next);
        let mut word = desc.pflags();
        while let Err(seen) = desc.pflags_exchange(word, word & !0xff | u32::from(links.bits)) {
            word = seen;
        }
    }

    fn compare_exchange_bits(&self, page: u64, current: u8, new: u8) -> Result<(), u8> {
        let desc = desc(frame_of(page));
        let mut word = desc.pflags();
        loop {
            if word as u8 != current {
                return Err(word as u8);
            }
            match desc.pflags_exchange(word, word & !0xff | u32::from(new)) {
                Ok(_) => return Ok(()),
                Err(seen) => word = seen,
            }
        }
    }
}

/// A new cache page enters its zone's inactive list (12.1).
fn lru_insert(frame: PhysFrame) {
    let zone = page_zone(desc(frame));
    let _ = with_lru(zone, true, |lists| lists.insert(&mut DescLinks, frame_pfn(frame)));
}

/// A page leaves its cache's tree: off its list, unless a reclaim scan has
/// it isolated, which then takes it off (`reclaim`). Its descriptor stops
/// naming the cache under the lists' lock, so a scan's putback, which reads
/// the owner under that lock, sees the removal and does not list it again.
fn lru_remove(frame: PhysFrame) {
    let desc = desc(frame);
    let pfn = frame_pfn(frame);
    let isolated = with_lru(page_zone(desc), true, |lists| {
        let bits = DescLinks.links(pfn).bits;
        if bits & lru::LISTED != 0 {
            let _ = lists.remove(&mut DescLinks, pfn);
        }
        desc.set_cache(0, 0);
        bits & lru::HELD != 0
    })
    .unwrap_or(false);
    if !isolated {
        desc.clear_links();
    }
}

/// A lookup of a cache page for mapping sets `USED` (12.1).
fn mark_referenced(frame: PhysFrame) {
    lru::record_use(&DescLinks, frame_pfn(frame));
}

/// A page in a cache's tree: its frame, whose descriptor holds its flags.
#[derive(Clone, Copy, Debug)]
struct PageRef {
    frame: PhysFrame,
}

impl PageRef {
    fn desc(self) -> &'static Desc {
        desc(self.frame)
    }

    fn ptr(self) -> *mut u8 {
        frame_ptr(self.frame)
    }

    /// Newer than the disk: mapped stores not yet written back, or a
    /// generation's write() bytes not yet adopted (`PAGE_IN_GENERATION`).
    fn dirty(self) -> bool {
        self.desc().pflags() & (PAGE_DIRTY | PAGE_IN_GENERATION) != 0
    }

    fn has(self, flag: u32) -> bool {
        self.desc().pflags() & flag != 0
    }

    fn set(self, flag: u32, on: bool) {
        if on {
            self.desc().pflags_set(flag);
        } else {
            self.desc().pflags_clear(flag);
        }
    }

    /// Zero the bytes at and after `offset` within the page.
    fn zero_from(self, offset: u64) {
        // SAFETY: the cache owns a reference to the frame; offset < PAGE_SIZE.
        unsafe {
            core::ptr::write_bytes(self.ptr().add(offset as usize), 0, (PAGE_SIZE - offset) as usize)
        };
    }
}

/// Spare nodes past this many go back to the heap after a removal.
const SPARE_NODES: usize = 64;

/// The heap bytes one cached page's tree entry costs, for budgets: its
/// share of a leaf node (4.3).
const PAGE_ENTRY_BYTES: u64 = (core::mem::size_of::<Node>() / crate::memory::page_tree::SLOTS) as u64;

/// A cache's frames by file page index (docs/plans/e3-page-cache.md 4.3,
/// 4.4): a radix tree of page entries, whose DIRTY tag marks the pages that
/// hold mapped stores not yet written back. The tree holds one reference to
/// each frame (`CachePage`), and the frame's descriptor names this cache and
/// the index while the tree holds it. Each frame in the tree is on its
/// zone's LRU lists or isolated by a reclaim scan (12.1, 12.3).
///
/// Stores take nodes from `spare`, which `reserve` fills before anything
/// changes, so the hooks that run after the disk changed allocate nothing.
/// Removal frees no memory under the caller's lock beyond the nodes past
/// `SPARE_NODES`.
/// claim-lint:ok: kernel/src/memory/file_map.rs PageMap::reserve and insert_reserved; tools/pagecache-host-tests/tests/page_tree.rs a_run_reservation_covers_each_store_of_the_run_seed_e3060001.
struct PageMap {
    tree: PageTree<CacheNodes>,
    spare: NodeList<CacheNodes>,
    count: usize,
    /// A weak reference to the owning `MapShared`, as `Weak::into_raw` made
    /// it (0 until `MapState::new` sets it): each page's descriptor records
    /// it so a reclaim scan can reach the cache (12.3).
    owner: u64,
}

// SAFETY: the tree's and the spare list's nodes are owned by this map alone,
// and reached only through it, which its owner keeps behind its map lock;
// `owner` is an address.
unsafe impl Send for PageMap {}

impl core::fmt::Debug for PageMap {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PageMap").field("pages", &self.count).finish_non_exhaustive()
    }
}

/// The pages of a `PageMap` in `[first, last)`, in index order.
struct PageIter<'a> {
    map: &'a PageMap,
    next: u64,
    last: u64,
    tag: Option<Tag>,
}

impl Iterator for PageIter<'_> {
    type Item = (u64, PageRef);

    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.last {
            return None;
        }
        let found = match self.tag {
            Some(tag) => self.map.tree.next_tagged(self.next, tag),
            None => self.map.tree.next_present(self.next),
        };
        match found {
            Some((index, Slot::Page { pfn })) if index < self.last => {
                self.next = index.saturating_add(1);
                if index == u64::MAX {
                    self.last = 0;
                }
                Some((index, PageRef { frame: frame_of(pfn) }))
            }
            _ => {
                self.next = self.last;
                None
            }
        }
    }
}

impl PageMap {
    const fn new() -> Self {
        Self { tree: PageTree::new(), spare: NodeList::new(), count: 0, owner: 0 }
    }

    fn len(&self) -> usize {
        self.count
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn get(&self, index: u64) -> Option<PageRef> {
        match self.tree.lookup(index) {
            Slot::Page { pfn } => Some(PageRef { frame: frame_of(pfn) }),
            _ => None,
        }
    }

    fn contains(&self, index: u64) -> bool {
        self.get(index).is_some()
    }

    /// The pages with index in `[first, last)`.
    fn range(&self, first: u64, last: u64) -> PageIter<'_> {
        PageIter { map: self, next: first, last, tag: None }
    }

    /// The dirty pages with index in `[first, last)`, through the DIRTY tag.
    fn dirty(&self, first: u64, last: u64) -> PageIter<'_> {
        PageIter { map: self, next: first, last, tag: Some(Tag::Dirty) }
    }

    fn any_dirty(&self) -> bool {
        self.tree.any_tagged(Tag::Dirty)
    }

    fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.range(0, u64::MAX).map(|(index, _)| index)
    }

    /// Mark the page at `index` dirty or clean, and its DIRTY tag with it.
    /// A clean page's writeback receipt goes too. Does not allocate.
    fn set_dirty(&mut self, index: u64, dirty: bool) {
        let Some(page) = self.get(index) else { return };
        if dirty {
            page.set(PAGE_DIRTY, true);
            let _ = self.tree.set_tag(index, Tag::Dirty);
        } else {
            page.set(PAGE_DIRTY | PAGE_STAGED | PAGE_STAGED_GEN, false);
            self.tree.clear_tag(index, Tag::Dirty);
        }
    }

    /// Mark the page at `index` as generation `generation`'s write() bytes
    /// (`PAGE_IN_GENERATION`), with the WRITEBACK tag. Does not allocate.
    fn set_gen(&mut self, index: u64, generation: u64) {
        let Some(page) = self.get(index) else { return };
        page.desc().set_dirty_gen(generation);
        page.set(PAGE_IN_GENERATION, true);
        let _ = self.tree.set_tag(index, Tag::Writeback);
    }

    /// The page at `index` no longer holds a generation's write() bytes.
    fn clear_gen(&mut self, index: u64) {
        let Some(page) = self.get(index) else { return };
        if page.has(PAGE_IN_GENERATION) {
            page.set(PAGE_IN_GENERATION, false);
            page.desc().set_dirty_gen(0);
            self.tree.clear_tag(index, Tag::Writeback);
        }
    }

    /// Whether any page holds a generation's write() bytes.
    fn any_gen(&self) -> bool {
        self.tree.any_tagged(Tag::Writeback)
    }

    /// The pages with index in `[first, last)` that hold a generation's
    /// write() bytes, through the WRITEBACK tag.
    fn gen_pages(&self, first: u64, last: u64) -> PageIter<'_> {
        PageIter { map: self, next: first, last, tag: Some(Tag::Writeback) }
    }

    /// `insert_reserved`, with the nodes from `nodes` rather than the
    /// map's spare list.
    fn insert_from(
        &mut self,
        index: u64,
        page: CachePage,
        nodes: &mut NodeList<CacheNodes>,
    ) -> Result<(), CachePage> {
        if self.contains(index) {
            return Err(page);
        }
        let Some(entry) = Entry::page(frame_pfn(page.frame)) else { return Err(page) };
        desc(page.frame).set_cache(self.owner, index);
        if self.tree.store(index, entry, nodes).is_err() {
            desc(page.frame).set_cache(0, 0);
            return Err(page);
        }
        let frame = page.frame;
        // The tree holds the page's reference now (`CachePage::adopt`).
        core::mem::forget(page);
        self.count += 1;
        RESIDENT_PAGES.fetch_add(1, Ordering::Relaxed);
        lru_insert(frame);
        Ok(())
    }

    /// Reserve the nodes that storing a page at each index of `[first,
    /// last)` can take, so the stores cannot fail for want of memory.
    fn reserve(&mut self, first: u64, last: u64) -> Result<(), &'static str> {
        let need = self.tree.run_nodes(first, last);
        if need > self.spare.len() {
            self.spare
                .fill_from(&mut CacheNodes, need - self.spare.len())
                .map_err(|_| "Out of memory for file mapping")?;
        }
        Ok(())
    }

    /// The nodes that storing a page at `index` takes and the spare list lacks.
    fn nodes_short(&self, index: u64) -> usize {
        self.tree.nodes_needed(index).saturating_sub(self.spare.len())
    }

    /// Store `page` at `index` with reserved nodes, onto its zone's
    /// inactive list (12.1). An index already present keeps its page, and
    /// `page` is dropped. A short reservation gives `page` back.
    fn insert_reserved(&mut self, index: u64, page: CachePage) -> Result<(), CachePage> {
        if self.contains(index) {
            return Ok(());
        }
        let Some(entry) = Entry::page(frame_pfn(page.frame)) else { return Err(page) };
        // The descriptor names the cache before a scan can find the page.
        desc(page.frame).set_cache(self.owner, index);
        if self.tree.store(index, entry, &mut self.spare).is_err() {
            desc(page.frame).set_cache(0, 0);
            return Err(page);
        }
        let frame = page.frame;
        // The tree holds the page's reference now (`CachePage::adopt`).
        core::mem::forget(page);
        self.count += 1;
        RESIDENT_PAGES.fetch_add(1, Ordering::Relaxed);
        lru_insert(frame);
        Ok(())
    }

    /// Reserve, then store `page` at `index`; fails with the map unchanged.
    /// An index already present keeps its page.
    fn try_insert(&mut self, index: u64, page: CachePage) -> Result<(), &'static str> {
        if self.contains(index) {
            return Ok(());
        }
        self.reserve(index, index + 1)?;
        self.insert_reserved(index, page).map_err(|_| "Out of memory for file mapping")
    }

    /// Store each of `new`, sorted and unique, with nodes `reserve` took for
    /// their span. Indices already present keep their page.
    fn merge_reserved(&mut self, new: Vec<(u64, CachePage)>) {
        for (index, page) in new {
            let refused = self.insert_reserved(index, page);
            debug_assert!(refused.is_ok(), "a reserved store was refused");
        }
    }

    /// Take the page at `index` out of the tree, returning the tree's
    /// reference. `listed` is false for a page a reclaim scan isolated and
    /// takes off the lists itself.
    fn take(&mut self, index: u64, listed: bool) -> Option<CachePage> {
        let Slot::Page { pfn } = self.tree.remove(index, &mut self.spare) else { return None };
        self.count -= 1;
        RESIDENT_PAGES.fetch_sub(1, Ordering::Relaxed);
        if self.spare.len() > SPARE_NODES {
            self.spare.release(&mut CacheNodes);
        }
        let frame = frame_of(pfn);
        if listed {
            lru_remove(frame);
        } else {
            desc(frame).set_cache(0, 0);
        }
        // SAFETY: the removal took the tree's reference to the frame.
        Some(unsafe { CachePage::adopt(frame) })
    }

    fn remove(&mut self, index: u64) -> Option<CachePage> {
        self.take(index, true)
    }

    /// Remove the pages at and after `index`. Allocates nothing.
    /// claim-lint:ok: kernel/src/memory/file_map.rs PageMap::take, which removes with the tree's free list.
    fn truncate_from(&mut self, index: u64) {
        while let Some((at, _)) = self.range(index, u64::MAX).next() {
            drop(self.remove(at));
        }
    }

    /// Keep the pages `keep` accepts and remove the others.
    fn retain(&mut self, keep: impl FnMut(u64, PageRef) -> bool) {
        self.retain_range(0, u64::MAX, keep);
    }

    /// `retain` over the pages with index in `[first, last)`.
    fn retain_range(&mut self, first: u64, last: u64, mut keep: impl FnMut(u64, PageRef) -> bool) {
        let mut cursor = first;
        while let Some((index, page)) = self.range(cursor, last).next() {
            if !keep(index, page) {
                drop(self.remove(index));
            }
            if index == u64::MAX {
                return;
            }
            cursor = index + 1;
        }
    }
}

impl Drop for PageMap {
    fn drop(&mut self) {
        self.truncate_from(0);
        self.spare.release(&mut CacheNodes);
        if self.owner != 0 {
            // SAFETY: `MapState::new` made `owner` with `Weak::into_raw`, and
            // only this drop gives that reference back.
            drop(unsafe { Weak::from_raw(self.owner as *const MapShared) });
        }
    }
}

/// The most pages reclaim takes from a zone's lists in one hold of their lock,
/// which masks interrupts, and how many a call looks at past its target before it
/// gives up. Passes that freed 512 clean pages on the R240, with 8, 16, 32, 64,
/// and 128 pages to a hold, took 337, 308, 299, 286, and 281 ns a page, and their
/// longest hold took 0.9, 1.5, 2.5, 4.4, and 8.3 us (medians of about 30 passes
/// each): 16 is the fewest within a tenth of the fastest, for a short hold and
/// half a kilobyte of arrays on the stack.
pub(crate) const PAGES_PER_HOLD: usize = 16;

/// What one reclaim call did (12.3, 12.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReclaimReport {
    pub scanned: usize,
    pub isolated: usize,
    pub freed: usize,
    /// A zone's lists were busy, and the call stopped (direct reclaim).
    pub busy: bool,
    /// Isolated pages the call put back because reclaim keeps them (dirty,
    /// a generation's, bound, busy, or referenced beside the tree).
    pub kept: usize,
}

/// Reclaim's custody of one isolated page: a reference to its frame, so the
/// frame is not reused under the scan, and to the cache that held it, so the
/// cache is not freed. None when the cache's last owner had already gone and
/// its drop is on the way to the page.
struct Isolated {
    page: CachePage,
    cache: Option<Arc<MapShared>>,
}

/// What reclaim found of an isolated page.
enum Verdict {
    /// It is out of its cache.
    Freed,
    /// Its state keeps it: covered, dirty, or referenced by someone else.
    Needed,
    /// Its cache was busy, or no longer has it.
    Passed,
}

impl Isolated {
    /// Take custody of `frame`, which this hold of the lists' lock isolated.
    fn hold(frame: PhysFrame) -> Result<Self, &'static str> {
        let page = CachePage::retain(frame)?;
        let owner = desc(frame).cache() as *const MapShared;
        let cache = if owner.is_null() {
            None
        } else {
            // SAFETY: `PageMap::owner` made this address with `Weak::into_raw`
            // and gives the reference back only after `lru_remove` cleared it
            // here for each of its pages, under the lock the caller holds. It
            // stays the map's: `ManuallyDrop` keeps this copy from ending it.
            let owner = core::mem::ManuallyDrop::new(unsafe { Weak::from_raw(owner) });
            owner.upgrade()
        };
        Ok(Self { page, cache })
    }

    /// Take the page out of its cache if nothing needs it there (12.2). The
    /// map lock decides: bindings, claims, and new references to a cache's
    /// frame are made under it. Called with no list lock held.
    fn free(&self) -> Verdict {
        let Some(cache) = &self.cache else {
            return Verdict::Passed;
        };
        let Some(mut inner) = cache.inner.try_lock() else {
            return Verdict::Passed;
        };
        let frame = self.page.frame;
        let index = desc(frame).page_index();
        let Some(page) = inner.pages.get(index).filter(|page| page.frame == frame) else {
            return Verdict::Passed;
        };
        let claimed = inner.populating.iter().any(|claim| claim.first <= index && index < claim.last);
        // The cache's reference and this scan's.
        let unreferenced = frame_refs(frame) == 2;
        if page.dirty() || claimed || inner.kept(index) || !unreferenced {
            return Verdict::Needed;
        }
        drop(inner.pages.take(index, false));
        cache.resident.store(!inner.pages.is_empty() || !inner.poisoned.is_empty(), Ordering::Release);
        Verdict::Freed
    }
}

/// The references to a cache page's frame.
fn frame_refs(frame: PhysFrame) -> u32 {
    super::frame_metadata::frame_refcount(frame)
}

/// Reclaim up to `target` clean, unmapped cache pages (12.2-12.4), and
/// return what it did. The call looks at no more than `target` pages plus
/// `PAGES_PER_HOLD`. With `wait` false (direct reclaim, from an allocation's slow
/// path) a busy zone lock stops the call with `busy` set. Nothing here
/// sleeps, does I/O or wakes a thread.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs the_shrinker_is_bounded_by_its_target_and_one_batch and reclaim_keeps_an_eager_mapping_before_its_first_touch.
pub(crate) fn reclaim(target: usize, wait: bool) -> ReclaimReport {
    reclaim_zones(lru_zones(), target, wait)
}

/// `reclaim` over the zones in `zones` only, highest first, as an allocation
/// that may use any zone takes them (`zone::order`).
pub(crate) fn reclaim_zones(zones: core::ops::Range<usize>, target: usize, wait: bool) -> ReclaimReport {
    let mut report = ReclaimReport::default();
    let most = target.saturating_add(PAGES_PER_HOLD);
    for zone in zones.rev() {
        while report.freed < target && report.scanned < most {
            let looks = PAGES_PER_HOLD.min(most - report.scanned);
            let room = PAGES_PER_HOLD.min(target - report.freed);
            let mut batch = [0u64; PAGES_PER_HOLD];
            let mut held: [Option<Isolated>; PAGES_PER_HOLD] = [const { None }; PAGES_PER_HOLD];
            let scan = with_lru(zone, wait, |lists| {
                let looked = lists.rebalance(&mut DescLinks, looks);
                let listed = lists.inactive_len();
                let count = lists.examine_inactive(&mut DescLinks, looks - looked, &mut batch[..room]);
                hold_isolated(lists, &batch[..count], &mut held);
                (looked + listed - lists.inactive_len(), count)
            });
            let Some((looked, isolated)) = scan else {
                RECLAIM_BUSY.fetch_add(1, Ordering::Relaxed);
                report.busy = true;
                return report;
            };
            if looked == 0 {
                break;
            }
            RECLAIM_SCANNED.fetch_add(looked as u64, Ordering::Relaxed);
            let (freed, kept) = settle_isolated(zone, &batch[..isolated], held);
            report.scanned += looked;
            report.isolated += isolated;
            report.freed += freed;
            report.kept += kept;
        }
    }
    report
}

/// Take custody of the pages of `batch`, which this hold of the lists' lock
/// isolated, for `settle_isolated` to judge without the lock. A page whose
/// frame gives no reference goes straight back to a list. Each scan isolates its
/// pages through here, so memory that is short knows of them (`Leaving`).
fn hold_isolated(lists: &mut lru::Lru, batch: &[u64], held: &mut [Option<Isolated>]) {
    super::oom_score::LEAVING.take(batch.len());
    for (&pfn, slot) in batch.iter().zip(held) {
        *slot = Isolated::hold(frame_of(pfn)).ok();
        if slot.is_none() {
            let _ = lists.give_back(&mut DescLinks, pfn, true);
        }
    }
}

/// Judge the pages `hold_isolated` took and end their isolation, with no list
/// lock held. Returns the pages freed and the pages put back. A page its
/// cache let go meanwhile, by a truncation say, is neither.
fn settle_isolated(zone: usize, batch: &[u64], held: [Option<Isolated>; PAGES_PER_HOLD]) -> (usize, usize) {
    if batch.is_empty() {
        return (0, 0);
    }
    RECLAIM_ISOLATED.fetch_add(batch.len() as u64, Ordering::Relaxed);
    #[cfg(test)]
    fill_window::isolated(batch.len() as u64);
    let mut freed = 0;
    let mut needed = [false; PAGES_PER_HOLD];
    for (isolated, needed) in held.iter().zip(&mut needed) {
        match isolated.as_ref().map(Isolated::free) {
            Some(Verdict::Freed) => freed += 1,
            Some(Verdict::Needed) => *needed = true,
            Some(Verdict::Passed) | None => {}
        }
    }
    RECLAIM_FREED.fetch_add(freed as u64, Ordering::Relaxed);
    #[cfg(test)]
    fill_window::judged(batch.len() as u64);
    let mut kept = 0;
    let _ = with_lru(zone, true, |lists| {
        for ((&pfn, isolated), &needed) in batch.iter().zip(&held).zip(&needed) {
            if isolated.is_none() {
                // Already back on a list.
                kept += 1;
                continue;
            }
            let desc = desc(frame_of(pfn));
            if desc.cache() == 0 {
                // It left its cache here or by `lru_remove`, which leaves an
                // isolated page's links to the scan. The frame allocator
                // uses those words once the frame is free.
                let _ = lists.retire(&mut DescLinks, pfn);
                desc.clear_links();
            } else {
                let _ = lists.give_back(&mut DescLinks, pfn, needed);
                kept += 1;
            }
        }
    });
    // The frames go now that no list links them, and with them any cache that
    // lost its other owners meanwhile: its drop takes the lists' lock.
    drop(held);
    // An allocation can be here, with any lock held, so this wakes nobody.
    super::oom_score::LEAVING.settle(batch.len());
    (freed, kept)
}

/// One page-daemon pass (12.4): reclaim `want` frames, waiting for the
/// zones' list locks, in calls that look at `PAGES_PER_HOLD` pages past what is left,
/// until `want` are free or a call frees nothing.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs reclaim_frees_the_stream_first_and_never_a_bound_claimed_or_dirty_page.
#[cfg(test)]
pub(crate) fn page_daemon_pass(want: usize) -> ReclaimReport {
    page_daemon_pass_in(lru_zones(), want)
}

/// `page_daemon_pass` over the zones in `zones` only.
pub(crate) fn page_daemon_pass_in(zones: core::ops::Range<usize>, want: usize) -> ReclaimReport {
    let mut total = ReclaimReport::default();
    while total.freed < want {
        let report = reclaim_zones(zones.clone(), want - total.freed, true);
        total.scanned += report.scanned;
        total.isolated += report.isolated;
        total.freed += report.freed;
        total.kept += report.kept;
        if report.freed == 0 {
            break;
        }
    }
    total
}

/// The page cache's part of one pass of the frame allocator's waiting step
/// (`frame_allocator::with_waiting_reclaim`, E3 plan 12.4, E1 7.2 step 4b),
/// run once an allocation that may wait for the lists' locks came up short
/// after its direct reclaim: a walk for `frames` frames and `PAGES_PER_HOLD` more
/// over the zones `limit` lets the request use (`walk_for_allocation`).
/// Returns the frames freed, each in one of those zones, and 0 only once the walk
/// has looked at each page those zones' lists held when it began.
pub(crate) fn reclaim_for_allocation(frames: usize, limit: super::zone::Want) -> usize {
    let want = frames.saturating_add(PAGES_PER_HOLD);
    let report = walk_for_allocation(allowed_zones(limit), want);
    for (slot, value) in LAST_ALLOCATION_PASS.iter().zip([want, report.scanned, report.freed, report.kept]) {
        slot.store(value as u64, Ordering::Relaxed);
    }
    report.freed
}

/// The zones whose frames a request limited to `limit` can use: DMA32 only
/// for a `Dma32` request, which cannot use NORMAL's frames, and each zone
/// for `Want::Any`.
fn allowed_zones(limit: super::zone::Want) -> core::ops::Range<usize> {
    match limit {
        super::zone::Want::Dma32 => super::zone::DMA32..super::zone::DMA32 + 1,
        super::zone::Want::Any => lru_zones(),
    }
}

/// The pages listed in the zones a request limited to `limit` can use: the
/// most a run of waiting passes for it can free from the page cache.
pub(crate) fn listed_for(limit: super::zone::Want) -> usize {
    let lengths = lru_lengths();
    allowed_zones(limit).map(|zone| lengths[zone][0] + lengths[zone][1]).sum()
}

/// The waiting walk (DEV-280, review of #3582) over `zones`, highest first
/// (NORMAL is the zone a `Want::Any` request takes first and DMA32 its
/// fallback, `zone::order`), until `want` pages are free: each zone's walk
/// (`walk_zone`). It stops short of `want` only once it has looked at every
/// page the zones' lists held when each zone's walk began, so a pass that
/// frees 0 has walked them in full. `scanned` counts the pages it looked at.
/// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs a_waiting_pass_frees_the_clean_page_behind_a_bound_run_on_the_active_list and a_waiting_pass_over_both_zones_frees_the_preferred_zones_clean_pages.
pub(crate) fn walk_for_allocation(zones: core::ops::Range<usize>, want: usize) -> ReclaimReport {
    let mut total = ReclaimReport::default();
    for zone in zones.rev() {
        if total.freed >= want {
            break;
        }
        let report = walk_zone(zone, want - total.freed);
        total.scanned += report.scanned;
        total.isolated += report.isolated;
        total.freed += report.freed;
        total.kept += report.kept;
    }
    total
}

/// One zone's waiting walk, until `want` pages are free: the inactive list
/// from its tail, as many pages as it held when the walk reached it, by the
/// scan's rule (a referenced page goes to the active list, the others are
/// judged); then the active list from its tail, as many pages as it held
/// when the walk reached it, each judged whatever its reference bit, since
/// the request is refused if the walk frees 0 pages. A page reclaim keeps
/// (bound, dirty, a generation's, busy) goes back to a list head, behind
/// the pages the walk has still to reach, and costs the walk one look, so
/// a run of them cannot end it before a clean page behind them. The walk
/// waits for the lists' lock, which its holders keep only for list edits,
/// and takes each cache's lock with `try_lock`.
fn walk_zone(zone: usize, want: usize) -> ReclaimReport {
    let mut report = ReclaimReport::default();
    for active in [false, true] {
        let mut left =
            with_lru(zone, true, |lists| if active { lists.active_len() } else { lists.inactive_len() }).unwrap_or(0);
        while report.freed < want && left > 0 {
            let budget = PAGES_PER_HOLD.min(left);
            let mut batch = [0u64; PAGES_PER_HOLD];
            let mut held: [Option<Isolated>; PAGES_PER_HOLD] = [const { None }; PAGES_PER_HOLD];
            let (looked, isolated) = with_lru(zone, true, |lists| {
                let (looked, count) = if active {
                    let count = lists.take_active(&mut DescLinks, &mut batch[..budget]);
                    (count, count)
                } else {
                    let listed = lists.inactive_len();
                    let count = lists.examine_inactive(&mut DescLinks, budget, &mut batch[..budget]);
                    (listed - lists.inactive_len(), count)
                };
                hold_isolated(lists, &batch[..count], &mut held);
                (looked, count)
            })
            .unwrap_or((0, 0));
            if looked == 0 {
                break;
            }
            left = left.saturating_sub(looked);
            report.scanned += looked;
            report.isolated += isolated;
            RECLAIM_SCANNED.fetch_add(looked as u64, Ordering::Relaxed);
            let (freed, kept) = settle_isolated(zone, &batch[..isolated], held);
            report.freed += freed;
            report.kept += kept;
        }
    }
    report
}

/// Free each clean page that nothing uses (/proc/sys/vm/drop_caches).
pub(crate) fn drop_clean_pages() {
    walk_for_allocation(lru_zones(), usize::MAX);
}

/// The last `reclaim_for_allocation` pass: its want, then the pages it
/// looked at, freed and kept.
static LAST_ALLOCATION_PASS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The last waiting pass an allocation ran (`reclaim_for_allocation`): want,
/// pages looked at, freed, kept. For a caller that reports a memory
/// failure it was handed. Lock-free.
pub(crate) fn last_allocation_pass() -> [u64; 4] {
    core::array::from_fn(|slot| LAST_ALLOCATION_PASS[slot].load(Ordering::Relaxed))
}

/// The page cache's part of an allocation's direct reclaim (12.4). A page
/// costs a disk read to have again, so it goes after memory that costs less.
static PAGE_CACHE_SHRINKER: super::kmem::Shrinker = super::kmem::Shrinker::new(
    "page-cache",
    28,
    || lru_lengths().as_flattened().iter().sum(),
    |target, _| reclaim(target, false).freed,
);

static PAGE_DAEMON: FirstUse<KthreadHandle> = FirstUse::new();
static PAGE_DAEMON_NUDGE: crate::task::nudge::Nudge = crate::task::nudge::Nudge::new();
static PAGE_DAEMON_PASSES: AtomicU64 = AtomicU64::new(0);

/// The page daemon's passes (`daemon_passes` in `/proc/breenix/pagecache`).
pub(crate) fn page_daemon_passes() -> u64 {
    PAGE_DAEMON_PASSES.load(Ordering::Relaxed)
}

/// Have the page daemon look: a zone came under pressure, or the frame allocator
/// refused a request. Its callers hold the zone's lock (`task::nudge`).
pub(crate) fn wake_page_daemon() {
    PAGE_DAEMON_NUDGE.raise();
}

/// Whether the page daemon's last look found no page to free, and it has not looked
/// again. By then it has let go of what only the path cache held (`PageDaemon::round`).
static PAGE_DAEMON_STALLED: AtomicBool = AtomicBool::new(false);

/// Whether the page daemon has yet to come to such a look.
pub(crate) fn page_daemon_looks() -> bool {
    PAGE_DAEMON.get().is_some() && !PAGE_DAEMON_STALLED.load(Ordering::Acquire)
}

/// Whether clean file pages, or dirty ones once they are written, can still give
/// memory back. The daemon looks again after `DAEMON_PERIOD_NS` in any case.
pub(crate) fn may_reclaim() -> bool {
    page_daemon_looks() || PAGE_DAEMON.get().is_some() && writeback_pages() != 0
}

/// The least time between two looks of the page daemon while its passes free
/// nothing. After a pass that freed pages, the next pressure is answered at once.
const DAEMON_PERIOD_NS: u64 = 200_000_000;

/// Register the page cache's shrinker and start the page daemon, once,
/// from a context that may start a kernel thread (a retaining filesystem's
/// service start). A failed start is tried again by the next caller.
pub(crate) fn start_page_daemon() {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if !REGISTERED.swap(true, Ordering::AcqRel) {
        super::kmem::register_shrinker(&PAGE_CACHE_SHRINKER);
    }
    let _ = PAGE_DAEMON.start(|| service(page_daemon, "pagedaemon"));
}

/// For each zone, the frames that bring it back to its `high` watermark and
/// its fallback reserve (E1 5.3) while it is under pressure, and 0 otherwise.
fn pressure_wants() -> [usize; super::zone::ZONES] {
    super::frame_allocator::zone_stats().map(|zone| {
        if zone.pressure {
            (zone.high + zone.reserve).saturating_sub(zone.free + zone.cached).max(PAGES_PER_HOLD as u64) as usize
        } else {
            0
        }
    })
}

/// The page daemon's state between its rounds (12.4).
pub(crate) struct PageDaemon {
    /// The last round's pass freed 0 pages, or only a refusal called for the
    /// round: the next round's wait lasts its period, or the daemon would run
    /// pass after pass while 0 pages are reclaimable.
    stalled: bool,
}

impl PageDaemon {
    pub(crate) const fn new() -> Self {
        Self { stalled: false }
    }

    /// One round: `wait(early, stalled)` sleeps, one period at least when
    /// `stalled`, and otherwise until a zone comes under pressure, not at all
    /// if `early()` holds, which it does not after a round that freed 0 pages;
    /// then each zone under pressure in `wants()` (each zone's want, 0 for
    /// a zone not under pressure) gets a pass of its own, by its own want,
    /// through `pass(zones, want)`, which returns the pages it freed: a
    /// page freed in another zone does not lift a zone's pressure. When the passes
    /// freed 0 pages, `release()` lets go of what only the path cache holds. That is
    /// no pass that freed pages, whatever came of it: lookups fill the cache again at
    /// once, and the daemon would empty it round after round. So it runs once in a
    /// period at most. Returns `None` when no zone was under pressure, and the
    /// pages that the passes freed otherwise.
    /// claim-lint:ok: `None` is the Option variant PageDaemon::round returns, checked by tools/breenfs-host-tests/src/file_cache.rs the_page_daemon_reclaims_each_pressured_zone_alone.
    pub(crate) fn round<const N: usize>(
        &mut self,
        wants: impl Fn() -> [usize; N],
        refused: impl FnOnce() -> bool,
        wait: impl FnOnce(&dyn Fn() -> bool, bool),
        mut pass: impl FnMut(core::ops::Range<usize>, usize) -> usize,
        release: impl FnOnce(),
    ) -> Option<usize> {
        let stalled = self.stalled;
        wait(&|| !stalled && wants().iter().any(|&want| want != 0), stalled);
        let mut freed = None;
        for (zone, want) in wants().into_iter().enumerate().filter(|&(_, want)| want != 0) {
            *freed.get_or_insert(0) += pass(zone..zone + 1, want);
        }
        if freed == Some(0) {
            release();
        }
        self.stalled = freed.map_or_else(refused, |freed| freed == 0);
        freed
    }
}

/// The page daemon (12.4): it sleeps until a zone comes under pressure
/// (`wake_page_daemon`), and while one is under pressure it reclaims
/// clean, unmapped cache pages until the zones are back at `high` or a
/// pass frees nothing. The allocator's slow path runs the shrinker itself
/// for an allocation that misses, so the daemon only keeps ahead of it.
/// claim-lint:ok: kernel/src/memory/file_map.rs page_daemon, PageDaemon::round and pressure_wants.
fn page_daemon() {
    use crate::task::nudge::now_ns;
    let Some(sleeper) = PAGE_DAEMON_NUDGE.sleeper() else { return };
    let mut daemon = PageDaemon::new();
    let mut reported = Reported { seen: super::frame_allocator::refusals(), lines: 0 };
    loop {
        let ran = daemon.round(
            pressure_wants,
            || super::frame_allocator::refusals() != reported.seen,
            |early, stalled| {
                sleeper.lower();
                if early() {
                    return;
                }
                // Pressure that the last pass could not relieve is the clock's, and
                // refusals in a row are one report.
                let due = super::frame_allocator::refusals() != reported.seen
                    || pressure_wants().iter().any(|&want| want != 0);
                let next = now_ns().saturating_add(DAEMON_PERIOD_NS);
                sleeper.rest(if stalled { next } else { 0 }, due.then_some(next));
            },
            |zones, mut want| {
                let share = want * usize::from(super::swap::swappiness()) / 200;
                if share != 0 && super::swap::ask(share, 1 << zones.start).is_some() {
                    want = (want - share).max(PAGES_PER_HOLD);
                }
                let freed = page_daemon_pass_in(zones, want).freed;
                if freed != 0 {
                    super::oom::note_freed();
                }
                freed
            },
            || {
                if crate::fs::vfs::path_cache::release_held() != 0 {
                    super::oom::note_freed();
                }
            },
        );
        // Whoever sees this finds the frames that the round freed.
        PAGE_DAEMON_STALLED.store(ran == Some(0), Ordering::Release);
        if ran.is_some() {
            PAGE_DAEMON_PASSES.fetch_add(1, Ordering::Relaxed);
            // What clean pages did not give, `swapd` looks for in the same zones.
            let wants = pressure_wants();
            let zones = (0..wants.len()).filter(|&zone| wants[zone] != 0).fold(0, |zones, zone| zones | 1 << zone);
            if zones != 0 {
                let _ = super::swap::ask(wants.iter().sum(), zones);
            }
        }
        report_refusals(&mut reported);
    }
}

/// The refusals the page daemon has reported: the count it last saw, and
/// the lines it has written.
struct Reported {
    seen: u64,
    lines: u32,
}

/// Write one line when the allocator refused a request since the daemon's
/// last round, at most 16 per boot (DEV-275(3)): the refusals so far, the
/// uptime, the last refusal's cause, context and size, the last waiting
/// pass, and each zone's free frames (buddy plus the CPUs' caches) and
/// list lengths. Written only after a refusal, from the daemon's thread,
/// so no allocation path logs.
fn report_refusals(reported: &mut Reported) {
    let now = super::frame_allocator::refusals();
    if now == reported.seen {
        return;
    }
    reported.seen = now;
    if reported.lines >= 16 {
        return;
    }
    reported.lines += 1;
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let uptime_ms = (seconds as u64).saturating_mul(1000).saturating_add(nanos as u64 / 1_000_000);
    let (cause, zone, order, ctx, size) = match super::kmem::last_failure() {
        Some((cause, ctx, size)) => {
            let (zone, order) = match cause {
                super::kmem::AllocError::NoFrames { zone, order } => (zone as i64, order as i64),
                _ => (-1, -1),
            };
            (cause.name(), zone, order, ctx.name(), size)
        }
        None => ("none", -1, -1, "none", 0),
    };
    let [want, looked, freed, kept] = last_allocation_pass();
    let zones = super::frame_allocator::zone_stats();
    let lists = lru_lengths();
    log::warn!(
        "[kmem] refusals={now} uptime_ms={uptime_ms} kmem_cause={cause} kmem_zone={zone} kmem_order={order} \
         kmem_ctx={ctx} kmem_size={size} pass_want={want} pass_looked={looked} pass_freed={freed} \
         pass_kept={kept} free0={} free1={} lru0={}/{} lru1={}/{}",
        zones[0].free + zones[0].cached,
        zones.get(1).map_or(0, |z| z.free + z.cached),
        lists[0][0],
        lists[0][1],
        lists.get(1).map_or(0, |l| l[0]),
        lists.get(1).map_or(0, |l| l[1]),
    );
}

/// The file side of one file VMA. Exec and exit transfer the VMA to its
/// retired page table. A committed exec releases its old bindings; exit
/// retains them until root retirement. Drop queues work without filesystem I/O.
#[derive(Debug)]
pub struct Binding {
    id: u64,
    handle: Arc<VNode>,
    /// The mapping uses the mount the file was opened through, also once the file is
    /// closed.
    mount: Option<MountPin>,
}

impl Binding {
    /// The file, while its cache has yet to come to a larger size, and what to sleep
    /// with until then (`MapState::growth_to_wait_for`).
    pub(crate) fn growth_to_wait_for(&self) -> Option<(Arc<VNode>, u64)> {
        let seen = self.handle.map.growth_to_wait_for(|| self.handle.size.load(Ordering::Acquire))?;
        Some((self.handle.clone(), seen))
    }

    /// The binding, as one that uses `mount`.
    pub(crate) fn through(mut self, mount: Option<MountPin>) -> Self {
        self.mount = mount;
        self
    }

    /// Widen a binding `bind_pending` registered to cover `vma`, the VMA it
    /// was registered for, with no allocation.
    pub(crate) fn cover(&self, vma: &Vma) {
        let mut inner = self.handle.map.state.inner.lock();
        if let Some(rec) = inner.rec_mut(self.id) {
            rec.pages = vma.size() / PAGE_SIZE;
        }
    }

    /// Whether this is a mapping of `file`: they share one page cache.
    pub(crate) fn maps(&self, file: &VNode) -> bool {
        Arc::ptr_eq(&self.handle.map.state, &file.map.state)
    }

    /// The file page at `address`, or `None` when the record is gone.
    pub(crate) fn index(&self, address: u64) -> Option<u64> {
        self.handle.map.state.inner.lock().rec_mut(self.id).map(|rec| rec.index(address))
    }

    /// A second binding of the same file, for a mapping from the file page at
    /// `address` on. It covers no page until `move_to`, as for `bind_pending`.
    pub(crate) fn second(&self, address: u64) -> Result<Binding, &'static str> {
        let mut inner = self.handle.map.state.inner.lock();
        inner.bindings.try_reserve(1).map_err(|_| "Out of memory for file binding")?;
        let first = inner.rec_mut(self.id).ok_or("File binding missing from its reverse map")?;
        let rec = BindingRec {
            id: next_binding(),
            pid: first.pid,
            space: first.space,
            va: address,
            pages: 0,
            pgoff: first.index(address),
            prot: first.prot,
            shared: first.shared,
            may_write: first.may_write,
            exec: first.exec,
            parked: Vec::new(),
        };
        let id = rec.id;
        if rec.writable_shared() {
            inner.writable_shared += 1;
        }
        inner.bindings.push(rec);
        Ok(Binding { id, handle: self.handle.clone(), mount: self.mount.clone() })
    }

    /// The binding's first file page is at `va` now, and it covers `pages`:
    /// mremap has moved its page table entries there under the page-table lock,
    /// which `revoke` holds while it reads the address. Private copies kept for
    /// pages it no longer covers go.
    pub(crate) fn move_to(&self, va: u64, pages: u64) {
        let mut inner = self.handle.map.state.inner.lock();
        if let Some(rec) = inner.rec_mut(self.id) {
            (rec.va, rec.pages) = (va, pages);
            let end = rec.pgoff + pages;
            rec.parked.truncate(rec.parked.partition_point(|(index, _)| *index < end));
        }
    }

    /// Give `each` the frame of every private copy that is kept for faults, and
    /// so is not mapped here.
    pub(crate) fn kept_copies(&self, mut each: impl FnMut(PhysFrame)) {
        let mut inner = self.handle.map.state.inner.lock();
        if let Some(rec) = inner.rec_mut(self.id) {
            rec.parked.iter().for_each(|(_, page)| each(page.frame));
        }
    }

    /// Hand the private copies kept for faults to `other`, a `second` binding
    /// of the same pages, which has none.
    pub(crate) fn give_parked(&self, other: &Binding) {
        let mut inner = self.handle.map.state.inner.lock();
        let parked = inner.rec_mut(self.id).map(|rec| core::mem::take(&mut rec.parked));
        if let (Some(parked), Some(rec)) = (parked, inner.rec_mut(other.id)) {
            rec.parked = parked;
        }
    }

    /// The profiler's identity of the file this binding maps (its mount and
    /// inode) and the file page at `address`, or `u64::MAX` when the cache is
    /// busy or the binding's record is gone.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    pub(crate) fn profile_identity(&self, address: u64) -> (usize, u64, u64) {
        let page = self.handle.map.state.inner.try_lock().and_then(|mut inner| {
            inner.rec_mut(self.id).filter(|rec| address >= rec.va).map(|rec| rec.index(address))
        });
        (self.handle.mount, self.handle.ino, page.unwrap_or(u64::MAX))
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        let map = &self.handle.map;
        let retains = map.retains();
        let (removed, cached, last) = {
            let mut inner = map.state.inner.lock();
            let removed = inner
                .bindings
                .iter()
                .position(|rec| rec.id == self.id)
                .map(|slot| inner.bindings.remove(slot));
            if removed.as_ref().is_some_and(BindingRec::writable_shared) {
                inner.writable_shared -= 1;
            }
            if retains {
                // The clean pages stay cached after their last binding
                // (docs/plans/e3-page-cache.md 4.2) until reclaim takes them.
                // A Hole or a poisoned page no binding covers now is only
                // known for the bindings' sake: it goes, in place. So do the
                // pages an observer's adoption kept for the bindings.
                inner.drop_unbound_holes();
                inner.drop_stale_view();
                map.refresh(&inner);
            }
            // Another binding of all its range leaves nothing to retire: the
            // pass would look at every cached page, at each end of one of
            // several processes that run a program.
            let covered = removed.as_ref().is_some_and(|gone| {
                inner.bindings.iter().any(|rec| {
                    rec.pgoff <= gone.pgoff && gone.pgoff + gone.pages <= rec.pgoff + rec.pages
                })
            });
            (
                removed,
                !covered
                    && (!inner.pages.is_empty() || !inner.holes.is_empty() || !inner.poisoned.is_empty()),
                inner.bindings.is_empty(),
            )
        };
        if retains {
            // Dirty pages still go to the writeback service. After the last
            // binding, the service's pass lets go of the VNode it pinned for
            // the bindings (a failed mount's pass also discards the pages no
            // one can observe any more).
            map.request_writeback();
            if last && cached {
                self.handle.filesystem.request_eviction();
            }
            // A program and its libraries have no descriptor open while they
            // run: hold the file for its next start, as a reader's close does.
            if last && !removed.as_ref().is_some_and(BindingRec::writable_shared) {
                crate::fs::vfs::path_cache::keep_closed(&self.handle);
            }
            drop(removed);
            return;
        }
        // Pages this binding covered may now be unbound: ask the filesystem service
        // to retire them. Parked copies release their frames here, outside
        // the map lock.
        map.request_writeback();
        if cached {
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

    /// Whether a binding keeps page `index` cached although no entry maps it.
    /// A running image's does not (12.2): the file cannot change while it
    /// runs, so the next fault reads the same bytes again.
    fn kept(&self, index: u64) -> bool {
        self.bindings.iter().any(|rec| !rec.exec && rec.covers(index))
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
    /// (`TEXT_BUSY`, 10.3) or of a loop device's file, counting the refusal.
    fn refuse_text_busy(&self, shared: bool, may_write: bool) -> Result<(), &'static str> {
        if shared && may_write && (self.deny_write() != 0 || self.disks != 0) {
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
        if let Some(page) = self.pages.get(index) {
            if stores || !page.has(PAGE_CODE_SYNCED) {
                sync_executable(page.frame);
                page.set(PAGE_CODE_SYNCED, !stores);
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
        if handle.filesystem.has_stopped() {
            return Err(STOPPED);
        }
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
            let known = self.pages.range(low, high).count()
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

    /// Drop the Holes and poisoned pages that no binding covers and no
    /// population claims: a retaining cache records them only for the
    /// bindings' faults (5.3), and an unbound poisoned page is Absent, its
    /// bytes read again when needed (5.1). Does not allocate.
    fn drop_unbound_holes(&mut self) {
        let MapInner { holes, poisoned, bindings, populating, .. } = self;
        let held = |index: u64| {
            bindings.iter().any(|rec| rec.covers(index))
                || populating.iter().any(|claim| claim.first <= index && index < claim.last)
        };
        holes.retain(|index| held(index));
        poisoned.retain(|index| held(index));
    }

    /// While `stale_view` is set (an observer adopted a newer generation and
    /// kept pages its bindings and claims still cover): drop the clean pages
    /// and Holes no binding or claim covers now, and clear the mark when the
    /// last binding or claim has gone. Takes no allocation.
    fn drop_stale_view(&mut self) {
        if !self.stale_view {
            return;
        }
        let MapInner { pages, holes, bindings, populating, .. } = self;
        let held = |index: u64| {
            bindings.iter().any(|rec| rec.covers(index))
                || populating.iter().any(|claim| claim.first <= index && index < claim.last)
        };
        holes.retain(|index| held(index));
        pages.retain(|index, page| page.dirty() || held(index));
        self.stale_view = !self.bindings.is_empty() || !self.populating.is_empty();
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
                    && !pages.get(index).is_some_and(|page| page.dirty())
                    && poisoned.spare() > 0
                {
                    poisoned.entries.push((index, ()));
                }
            }
        });
        poisoned.entries.sort_unstable_by_key(|(index, _)| *index);
    }

    /// Whether the bound index `index` below EOF is absent: not resident,
    /// not a Hole and not poisoned, so its bytes are unknown until a fill
    /// reads them (docs/plans/e3-page-cache.md 5.1). A fault that may park
    /// fills it with no lock held, before its access runs again
    /// (`fill_for_fault`); `fault_frame` refuses it.
    fn absent(&self, index: u64) -> bool {
        !self.pages.contains(index) && !self.holes.contains(index) && !self.poisoned.contains(index)
    }

    /// The cache frame a fault maps for the bound index `index` below EOF.
    /// An error is SIGBUS for the access. Called under the map lock, so it
    /// does no I/O.
    fn fault_frame(&mut self, index: u64) -> Result<PhysFrame, &'static str> {
        if self.poisoned.contains(index) {
            return Err("Unknown mapped file bytes");
        }
        if let Some(page) = self.pages.get(index) {
            return Ok(page.frame);
        }
        if !self.holes.contains(index) {
            // Absent: the bytes are unknown, and this fault may not read them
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

    /// Give the Hole at `index` the frame that a fault took for it, so that
    /// `fault_frame` finds it resident and allocates nothing.
    fn fill_hole(&mut self, index: u64, blank: &mut Blank) {
        if !self.holes.contains(index) {
            return;
        }
        let Some(page) = blank.page.take() else { return };
        let short = self.pages.nodes_short(index);
        self.pages.spare.take_from(&mut blank.nodes, short);
        match self.pages.insert_reserved(index, page) {
            Ok(()) => drop(self.holes.remove(index)),
            Err(page) => blank.page = Some(page),
        }
    }

    fn rec_mut(&mut self, id: u64) -> Option<&mut BindingRec> {
        self.bindings.iter_mut().find(|rec| rec.id == id)
    }
}

/// A weak reference to a cache, which does not keep its pages (`MapState::downgrade`).
pub(crate) struct MapWeak(Weak<MapShared>);

impl MapWeak {
    /// Whether the cache is still alive and holds dirty pages.
    pub(crate) fn alive_dirty(&self) -> bool {
        self.0.upgrade().is_some_and(|state| state.dirty.load(Ordering::Acquire))
    }

    /// The cache, while it is alive.
    pub(crate) fn upgrade(&self) -> Option<MapState> {
        self.0.upgrade().map(|state| MapState { state })
    }
}

impl MapState {
    /// A weak reference to this cache.
    pub(crate) fn downgrade(&self) -> MapWeak {
        MapWeak(Arc::downgrade(&self.state))
    }

    pub fn new(
        size: u64,
        durable_epoch: u64,
        filesystem: Arc<dyn FileSystem>,
    ) -> Result<Self, Errno> {
        let map = Self {
            state: Arc::try_new(MapShared {
                native: matches!(filesystem.cache_policy(), CachePolicy::Native),
                filesystem: Mutex::new(Arc::downgrade(&filesystem)),
                io: SleepRwLock::new(()),
                stream: SpinLock::new(Readahead::new()),
                inner: Mutex::new(MapInner {
                    mapped_size: size,
                    pages: PageMap::new(),
                    holes: PageVec::new(),
                    poisoned: PageVec::new(),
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
                binding_gate: spin::RwLock::new(()),
                binding_waiters: WaitQueue::new(),
                sized: Progress::new(),
                eviction_pending: AtomicBool::new(false),
                resident: AtomicBool::new(false),
                dirty: AtomicBool::new(false),
                writeback_pending: AtomicBool::new(false),
                writeback_requests: AtomicU64::new(0),
                disk_epoch: AtomicU64::new(durable_epoch),
                disk_write_seq: AtomicU64::new(0),
                syncers: AtomicUsize::new(0),
                hole_claimed: AtomicBool::new(false),
                last_change: AtomicU64::new(0),
                removed: spin::Once::new(),
                kept_by: AtomicU32::new(0),
                wb_err: AtomicU64::new(0),
            })
            .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?,
        };
        map.state.inner.lock().pages.owner = Weak::into_raw(Arc::downgrade(&map.state)) as u64;
        Ok(map)
    }

    /// Hold the I/O lock shared (7.3), for a read through the cache.
    fn io_shared(&self) -> SleepReadGuard<'_, ()> {
        self.state.io.read()
    }

    /// Hold the I/O lock exclusive (7.3), for a write from its first part to
    /// its last, or a truncation: a read through the cache sees it whole or
    /// not at all. Take it before the filesystem's locks (15).
    pub(crate) fn io_exclusive(&self) -> SleepWriteGuard<'_, ()> {
        self.state.io.write()
    }

    /// Host checks: contended acquisitions of the I/O lock that parked.
    #[cfg(test)]
    pub(crate) fn io_parks(&self) -> u64 {
        self.state.io.parks()
    }

    pub(crate) fn restore_disk_epoch(&self, epoch: u64) {
        self.state.disk_epoch.store(epoch, Ordering::Release);
    }

    pub(crate) fn nonempty(&self) -> bool {
        let inner = self.state.inner.lock();
        !inner.pages.is_empty()
            || !inner.holes.is_empty()
            || !inner.poisoned.is_empty()
            || !inner.bindings.is_empty()
    }

    /// Whether the filesystem service still owes this cache work: bindings
    /// to keep a VNode for, dirty pages to write back, or a pending
    /// writeback or eviction request. Clean pages alone need no service:
    /// they stay cached until reclaim takes them (docs/plans/e3-page-cache.md
    /// 4.2, 12).
    pub(crate) fn needs_service(&self) -> bool {
        let inner = self.state.inner.lock();
        !inner.bindings.is_empty()
            || !inner.populating.is_empty()
            || !inner.poisoned.is_empty()
            || inner.pages.any_dirty()
            || self.writeback_pending()
            || self.eviction_pending()
    }

    /// Whether no binding and no population holds the cache.
    pub(crate) fn unbound(&self) -> bool {
        let inner = self.state.inner.lock();
        inner.bindings.is_empty() && inner.populating.is_empty()
    }

    /// Whether the cache holds nothing a later open could use: no page, Hole,
    /// poisoned page, binding or population (a retained cache no VNode
    /// holds leaves its mount's index then, 4.2).
    /// claim-lint:ok: kernel/src/memory/file_map.rs MapState::idle and nonempty.
    pub(crate) fn idle(&self) -> bool {
        !self.nonempty() && self.state.inner.lock().populating.is_empty()
    }

    /// The references to this incarnation's cache: its index entry's, its
    /// VNodes', and those of populations, exec loads and claims.
    pub(crate) fn holders(&self) -> usize {
        Arc::strong_count(&self.state)
    }

    /// An observer mount adopted a newer generation (4.2): drop the clean
    /// pages and Holes that no binding covers and no population claims,
    /// read from the older one. A bound page stays, as it does today, since
    /// a fault cannot refill it before E3-11, and goes once no binding or
    /// claim covers it (`drop_stale_view`). Allocates nothing.
    /// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs an_observer_adopting_a_newer_generation_drops_its_clean_pages and an_observer_drops_pages_it_kept_for_a_binding_across_an_adoption_at_the_unmap.
    pub(crate) fn drop_unbound_clean(&self) {
        let mut inner = self.state.inner.lock();
        inner.stale_view = true;
        inner.drop_stale_view();
        self.refresh(&inner);
    }

    /// A read's claim ended (`read_cached`): the Holes and poisoned pages
    /// that bindings and claims do not hold go (`drop_unbound_holes`).
    /// A Hole is a sorted-set entry that reclaim does not visit before
    /// E3-11's tree entries, so the Holes a read of a sparse file finds are
    /// not kept for it; its next read fills them again. Does not allocate.
    fn drop_unheld_holes(&self) {
        let mut inner = self.state.inner.lock();
        if inner.holes.is_empty() && inner.poisoned.is_empty() {
            return;
        }
        inner.drop_unbound_holes();
        self.refresh(&inner);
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
        for (_, page) in inner.pages.dirty(0, u64::MAX) {
            report.dirty += 1;
            let receipt = page.desc().pflags();
            if receipt & PAGE_STAGED != 0 && receipt & PAGE_STAGED_GEN != 0 {
                let generation = page.desc().dirty_gen();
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
            let outcome = shared.binding_waiters.begin_wait_if(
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
            || inner.pages.any_dirty()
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

    /// The file `node` backs a loop device that writes it, until the returned
    /// `DiskFile` drops: a change of its bytes by anyone but the device's
    /// worker is refused from now on (`backs_disk`), and one under way has
    /// ended. EBUSY while a shared mapping could store into it, and while a
    /// freeze holds or starts, which sees this or is seen here
    /// (`gain_writable_shared`).
    pub(crate) fn back_disk(node: &VNode) -> Result<DiskFile, Errno> {
        let map = &node.map;
        let _io = map.io_exclusive();
        let mut inner = map.state.inner.lock();
        if inner.bindings.iter().any(|rec| rec.shared && rec.may_write) {
            return Err(Errno(crate::syscall::errno::EBUSY));
        }
        inner.disks += 1;
        if node.filesystem.refuses_shared_write(node) {
            inner.disks -= 1;
            return Err(Errno(crate::syscall::errno::EBUSY));
        }
        DISK_FILES.fetch_add(1, Ordering::Relaxed);
        drop(inner);
        Ok(DiskFile(map.clone()))
    }

    /// Whether this file backs a loop device that writes it. A caller that
    /// holds the I/O lock exclusive sees each `back_disk` that ended before it
    /// took the lock.
    pub(crate) fn backs_disk(&self) -> bool {
        DISK_FILES.load(Ordering::Relaxed) != 0 && self.disks() != 0
    }

    /// The loop devices that write this file, read under the lock that
    /// `back_disk` holds as it looks for a freeze.
    pub(crate) fn disks(&self) -> usize {
        self.state.inner.lock().disks
    }

    /// Room for one more binding, made before an mmap changes anything the
    /// refusal of it could not undo. `bind` reserves again, which allocates
    /// only if another binding used this room meanwhile.
    pub(crate) fn reserve_binding(&self) -> Result<(), &'static str> {
        self.state
            .inner
            .lock()
            .bindings
            .try_reserve(1)
            .map_err(|_| "Out of memory for file binding")
    }

    /// Open descriptions with write access to this file (`WriteOpen`).
    pub(crate) fn write_opens(&self) -> usize {
        self.state.inner.lock().write_opens
    }

    /// Bindings that can store into this file without another fault.
    pub(crate) fn writable_shared(&self) -> usize {
        self.state.inner.lock().writable_shared
    }

    pub(crate) fn has_dirty(&self) -> bool {
        self.state.dirty.load(Ordering::Acquire)
    }

    /// Walk shared stores that may still be waiting for writeback. Release
    /// the map lock before the caller visits filesystem extents.
    pub(crate) fn dirty_indexes(&self, mut first: u64, last: u64) -> impl Iterator<Item = u64> + '_ {
        core::iter::from_fn(move || {
            let inner = self.state.inner.lock();
            let (index, _) = inner.pages.dirty(first, last).next()?;
            first = index + 1;
            Some(index)
        })
    }

    /// The pages from `first` up to `last` that are in memory, for cachestat(2). The lock is
    /// let go between two batches, so a large file holds up nobody.
    pub(crate) fn counts(&self, mut first: u64, last: u64) -> crate::fs::vfs::CachedPages {
        const BATCH: usize = 512;
        let mut counts = crate::fs::vfs::CachedPages::default();
        loop {
            let mut seen = 0;
            let inner = self.state.inner.lock();
            for (index, page) in inner.pages.range(first, last).take(BATCH) {
                seen += 1;
                first = index + 1;
                counts.cached += 1;
                if page.dirty() {
                    *(if page.has(PAGE_STAGED) { &mut counts.writeback } else { &mut counts.dirty }) += 1;
                }
            }
            if seen < BATCH {
                return counts;
            }
        }
    }

    /// How many pages from `first` up to `last` have a store that no writeback
    /// has staged: `writeback_snapshot` would write them.
    pub(crate) fn unstaged(&self, first: u64, last: u64) -> usize {
        let inner = self.state.inner.lock();
        let receipt = PAGE_STAGED | PAGE_STAGED_GEN;
        inner.pages.dirty(first, last)
            .filter(|(_, page)| inner.writable_shared != 0 || page.desc().pflags() & receipt != receipt)
            .count()
    }

    pub(crate) fn request_writeback(&self) {
        if self.has_dirty() {
            self.requeue_writeback();
            self.state.request_eviction();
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
            let inner = self.state.inner.lock();
            let writable = inner.writable_shared;
            let count = inner.pages.dirty(first, last).take(limit).count();
            let mut snapshot = Vec::new();
            snapshot
                .try_reserve(count)
                .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
            for (index, page) in inner.pages.dirty(first, last).take(limit) {
                // A receipt holds for the page's current version: a store
                // fault since it was taken cleared it.
                let flags = page.desc().pflags();
                let staged = (writable == 0 && flags & PAGE_STAGED != 0 && flags & PAGE_STAGED_GEN != 0)
                    .then(|| page.desc().dirty_gen());
                if staged.is_none() {
                    page.set(PAGE_STAGED | PAGE_STAGED_GEN, false);
                }
                snapshot.push(WritebackPage { index, frame: page.frame, version: page.desc().version(), staged });
            }
            (snapshot, writable)
        };
        // proc_vmstat(5) nr_writeback. Drop balances the charge on early returns.
        struct InFlight(u64);
        impl Drop for InFlight {
            fn drop(&mut self) {
                WRITING.fetch_sub(self.0, core::sync::atomic::Ordering::Relaxed);
            }
        }
        let inflight = InFlight(snapshot.iter().filter(|p| p.staged.is_none()).count() as u64);
        WRITING.fetch_add(inflight.0, core::sync::atomic::Ordering::Relaxed);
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
            let mut run = &snapshot[start..cursor];
            let offset = run[0].index * PAGE_SIZE;
            let mut length = (run.len() * PAGE_SIZE as usize).min(size.saturating_sub(offset) as usize);
            let generation = if length == 0 {
                None
            } else {
                #[cfg(test)]
                fill_window::snapshot(run[0].index);
                let inner = self.state.inner.lock();
                // The snapshot holds no reference to its frames. A page whose
                // tree entry is no longer the snapshot's frame left the cache
                // meanwhile (reclaim after another writeback cleaned it, or a
                // truncation), and its frame may be free: the run stops before
                // it, it is skipped, and the pages after it make the next run.
                let kept = run
                    .iter()
                    .take_while(|page| inner.pages.get(page.index).is_some_and(|tree| tree.frame == page.frame))
                    .count();
                if kept < run.len() {
                    cursor = start + kept + 1;
                    run = &run[..kept];
                    length = length.min(kept * PAGE_SIZE as usize);
                }
                if length == 0 {
                    drop(inner);
                    None
                } else {
                    for (slot, page) in run.iter().enumerate() {
                        let at = slot * PAGE_SIZE as usize;
                        if at >= length {
                            break;
                        }
                        let ptr = (super::physical_memory_offset().as_u64()
                            + page.frame.start_address().as_u64()) as *const u8;
                        // SAFETY: each frame of `run` is still its page's tree
                        // entry (checked above), and the map lock keeps it there.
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
                }
            };
            latest = latest.max(generation);
            let inner = self.state.inner.lock();
            if writable == 0 && inner.writable_shared == 0 {
                for snapshot in run {
                    if let Some(page) = inner.pages.get(snapshot.index) {
                        if page.frame == snapshot.frame && page.desc().version() == snapshot.version {
                            // The receipt: this version's bytes are staged,
                            // in `generation` when the backend names one.
                            page.desc().set_dirty_gen(generation.unwrap_or(0));
                            page.set(PAGE_STAGED_GEN, generation.is_some());
                            page.set(PAGE_STAGED, true);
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
            let mut cursor = first;
            while let Some((index, page)) = inner.pages.dirty(cursor, last).next() {
                let flags = page.desc().pflags();
                if flags & PAGE_STAGED != 0 {
                    if flags & PAGE_STAGED_GEN != 0 && page.desc().dirty_gen() > installed {
                        deferred = true;
                    } else {
                        inner.pages.set_dirty(index, false);
                    }
                }
                cursor = index + 1;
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
            let count = inner.pages.dirty(first, u64::MAX).take(*budget).count();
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
        let more = inner.pages.dirty(next, u64::MAX).next().is_some();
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
                || inner.pages.any_dirty()
                || inner.pages.any_gen()
            {
                return;
            }
            inner.mapped_size = size;
            self.state.resident.store(false, Ordering::Release);
            inner.pages.truncate_from(0);
            (core::mem::replace(&mut inner.poisoned, PageVec::new()), core::mem::replace(&mut inner.holes, PageVec::new()))
        };
        self.state.sized.advance_deferred();
        drop(stale);
    }

    /// Whether this cache keeps its clean pages after their bindings go
    /// (docs/plans/e3-page-cache.md 4.2): a `Native` filesystem's does, and
    /// reclaim takes them (12). A `MappedOnly` one keeps today's eviction
    /// at unbind (6.5).
    fn retains(&self) -> bool {
        self.state.native
    }

    /// A new VNode takes this kept cache over (4.2): its eviction requests
    /// go to that VNode's filesystem from now on.
    pub(crate) fn adopt_filesystem(&self, filesystem: &Arc<dyn FileSystem>) {
        *self.state.filesystem.lock() = Arc::downgrade(filesystem);
    }

    /// mmap failed after `populate`. A retaining cache keeps the pages it
    /// read, and drops the Holes a growth recorded for its claim that no
    /// binding covers. Otherwise those pages and Holes are left for the
    /// filesystem service to retire.
    pub(crate) fn abandon_population(&self) {
        if self.retains() {
            let mut inner = self.state.inner.lock();
            inner.drop_unbound_holes();
            inner.drop_stale_view();
            self.refresh(&inner);
            return;
        }
        let unbound = {
            let inner = self.state.inner.lock();
            let unbound = inner.pages.keys().chain(inner.holes.keys())
                .any(|index| !inner.bound(index));
            unbound
        };
        if unbound {
            self.state.eviction_pending.store(true, Ordering::Release);
            self.state.request_eviction();
        }
    }

    pub(crate) fn eviction_pending(&self) -> bool {
        self.state.eviction_pending.load(Ordering::Acquire)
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
        pages.retain(|index, page| {
            if *budget == 0 || !unbound(index) || page.dirty() {
                return true;
            }
            *budget -= 1;
            false
        });
        let more = pages.range(0, u64::MAX).any(|(index, page)| unbound(index) && !page.dirty());
        self.state.resident
            .store(!pages.is_empty() || !poisoned.is_empty(), Ordering::Release);
        // Dirty unbound pages still owe eviction after writeback. Preserve
        // that request even when this pass has no clean page left to retire;
        // writeback owns rescheduling until those pages become clean. Pages
        // and Holes only a population holds stay pending; its drop requests
        // the pass.
        let pending = pages.keys().any(|index| unmapped(index))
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
                inner.pages.reserve(first, last)?;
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

    /// Prepare a write of pages `[first, last)` through this `Native` cache
    /// (docs/plans/e3-page-cache.md 7.2, step 2; E3-8). A resident page is
    /// changed in place; an absent one gets a new frame, which `fill` gives
    /// the page's current bytes when `partial(index)` says the write leaves
    /// some of them (read-modify-write); a Hole's are zero. When a shared
    /// writable binding could store into the cache's frames, the generation
    /// gets frames of its own. Reserves the tree nodes the absent pages take.
    /// Fails with ENOMEM, or `fill`'s error, having changed nothing.
    /// claim-lint:ok: kernel/src/memory/file_map.rs CacheWrite::publish, the only step that changes the cache.
    pub(crate) fn prepare_cache_write(
        &self,
        first: u64,
        last: u64,
        partial: impl Fn(u64) -> bool,
        mut fill: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> Result<CacheWrite, Errno> {
        let enomem = || Errno(crate::syscall::errno::ENOMEM);
        let count = last.saturating_sub(first) as usize;
        // What the tree holds now, and the nodes the absent pages take.
        let mut resident: Vec<Option<CachePage>> = Vec::new();
        resident.try_reserve_exact(count).map_err(|_| enomem())?;
        let mut holes: Vec<bool> = Vec::new();
        holes.try_reserve_exact(count).map_err(|_| enomem())?;
        let (shared, need) = {
            let inner = self.state.inner.lock();
            for index in first..last {
                let page = match inner.pages.get(index) {
                    Some(page) => Some(CachePage::retain(page.frame).map_err(|_| enomem())?),
                    None => None,
                };
                resident.push(page);
                holes.push(inner.holes.contains(index));
            }
            (inner.writable_shared == 0, inner.pages.tree.run_nodes(first, last))
        };
        let mut write = CacheWrite { first, pages: Vec::new(), nodes: NodeList::new(), shared };
        write.pages.try_reserve_exact(count).map_err(|_| enomem())?;
        write.nodes.fill_from(&mut CacheNodes, need).map_err(|_| enomem())?;
        for (n, cached) in resident.into_iter().enumerate() {
            let index = first + n as u64;
            let (frame, insert) = match cached {
                Some(frame) => (frame, None),
                None => {
                    let frame = CachePage::allocate().map_err(|_| enomem())?;
                    if partial(index) && !holes[n] {
                        // SAFETY: a new frame only this write references; a page.
                        fill(index, unsafe { core::slice::from_raw_parts_mut(frame.ptr(), PAGE_SIZE as usize) })?;
                    }
                    let insert = CachePage::retain(frame.frame).map_err(|_| enomem())?;
                    (frame, Some(insert))
                }
            };
            let generation = if shared {
                GenFrame::of(CachePage::retain(frame.frame).map_err(|_| enomem())?)
            } else {
                GenFrame::zeroed()?
            };
            write.pages.push(WritePage { frame, insert, generation, copy: None });
        }
        Ok(write)
    }

    /// The pages of `[first, last)` no longer hold a generation's write()
    /// bytes: the open generation took frames of its own for them (a mapped
    /// admission), and their stores are the mapped writeback's to admit.
    /// Allocates nothing.
    /// claim-lint:ok: kernel/src/memory/file_map.rs PageMap::clear_gen.
    pub(crate) fn disown(&self, first: u64, last: u64) {
        let mut inner = self.state.inner.lock();
        let mut cursor = first;
        while let Some((index, _)) = inner.pages.gen_pages(cursor, last).next() {
            inner.pages.clear_gen(index);
            cursor = index + 1;
        }
    }

    /// Generation `generation` is durable and the open view has adopted it
    /// (docs/plans/e3-page-cache.md 11.2): each of `written`, the pages its
    /// dirty map shares, that the tree still holds and that no later write
    /// took becomes clean, so it stays cached and reclaim may take it.
    /// Allocates nothing.
    /// claim-lint:ok: kernel/src/fs/breenfs/vfs.rs FrozenPages::adopt, its caller after install and after the replay.
    pub(crate) fn adopt_generation<'a>(&self, generation: u64, written: impl Iterator<Item = (u64, &'a GenFrame)>) {
        let mut inner = self.state.inner.lock();
        for (index, frame) in written {
            let Some(page) = inner.pages.get(index) else { continue };
            if page.has(PAGE_IN_GENERATION) && page.desc().dirty_gen() == generation && frame.is(frame_pfn(page.frame)) {
                inner.pages.clear_gen(index);
            }
        }
    }

    /// The frame the cache holds for page `index`, as `GenFrame::is` names
    /// frames.
    pub(crate) fn cached_frame(&self, index: u64) -> Option<u64> {
        self.state.inner.lock().pages.get(index).map(|page| frame_pfn(page.frame))
    }

    /// Record that generation `generation` changed the file (11.6).
    pub(crate) fn note_change(&self, generation: u64) {
        self.state.last_change.fetch_max(generation, Ordering::AcqRel);
    }

    /// Whether this directory, which is being removed, keeps `above`, the one it is in. The
    /// filesystem asks under the lock of the removal.
    pub(crate) fn keeps_above(&self, above: &MapState) -> bool {
        let kept_by = self.state.kept_by.load(Ordering::Relaxed) + 1;
        let keeps = kept_by <= KEPT_ABOVE;
        if keeps {
            above.state.kept_by.fetch_max(kept_by, Ordering::Relaxed);
        }
        keeps
    }

    /// Record where this directory was. Its first removal is its only one.
    pub(crate) fn set_removed(&self, from: Box<RemovedFrom>) {
        self.state.removed.call_once(|| from);
    }

    pub(crate) fn removed(&self) -> Option<&RemovedFrom> {
        self.state.removed.get().map(|from| &**from)
    }

    /// The generation that last changed the file (11.6).
    pub(crate) fn last_change(&self) -> u64 {
        self.state.last_change.load(Ordering::Acquire)
    }

    /// The file's writeback error sequence (11.6).
    pub(crate) fn wb_err_seq(&self) -> u64 {
        self.state.wb_err.load(Ordering::Acquire)
    }

    /// A generation that held the file's changes failed (11.6).
    pub(crate) fn note_wb_err(&self) {
        self.state.wb_err.fetch_add(1, Ordering::AcqRel);
    }

    /// The generation whose write() bytes page `index` holds, while it holds
    /// them (`PAGE_IN_GENERATION`): Dirty while that generation is open, Writeback
    /// once it froze.
    #[cfg(test)]
    pub(crate) fn page_generation(&self, index: u64) -> Option<u64> {
        let inner = self.state.inner.lock();
        inner.pages.get(index).filter(|page| page.has(PAGE_IN_GENERATION)).map(|page| page.desc().dirty_gen())
    }

    /// A copy of the bytes the cache holds for page `index`.
    #[cfg(test)]
    pub(crate) fn cached_page(&self, index: u64) -> Option<Vec<u8>> {
        let inner = self.state.inner.lock();
        let page = inner.pages.get(index)?;
        // SAFETY: the map lock keeps the tree's reference to the frame; a page.
        Some(unsafe { core::slice::from_raw_parts(page.ptr(), PAGE_SIZE as usize) }.to_vec())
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
    pub(crate) fn commit_write(&self, offset: u64, bytes: WriteBytes<'_>) {
        let end = offset + bytes.len() as u64;
        #[cfg(test)]
        fill_window::committing(offset / PAGE_SIZE);
        let mut inner = self.state.inner.lock();
        inner.mark_populating(offset / PAGE_SIZE, pages(end));
        inner.drop_holes(offset / PAGE_SIZE, pages(end));
        for (_, page) in inner.pages.range(offset / PAGE_SIZE, pages(end)) {
            page.set(PAGE_CODE_SYNCED, false);
        }
        for (index, page) in inner.pages.range(offset / PAGE_SIZE, pages(end)) {
            let start = offset.max(index * PAGE_SIZE);
            let stop = end.min((index + 1) * PAGE_SIZE);
            // SAFETY: the cache holds the frame, and the range lies within
            // the page.
            let target = unsafe {
                core::slice::from_raw_parts_mut(
                    page.ptr().add((start % PAGE_SIZE) as usize),
                    (stop - start) as usize,
                )
            };
            bytes.copy_to((start - offset) as usize, target);
            inner.sync_if_executable(index);
        }
    }

    /// fallocate(2) PUNCH_HOLE supersedes earlier stores to whole pages.
    /// Under the mount and exclusive I/O guards, retire their receipts and
    /// revoke cache aliases so a later shared store faults and dirties again.
    /// Private copies and existing sparse Hole entries remain intact.
    pub(crate) fn commit_punch(&self, first: u64, last: u64) {
        {
            let mut inner = self.state.inner.lock();
            inner.mark_populating(first, last);
            for index in first..last {
                inner.pages.set_dirty(index, false);
            }
            self.refresh(&inner);
        }
        self.revoke(first, last, Entries::Clean);
        // Zero after revocation so a store through a formerly writable
        // translation cannot leave bytes in a clean cache frame.
        let inner = self.state.inner.lock();
        for (index, page) in inner.pages.range(first, last) {
            page.zero_from(0);
            page.set(PAGE_CODE_SYNCED, false);
            inner.sync_if_executable(index);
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
            inner.pages.range(first, last).next().is_some()
        };
        if cached {
            self.revoke(first, last, Entries::Clean);
            let mut inner = self.state.inner.lock();
            inner
                .pages
                .retain(|index, page| index < first || index >= last || page.dirty());
            self.refresh(&inner);
        }
    }

    /// Bring the cache to `size`, the EOF the filesystem published, on success or
    /// failure of the mutation. Its caller is the end of a change of the size
    /// (`fs::vfs::Sizing`). Growth moves the EOF and records the bound pages it
    /// makes valid as Holes, in the room `prepare_write` or `prepare_resize`
    /// reserved, so a fault gives each a zero frame. A shrink drops the cache, Holes, poison and parked copies past the new EOF, in
    /// place, and removes every entry there. Allocates nothing when prepared.
    /// claim-lint:ok: kernel/src/memory/file_map.rs transition retains the reserved-capacity PageVec and revocation algorithm.
    pub(crate) fn transition(&self, size: u64) {
        self.unreserve(size);
        let shrunk_from = 'size: {
            let mut inner = self.state.inner.lock();
            let old = inner.mapped_size;
            if size == old {
                break 'size None;
            }
            inner.mapped_size = size;
            let boundary = old.min(size);
            if boundary % PAGE_SIZE != 0 {
                if let Some(page) = inner.pages.get(boundary / PAGE_SIZE) {
                    page.zero_from(boundary % PAGE_SIZE);
                    page.set(PAGE_CODE_SYNCED, false);
                }
                inner.sync_if_executable(boundary / PAGE_SIZE);
            }
            if size > old {
                inner.add_holes(pages(old), pages(size));
                break 'size None;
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
            Some(old)
        };
        // The cache has the size now, or had it before.
        self.state.sized.advance_deferred();
        if let Some(old) = shrunk_from {
            self.revoke(pages(size), pages(old), Entries::All);
        }
    }

    /// While the cache has yet to come to the size `published`, a larger one, what to
    /// give `sized().wait_past` to sleep until it has. Both sizes are read by the look: the
    /// one that told the fault to wait can be gone by now. None too while another CPU has
    /// the map lock, which a fault only tries.
    pub(crate) fn growth_to_wait_for(&self, published: impl FnOnce() -> u64) -> Option<u64> {
        self.state.sized.while_seen(|| {
            let published = published();
            self.state.inner.try_lock().is_some_and(|inner| pages(inner.mapped_size) < pages(published))
        })
    }

    pub(crate) fn sized(&self) -> &Progress {
        &self.state.sized
    }

    /// Before the file ends at `size`: in the page at the smaller size, the
    /// blocks from there on are not the reserved ones, so a program's next store
    /// asks for them. No store comes between this and the new size, as the
    /// caller has the file, which `FileSystem::reserve` waits for.
    fn unreserve(&self, size: u64) {
        let boundary = {
            let inner = self.state.inner.lock();
            let boundary = inner.mapped_size.min(size);
            let page = inner.pages.get(boundary / PAGE_SIZE).filter(|page| page.has(PAGE_RESERVED));
            let Some(page) = page.filter(|_| size != inner.mapped_size && boundary % PAGE_SIZE != 0) else { return };
            page.set(PAGE_RESERVED, false);
            boundary
        };
        self.revoke(boundary / PAGE_SIZE, pages(boundary), Entries::Stores);
    }

    /// Take the entries of shared writable mappings away: each store after this
    /// is a fault. The pages stay, with what was stored.
    pub(crate) fn revoke_shared_stores(&self) {
        self.revoke(0, u64::MAX, Entries::Stores);
    }

    /// The file has every block of page `index`.
    pub(crate) fn note_reserved(&self, index: u64) {
        if let Some(page) = self.state.inner.lock().pages.get(index) {
            page.set(PAGE_RESERVED, true);
        }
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
    /// whose address space is live, those that `of` names. Bindings are visited in id order, one
    /// at a time: a PROCESS_MANAGER section revokes at most `REVOKE_WINDOW`
    /// pages of one binding and passes over at most `REVOKE_WINDOW` bindings
    /// that miss the range. A binding created between sections has a larger
    /// id than the cursor, and so has one that takes another's pages over
    /// (`rejoin`), so a later section covers it. Allocates nothing.
    fn revoke(&self, first: u64, last: u64, of: Entries) {
        // The next section resumes at binding `id`, file page `resume`.
        let (mut id, mut resume) = (0u64, first);
        loop {
            // The binding and the window this section revokes, chosen under
            // MapState alone: the page-table lock comes before it.
            let (rec_id, pid, space_id, low, stop, high) = {
                let inner = self.state.inner.lock();
                let mut slot = inner.bindings.partition_point(|rec| rec.id < id);
                let mut passed = 0;
                let (rec, low, high) = loop {
                    let Some(rec) = inner.bindings.get(slot) else {
                        return;
                    };
                    let from = if rec.id == id { resume } else { first };
                    let (low, high) = (from.max(rec.pgoff), last.min(rec.pgoff + rec.pages));
                    if low < high && (of != Entries::Stores || rec.writable_shared()) {
                        break (rec, low, high);
                    }
                    slot += 1;
                    passed += 1;
                    if passed == REVOKE_WINDOW {
                        break (rec, low, low);
                    }
                };
                (rec.id, rec.pid, rec.space, low, high.min(low + REVOKE_WINDOW), high)
            };
            if low < stop {
                match live_space(pid, space_id) {
                    // Wait, with no lock held, for the fork to publish or
                    // abandon the child, then run this section again, so a
                    // child that appears keeps no revoked page.
                    SpaceState::Forming => {
                        super::fork_copy::wait_for_child(space_id);
                        continue;
                    }
                    // The binding's process exec'd or exited: no thread runs
                    // in its old table, and the table holds its own references.
                    SpaceState::Gone => {}
                    // A fork copying the space holds its page-table lock for
                    // the copy, so this waits for the copy to end.
                    SpaceState::Live(space) => {
                        let mut tables = space.tables();
                        let inner = self.state.inner.lock();
                        let rec = inner.bindings.iter().find(|rec| rec.id == rec_id);
                        let pt = tables
                            .table
                            .as_deref_mut()
                            .filter(|pt| pt.address_space() == space_id);
                        if let (Some(rec), Some(pt)) = (rec, pt) {
                            // The binding may have shrunk since it was chosen.
                            let (low, stop) = (low.max(rec.pgoff), stop.min(rec.pgoff + rec.pages));
                            if low < stop {
                                let end = rec.page(stop - 1).start_address().as_u64() + PAGE_SIZE;
                                let mut from = rec.page(low).start_address().as_u64();
                                let mut leaves = super::process_memory::LeafBatch::new();
                                while let Some(page) = pt.next_mapped_page(from, end) {
                                    from = page.start_address().as_u64() + PAGE_SIZE;
                                    if of == Entries::Clean {
                                        let index = rec.index(page.start_address().as_u64());
                                        if inner.pages.get(index).is_some_and(|page| page.dirty()) {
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
                    }
                }
            }
            if stop < high {
                (id, resume) = (rec_id, stop);
            } else {
                (id, resume) = (rec_id + 1, first);
            }
        }
    }
}

/// Which entries `MapState::revoke` removes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entries {
    All,
    /// Those that map the cache page at their index, if that is not dirty.
    Clean,
    /// Those of shared writable mappings.
    Stores,
}

/// What `live_space` found of a binding's address space.
enum SpaceState {
    Live(Arc<crate::memory::address_space::AddressSpace>),
    /// A fork's child, whose pages may be copied, and which is not published yet.
    Forming,
    /// No row has it, and none will.
    Gone,
}

/// The live address space a binding maps into: its process's, or, once that
/// row has left a space its CLONE_VM siblings still run on, a sibling's. A
/// binding whose space has no row left no longer matches: no thread runs in
/// its old table, and the table holds its own frame references. Takes
/// PROCESS_MANAGER, briefly, with no lock of the address space or the cache
/// held.
///
/// A space without a row is asked for among the forming ones in the same hold:
/// a fork publishes its child and stops forming it in one section, so a
/// question after this one could miss the child in both places.
fn live_space(pid: ProcessId, space: u64) -> SpaceState {
    crate::process::with_process_manager(|manager| {
        let matches = |row: &Process| {
            row.address_space.as_ref().filter(|candidate| candidate.id() == space).cloned()
        };
        let live = manager.get_process(pid).and_then(matches).or_else(|| {
            manager.iter_processes().find_map(|(_, row)| if row.is_tombstone() { None } else { matches(row) })
        });
        match live {
            Some(space) => SpaceState::Live(space),
            None if super::fork_copy::forming(space) => SpaceState::Forming,
            None => SpaceState::Gone,
        }
    })
    .unwrap_or(SpaceState::Gone)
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
    /// shorter than the size it was sampled against is EIO. A backend that
    /// found no memory is `NoMemory` (`From<Errno>`).
    Io(Errno),
}

/// A backend's refusal. Its ENOMEM is `NoMemory`, as is one of the cache's own:
/// it says nothing of the file's bytes, so a fault waits for memory and looks
/// again instead of SIGBUS, and a readahead window counts as canceled.
impl From<Errno> for MapError {
    fn from(errno: Errno) -> Self {
        if errno == Errno(crate::syscall::errno::ENOMEM) { MapError::NoMemory } else { MapError::Io(errno) }
    }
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
/// page the cache lacks is SIGBUS for a fault that may not park (`MapInner::fault_frame`).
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
            self.map.state.request_eviction();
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
        static UNCLAIMED: RefCell<Hook> = const { RefCell::new(None) };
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
    /// Run `hook(page)` when this thread's fault on file page `page` has
    /// ended its fill's claim, before each look whether the page is there.
    pub fn on_unclaimed(hook: Hook) {
        UNCLAIMED.with(|slot| *slot.borrow_mut() = hook);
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
    pub(super) fn unclaimed(page: u64) {
        run(&UNCLAIMED, page);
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
    std::thread_local! {
        static ISOLATED: RefCell<Hook> = const { RefCell::new(None) };
    }
    /// Run `hook(pages)` when this thread's reclaim scan has isolated
    /// `pages` pages, after it released the lists' lock and before it looks
    /// at their caches.
    pub fn on_isolated(hook: Hook) {
        ISOLATED.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn isolated(pages: u64) {
        run(&ISOLATED, pages);
    }
    std::thread_local! {
        static JUDGED: RefCell<Hook> = const { RefCell::new(None) };
    }
    /// Run `hook(pages)` when this thread's reclaim scan has judged its
    /// `pages` isolated pages, after it released their caches' locks and
    /// before it puts the kept ones back on the lists.
    pub fn on_judged(hook: Hook) {
        JUDGED.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn judged(pages: u64) {
        run(&JUDGED, pages);
    }
    std::thread_local! {
        static SNAPSHOT: RefCell<Hook> = const { RefCell::new(None) };
    }
    /// Run `hook(first)` when this thread's writeback has taken a snapshot
    /// and released the map lock, before it copies the run from file page
    /// `first`.
    pub fn on_snapshot(hook: Hook) {
        SNAPSHOT.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn snapshot(first: u64) {
        run(&SNAPSHOT, first);
    }
}

/// A population's transfer lease and the claim on any pages it populates.
pub(crate) struct Population {
    file: Box<dyn MappingIo>,
    _claim: Option<PageClaim>,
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
    let file = handle.filesystem.mapping_io(handle).map_err(MapError::from)?;
    let claim = populate_through(handle, &*file, first, count)?;
    Ok(Population { file, _claim: Some(claim) })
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
    let at = stream.lock().trigger_page();
    let (miss, hit) = {
        let inner = handle.map.state.inner.lock();
        let last = end.min(pages(inner.mapped_size));
        let miss = (first..last).find(|&index| !inner.pages.contains(index) && !inner.holes.contains(index));
        let hit = (first..last).contains(&at) && inner.pages.get(at).is_some_and(|page| page.has(PAGE_NEXT_WINDOW));
        (miss, hit)
    };
    let population = populate(handle, first, count)?;
    read_ahead(handle, end, miss, hit.then_some(at), stream);
    Ok(population)
}

/// Whether mmap populates a file mapping with the mmap `flags` before it
/// publishes it (docs/plans/e3-page-cache.md 9.1, E3-11): MAP_POPULATE and
/// MAP_LOCKED ask for that, and so does `locks_future`, whether
/// mlockall(MCL_FUTURE) without MCL_ONFAULT holds for the process, which
/// locks the new mapping. A populated mapping's read error refuses the mmap
/// before publication; the population after it only maps entries.
pub(crate) fn mmap_populates(flags: u32, locks_future: bool) -> bool {
    const MAP_LOCKED: u32 = 0x2000;
    const MAP_POPULATE: u32 = 0x8000;
    locks_future || flags & (MAP_LOCKED | MAP_POPULATE) != 0
}

/// The population mmap makes before it binds `count` pages from `first`
/// (docs/plans/e3-page-cache.md 9.1, E3-11). An `eager` mapping populates
/// them all, through the descriptor's readahead `stream` when it has one:
/// MAP_POPULATE and MAP_LOCKED ask for that. Any other mapping populates no page: its pages fill
/// from its faults (`fill_for_fault`). The population returned is the
/// transfer the binding is published through.
/// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
pub(crate) fn populate_for_mmap(
    handle: &Arc<VNode>,
    first: u64,
    count: u64,
    stream: Option<&SpinLock<Readahead>>,
    eager: bool,
) -> Result<Population, MapError> {
    if !eager {
        // Publication still needs a transfer lease. Before the first fault
        // there are no cache pages for this mapping to keep against eviction.
        let file = handle.filesystem.mapping_io(handle).map_err(MapError::from)?;
        return Ok(Population { file, _claim: None });
    }
    match stream {
        Some(stream) => populate_stream(handle, first, count, stream),
        None => populate(handle, first, count),
    }
}

/// The file pages `[first, last)` to read for a fault on absent page `index`:
/// its aligned cluster, cut to the binding's pages `[low, high)` and to the
/// `valid` pages before EOF. `index` lies in both.
pub(crate) fn fault_cluster(index: u64, low: u64, high: u64, valid: u64) -> (u64, u64) {
    let first = index - index % CLUSTER_PAGES;
    let last = first.saturating_add(CLUSTER_PAGES);
    (first.max(low), last.min(high).min(valid))
}

/// Fill the absent page `index` of `handle` for a fault that may park
/// (docs/plans/e3-page-cache.md 9.2, "Absent"), with the rest of its cluster
/// `[first, last)` (`fault_cluster`), in batches of the fill interface
/// (`fill_claimed`). It runs with no VM lock held (section 15), and a page
/// another claim holds is waited for. It maps nothing: the access runs again,
/// and its next fault maps the page.
/// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
///
/// Ok when the page is cached now, a Hole, or past EOF (the next fault maps
/// it, or raises SIGBUS). Ok too when reclaim took the page again since its
/// claim ended, as it may a running image's (12.2): the next fault fills it.
/// Otherwise the fill's error: `NoMemory`, for which the fault waits, or one
/// that is SIGBUS for the access (POSIX `mmap`: a reference to a page that
/// cannot be read). A page of the cluster that cannot be read does not fail
/// the fault on another: a device request that covers it fails whole, so when
/// the cluster leaves `index` unfilled, `index` is filled again on its own.
pub(crate) fn fill_for_fault(handle: &VNode, index: u64, first: u64, last: u64) -> Result<(), MapError> {
    let map = &handle.map;
    let settled = || {
        #[cfg(test)]
        fill_window::unclaimed(index);
        let inner = map.state.inner.lock();
        inner.pages.contains(index) || inner.holes.contains(index) || index >= pages(inner.mapped_size)
    };
    let mut transfer = Transfer::Lazy(None);
    let mut fill = |first: u64, last: u64| -> Result<(), MapError> {
        // The claim keeps the filled pages from eviction until the binding,
        // which covers them, is what keeps them.
        let claim = claim_pages(map, first, last, false)?;
        fill_claimed(handle, &mut transfer, claim.id, first, last, Others::Wait, true)
    };
    let mut filled = fill(first, last);
    // One look that finds the page is enough: reclaim can take it before another.
    if settled() {
        return Ok(());
    }
    if filled.is_err() && (first, last) != (index, index + 1) {
        filled = fill(index, index + 1);
        if settled() {
            return Ok(());
        }
    }
    filled
}

/// The readahead a stream's demand ending at `end` asks for (`populate_stream`).
fn read_ahead(node: &Arc<VNode>, end: u64, miss: Option<u64>, hit: Option<u64>, stream: &SpinLock<Readahead>) {
    // A queued window claims its pages until the one readahead worker fills
    // it. On a loop mount that fill waits for the loop device's worker, which
    // may wait for a page of a window queued behind it
    // (docs/devices/loop-devices.md).
    if node.filesystem.stacked() {
        return;
    }
    let asked = miss.map_or(0, |index| end - index);
    let max = readahead::within(|| node.filesystem.disk(), asked, readahead_max());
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
                if let Some(page) = node.map.state.inner.lock().pages.get(at) {
                    page.set(PAGE_NEXT_WINDOW, false);
                }
                stream.on_trigger(at, max)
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

/// `read(2)` of a file through its cache (docs/plans/e3-page-cache.md 7.1,
/// E3-7), for a filesystem whose cache policy is `Native`. Holding the
/// incarnation's I/O lock shared (7.3), and between its steps only that,
/// it copies each byte of `buf` below the cache's EOF from one source: a
/// cache page, or 00 for a Hole. An absent page is claimed with the rest of
/// its readahead window (8.1) and filled outside the map lock (6.1); a page
/// a readahead window's claim holds is waited on (8.2). A page whose fill
/// fails ends the read with the bytes before it, or with its errno when
/// it is the first page (POSIX `read`). Returns the bytes read, fewer than
/// `buf.len()` only at EOF or at a failed page.
pub(crate) fn read_cached(
    node: &VNode,
    offset: u64,
    buf: &mut [u8],
    retain: impl Fn(&VNode) -> Option<Arc<VNode>>,
) -> Result<usize, Errno> {
    read_cached_into(node, offset, buf, retain).map(|read| read.bytes)
}

/// `read_cached` into `target`, whose hooks bound each run of copies
/// (`ReadTarget`; docs/plans/seq-read-zero-copy-20261207.md): a run starts
/// holding only the I/O lock and ends before a fill or a wait. A file page
/// whose bytes the target cannot take now stops the read before it, with
/// `blocked` set and the bytes before it delivered; no byte reaches that page
/// or a later one.
/// claim-lint:ok: tools/breenfs-host-tests/src/read_cache.rs a_direct_read_stops_before_a_page_its_target_refuses.
pub(crate) fn read_cached_into<T: ReadTarget + ?Sized>(
    node: &VNode,
    offset: u64,
    target: &mut T,
    retain: impl Fn(&VNode) -> Option<Arc<VNode>>,
) -> Result<DirectRead, Errno> {
    let map = &node.map;
    let _io = map.io_shared();
    let size = map.state.inner.lock().mapped_size;
    let wanted = target.wanted();
    if wanted == 0 || offset >= size {
        return Ok(DirectRead { bytes: 0, blocked: false });
    }
    let length = (size - offset).min(wanted as u64) as usize;
    target.clip(length);
    let last = pages(offset + length as u64);
    // The bytes of the pages before `index`.
    let copied = |index: u64| (index.saturating_mul(PAGE_SIZE).saturating_sub(offset) as usize).min(length);
    let blocked_at = |index: u64| -> Result<DirectRead, Errno> { Ok(DirectRead { bytes: copied(index), blocked: true }) };
    let mut transfer = Transfer::Lazy(None);
    let mut index = offset / PAGE_SIZE;
    loop {
        let (miss, trigger, blocked) = copy_cached(map, offset, length, target, index, last, None);
        if let Some(at) = trigger {
            read_ahead_from(node, at, &retain);
        }
        if blocked {
            return blocked_at(miss);
        }
        if miss >= last {
            return Ok(DirectRead { bytes: length, blocked: false });
        }
        let max = readahead::within(|| node.filesystem.disk(), last - miss, readahead_max());
        let window = map.state.stream.lock().on_miss(miss, last - miss, max);
        let claim = claim_pages(map, window.start, window.end(), false).map_err(|error| Errno(error.errno()))?;
        let filled = fill_claimed(node, &mut transfer, claim.id, window.start, window.end(), Others::Wait, true);
        if filled.is_ok() && window.trigger != readahead::NO_TRIGGER {
            if let Some(page) = map.state.inner.lock().pages.get(window.trigger) {
                page.set(PAGE_NEXT_WINDOW, true);
            }
        }
        // The claim keeps the window's pages from reclaim until they are copied.
        let (reached, _, blocked) = copy_cached(map, offset, length, target, miss, last, Some((window.start, window.end())));
        drop(claim);
        map.drop_unheld_holes();
        // A target that stopped the copy is the caller's to resume; the
        // bytes from `reached` on, and any error among them, are read again.
        if blocked {
            return blocked_at(reached);
        }
        match filled {
            Ok(()) if reached > miss => index = reached,
            // A fill that published no page for the page it was claimed for
            // is a fault of the cache, not 00 bytes (5.1).
            Ok(()) => return if copied(miss) != 0 { Ok(DirectRead { bytes: copied(miss), blocked: false }) } else { Err(Errno(crate::syscall::errno::EIO)) },
            Err(error) => return if copied(reached) != 0 { Ok(DirectRead { bytes: copied(reached), blocked: false }) } else { Err(Errno(error.errno())) },
        }
    }
}

/// Copy pages `[from, last)` of `map` into `target`, whose first `length`
/// bytes are the file's bytes from `offset`, while each is a cache page or a
/// Hole (whose bytes are 00), one page per map lock hold, in one run of the
/// target (`begin` to `end`). Returns the first page it did not copy, the
/// first copied page marked READAHEAD (8.2), and whether the target refused
/// that page. A copied page is referenced (12.1) unless `fresh` holds it: the
/// read's own fill, whose copy is the page's first use, as a population's own
/// pages are (E3-6).
fn copy_cached<T: ReadTarget + ?Sized>(
    map: &MapState,
    offset: u64,
    length: usize,
    target: &mut T,
    from: u64,
    last: u64,
    fresh: Option<(u64, u64)>,
) -> (u64, Option<u64>, bool) {
    let end = offset + length as u64;
    let mut trigger = None;
    let mut blocked = false;
    let mut index = from;
    let mut hits = 0;
    target.begin();
    while index < last {
        let start = offset.max(index * PAGE_SIZE);
        let stop = end.min((index + 1) * PAGE_SIZE);
        let (at, count) = ((start - offset) as usize, (stop - start) as usize);
        if !target.ready(at, count) {
            blocked = true;
            break;
        }
        let inner = map.state.inner.lock();
        if inner.poisoned.contains(index) {
            // Its bytes are unknown: Absent, to be read again (5.1).
            break;
        }
        if let Some(page) = inner.pages.get(index) {
            // SAFETY: the map lock keeps the frame in the tree; the range
            // lies within the page, and `ready` accepted it in the target.
            unsafe { target.put(at, page.ptr().add((start % PAGE_SIZE) as usize), count) };
            if !fresh.is_some_and(|(low, high)| low <= index && index < high) {
                mark_referenced(page.frame);
                hits += 1;
            }
            if trigger.is_none() && page.has(PAGE_NEXT_WINDOW) {
                trigger = Some(index);
            }
        } else if inner.holes.contains(index) {
            target.zero(at, count);
        } else {
            break;
        }
        drop(inner);
        index += 1;
    }
    target.end();
    if hits != 0 {
        READ_HITS.fetch_add(hits, Ordering::Relaxed);
    }
    (index, trigger, blocked)
}

/// A read reached the READAHEAD page `at` (8.2): queue the stream's next
/// window to the worker. The queued window holds the file as an open does.
fn read_ahead_from(node: &VNode, at: u64, retain: impl Fn(&VNode) -> Option<Arc<VNode>>) {
    let Some(held) = retain(node) else { return };
    read_ahead(&held, at, None, Some(at), &node.map.state.stream);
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
    fill_claimed(handle, &mut Transfer::Held(file), claim.id, first, end, Others::Wait, false)?;
    Ok(claim)
}

/// The transfer a fill hands to `FileSystem::fill`: one its caller holds
/// (population and the readahead worker), or one a read opens at its first
/// batch (`read_cached`), since a read that finds its pages in other
/// windows only waits for them and needs no transfer.
enum Transfer<'a> {
    Held(&'a dyn MappingIo),
    Lazy(Option<Box<dyn MappingIo>>),
}

impl Transfer<'_> {
    fn get(&mut self, handle: &VNode) -> Result<&dyn MappingIo, MapError> {
        match self {
            Transfer::Held(file) => Ok(*file),
            Transfer::Lazy(slot) => {
                if slot.is_none() {
                    *slot = Some(handle.filesystem.mapping_io(handle).map_err(MapError::from)?);
                }
                slot.as_deref().ok_or(MapError::NoMemory)
            }
        }
    }
}

/// Push a claim on pages `[first, last)`: a readahead window's when `filling`.
fn claim_pages(map: &MapState, first: u64, last: u64, filling: bool) -> Result<PageClaim, MapError> {
    let id = NEXT_CLAIM.fetch_add(1, Ordering::Relaxed);
    let outcome = if filling {
        Some(Arc::try_new(WindowOutcome::default()).map_err(|_| MapError::NoMemory)?)
    } else {
        None
    };
    let mut inner = map.state.inner.lock();
    inner
        .populating
        .try_reserve(1)
        .map_err(|_| MapError::NoMemory)?;
    inner.populating.push(Claim { id, first, last, stale: None, filling, outcome });
    drop(inner);
    Ok(PageClaim { map: map.clone(), id })
}

/// What a fill does with a page that another readahead window's claim holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Others {
    /// A demand: wait for the window, then fill what it left absent. A read
    /// (`keep_prefix`) takes the failure of a window it waited on (5.1).
    Wait,
    /// The worker: leave it to its own window.
    Skip,
    /// A demand in a context that may not wait: fill it as well.
    Fill,
}

/// Fill the absent pages of `[first, end)` that the claim `id` holds, as
/// `populate_through` describes. With `keep_prefix` (a read, 7.1 step 3),
/// the read's first failed page ends the fill: a page its own fill failed,
/// or one a window it waited on did not publish. The pages before it are
/// still filled, or waited on, and published, so the read can return them;
/// then the fill returns that page's errno. A readahead window's failed fill
/// records its failure on its claim for those waiters (`WindowOutcome`).
fn fill_claimed(
    handle: &VNode,
    file: &mut Transfer<'_>,
    id: u64,
    first: u64,
    end: u64,
    mut others: Others,
    keep_prefix: bool,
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
    // A read's first failed page and its errno (`keep_prefix`); the fill
    // claims only the pages before it.
    let mut failure: Option<(u64, Errno)> = None;
    let fail = |failure: &mut Option<(u64, Errno)>, page: u64, errno: Errno| {
        if failure.is_none_or(|(at, _)| page < at) {
            *failure = Some((page, errno));
        }
    };
    // The outcomes of the windows a read's deferred pages wait on, each with
    // its window's end.
    let mut waited: Vec<(Arc<WindowOutcome>, u64)> = Vec::new();
    let mut range = (first, end);
    loop {
        let (size, last) = {
            let inner = map.state.inner.lock();
            let size = inner.mapped_size;
            (size, range.1.min(pages(size)).min(failure.map_or(u64::MAX, |(at, _)| at)))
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
                        if keep_prefix {
                            let holders = inner.populating.iter().filter(|claim| {
                                claim.filling && claim.id != id && claim.first <= low && low < claim.last
                            });
                            for claim in holders {
                                let Some(outcome) = &claim.outcome else { continue };
                                if !waited.iter().any(|(seen, _)| Arc::ptr_eq(seen, outcome)) {
                                    waited.try_reserve(1).map_err(|_| MapError::NoMemory)?;
                                    waited.push((outcome.clone(), claim.last));
                                }
                            }
                        }
                    }
                    // A page a population finds already resident is in use
                    // again (12.1): a second mapping or exec of the file.
                    // The faults that then map a population's own pages
                    // are part of its first use, and set no bit.
                    if let Some(page) = inner.pages.get(low) {
                        mark_referenced(page.frame);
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
            match file.get(handle).and_then(|io| handle.filesystem.fill(handle, io, &mut batch).map_err(MapError::from)) {
                Ok(()) => {}
                Err(error) if keep_prefix => {
                    fail(&mut failure, low, Errno(error.errno()));
                    break;
                }
                Err(error) => {
                    note_window_failure(map, id, low, &error);
                    return Err(error);
                }
            }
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
            let mut failed_page = None;
            match merge_batch(map, id, read, holes, &failed, keep_prefix.then_some(&mut failed_page)) {
                Ok(mark) => join(&mut stale, mark),
                Err(error) => {
                    note_window_failure(map, id, low, &error);
                    return Err(error);
                }
            }
            if let Some((page, errno)) = failed_page {
                fail(&mut failure, page, errno);
                break;
            }
            index = high;
        }
        // A mutation after the last merge (a Hole it dropped) marks the claim
        // too; this round's last look takes that mark.
        join(&mut stale, merge_batch(map, id, Vec::new(), Vec::new(), &[], None)?);
        range = match (stale, deferred) {
            (None, None) => return failure.map_or(Ok(()), |(_, errno)| Err(errno.into())),
            (Some(marked), None) => marked,
            (None, Some(span)) => span,
            (Some((a, b)), Some((c, d))) => (a.min(c), b.max(d)),
        };
        if let Some(span) = deferred {
            match await_windows(map, id, span) {
                // A window that failed for a page the read waited on ends the
                // read there (5.1): its waiters see that fill's outcome.
                Ok(true) => {
                    for (outcome, window_last) in waited.drain(..) {
                        if let Some((page, errno)) = outcome.failure() {
                            let page = page.max(span.0);
                            if page < window_last.min(span.1) {
                                fail(&mut failure, page, errno);
                            }
                        }
                    }
                }
                // The context may not park: it fills those pages itself.
                Ok(false) => {
                    others = Others::Fill;
                    waited.clear();
                }
                Err(errno) => return Err(errno.into()),
            }
        }
    }
}

/// Publish one fill batch of the claim `id` (`fill_claimed`): its Data pages
/// `read` as cache pages, its `holes` as Holes, under the map lock. Takes and
/// returns the claim's mark: a mutation changed the marked pages since the
/// last merge, so this batch's copies of them are discarded and the caller
/// fills them again. A `failed` run the mark does not cover fails the
/// population with its errno; with `prefix` (a read) the batch's pages
/// before that run are published instead, and `prefix` takes the run's
/// first page and errno.
fn merge_batch(
    map: &MapState,
    id: u64,
    mut read: Vec<(u64, CachePage)>,
    mut holes: Vec<(u64, ())>,
    failed: &[(u64, u64, Errno)],
    prefix: Option<&mut Option<(u64, Errno)>>,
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
    if let Some(&(low, _, errno)) = failed.iter().find(|(low, high, _)| !(marked(*low) && marked(*high - 1))) {
        let Some(prefix) = prefix else {
            return Err(errno.into());
        };
        read.retain(|(index, _)| *index < low);
        holes.retain(|(index, _)| *index < low);
        *prefix = Some((low, errno));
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
    if let (Some(&(low, _)), Some(&(high, _))) = (read.first(), read.last()) {
        inner.pages.reserve(low, high + 1).map_err(|_| MapError::NoMemory)?;
    }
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

/// A fill of the claim `id` failed at page `page`: a readahead window's
/// claim records an I/O failure for the reads that wait on it (5.1). A
/// failure for want of memory is not the fill's outcome but a canceled
/// window (8.2), and leaves the record empty.
fn note_window_failure(map: &MapState, id: u64, page: u64, error: &MapError) {
    let &MapError::Io(errno) = error else { return };
    let inner = map.state.inner.lock();
    if let Some(outcome) = inner.populating.iter().find(|claim| claim.id == id).and_then(|claim| claim.outcome.as_ref()) {
        outcome.fail(page, errno);
    }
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
    let entry = PAGE_ENTRY_BYTES;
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

/// What the filled windows not yet retired hold resident.
pub(crate) fn readahead_resident() -> Cost {
    with_readahead(|queue| queue.budget.resident())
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
    // As `read_ahead`: a loop mount queues no windows.
    if node.filesystem.stacked() || !matches!(node.filesystem.cache_policy(), CachePolicy::Native) || !start_readahead_worker() {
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
    pages.retain_range(first, last, |index, page| page.dirty() || !unbound(index));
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
        .map_err(MapError::from)
        .and_then(|file| {
            fill_claimed(&node, &mut Transfer::Held(&*file), job.claim.id, job.first, job.last, Others::Skip, false)
        });
    if filled.is_ok() {
        if job.trigger != readahead::NO_TRIGGER {
            if let Some(page) = node.map.state.inner.lock().pages.get(job.trigger) {
                page.set(PAGE_NEXT_WINDOW, true);
            }
        }
        READAHEAD_FILLED.fetch_add(1, Ordering::Relaxed);
    } else {
        // A failed window is dropped: the hint ends. A read that waited on
        // it takes the failure its claim recorded (`WindowOutcome`); a later
        // demand fills the pages again.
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
            node.note_readahead_window();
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
    let page = PAGE_ENTRY_BYTES;
    let hole = core::mem::size_of::<(u64, ())>() as u64;
    Cost { frames: pages, bytes: pages * page + holes * hole }
}

/// Take `node`'s resident windows off the list as the node goes (its `Drop`),
/// returning their charge. No window can reach the node's pages any more:
/// they left with its cache, or stay with a cache its mount keeps, which the
/// cache's own release and reclaim cover. No caller holds the list's lock
/// while dropping a node: a queued job, which holds its node, is dropped only
/// after the lock is released.
pub(crate) fn forget_windows(node: &VNode) {
    let node: *const VNode = node;
    with_readahead(|queue| {
        let ReadaheadQueue { budget, resident, .. } = queue;
        resident.retain(|window| {
            let named = core::ptr::eq(window.node.as_ptr(), node);
            if named {
                budget.retire(window.kept);
            }
            !named
        });
    });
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
static READAHEAD_WORK: WaitQueue = WaitQueue::new();
/// Demands waiting on windows' claims park here: one channel for the pages
/// until E3-6 hashes pages to channels (4.5). Each waiter rechecks its own
/// claims, so a wake for another page costs a spurious wakeup only.
static WINDOW_WAITERS: WaitQueue = WaitQueue::new();

static READAHEAD_WORKER: FirstUse<KthreadHandle> = FirstUse::new();

/// Start the page daemon and the readahead worker at boot, from the
/// filesystem services' start once the scheduler runs (`vfs::init_services`).
/// Both live for the boot, so their stacks are taken before any suite's
/// memory reading, as the path cache's sets are (DEV-359(3)(a)), rather than
/// by the boot's first BreenFS mount or first window. A later caller finds
/// them running; a failed start is handled as at those callers.
#[cfg(not(test))]
pub(crate) fn start_cache_services() {
    start_page_daemon();
    let _ = start_readahead_worker();
}

/// Start the readahead worker thread once, at the first window offered.
/// False when it could not start, or while another caller is starting it:
/// the caller then queues no window and takes the synchronous path, rather
/// than spin on a starter that may be preempted on its own CPU.
fn start_readahead_worker() -> bool {
    matches!(READAHEAD_WORKER.try_start(|| service(readahead_worker, "readahead")), Some(Ok(_)))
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
    READAHEAD_WORK.notify_all();
}

fn wake_window_waiters() {
    WINDOW_WAITERS.notify_all();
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

/// `DiskFile`s there are, so a write takes no map lock to ask when that is 0.
static DISK_FILES: AtomicUsize = AtomicUsize::new(0);

/// A loop device's hold on the file it writes (`MapState::back_disk`).
pub(crate) struct DiskFile(MapState);

impl Drop for DiskFile {
    fn drop(&mut self) {
        self.0.state.inner.lock().disks -= 1;
        DISK_FILES.fetch_sub(1, Ordering::Relaxed);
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
    mount: &'a MountPin,
    _load: ExecLoad,
    /// One claim per populated run of the image's file pages.
    population: Vec<PageClaim>,
}

impl<'a> ExecImage<'a> {
    /// Admit an exec of `node`, found through `mount` and read through the transfer
    /// `file` the exec holds. A file with writers is not admitted: exec copies its pages
    /// instead (10.3), and the copy is counted.
    pub(crate) fn new(node: &'a Arc<VNode>, file: &'a dyn MappingIo, mount: &'a MountPin) -> Option<Self> {
        let mut inner = node.map.state.inner.lock();
        if inner.writers() != 0 {
            drop(inner);
            note_exec_fallback();
            return None;
        }
        inner.exec_loads += 1;
        drop(inner);
        Some(Self { node, file, mount, _load: ExecLoad(node.map.clone()), population: Vec::new() })
    }

    /// Read file pages `[first, first + count)` into the cache and hold them,
    /// with the runs populated before, until this load ends. A second exec
    /// of a resident image finds its pages resident and does not read them.
    /// In a suite boot, test control op 7 can hold the exec here, with this
    /// run held, until a release or a kill; a kill fails the exec with EINTR.
    pub(crate) fn populate(&mut self, first: u64, count: u64) -> Result<(), MapError> {
        self.population.try_reserve(1).map_err(|_| MapError::NoMemory)?;
        self.population.push(populate_through(self.node, self.file, first, count)?);
        crate::test_control::exec_stall()
            .map_err(|_| MapError::Io(Errno(crate::syscall::errno::EINTR)))
    }

    /// The cache frames exec maps for the file pages from `index` on, at most
    /// `frames` of them, made coherent for instruction fetch first when they
    /// are `executable` (10.4). `populate` holds the pages until the load ends.
    fn frames(&self, index: u64, executable: bool, frames: &mut [Option<PhysFrame>]) -> Result<(), &'static str> {
        let mut inner = self.node.map.state.inner.lock();
        for (index, slot) in (index..).zip(frames) {
            // A Hole a fill reported gets a cleared frame of its own here, as a
            // fault gives one.
            *slot = Some(match inner.pages.get(index) {
                Some(page) => page.frame,
                None if inner.holes.contains(index) => inner.fault_frame(index)?,
                None => return Err("Absent exec image page"),
            });
            if executable {
                inner.make_executable(index);
            }
        }
        Ok(())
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
    /// for each page of `now`, which `populate` holds. The other pages fault
    /// in as those of any lazy mapping do (10.2). A writable VMA's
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
        now: core::ops::Range<u64>,
    ) -> Result<Vma, &'static str> {
        let mut vma = Vma::new(VirtAddr::new(start), RangeEnd::new(end), prot, MmapFlags::PRIVATE);
        let binding = bind(self.node.clone(), ProcessId::new(0), pt, &vma, pgoff, false, None, true)?;
        vma.backing = Some(binding.through(Some(self.mount.clone())));
        let flags = entry_flags(prot, false);
        let mut at = now.start;
        while at < now.end {
            let mut frames = [None; AROUND_PAGES as usize];
            let count = ((now.end - at) / PAGE_SIZE).min(AROUND_PAGES) as usize;
            let index = pgoff + (at - start) / PAGE_SIZE;
            self.frames(index, prot.contains(Protection::EXEC), &mut frames[..count])?;
            for frame in frames.into_iter().flatten() {
                pt.map_page(Page::containing_address(VirtAddr::new(at)), frame, flags)?;
                at += PAGE_SIZE;
            }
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
    let binding = bind_pending(handle, pid, pt, vma, pgoff, may_write, claim, exec)?;
    binding.cover(vma);
    Ok(binding)
}

/// `bind`, with the binding covering no page until `Binding::cover`: mmap
/// registers it before it clears the range a MAP_FIXED request replaces, so
/// the refusals here come before that mapping is removed. Until it covers its
/// range, no fault, writeback or eviction finds a page of it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_pending(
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
            pages: 0,
            pgoff,
            prot: vma.prot,
            shared: vma.flags.bits() & 3 != 2,
            may_write,
            exec,
            parked: Vec::new(),
        });
        id
    };
    Ok(Binding { id, handle, mount: None })
}

fn is_window_vma(vma: &Vma) -> bool {
    vma.shm
        .as_ref()
        .is_some_and(|m| m.origin() == crate::ipc::shmem::MappingOrigin::Window)
}

/// The ranges of `vmas` a fork leaves out of the child, as its shared objects have it.
pub(crate) fn dontcopy_ranges(vmas: &VmaIndex) -> Result<Vec<(u64, u64)>, &'static str> {
    let mut ranges = Vec::new();
    for range in vmas.iter().filter_map(crate::ipc::shmem::not_for_a_fork) {
        ranges
            .try_reserve(1)
            .map_err(|_| "Out of memory for child VMAs")?;
        ranges.push(range);
    }
    Ok(ranges)
}

/// Children's VMAs for fork. Each file VMA gets its own binding in the child's
/// address space, sharing the parent's parked copies.
pub(crate) fn fork_vmas(
    vmas: &VmaIndex,
    pid: ProcessId,
    pt: &ProcessPageTable,
) -> Result<VmaIndex, &'static str> {
    vmas.try_copy(|parent| {
        // Window mappings are not inherited: the child gets neither the mapping nor its
        // pages (`dontcopy_ranges`).
        if is_window_vma(parent) {
            return Ok(None);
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
        child.noexec = parent.noexec;
        if let Some(binding) = &parent.backing {
            child.backing = Some(binding.fork(pid, pt)?);
        }
        Ok(Some(child))
    })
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
            mount: self.mount.clone(),
        })
    }
}

/// ID of the file VMA that is exactly `[start, end)`, after splitting the
/// VMA containing it at `start`, at `end`, or at both. The range must lie
/// within one file VMA; ranges that span VMAs return EINVAL, as for anonymous
/// memory. The isolated VMA's binding gets room to park `extra_parked` more
/// private copies. Everything that can fail runs before the first change, so
/// on error the VMAs and bindings are as they were. PROCESS_MANAGER held.
pub(crate) fn isolate(
    vmas: &mut VmaIndex,
    index: VmaId,
    start: u64,
    end: u64,
    extra_parked: usize,
) -> Result<VmaId, &'static str> {
    let (vma_start, vma_end, prot, flags, noexec) = {
        let vma = vmas.get(index);
        (vma.start.as_u64(), vma.end.as_u64(), vma.prot, vma.flags, vma.noexec)
    };
    let Some(binding) = vmas.get(index).backing.as_ref() else {
        return Err("Not a file VMA");
    };
    if start < vma_start || start >= end || end > vma_end {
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
    let (head_id, handle, mount) = (binding.id, binding.handle.clone(), binding.mount.clone());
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
        vmas.set_end(index, first);
    }
    let mut isolated = index;
    for (slot, &at) in cuts.iter().enumerate() {
        let Some(mut rec) = tails[slot].take() else {
            continue;
        };
        rec.id = next_binding();
        let next = cuts.get(slot + 1).copied().unwrap_or(vma_end);
        let mut vma = Vma::new(VirtAddr::new(at), RangeEnd::new(next), prot, flags);
        vma.noexec = noexec;
        vma.backing = Some(Binding {
            id: rec.id,
            handle: handle.clone(),
            mount: mount.clone(),
        });
        if rec.writable_shared() {
            inner.writable_shared += 1;
        }
        inner.bindings.push(rec);
        let id = vmas.insert(vma);
        if at == start {
            isolated = id;
        }
    }
    drop(inner);
    // The range is the VMA that starts at `start`.
    Ok(isolated)
}

/// Join the file VMA that ends at `at` with the one that starts there, the
/// two halves of one mapping, into the first. A caller whose later step was
/// refused undoes its `isolate` this way, and then the join needs no
/// allocation: the first binding's parked copies keep the room the split moved
/// the second's out of. mremap joins the pieces that mprotect left. The joined
/// binding gets a new id: a `revoke` that has passed the first half's id, or
/// was about to visit the second's, still comes to the pages of both. Err, with
/// the VMAs unchanged, when the two are not halves of one mapping.
pub(crate) fn rejoin(vmas: &mut VmaIndex, at: u64) -> Result<(), &'static str> {
    const NOT_HALVES: &str = "Not the halves of one file VMA split";
    let left = at.checked_sub(1)
        .and_then(|before| vmas.containing(before))
        .filter(|&id| vmas.get(id).end.as_u64() == at)
        .ok_or(NOT_HALVES)?;
    let right = vmas.higher(left)
        .filter(|&id| vmas.get(id).start.as_u64() == at)
        .ok_or(NOT_HALVES)?;
    let (Some(head), Some(tail)) = (vmas.get(left).backing.as_ref(), vmas.get(right).backing.as_ref())
    else {
        return Err(NOT_HALVES);
    };
    if !Arc::ptr_eq(&head.handle, &tail.handle)
        || vmas.get(left).prot != vmas.get(right).prot
        || vmas.get(left).flags != vmas.get(right).flags
    {
        return Err(NOT_HALVES);
    }
    let (head_id, tail_id) = (head.id, tail.id);
    let joined = {
        let mut inner = head.handle.map.state.inner.lock();
        let first = inner.bindings.iter().position(|rec| rec.id == head_id);
        let second = inner.bindings.iter().position(|rec| rec.id == tail_id);
        let (Some(first), Some(second)) = (first, second) else {
            return Err("File binding missing from its reverse map");
        };
        let (h, t) = (&inner.bindings[first], &inner.bindings[second]);
        if h.va + h.pages * PAGE_SIZE != at
            || t.va != at
            || h.pgoff + h.pages != t.pgoff
            || h.prot != t.prot
            || h.shared != t.shared
            || h.may_write != t.may_write
            || h.exec != t.exec
        {
            return Err(NOT_HALVES);
        }
        let parked = inner.bindings[second].parked.len();
        inner.bindings[first]
            .parked
            .try_reserve(parked)
            .map_err(|_| "Out of memory for VMA join")?;
        let moved = core::mem::take(&mut inner.bindings[second].parked);
        let pages = core::mem::take(&mut inner.bindings[second].pages);
        let mut head = inner.bindings.remove(first);
        // The second half's copies index pages past the first's, so the
        // first stays sorted.
        head.parked.extend(moved);
        head.pages += pages;
        head.id = next_binding();
        let id = head.id;
        // Into the room that it left.
        inner.bindings.push(head);
        id
    };
    if let Some(binding) = vmas.backing_mut(left) {
        binding.id = joined;
    }
    let end = vmas.get(right).end.as_u64();
    // Dropping the second half's binding removes its record, and the shared
    // write count `isolate` gave it.
    drop(vmas.remove(right));
    vmas.set_end(left, end);
    Ok(())
}

/// Remove the leaves of a file VMA. The caller keeps its binding
/// alive until the shared leaf batch is flushed, then removes the VMA.
pub(crate) fn unmap(
    vma: &Vma,
    pt: &mut ProcessPageTable,
    leaves: &mut super::process_memory::LeafBatch,
) -> Result<(), &'static str> {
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

/// mprotect's change of one file VMA's part `[start, end)`, prepared and not
/// yet made: the part is split out, the private copies its entries hold are
/// referenced, and the shared write authority it adds is counted. Its
/// entries, binding and VMA protection are unchanged until `protect_commit`.
pub(crate) struct ProtectPlan {
    id: VmaId,
    start: u64,
    end: u64,
    handle: Arc<VNode>,
    copies: Vec<(u64, CachePage)>,
    gains: bool,
    cut_start: bool,
    cut_end: bool,
}

impl ProtectPlan {
    /// Undo the plan, when a later part of the same mprotect is refused: the
    /// gained authority is returned, the copies' references dropped, and the
    /// split joined back, start first so the original binding takes both
    /// halves back into the room it had, with no allocation.
    pub(crate) fn abandon(self, vmas: &mut VmaIndex) {
        if self.gains {
            self.handle.map.state.inner.lock().writable_shared -= 1;
        }
        drop(self.copies);
        if self.cut_start {
            let _ = rejoin(vmas, self.start);
        }
        if self.cut_end {
            let _ = rejoin(vmas, self.end);
        }
    }
}

/// Prepare mprotect of `[start, end)`, which must lie within one file VMA,
/// to `prot`. Everything that can fail runs here, before any entry, binding
/// or protection changes: the entries' custody is checked, the private copies
/// are referenced, shared write authority it adds is counted (a frozen root
/// refuses it, DEV-44), and the part is split out with room to park the
/// copies. On error the PTEs, bindings and VMAs are as they were. Err("Not a
/// file VMA") when `start` is not in one. The mapping lock is held exclusive
/// (`sys_mprotect`), which a fork's copy needs too, so the lookups skip the
/// copy wait.
pub(crate) fn protect_prepare(
    vmas: &mut VmaIndex,
    id: VmaId,
    pt: &ProcessPageTable,
    start: u64,
    end: u64,
    prot: Protection,
) -> Result<ProtectPlan, &'static str> {
    let vma = vmas.get(id);
    let (vma_start, vma_end) = (vma.start.as_u64(), vma.end.as_u64());
    let Some(binding) = vma.backing.as_ref() else {
        return Err("Not a file VMA");
    };
    // The commit removes the part's entries; a disagreeing custody
    // record is refused now, before any change.
    if !pt.can_unmap_range(start, end) {
        return Err("File mapping entry custody disagreed");
    }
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
        while let Some(page) = pt.next_mapped_page_under_mapping_lock(from, end) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            let index = rec.index(page.start_address().as_u64());
            if let Some((frame, _)) = pt.leaf_under_mapping_lock(page) {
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
    let id = match isolate(vmas, id, start, end, copies.len()) {
        Ok(id) => id,
        Err(error) => {
            if gains {
                handle.map.state.inner.lock().writable_shared -= 1;
            }
            return Err(error);
        }
    };
    Ok(ProtectPlan {
        id,
        start,
        end,
        handle,
        copies,
        gains,
        cut_start: start > vma_start,
        cut_end: end < vma_end,
    })
}

/// Make the change `plan` prepared: the part's entries are removed, and
/// faults install them again under `prot`; a private copy is parked in its
/// binding instead of being lost. The commit needs no allocation: `protect_prepare` made
/// room to park the copies. The address space's mapping lock is held exclusive
/// since the plan was made (`sys_mprotect`), so no fork copies the table and
/// the walk skips the copy wait (`ProcessPageTable::leaf_under_mapping_lock`).
pub(crate) fn protect_commit(
    vmas: &mut VmaIndex,
    pt: &mut ProcessPageTable,
    plan: ProtectPlan,
    prot: Protection,
) -> Result<(), &'static str> {
    let ProtectPlan { id, start, end, copies, gains, .. } = plan;
    let Some(binding) = vmas.get(id).backing.as_ref() else {
        return Err("Not a file VMA");
    };
    // The mapping lock is held exclusive throughout, so no fault observes the
    // binding and the VMA apart.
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
    while let Some(page) = pt.next_mapped_page_under_mapping_lock(from, end) {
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
    vmas.set_prot(id, prot);
    Ok(())
}

// ---------------------------------------------------------------------------
// Faults
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
    Execute,
    /// A tracer's look at the page, whatever the mapping permits (`foreign`).
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultOutcome {
    /// Not a file mapping, or an entry the copy-on-write path owns.
    NotFile,
    /// The access can be retried.
    Resolved,
    /// The access cannot complete; a user access raises this signal.
    Signal(u32),
    /// No frame could back the page, and no process could be ended for one
    /// (`memory::oom`): the faulting process gets SIGKILL.
    OutOfMemory,
    /// Nothing is resolved: another CPU has the lock or the frame that the
    /// fault needs, for a moment. It looks again.
    Again,
    /// Nothing is resolved: another thread changes the size of what is mapped,
    /// or is still mapping it, and may sleep before it is done. The fault sleeps
    /// until then (`memory::fault_wait`).
    Moving,
}

impl FaultOutcome {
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
        Access::Any => true,
    }
}

fn entry_permits(flags: PageTableFlags, access: Access) -> bool {
    flags.contains(PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE)
        && match access {
            Access::Read | Access::Any => true,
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

/// A page table that fault-around installs into (docs/plans/e3-page-cache.md 9.3).
pub(crate) trait AroundTable {
    /// Whether the page at `address` has an entry.
    fn mapped(&self, address: u64) -> bool;
    /// Map `frame` at `address` with `flags`; false when the table refused.
    fn map(&mut self, address: u64, frame: PhysFrame, flags: PageTableFlags) -> bool;
}

/// Where fault-around may map after a fault at `address`, as the first address
/// and the end (docs/plans/e3-page-cache.md 9.3). From the faulted page it goes
/// back and on to the edges of that page's block of `AROUND_PAGES`, or only to
/// an edge of `vma` that is nearer. It also stops at the last of the file's
/// `valid` pages, since POSIX mmap leaves a page wholly past the end of the file
/// to SIGBUS. `vma` is a first address and an end, and holds `address`. The
/// binding maps file page `pgoff` at `va`, at or below `vma`.
pub(crate) fn neighbor_window(
    address: u64,
    vma: (u64, u64),
    (va, pgoff): (u64, u64),
    valid: u64,
) -> (u64, u64) {
    let page = address - address % PAGE_SIZE;
    let slot = page / PAGE_SIZE % AROUND_PAGES;
    let back = slot.min((page - vma.0) / PAGE_SIZE);
    let in_file = valid.saturating_sub(pgoff + (page - va) / PAGE_SIZE);
    let on = (AROUND_PAGES - slot).min((vma.1 - page) / PAGE_SIZE).min(in_file);
    (page - back * PAGE_SIZE, page + on * PAGE_SIZE)
}

/// Fault-around (docs/plans/e3-page-cache.md 9.3): after a fault at
/// `address` mapped its page, map each other page of `window`
/// (`neighbor_window`) that has no entry and whose file page is resident in
/// the cache, with `flags`. The binding `id` maps file page `pgoff` at `va`.
/// The caller makes `flags` read-only for any writable mapping: a private
/// one's entries are copy-on-write, so a store still faults and copies. It
/// starts no I/O and waits for nothing. A Hole, an absent or poisoned page,
/// and a page the binding keeps a private copy of (`parked`), are left to
/// their own faults. Called under the map lock. Returns the pages it mapped.
/// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
#[allow(clippy::too_many_arguments)]
fn map_around<T: AroundTable>(
    inner: &mut MapInner,
    table: &mut T,
    id: u64,
    address: u64,
    window: (u64, u64),
    (va, pgoff): (u64, u64),
    flags: PageTableFlags,
    exec: bool,
) -> u64 {
    let faulted = address - address % PAGE_SIZE;
    // The binding's record, found once: a file can have many bindings.
    let Some(slot) = inner.bindings.iter().position(|rec| rec.id == id) else {
        return 0;
    };
    let image = inner.bindings[slot].exec;
    let mut mapped = 0;
    let mut at = window.0;
    while at < window.1 {
        let index = pgoff + (at - va) / PAGE_SIZE;
        let frame = inner.pages.get(index).map(|page| page.frame).filter(|_| {
            at != faulted
                && !inner.poisoned.contains(index)
                && !inner.bindings[slot].parked.iter().any(|(parked, _)| *parked == index)
                && !table.mapped(at)
        });
        if let Some(frame) = frame {
            if exec {
                inner.make_executable(index);
            }
            if !table.map(at, frame, flags) {
                break;
            }
            if image {
                // The program's next start wants them too (12.1): nothing
                // records a use of a page that already has its entry.
                mark_referenced(frame);
            }
            mapped += 1;
        }
        at += PAGE_SIZE;
    }
    mapped
}

impl AroundTable for ProcessPageTable {
    fn mapped(&self, address: u64) -> bool {
        self.get_page_info(Page::containing_address(VirtAddr::new(address))).is_some()
    }

    fn map(&mut self, address: u64, frame: PhysFrame, flags: PageTableFlags) -> bool {
        self.map_page(Page::containing_address(VirtAddr::new(address)), frame, flags).is_ok()
    }
}

/// A fault's fill of an absent page (docs/plans/e3-page-cache.md 9.2), taken
/// under the fault's locks and run once it has dropped them
/// (`memory::fault::mapping_fault`, `fill_for_fault`).
pub(crate) struct FaultFill {
    handle: Arc<VNode>,
    index: u64,
    /// What to read with it. None for a page that is there: a store waits for
    /// the blocks that its write-back needs.
    cluster: Option<(u64, u64)>,
}

impl FaultFill {
    /// Run the fill: `Resolved` when the access may run again.
    pub(crate) fn run(self) -> FaultOutcome {
        let done = match self.cluster {
            Some((first, last)) => fill_for_fault(&self.handle, self.index, first, last),
            // SIGBUS on a full disk, as on Linux.
            None => self.handle.filesystem.reserve(&self.handle, self.index).map_err(MapError::from),
        };
        match done {
            Ok(()) => FaultOutcome::Resolved,
            Err(MapError::NoMemory) => FaultOutcome::OutOfMemory,
            Err(MapError::Io(_)) => FaultOutcome::Signal(SIGBUS),
        }
    }
}

/// Fill the page at `address` of the current space before a population maps
/// it (`syscall::memory_advice::populate`: mlock, mlockall and MAP_LOCKED),
/// when it is an absent page of a file mapping, as a fault does
/// (docs/plans/e3-page-cache.md 9.1-9.2): with no VM lock held, so the
/// population then finds it resident. An error is the population's errno.
pub(crate) fn prefill_for_population(address: u64) -> Result<(), u64> {
    let Some(space) = super::address_space::current() else {
        return Ok(());
    };
    let fill = {
        let mapping = space.read();
        let Some(binding) = mapping
            .vma_at(address)
            .and_then(|vma| vma.backing.as_ref())
        else {
            return Ok(());
        };
        let mut inner = binding.handle.map.state.inner.lock();
        let valid = pages(inner.mapped_size);
        let Some(rec) = inner.rec_mut(binding.id) else {
            return Ok(());
        };
        let (index, low, high) = (rec.index(address), rec.pgoff, rec.pgoff + rec.pages);
        if index >= valid || !inner.absent(index) {
            return Ok(());
        }
        FaultFill { handle: binding.handle.clone(), index, cluster: Some(fault_cluster(index, low, high, valid)) }
    };
    match fill.run() {
        FaultOutcome::Resolved => Ok(()),
        _ => Err(crate::syscall::errno::ENOMEM as u64),
    }
}

/// Resolve through the table and the VMA bindings without accessing a user
/// virtual address. The mapping lock is held (shared is enough) and the
/// page-table lock; the file cache supplies the page without disk I/O, and
/// `MapState` is only tried, as it comes after the page-table lock. An
/// absent page is SIGBUS, counted in `absent_bound`.
pub(crate) fn resolve_page(
    pt: &mut ProcessPageTable,
    vma: Option<&Vma>,
    address: u64,
    access: Access,
) -> FaultOutcome {
    resolve_file_page(pt, vma, address, access, None)
}

/// `resolve_page` for a fault that may park and fill (`fill`): an absent
/// page leaves its fill there, to run once the fault has dropped its locks
/// (docs/plans/e3-page-cache.md 9.2, "Absent"), and resolves, so the access
/// runs again after the fill.
fn resolve_file_page(
    pt: &mut ProcessPageTable,
    vma: Option<&Vma>,
    address: u64,
    access: Access,
    fill: Option<&mut Option<FaultFill>>,
) -> FaultOutcome {
    let Some(vma) = vma else {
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
        if access == Access::Write && vma.flags.contains(MmapFlags::SHARED) {
            return store_shared(pt, binding, page, fill);
        }
        return FaultOutcome::NotFile;
    }
    let object = &binding.handle;
    let mut frames = FileFrames {
        pt,
        object,
        id: binding.id,
        at: page.start_address().as_u64(),
        access,
        fill,
        slot: 0,
        index: 0,
        resident: None,
        held: None,
        blank: Blank { page: None, nodes: NodeList::new() },
        nodes_wanted: 0,
        spare: SpareFrame(None),
        hole: None,
    };
    // A store to a private writable mapping maps a copy of the page at once
    // (`private_store`), in a frame that is taken with the others. The map
    // lock's record decides again below, through the same function
    // (tests/private_file_store.rs reads both calls).
    let copy = super::private_store::copies_at_once(
        vma.flags.contains(MmapFlags::SHARED),
        vma.prot.contains(Protection::WRITE),
        access == Access::Write,
    );
    let mut inner = match super::fault_frames::gather(&mut frames, copy) {
        Ok(inner) => inner,
        Err(outcome) => return outcome,
    };
    // `_held` and `_hole` end with the fault, after the page is mapped.
    let FileFrames { hole: _hole, held: _held, pt, slot, index, fill, mut blank, spare, .. } = frames;
    let mapped_size = inner.mapped_size;
    let rec = &mut inner.bindings[slot];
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
    let (va, pgoff, bound, image) = (rec.va, rec.pgoff, rec.pages, rec.exec);
    inner.fill_hole(index, &mut blank);
    let Ok(frame) = inner.fault_frame(index) else {
        return FaultOutcome::Signal(SIGBUS);
    };
    object.map.state.resident.store(true, Ordering::Release);
    if image {
        mark_referenced(frame);
    }
    let writable = prot.contains(Protection::WRITE);
    let store = access == Access::Write;
    let mut entry = prot;
    if shared && writable {
        match inner.stores(object, index, store) {
            Stores::Taken => {}
            Stores::NotYet => entry = Protection::from_bits_truncate(prot.bits() & !Protection::WRITE.bits()),
            Stores::Refused => return FaultOutcome::Signal(SIGBUS),
            Stores::Unreserved => return leave_reserve(object, index, fill),
        }
    }
    // The VMA's part that the binding's record covers.
    let start = vma.start.as_u64().max(va);
    let end = vma.end.as_u64().min(va.saturating_add(bound.saturating_mul(PAGE_SIZE)));
    let mut fault = FileFault {
        pt,
        inner: &mut *inner,
        page,
        index,
        frame,
        prot: entry,
        shared,
        store,
        id: binding.id,
        address,
        window: neighbor_window(address, (start, end), (va, pgoff), pages(mapped_size)),
        binding_at: (va, pgoff),
        spare,
    };
    if super::private_store::map_absent(&mut fault, super::private_store::copies_at_once(shared, writable, store)) {
        FaultOutcome::Resolved
    } else {
        FaultOutcome::Signal(SIGBUS)
    }
}

/// Whether an entry of a shared writable mapping takes stores.
enum Stores {
    /// It does, and its page counts as dirty from now on.
    Taken,
    /// It does not: this access only reads, and the first store is a fault.
    NotYet,
    /// After `leave_reserve`.
    Unreserved,
    /// Never again.
    Refused,
}

impl MapInner {
    /// For the resident page `index` of `object` in a shared writable mapping:
    /// `store` says that this access is one.
    fn stores(&mut self, object: &VNode, index: u64, store: bool) -> Stores {
        let fs = &object.filesystem;
        let Some(page) = self.pages.get(index) else { return Stores::Refused };
        match (fs.has_stopped(), store) {
            (true, true) => return Stores::Refused,
            (true, false) => return Stores::NotYet,
            (false, false) if fs.reserves() => return Stores::NotYet,
            (false, true) if fs.reserves() && !page.has(PAGE_RESERVED) => return Stores::Unreserved,
            _ => {}
        }
        // Stores through this entry change the bytes without a fault.
        self.note_stores(object, index);
        Stores::Taken
    }

    /// Page `index` counts as dirty from now on.
    fn note_stores(&mut self, object: &VNode, index: u64) {
        let first = self.pages.get(index).is_some_and(|page| !page.has(PAGE_DIRTY));
        if let Some(page) = self.pages.get(index) {
            // A new version: a writeback receipt for the old one no longer holds.
            page.desc().bump_version();
            page.set(PAGE_CODE_SYNCED | PAGE_STAGED | PAGE_STAGED_GEN, false);
        }
        self.pages.set_dirty(index, true);
        object.map.state.dirty.store(true, Ordering::Release);
        // `st_blocks` can count the page from now on, and a store sets no time
        // that would retire the attributes kept for stat(2).
        if let Some(cache) = first.then(|| object.filesystem.pathname_cache(object.ino)).flatten() {
            cache.invalidate_attrs(object.ino);
        }
    }

    /// Store `bytes` at `within` of page `index` for the kernel itself, which may
    /// not wait for the page's blocks: whether it could. No entry changes, so a
    /// program's next store asks for them. A disk that is full until then is an
    /// error of the write-back.
    fn store_unwaited(&mut self, object: &VNode, index: u64, within: usize, bytes: &[u8]) -> bool {
        let fs = &object.filesystem;
        if index >= pages(self.mapped_size) || !fs.reserves() || fs.has_stopped() {
            return false;
        }
        let Some(to) = self.pages.get(index).map(|page| page.ptr()) else { return false };
        assert!(within + bytes.len() <= PAGE_SIZE as usize);
        self.note_stores(object, index);
        // SAFETY: the cache keeps the frame while its lock is held, and the
        // bytes end within it. A program can store there too, as into any page.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), to.add(within), bytes.len()) };
        self.sync_if_executable(index);
        true
    }
}

/// Go on with a kernel copy to `address` that ended at a store which may not wait
/// for the page's blocks (`Stores::Unreserved`): how many of `bytes` are there now,
/// at most to the end of the page. None for any other reason to end.
pub(crate) fn store_unwaited(address: u64, bytes: &[u8]) -> usize {
    use super::address_space::{current_for_fault, fault_mode, FaultMode};
    if fault_mode(crate::arch_interrupts_enabled()) == FaultMode::Sleepable {
        return 0;
    }
    let Some(mapping) = current_for_fault().and_then(|space| space.fault_mapping()) else { return 0 };
    let Some(vma) = mapping.vmas.find(address) else { return 0 };
    let Some(binding) = vma.backing.as_ref() else { return 0 };
    if !vma.flags.contains(MmapFlags::SHARED) || !vma.prot.contains(Protection::WRITE) {
        return 0;
    }
    let object = &binding.handle;
    let Some(mut inner) = object.map.state.inner.try_lock() else { return 0 };
    let Some(rec) = inner.bindings.iter().find(|rec| rec.id == binding.id) else { return 0 };
    if address < rec.va || !rec.covers(rec.index(address)) {
        return 0;
    }
    let (index, within) = (rec.index(address), (address % PAGE_SIZE) as usize);
    let count = bytes.len().min(PAGE_SIZE as usize - within);
    if inner.store_unwaited(object, index, within, &bytes[..count]) { count } else { 0 }
}

/// Have the fault give the page its blocks once it has dropped its locks. The
/// access then runs again. Only the kernel's own copy has a fault that may not
/// wait: it ends there, and `store_unwaited` goes on.
fn leave_reserve(object: &Arc<VNode>, index: u64, fill: Option<&mut Option<FaultFill>>) -> FaultOutcome {
    let Some(fill) = fill else { return FaultOutcome::Signal(SIGBUS) };
    *fill = Some(FaultFill { handle: object.clone(), index, cluster: None });
    FaultOutcome::Resolved
}

/// The first store through an entry at `page` that a load made.
fn store_shared(
    pt: &mut ProcessPageTable,
    binding: &Binding,
    page: Page<Size4KiB>,
    fill: Option<&mut Option<FaultFill>>,
) -> FaultOutcome {
    let object = &binding.handle;
    let at = page.start_address().as_u64();
    let Some(mut inner) = object.map.state.inner.try_lock() else { return FaultOutcome::Again };
    let Some(rec) = inner.bindings.iter().find(|rec| rec.id == binding.id) else { return FaultOutcome::NotFile };
    if rec.space != pt.address_space() || at < rec.va || !rec.covers(rec.index(at)) || !rec.writable_shared() {
        return FaultOutcome::Signal(SIGSEGV);
    }
    let (index, prot) = (rec.index(at), rec.prot);
    if index >= pages(inner.mapped_size) {
        return FaultOutcome::Signal(SIGBUS);
    }
    match inner.stores(object, index, true) {
        Stores::Taken => {}
        Stores::Unreserved => return leave_reserve(object, index, fill),
        Stores::NotYet | Stores::Refused => return FaultOutcome::Signal(SIGBUS),
    }
    if pt.update_page_flags(page, entry_flags(prot, true)).is_err() {
        return FaultOutcome::Signal(SIGBUS);
    }
    crate::memory::tlb::flush_user_page(pt.level_4_frame().start_address().as_u64(), page.start_address());
    FaultOutcome::Resolved
}

/// A Hole's cleared cache frame, and the tree nodes that storing it takes
/// beyond those the cache has spare (`PageMap::nodes_short`).
struct Blank {
    page: Option<CachePage>,
    nodes: NodeList<CacheNodes>,
}

impl Drop for Blank {
    fn drop(&mut self) {
        self.nodes.release(&mut CacheNodes);
    }
}

/// The one fault that takes a frame for a Hole of a file (`claim_hole`).
struct HoleClaim<'a>(&'a AtomicBool);

impl Drop for HoleClaim<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// `resolve_file_page`'s fault at page `at` of the binding `id` of `object`,
/// under the page-table lock, for `fault_frames::gather`.
struct FileFrames<'a> {
    pt: &'a mut ProcessPageTable,
    object: &'a Arc<VNode>,
    id: u64,
    at: u64,
    access: Access,
    fill: Option<&'a mut Option<FaultFill>>,
    /// The binding's record and the file page, as `look` found them.
    slot: usize,
    index: u64,
    /// The cache's frame, when `look` found one.
    resident: Option<PhysFrame>,
    /// A reference to that frame, with which reclaim leaves the page alone
    /// (`Isolated::free`).
    held: Option<CachePage>,
    blank: Blank,
    nodes_wanted: usize,
    spare: SpareFrame,
    /// Dropped after the frames, so the next fault to claim the Hole finds
    /// free what this one did not use.
    hole: Option<HoleClaim<'a>>,
}

impl<'a> super::fault_frames::FaultFrames for FileFrames<'a> {
    type Cache = spin::MutexGuard<'a, MapInner>;
    type End = FaultOutcome;

    /// Delivery runs with interrupts masked, so a contended cache requests a
    /// retry, just like the size transition in `look`.
    fn lock_cache(&mut self) -> Option<Self::Cache> {
        self.object.map.state.inner.try_lock()
    }

    fn look(&mut self, inner: &mut Self::Cache) -> super::fault_frames::CachePageState<FaultOutcome> {
        use super::fault_frames::CachePageState::{Absent, End, Hole, Resident};
        let Some(slot) = inner.bindings.iter().position(|rec| rec.id == self.id) else {
            return End(FaultOutcome::NotFile);
        };
        let rec = &inner.bindings[slot];
        // The live VMA and binding must belong to this table, including when
        // delivery reached it through a CLONE_VM sibling. Never publish a leaf
        // from a retired or differently protected binding.
        if rec.space != self.pt.address_space()
            || self.at < rec.va
            || (self.at - rec.va) / PAGE_SIZE >= rec.pages
            || !permits(rec.prot, self.access)
        {
            return End(FaultOutcome::Signal(SIGSEGV));
        }
        let index = rec.index(self.at);
        let valid = pages(inner.mapped_size);
        if index >= valid {
            // The filesystem has published a larger size that the transition has not yet
            // applied: the fault waits until it has.
            if index < pages(self.object.size.load(Ordering::Acquire)) {
                return End(FaultOutcome::Moving);
            }
            return End(FaultOutcome::Signal(SIGBUS));
        }
        (self.slot, self.index, self.resident) = (slot, index, None);
        if rec.parked.binary_search_by_key(&index, |(index, _)| *index).is_ok() {
            // The binding has its own copy, which reclaim does not take.
            return Resident;
        }
        if self.fill.is_some() && inner.absent(index) {
            return Absent;
        }
        if !inner.poisoned.contains(index) {
            if let Some(page) = inner.pages.get(index) {
                self.resident = Some(page.frame);
                return Resident;
            }
            if inner.holes.contains(index) {
                self.nodes_wanted = inner.pages.nodes_short(index);
                return Hole;
            }
        }
        // Unknown bytes, which this fault may not read: refused, and counted
        // when the page is absent.
        let _ = inner.fault_frame(index);
        End(FaultOutcome::Signal(SIGBUS))
    }

    /// Fault-around's window lies under the same last table.
    fn has_tables(&mut self) -> bool {
        self.pt.page_prepared(self.at)
    }

    fn has_blank(&self) -> bool {
        self.blank.page.is_some() && self.blank.nodes.len() >= self.nodes_wanted
    }

    fn leave_fill(&mut self, inner: &Self::Cache) -> FaultOutcome {
        let rec = &inner.bindings[self.slot];
        let cluster = fault_cluster(self.index, rec.pgoff, rec.pgoff + rec.pages, pages(inner.mapped_size));
        if let Some(fill) = self.fill.as_deref_mut() {
            *fill = Some(FaultFill { handle: self.object.clone(), index: self.index, cluster: Some(cluster) });
        }
        FaultOutcome::Resolved
    }

    fn hold(&mut self, _: &Self::Cache) {
        self.held = self.resident.and_then(|frame| CachePage::retain(frame).ok());
    }

    fn claim_hole(&mut self, _: &Self::Cache) -> bool {
        if self.hole.is_none() {
            let claimed = &self.object.map.state.hole_claimed;
            if claimed.swap(true, Ordering::Acquire) {
                return false;
            }
            self.hole = Some(HoleClaim(claimed));
        }
        true
    }

    fn take_tables(&mut self) -> bool {
        self.pt.prepare_user_range(self.at, self.at + PAGE_SIZE).is_ok()
    }

    fn take_blank(&mut self) -> bool {
        if self.blank.page.is_none() {
            self.blank.page = CachePage::allocate().ok();
        }
        let nodes = self.nodes_wanted.saturating_sub(self.blank.nodes.len());
        self.blank.page.is_some() && self.blank.nodes.fill_from(&mut CacheNodes, nodes).is_ok()
    }

    fn take_copy(&mut self) {
        self.spare = SpareFrame(super::anon_map::user_frame());
    }

    fn again(&self) -> FaultOutcome {
        FaultOutcome::Again
    }

    fn out_of_memory(&self) -> FaultOutcome {
        super::anon_map::out_of_memory()
    }
}

/// A frame taken for a private copy without the map lock
/// (`FileFrames::take_copy`), returned on drop unless a copy took it.
struct SpareFrame(Option<PhysFrame>);

impl Drop for SpareFrame {
    fn drop(&mut self) {
        if let Some(frame) = self.0.take() {
            let _ = super::frame_allocator::deallocate_leaf_frame(frame);
        }
    }
}

/// A fault on an absent page whose file page `index` is resident in the
/// cache at `frame` (`resolve_file_page`), under the page-table and map
/// locks, for `private_store::map_absent`.
struct FileFault<'a> {
    pt: &'a mut ProcessPageTable,
    inner: &'a mut MapInner,
    page: Page<Size4KiB>,
    index: u64,
    frame: PhysFrame,
    prot: Protection,
    shared: bool,
    store: bool,
    id: u64,
    address: u64,
    /// Fault-around's window (`neighbor_window`).
    window: (u64, u64),
    /// The binding maps file page `.1` at `.0`.
    binding_at: (u64, u64),
    spare: SpareFrame,
}

impl FileFault<'_> {
    fn exec(&self) -> bool {
        self.prot.contains(Protection::EXEC)
    }

    fn private_writable(&self) -> bool {
        !self.shared && self.prot.contains(Protection::WRITE)
    }
}

impl super::private_store::AbsentTable for FileFault<'_> {
    type Frame = PhysFrame;

    fn install_resident(&mut self) -> bool {
        if self.exec() {
            self.inner.make_executable(self.index);
        }
        if self.pt.map_page(self.page, self.frame, entry_flags(self.prot, self.shared)).is_err() {
            return false;
        }
        if self.private_writable() && self.store {
            // The store runs again on a read-only entry and copies.
            super::cow_stats::work_count(super::cow_stats::work::FILE_WRITE_ABSENT);
        }
        true
    }

    fn around(&mut self) {
        // A shared writable mapping maps a page writable only once a store
        // has dirtied it (9.5), so its neighbours are left to their own faults,
        // but for an entry that only reads.
        if self.shared && self.prot.contains(Protection::WRITE) {
            return;
        }
        let flags = entry_flags(self.prot, self.shared);
        let exec = self.exec();
        let (inner, pt) = (&mut *self.inner, &mut *self.pt);
        let around = map_around(inner, pt, self.id, self.address, self.window, self.binding_at, flags, exec);
        if self.private_writable() {
            for _ in 0..around {
                super::cow_stats::work_count(super::cow_stats::work::FILE_AROUND_COW);
            }
        }
    }

    fn copy_resident(&mut self) -> Option<PhysFrame> {
        let copy = self.spare.0.take()?;
        // SAFETY: HHDM aliases of the cache frame, which the map lock keeps
        // resident, and of a frame this fault took and no entry maps yet.
        unsafe { core::ptr::copy_nonoverlapping(frame_ptr(self.frame), frame_ptr(copy), PAGE_SIZE as usize) };
        // The copy's stores complete before the entry that publishes it, for
        // another thread of the space that reaches the page at once.
        #[cfg(target_arch = "aarch64")]
        // SAFETY: a barrier only.
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags))
        };
        if self.exec() {
            super::anon_map::sync_for_execution([copy]);
        }
        super::cow_stats::work_count(super::cow_stats::work::FILE_STORE_COPY);
        Some(copy)
    }

    fn install_copy(&mut self, copy: PhysFrame) -> bool {
        // An absent entry is replaced without break-before-make: no TLB
        // holds a translation for it.
        self.pt.map_page(self.page, copy, entry_flags(self.prot, true)).is_ok()
    }

    fn give_back(&mut self, copy: PhysFrame) {
        let _ = super::frame_allocator::deallocate_leaf_frame(copy);
    }
}

/// Resolve a user-address fault in a file mapping of `space`, whose mapping
/// lock the caller holds shared (`AddressSpace::fault_mapping`), taking its
/// page-table lock. No PROCESS_MANAGER: the signal of an access that cannot
/// complete is the caller's to raise. A fault that may park passes `fill`:
/// an absent page's fill is left there (`resolve_file_page`).
pub(crate) fn handle_fault(
    space: &crate::memory::address_space::AddressSpace,
    mapping: &crate::memory::address_space::Mapping,
    address: u64,
    access: Access,
    fill: Option<&mut Option<FaultFill>>,
) -> FaultOutcome {
    let mut tables = space.tables();
    let Some(table) = tables.table.as_deref_mut() else {
        return FaultOutcome::NotFile;
    };
    resolve_file_page(table, mapping.vmas.find(address), address, access, fill)
}

