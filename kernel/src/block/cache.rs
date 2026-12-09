//! Shared block cache ordering core (breenfs design section 1.2).
//!
//! Admission is FIFO per BlockDevice::identity. A flush takes a place in that
//! queue before waiting for earlier I/O, so later writes cannot pass it while
//! it drains or while the device flush is open. Device calls and sleeping are
//! outside the state lock. Reads use the same queue to keep cached copies coherent.
//!
//! The kernel wait provider and system-wide instance live in cache_kernel.rs.

use crate::block::{BlockDevice, BlockError};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::{Bound, Deref};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use spin::Mutex;

/// A generation-based sleep/wake interface, supplied by the caller.
///
/// `wait(observed)` must return immediately if a wake happened after `observed`
/// was sampled. Otherwise it sleeps until a wake (spurious wakes are allowed).
/// This closes the predicate-check-to-sleep race without holding the cache lock.
/// The kernel provider sleeps BlockedOnIO and returns with scheduler guards
/// released; neither a device call nor this trait runs under the cache lock.
pub trait Wait: Send + Sync {
    fn generation(&self) -> u64;
    fn wait(&self, observed: u64);
    fn wake_all(&self);

    /// One bounded wait for already-issued I/O. Providers without a timed
    /// wait can decline it; publication has a path that needs no cache space.
    fn wait_for_pressure(&self, _observed: u64) -> PressureWait {
        PressureWait::Unavailable
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureWait {
    Progress,
    TimedOut,
    Unavailable,
}

/// WriteThrough writes synchronously; Hold retains bytes until explicit submit.
#[derive(Clone)]
pub enum WriteGroup {
    WriteThrough,
    Hold(Arc<HoldGroup>),
    Refused,
}

/// A device-bound transaction owner. The callback asks its commit worker to run;
/// it runs outside cache locks and device admission and may reenter the cache.
pub struct HoldGroup {
    device: usize,
    request_commit: Arc<dyn Fn() + Send + Sync>,
    requested: AtomicBool,
    ready_device: Option<Arc<dyn BlockDevice>>,
    // Serialized by this device's cache admission. The publisher consumes
    // errors from writes that another publisher completed on its behalf.
    assisted_error: Mutex<Option<BlockError>>,
    // The chain of this group's Dirty entries (DEV-297(6)): a commit visits
    // these, not the device's whole cache. Locked only inside the state lock.
    staged: Mutex<Staged>,
}

/// The head and length of a group's staged chain. Each Dirty(group) entry is
/// on it exactly once, linked through `BufferState::Dirty::staged_next`, as
/// clean entries are linked through their LRU keys. stage links an entry
/// when it creates the key's Dirty(group) state, and a replacement keeps the
/// link. Submission, the only path that takes an entry out of Dirty(group),
/// unlinks the whole chain; linking and unlinking make no allocation.
#[derive(Default)]
struct Staged {
    head: Option<u64>,
    len: usize,
}

impl WriteGroup {
    pub fn hold(device: &dyn BlockDevice, request_commit: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::try_hold(device.identity(), request_commit, None).unwrap_or(Self::Refused)
    }

    fn try_hold(
        device: usize,
        request_commit: Arc<dyn Fn() + Send + Sync>,
        ready_device: Option<Arc<dyn BlockDevice>>,
    ) -> Result<Self, BlockError> {
        Arc::try_new(HoldGroup {
            device,
            request_commit,
            requested: AtomicBool::new(false),
            ready_device,
            assisted_error: Mutex::new(None),
            staged: Mutex::new(Staged::default()),
        }).map(Self::Hold).map_err(|_| BlockError::IoError)
    }

    /// Stage frozen copy-on-write data that may be submitted by a peer.
    /// The owner still controls the durability barriers and publication.
    pub fn try_ready_hold(
        device: Arc<dyn BlockDevice>,
        request_commit: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, BlockError> {
        Self::try_hold(device.identity(), request_commit, Some(device))
    }

    /// A refused allocation yields `Refused`, which write and submit reject
    /// with an I/O error. BreenFS calls try_ready_hold before its freeze (E1-15).
    pub fn ready_hold(device: Arc<dyn BlockDevice>, request_commit: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::try_ready_hold(device, request_commit).unwrap_or(Self::Refused)
    }
}

/// Observable state of the bytes at a device/block key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferStatus {
    Clean,
    Dirty,
    InFlight,
    Failed,
}

/// Completion of a submitted group. BlockDevice is synchronous, so submit drives
/// the device writes and returns a completed Batch. No flush is implied: the
/// owner waits on the batch, then calls flush for its durability boundary.
pub struct Batch {
    result: Result<(), BlockError>,
}

impl Batch {
    pub fn wait(&self) -> Result<(), BlockError> {
        self.result
    }
}

/// A count and its last change on this cache's shared sequence clock.
/// Device request counters advance on completion, including failed requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counter {
    pub count: u64,
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub hits: Counter,
    pub misses: Counter,
    pub device_reads: Counter,
    pub device_writes: Counter,
    pub pending_writes: Counter,
    pub flushes: Counter,
}

#[derive(Default)]
struct Queue {
    next: u64,
    completed: u64,
}

// The floor keeps a working metadata cache on a small machine.
const MIN_BYTES: usize = 4 * 1024 * 1024;
// The cache holds BreenFS nodes, the superblock rings, and ext2's blocks,
// file data included, because ext2 stays MappedOnly (docs/plans/e3-page-cache.md
// 6.5, 14 and Q3). BreenFS file data lives in the page cache, so a small
// share of RAM is enough; a tuning value.
const RAM_SHARE: usize = 32;
/// One entry's charge beside its bytes, from the index's real size: a whole
/// leaf of index slots (a lone entry can keep a leaf to itself), the leaf's
/// directory record, and the Arc that holds the Buffer. Detached pins keep
/// the charge until they drop.
pub const BUFFER_OVERHEAD: usize = CACHE_LEAF_ENTRIES * core::mem::size_of::<(Key, Entry)>()
    + core::mem::size_of::<CacheLeaf>()
    + core::mem::size_of::<Buffer>()
    + 2 * core::mem::size_of::<usize>();
/// The most bytes one coalesced device call carries (E24 ledger 368, #3040).
/// submit and read_blocks join LBA-contiguous blocks into runs of at most this
/// size; a driver may still split a run at its own transfer limit.
pub const RUN_BYTES: usize = 64 * 1024;
type Key = (usize, u64);

/// RAM/32 with a 4 MiB floor and no maximum (docs/plans/e3-page-cache.md 14).
pub fn bound_for_memory(memory: usize) -> usize {
    (memory / RAM_SHARE).max(MIN_BYTES)
}

/// Frame-backed storage (docs/plans/e3-page-cache.md 14): a block of 2^order
/// frames of the reclaimable class. In the kernel it comes from the frame
/// allocator and is reached through the direct map; a host fixture stands
/// it in with a page-aligned allocation of the same size. A new block's
/// bytes are uninitialized, so it is filled through its raw pointer, and its
/// slices cover only the `len` bytes it was filled with.
pub(crate) mod frames {
    pub const FRAME: usize = 4096;

    /// The order of the smallest block of frames that holds `len` bytes.
    pub fn order(len: usize) -> u8 {
        len.div_ceil(FRAME).max(1).next_power_of_two().trailing_zeros() as u8
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    pub struct Block {
        lease: Option<crate::memory::frame_meta::BlockLease>,
        bytes: *mut u8,
        len: usize,
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    impl Block {
        fn try_new(order: u8) -> Option<Self> {
            Self::try_new_in(order, crate::memory::kmem::Ctx::Normal)
        }

        #[track_caller]
        fn try_new_in(order: u8, ctx: crate::memory::kmem::Ctx) -> Option<Self> {
            use crate::memory::{frame_allocator, zone::Want};
            let lease = frame_allocator::alloc_pages(order, Want::Any, ctx).ok()?;
            let at = crate::memory::physical_memory_offset().as_u64() + lease.pfn() * FRAME as u64;
            Some(Self { lease: Some(lease), bytes: at as *mut u8, len: 0 })
        }

        /// Try a direct-map copy without reclaim before the caller falls back
        /// to its usual allocation. The caller picks sizes that use the whole block.
        #[track_caller]
        pub(crate) fn try_copy_no_reclaim(from: &[u8]) -> Option<Self> {
            Self::try_new_in(order(from.len()), crate::memory::kmem::Ctx::NoReclaim)
                .map(|block| block.initialize(from))
        }

        /// A direct-map block without reclaim, as `try_copy_no_reclaim`,
        /// whose `len` bytes `fill` writes in place: the caller's one copy
        /// of its source. `fill` returns the bytes it initialized; when they
        /// are not the `len` bytes it was given, the block is cleared to 0,
        /// so a byte nobody wrote cannot be read through it.
        #[track_caller]
        pub(crate) fn try_fill_no_reclaim(
            len: usize,
            fill: impl for<'x> FnOnce(&'x mut [core::mem::MaybeUninit<u8>]) -> &'x mut [u8],
        ) -> Option<Self> {
            let mut block = Self::try_new_in(order(len), crate::memory::kmem::Ctx::NoReclaim)?;
            // SAFETY: the new block owns at least `len` bytes at `bytes`, which
            // no other reference reaches; MaybeUninit admits their contents.
            let back = fill(unsafe { core::slice::from_raw_parts_mut(block.bytes.cast(), len) });
            if !core::ptr::eq(back.as_ptr(), block.bytes) || back.len() != len {
                // SAFETY: as above; this initializes the `len` bytes.
                unsafe { core::ptr::write_bytes(block.bytes, 0, len) };
            }
            block.len = len;
            Some(block)
        }

        /// The frames the block holds, which its drop returns.
        pub fn frames(&self) -> usize {
            1 << self.lease.as_ref().map_or(0, |lease| lease.order())
        }

        /// The block's first frame, which names its zone.
        pub fn pfn(&self) -> u64 {
            self.lease.as_ref().map_or(0, |lease| lease.pfn())
        }
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    impl Drop for Block {
        fn drop(&mut self) {
            if let Some(lease) = self.lease.take() {
                // A refused return leaks the block, and return_block counts it.
                let _ = crate::memory::frame_allocator::return_block(lease);
            }
        }
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    pub struct Block {
        layout: core::alloc::Layout,
        bytes: *mut u8,
        len: usize,
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    impl Block {
        fn try_new(order: u8) -> Option<Self> {
            let layout = core::alloc::Layout::from_size_align(FRAME << order, FRAME).ok()?;
            // SAFETY: the layout has a nonzero size.
            let bytes = unsafe { alloc::alloc::alloc(layout) };
            (!bytes.is_null()).then_some(Self { layout, bytes, len: 0 })
        }

        /// The frames the block stands in for, which its drop returns.
        pub fn frames(&self) -> usize {
            self.layout.size() / FRAME
        }

        /// The frame number its address stands for.
        pub fn pfn(&self) -> u64 {
            self.bytes as u64 / FRAME as u64
        }
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    impl Drop for Block {
        fn drop(&mut self) {
            // SAFETY: allocated with this layout in try_new.
            unsafe { alloc::alloc::dealloc(self.bytes, self.layout) };
        }
    }

    impl Block {
        /// The smallest block that holds `from`, holding a copy of it.
        pub fn try_copy(from: &[u8]) -> Option<Self> {
            Self::try_new(order(from.len())).map(|block| block.initialize(from))
        }

        fn initialize(mut self, from: &[u8]) -> Self {
            debug_assert!(from.len() <= self.frames() * FRAME);
            // SAFETY: the new block owns at least `from.len()` bytes at
            // `bytes`, which no reference reaches and `from` cannot overlap.
            unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), self.bytes, from.len()) };
            self.len = from.len();
            self
        }

        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: the block owns its first `len` bytes until it drops,
            // and try_copy or try_fill_no_reclaim wrote them.
            unsafe { core::slice::from_raw_parts(self.bytes, self.len) }
        }

        pub fn as_mut_slice(&mut self) -> &mut [u8] {
            // SAFETY: as as_slice, and `&mut self` makes this the only view.
            unsafe { core::slice::from_raw_parts_mut(self.bytes, self.len) }
        }
    }

    // SAFETY: a block is plain memory owned by one Buffer; shared access is
    // read-only, and writes need `&mut`.
    unsafe impl Send for Block {}
    unsafe impl Sync for Block {}
}

/// A buffer's bytes: frames for a block of a frame or more (a 16 KiB BreenFS
/// node is an order-2 block, a 4 KiB ext2 block one frame), and a slab object
/// for a smaller one, such as the 512-byte sectors a commit stages, which a
/// frame would hold eight times over.
enum Storage {
    Frames(frames::Block),
    Heap(Vec<u8>),
}

impl Storage {
    /// The bytes a buffer of `len` bytes takes from memory.
    fn charged(len: usize) -> usize {
        if len >= frames::FRAME {
            frames::FRAME << frames::order(len)
        } else {
            len
        }
    }

    fn try_copy(bytes: &[u8]) -> Result<Self, BlockError> {
        if bytes.len() >= frames::FRAME {
            frames::Block::try_copy(bytes).map(Self::Frames).ok_or(BlockError::OutOfMemory)
        } else {
            let mut copy = Vec::new();
            copy.try_reserve_exact(bytes.len()).map_err(|_| BlockError::OutOfMemory)?;
            copy.extend_from_slice(bytes);
            Ok(Self::Heap(copy))
        }
    }

    /// The frames dropping this storage returns: a slab object's bytes go
    /// back to the slab, which gives whole frames back on its own (E1 7.2).
    fn frames(&self) -> usize {
        match self {
            Self::Frames(block) => block.frames(),
            Self::Heap(_) => 0,
        }
    }

    /// The first frame of frame-backed storage, which names its zone.
    fn pfn(&self) -> Option<u64> {
        match self {
            Self::Frames(block) => Some(block.pfn()),
            Self::Heap(_) => None,
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Frames(block) => block.as_slice(),
            Self::Heap(bytes) => bytes,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Self::Frames(block) => block.as_mut_slice(),
            Self::Heap(bytes) => bytes,
        }
    }
}

#[derive(Clone)]
enum Resident {
    Shared(Arc<AtomicUsize>),
    Static(&'static AtomicUsize),
}

impl Deref for Resident {
    type Target = AtomicUsize;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Shared(counter) => counter,
            Self::Static(counter) => counter,
        }
    }
}

// The charge outlives the cache key when a caller retains a pinned snapshot.
struct Charge {
    resident: Resident,
    size: usize,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.resident.fetch_sub(self.size, Ordering::Relaxed);
    }
}

/// An immutable buffer snapshot. Holding its Arc pins the bytes against eviction.
pub struct Buffer {
    bytes: Storage,
    len: usize,
    // Held, not read: its drop returns the buffer's charge, also after a
    // write has detached the snapshot from its key.
    _charge: Charge,
}

impl Deref for Buffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes.as_slice()[..self.len]
    }
}

impl Buffer {
    fn try_snapshot(bytes: &[u8], charge: Charge) -> Result<Arc<Self>, BlockError> {
        let copy = Storage::try_copy(bytes)?;
        Arc::try_new(Self { bytes: copy, len: bytes.len(), _charge: charge }).map_err(|_| BlockError::OutOfMemory)
    }
}

enum BufferState {
    Clean {
        buffer: Arc<Buffer>,
        older: Option<Key>,
        newer: Option<Key>,
    },
    Dirty {
        buffer: Arc<Buffer>,
        group: Arc<HoldGroup>,
        // The next block on the group's staged chain (`Staged`).
        staged_next: Option<u64>,
    },
    InFlight,
    Failed,
}

struct Entry {
    status: BufferState,
    generation: u64,
    waiters: usize,
}

// The device admission table has one entry per device, independent of the
// number of cached sectors.
struct Index<K, V>(Vec<(K, V)>);

impl<K: Ord, V> Index<K, V> {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn get(&self, key: &K) -> Option<&V> {
        let index = self.0.binary_search_by(|(k, _)| k.cmp(key)).ok()?;
        Some(&self.0[index].1)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let index = self.0.binary_search_by(|(k, _)| k.cmp(key)).ok()?;
        Some(&mut self.0[index].1)
    }

    fn reserve_entry(&mut self) -> Result<(), BlockError> {
        self.0.try_reserve(1).map_err(|_| BlockError::OutOfMemory)
    }

    fn insert_reserved(&mut self, key: K, value: V) {
        assert!(self.0.len() < self.0.capacity(), "reserved cache index slot");
        let index = self.0.binary_search_by(|(k, _)| k.cmp(&key))
            .expect_err("new cache key");
        self.0.insert(index, (key, value));
    }
}

// Keep the entries sorted in small, nonempty leaves. Adding or losing a leaf
// moves only directory records outside that leaf, and end churn uses the ends
// of the deque. An eight-entry leaf fits in one slab object.
const CACHE_LEAF_ENTRIES: usize = 8;
// Leave insertion slack so a discard followed by an insert cannot immediately
// split the merged leaf.
const CACHE_LEAF_MERGE_LIMIT: usize = CACHE_LEAF_ENTRIES - 2;
type CacheLeaf = Vec<(Key, Entry)>;

struct BufferIndex {
    leaves: VecDeque<CacheLeaf>,
}

impl BufferIndex {
    fn new() -> Self {
        Self { leaves: VecDeque::new() }
    }

    /// The entries in the index, clean, dirty and in flight.
    fn len(&self) -> usize {
        self.leaves.iter().map(|leaf| leaf.len()).sum()
    }

    fn lower_bound(&self, bound: Bound<Key>) -> (usize, usize) {
        let before = |key| match bound {
            Bound::Included(start) => key < start,
            Bound::Excluded(start) => key <= start,
            Bound::Unbounded => false,
        };
        let page = self.leaves.partition_point(|leaf| before(leaf.last().unwrap().0));
        let slot = self.leaves.get(page)
            .map_or(0, |leaf| leaf.partition_point(|(key, _)| before(*key)));
        (page, slot)
    }

    fn locate(&self, key: &Key) -> Option<(usize, usize)> {
        let (page, slot) = self.lower_bound(Bound::Included(*key));
        (self.leaves.get(page)?[slot].0 == *key).then_some((page, slot))
    }

    fn get(&self, key: &Key) -> Option<&Entry> {
        let (page, slot) = self.locate(key)?;
        Some(&self.leaves[page][slot].1)
    }

    fn get_mut(&mut self, key: &Key) -> Option<&mut Entry> {
        let (page, slot) = self.locate(key)?;
        Some(&mut self.leaves[page][slot].1)
    }

    fn remove(&mut self, key: &Key) -> Option<Entry> {
        let (page, slot) = self.locate(key)?;
        let leaf = &mut self.leaves[page];
        #[cfg(test)]
        measurement::move_entries(leaf.len() - slot - 1);
        let (_, entry) = leaf.remove(slot);
        if leaf.is_empty() {
            self.remove_leaf(page);
        } else if leaf.len() <= CACHE_LEAF_MERGE_LIMIT / 2 {
            let len = leaf.len();
            if page > 0 && self.leaves[page - 1].len() + len <= CACHE_LEAF_MERGE_LIMIT {
                self.merge_leaves(page - 1);
            } else if self.leaves.get(page + 1)
                .is_some_and(|right| len + right.len() <= CACHE_LEAF_MERGE_LIMIT)
            {
                self.merge_leaves(page);
            }
        }
        Some(entry)
    }

    fn remove_leaf(&mut self, page: usize) -> CacheLeaf {
        #[cfg(test)]
        measurement::move_leaves(usize::min(page, self.leaves.len() - page - 1));
        self.leaves.remove(page).expect("present cache leaf")
    }

    fn merge_leaves(&mut self, left: usize) {
        let mut right = self.remove_leaf(left + 1);
        #[cfg(test)]
        measurement::move_entries(right.len());
        self.leaves[left].append(&mut right);
    }

    fn reserve_leaf(&mut self) -> Result<CacheLeaf, BlockError> {
        self.leaves.try_reserve(1).map_err(|_| BlockError::OutOfMemory)?;
        let mut leaf = Vec::new();
        leaf.try_reserve_exact(CACHE_LEAF_ENTRIES).map_err(|_| BlockError::OutOfMemory)?;
        Ok(leaf)
    }

    fn try_insert(&mut self, key: Key, entry: Entry) -> Result<Option<Entry>, BlockError> {
        let (mut page, mut slot) = self.lower_bound(Bound::Included(key));
        if page == self.leaves.len() {
            if let Some(leaf) = self.leaves.back_mut().filter(|leaf| leaf.len() < CACHE_LEAF_ENTRIES) {
                leaf.push((key, entry));
            } else {
                let mut leaf = self.reserve_leaf()?;
                leaf.push((key, entry));
                self.leaves.push_back(leaf);
            }
            return Ok(None);
        }

        if self.leaves[page][slot].0 == key {
            return Ok(Some(core::mem::replace(&mut self.leaves[page][slot].1, entry)));
        }
        // A key between leaves can use the preceding leaf's tail.
        if slot == 0 && page > 0 && self.leaves[page - 1].len() < CACHE_LEAF_ENTRIES {
            self.leaves[page - 1].push((key, entry));
            return Ok(None);
        }
        if self.leaves[page].len() == CACHE_LEAF_ENTRIES {
            let split = CACHE_LEAF_ENTRIES / 2;
            let mut right = self.reserve_leaf()?;
            #[cfg(test)]
            measurement::move_entries(CACHE_LEAF_ENTRIES - split);
            right.extend(self.leaves[page].drain(split..));
            #[cfg(test)]
            measurement::move_leaves(usize::min(page + 1, self.leaves.len() - page - 1));
            self.leaves.insert(page + 1, right);
            if slot >= split {
                page += 1;
                slot -= split;
            }
        }
        let leaf = &mut self.leaves[page];
        #[cfg(test)]
        measurement::move_entries(leaf.len() - slot);
        leaf.insert(slot, (key, entry));
        Ok(None)
    }

    fn range(&self, start: Bound<Key>) -> impl Iterator<Item = &(Key, Entry)> {
        let (page, slot) = self.lower_bound(start);
        self.leaves.range(page..).flatten().skip(slot)
    }
}

struct State {
    buffers: BufferIndex,
    next_generation: u64,
    oldest: Option<Key>,
    newest: Option<Key>,
    devices: Index<usize, Queue>,
    sequence: u64,
    counters: Counters,
}

impl State {
    fn remove(&mut self, key: Key) {
        let removed = self.buffers.remove(&key);
        self.unlink_removed(removed);
    }

    fn insert(&mut self, key: Key, status: BufferState) -> Result<(), BlockError> {
        let generation = self.next_generation.checked_add(1).expect("cache generation exhausted");
        let replaced = self.buffers.try_insert(key, Entry { status, generation, waiters: 0 })?;
        self.next_generation = generation;
        self.unlink_removed(replaced);
        Ok(())
    }

    fn unlink_removed(&mut self, entry: Option<Entry>) {
        if let Some(Entry {
            status: BufferState::Clean { older, newer, .. },
            ..
        }) = entry
        {
            self.unlink(older, newer);
        }
    }

    fn unlink(&mut self, older: Option<Key>, newer: Option<Key>) {
        if let Some(key) = older {
            let BufferState::Clean { newer: link, .. } = &mut self.buffers.get_mut(&key).unwrap().status
                else { unreachable!("LRU links only clean entries") };
            *link = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(key) = newer {
            let BufferState::Clean { older: link, .. } = &mut self.buffers.get_mut(&key).unwrap().status
                else { unreachable!("LRU links only clean entries") };
            *link = older;
        } else {
            self.newest = older;
        }
    }

    fn link_newest(&mut self, key: Key) {
        let BufferState::Clean { older, newer, .. } = &mut self.buffers.get_mut(&key).unwrap().status
            else { unreachable!("LRU links only clean entries") };
        *older = self.newest;
        *newer = None;
        if let Some(previous) = self.newest.replace(key) {
            let BufferState::Clean { newer, .. } = &mut self.buffers.get_mut(&previous).unwrap().status
                else { unreachable!("LRU links only clean entries") };
            *newer = Some(key);
        } else {
            self.oldest = Some(key);
        }
    }

    fn touch(&mut self, key: Key) {
        if self.newest == Some(key) {
            return;
        }
        if let Some(&Entry {
            status: BufferState::Clean { older, newer, .. },
            ..
        }) = self.buffers.get(&key)
        {
            self.unlink(older, newer);
            self.link_newest(key);
        }
    }

    fn publish_clean(&mut self, key: Key, buffer: Arc<Buffer>) {
        self.buffers.get_mut(&key).expect("admitted cache request").status =
            BufferState::Clean { buffer, older: None, newer: None };
        self.link_newest(key);
    }

    fn staged_link(&mut self, key: Key) -> &mut Option<u64> {
        let BufferState::Dirty { staged_next, .. } =
            &mut self.buffers.get_mut(&key).expect("staged cache entry").status
            else { unreachable!("staged chains link only dirty entries") };
        staged_next
    }

    /// Take the head of `group`'s staged chain out of Dirty into InFlight and
    /// return its bytes. The caller holds `staged`, the group's chain.
    fn unstage(&mut self, staged: &mut Staged, group: &HoldGroup) -> Arc<Buffer> {
        #[cfg(test)] measurement::commit_visit();
        let block = staged.head.expect("staged chain head");
        let entry = self.buffers.get_mut(&(group.device, block)).expect("staged cache entry");
        let BufferState::Dirty { buffer, group: owner, staged_next } =
            core::mem::replace(&mut entry.status, BufferState::InFlight)
            else { unreachable!("staged chains link only dirty entries") };
        debug_assert!(core::ptr::eq(owner.as_ref(), group), "a staged chain links only its group's entries");
        staged.head = staged_next;
        staged.len -= 1;
        buffer
    }

    /// Sort a group's staged chain by block in place and return its new
    /// head: a bottom-up merge sort over the entries' own links, so it
    /// neither allocates nor recurses, and visits only the chain's entries.
    fn sort_staged(&mut self, device: usize, mut head: Option<u64>) -> Option<u64> {
        let mut width = 1usize;
        loop {
            let (mut left, mut tail, mut merges) = (head.take(), None, 0);
            while let Some(start) = left {
                merges += 1;
                // The left run is up to `width` entries from `start`; the
                // right run is up to `width` entries after it.
                let (mut right, mut left_len) = (Some(start), 0);
                while left_len < width {
                    left_len += 1;
                    right = *self.staged_link((device, right.expect("left run entry")));
                    if right.is_none() {
                        break;
                    }
                }
                let (mut left_at, mut right_len) = (Some(start), width);
                while left_len > 0 || (right_len > 0 && right.is_some()) {
                    let take_left = match (left_len, right_len, left_at, right) {
                        (0, ..) => false,
                        (_, 0, ..) | (_, _, _, None) => true,
                        (_, _, Some(l), Some(r)) => l < r,
                        (_, _, None, Some(_)) => unreachable!("left run shorter than its count"),
                    };
                    let block = if take_left {
                        let block = left_at.expect("left run entry");
                        left_at = *self.staged_link((device, block));
                        left_len -= 1;
                        block
                    } else {
                        let block = right.expect("right run entry");
                        right = *self.staged_link((device, block));
                        right_len -= 1;
                        block
                    };
                    match tail {
                        Some(last) => *self.staged_link((device, last)) = Some(block),
                        None => head = Some(block),
                    }
                    tail = Some(block);
                }
                left = right;
            }
            if let Some(last) = tail {
                *self.staged_link((device, last)) = None;
            }
            if merges <= 1 {
                return head;
            }
            width = width.saturating_mul(2);
        }
    }

    fn reserve_queue(&mut self, device: usize) -> Result<(), BlockError> {
        if self.devices.get(&device).is_none() {
            #[cfg(test)]
            if measurement::queue_refused() {
                return Err(BlockError::OutOfMemory);
            }
            self.devices.reserve_entry()?;
            self.devices.insert_reserved(device, Queue::default());
        }
        Ok(())
    }

    /// The next newer key, and for an unpinned entry with no waiter, the
    /// frames its removal returns.
    fn reclaimable(&self, key: Key) -> (Option<Key>, Option<usize>) {
        let Entry { status: BufferState::Clean { buffer, newer, .. }, waiters, .. } =
            self.buffers.get(&key).expect("LRU key")
        else {
            unreachable!("LRU links only clean entries");
        };
        let frames = (*waiters == 0 && Arc::strong_count(buffer) == 1)
            .then(|| buffer.bytes.frames());
        (*newer, frames)
    }

    fn reserve_charge(
        &mut self,
        size: usize,
        bound: usize,
        resident: &Resident,
    ) -> Option<Charge> {
        let size = Storage::charged(size).checked_add(BUFFER_OVERHEAD)?;
        if size > bound {
            return None;
        }
        while resident.load(Ordering::Relaxed) > bound - size {
            let mut victim = self.oldest?;
            loop {
                let (newer, frames) = self.reclaimable(victim);
                if frames.is_some() {
                    break;
                }
                victim = newer?;
            }
            self.remove(victim);
        }
        resident.fetch_add(size, Ordering::Relaxed);
        Some(Charge {
            resident: resident.clone(),
            size,
        })
    }

    /// Drop clean, unpinned entries from the LRU's cold end until the frames
    /// their storage holds reach `target_frames`, visiting at most
    /// `target_frames + SHRINK_BATCH` entries. Returns those frames: a
    /// slab-backed entry and each entry's index overhead return 0 frames
    /// here (#3392 review).
    fn shrink(&mut self, target_frames: usize) -> usize {
        let budget = target_frames.saturating_add(SHRINK_BATCH);
        let (mut freed, mut visits, mut next) = (0, 0, self.oldest);
        while freed < target_frames && visits < budget {
            let Some(key) = next else {
                break;
            };
            let (newer, frames) = self.reclaimable(key);
            next = newer;
            visits += 1;
            #[cfg(test)] measurement::shrink_visit();
            if let Some(frames) = frames {
                freed += frames;
                self.remove(key);
            }
        }
        freed
    }

    /// One batch of a waiting walk (`BufferCache::reclaim_for_allocation`):
    /// visit up to `budget` entries from the LRU's cold end, dropping each
    /// clean, unpinned, frame-backed entry with no waiter whose block
    /// `usable` accepts until `target_frames` are given back, and moving
    /// each other entry it visits to the newest end, so the walk's next
    /// batch meets entries it has not visited. Returns the frames given back
    /// and the entries visited.
    fn walk(&mut self, target_frames: usize, budget: usize, usable: &impl Fn(u64) -> bool) -> (usize, usize) {
        let (mut freed, mut visits) = (0, 0);
        while freed < target_frames && visits < budget {
            let Some(key) = self.oldest else {
                break;
            };
            visits += 1;
            let frames = self.reclaimable(key).1.filter(|_| {
                matches!(self.buffers.get(&key), Some(Entry { status: BufferState::Clean { buffer, .. }, .. })
                    if buffer.bytes.pfn().is_some_and(usable))
            });
            match frames {
                Some(frames) => {
                    freed += frames;
                    self.remove(key);
                }
                None => self.touch(key),
            }
        }
        (freed, visits)
    }

    /// Drop up to `limit` clean, unpinned entries with no waiter, by the
    /// shrinker's rule, walking the LRU from its cold end. Returns how many
    /// it dropped and whether it stopped at `limit` with entries left.
    fn release_clean(&mut self, limit: usize) -> (usize, bool) {
        let (mut released, mut next) = (0, self.oldest);
        while let Some(key) = next {
            if released == limit {
                return (released, true);
            }
            let (newer, frames) = self.reclaimable(key);
            next = newer;
            if frames.is_some() {
                self.remove(key);
                released += 1;
            }
        }
        // An empty directory can return its allocation without a realloc.
        if self.buffers.leaves.is_empty() {
            self.buffers.leaves = VecDeque::new();
        }
        (released, false)
    }
}

/// Entries a shrink may visit beyond its target, so a few pinned entries at
/// the cold end do not end it before it frees anything.
pub const SHRINK_BATCH: usize = 8;
/// Entries a waiting walk visits per hold of the state lock, so a walk of
/// a full cache does not keep interrupts masked for its whole length.
const WALK_BATCH: usize = 32;
/// What `BufferCache::release_clean` did: the entries it dropped, and the
/// entries left in the cache (in use, in flight or dirty) when it finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub released: usize,
    pub kept: usize,
}

/// Entries `release_clean` drops per hold of the state lock, so a release
/// of a full cache does not keep interrupts masked for its whole walk.
const RELEASE_BATCH: usize = 64;
/// The unit a shrinker counts in (E1 plan, 7.3).
const FRAME_BYTES: usize = 4096;

/// claim-lint:ok: Caller contract for cache identity and access, docs/fs/breenfs-design.md section 1.2.
/// One cache is shared by its device users; wrappers must preserve identity and
/// all their I/O must pass through it. Identities must remain stable and must not
/// be reused for another device during this cache's lifetime.
#[cfg(test)]
pub mod measurement {
    extern crate std;

    std::thread_local! {
        static INDEX_ENTRY_MOVES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        static INDEX_LEAF_MOVES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    pub fn index_entry_moves() -> usize {
        INDEX_ENTRY_MOVES.with(|count| count.get())
    }

    pub(super) fn move_entries(moved: usize) {
        INDEX_ENTRY_MOVES.with(|count| count.set(count.get() + moved));
    }

    /// Directory records shifted by deque edits, excluding capacity growth.
    pub fn index_leaf_moves() -> usize {
        INDEX_LEAF_MOVES.with(|count| count.get())
    }

    pub(super) fn move_leaves(moved: usize) {
        INDEX_LEAF_MOVES.with(|count| count.set(count.get() + moved));
    }
    std::thread_local! {
        static REFUSE_QUEUES: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        static QUEUE_REFUSALS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }
    /// While `on`, refuse this thread's allocations of a device's admission
    /// queue, as a heap that stays exhausted would (#3392 review).
    pub fn refuse_queues(on: bool) { REFUSE_QUEUES.with(|refuse| refuse.set(on)); }
    /// The admission-queue allocations this thread has refused.
    pub fn queue_refusals() -> usize { QUEUE_REFUSALS.with(|count| count.get()) }
    pub(super) fn queue_refused() -> bool {
        let refused = REFUSE_QUEUES.with(|refuse| refuse.get());
        if refused {
            QUEUE_REFUSALS.with(|count| count.set(count.get() + 1));
        }
        refused
    }
    std::thread_local! { static DISCARD: core::cell::Cell<u64> = const { core::cell::Cell::new(0) }; }
    pub fn discard_visits() -> u64 { DISCARD.with(|n| n.get()) }
    pub(super) fn discard_visit() { DISCARD.with(|n| n.set(n.get()+1)); }
    std::thread_local! { static SHRINK: core::cell::Cell<u64> = const { core::cell::Cell::new(0) }; }
    pub fn shrink_visits() -> u64 { SHRINK.with(|n| n.get()) }
    pub(super) fn shrink_visit() { SHRINK.with(|n| n.set(n.get()+1)); }
    std::thread_local! {
        static COMMITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static COMMIT_VISITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    }
    /// Group submissions this thread ran, and the index entries they visited.
    pub fn commits() -> u64 { COMMITS.with(|n| n.get()) }
    pub fn commit_visits() -> u64 { COMMIT_VISITS.with(|n| n.get()) }
    pub(super) fn commit() { COMMITS.with(|n| n.set(n.get()+1)); }
    pub(super) fn commit_visit() { COMMIT_VISITS.with(|n| n.set(n.get()+1)); }
}

pub struct BufferCache<W: Wait> {
    state: Mutex<State>,
    wait: W,
    bound: usize,
    resident: Resident,
}

impl<W: Wait> BufferCache<W> {
    pub fn new(wait: W) -> Self {
        Self::with_capacity(wait, bound_for_memory(0))
    }

    /// An independent cache for host fixtures and constrained owners.
    pub fn with_capacity(wait: W, bound: usize) -> Self {
        let resident =
            Arc::try_new(AtomicUsize::new(0)).expect("boot: independent block cache accounting");
        Self::with_resident(wait, bound, Resident::Shared(resident))
    }

    /// The system cache and its snapshots can share a kernel-lifetime counter.
    pub fn with_static_resident(wait: W, bound: usize, resident: &'static AtomicUsize) -> Self {
        Self::with_resident(wait, bound, Resident::Static(resident))
    }

    fn with_resident(wait: W, bound: usize, resident: Resident) -> Self {
        Self {
            state: Mutex::new(State {
                buffers: BufferIndex::new(),
                next_generation: 0,
                oldest: None,
                newest: None,
                devices: Index::new(),
                sequence: 0,
                counters: Counters::default(),
            }),
            wait,
            bound,
            resident,
        }
    }

    /// Charged budget: each buffer's storage (whole frames from a frame up)
    /// and its index overhead, including in-flight reservations and snapshots
    /// detached by writes.
    pub fn resident_bytes(&self) -> usize {
        self.resident.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn index_leaf_occupancy(&self) -> [usize; CACHE_LEAF_ENTRIES] {
        self.with(|state| {
            let mut occupancy = [0; CACHE_LEAF_ENTRIES];
            for leaf in &state.buffers.leaves {
                occupancy[leaf.len() - 1] += 1;
            }
            occupancy
        })
    }

    /// Pin a resident snapshot without issuing I/O. Clean bytes get an LRU
    /// access. A later write may replace the key but cannot mutate this snapshot.
    pub fn pin(&self, device: &dyn BlockDevice, block: u64) -> Option<Arc<Buffer>> {
        self.with(|state| {
            state.touch((device.identity(), block));
            match state.buffers.get(&(device.identity(), block)) {
                Some(Entry {
                    status: BufferState::Clean { buffer, .. } | BufferState::Dirty { buffer, .. },
                    ..
                }) => Some(buffer.clone()),
                _ => None,
            }
        })
    }

    /// Count one block the caller read from `device` itself, outside device
    /// admission, and keep it as a clean copy when the key has no entry and
    /// the cache has room. A no-wait pass's fetch (E2 design 7.2) does this:
    /// its reader holds a generation pin, so no write can reach the block,
    /// and a reader queued at admission must not wait behind it.
    pub fn adopt_clean(&self, device: &dyn BlockDevice, block: u64, bytes: &[u8]) {
        self.count(|c| &mut c.misses);
        self.count(|c| &mut c.device_reads);
        let key = (device.identity(), block);
        let charge = self.with(|state| {
            if state.buffers.get(&key).is_some() {
                return None;
            }
            state.reserve_charge(bytes.len(), self.bound, &self.resident)
        });
        let Some(charge) = charge else { return };
        let Ok(buffer) = Buffer::try_snapshot(bytes, charge) else { return };
        self.with(|state| {
            if state.buffers.get(&key).is_some() || state.insert(key, BufferState::InFlight).is_err() {
                return;
            }
            state.publish_clean(key, buffer);
        });
    }

    pub fn status(&self, device: &dyn BlockDevice, block: u64) -> Option<BufferStatus> {
        self.with(|state| {
            state
                .buffers
                .get(&(device.identity(), block))
                .map(|entry| match entry.status {
                    BufferState::Clean { .. } => BufferStatus::Clean,
                    BufferState::Dirty { .. } => BufferStatus::Dirty,
                    BufferState::InFlight => BufferStatus::InFlight,
                    BufferState::Failed => BufferStatus::Failed,
                })
        })
    }

    fn request_commits(&self) {
        use core::ops::Bound::{Excluded, Unbounded};
        let mut start = Unbounded;
        while let Some((key, holder)) = self.with(|state| {
            state.buffers.range(start).find_map(|&(key, ref entry)| {
                if let BufferState::Dirty { group, .. } = &entry.status {
                    if !group.requested.swap(true, Ordering::Relaxed) {
                        return Some((key, group.clone()));
                    }
                }
                None
            })
        }) {
            start = Excluded(key);
            (holder.request_commit)();
        }
    }

    // claim-lint:ok: kernel/src/block/cache.rs enter waits after with returns; read/write/flush call the driver outside with.
    // The state lock is short and never held over I/O or a sleep. Masking
    // interrupts prevents a preempting local thread spinning on its owner.
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        crate::arch_without_interrupts(|| f(&mut self.state.lock()))
    }

    /// Allocate `device`'s admission queue when it lacks one. A queue is
    /// kept for the cache's lifetime, so once this succeeds, admissions for
    /// `device` do not allocate. A caller that cannot stop cleanly once its
    /// I/O starts, such as a BreenFS publication, reserves it first and takes
    /// a refusal as OutOfMemory before it changes its state (#3392 review).
    pub fn reserve_admission(&self, device: &dyn BlockDevice) -> Result<(), BlockError> {
        self.with(|state| state.reserve_queue(device.identity()))
    }

    fn enter(&self, device: usize) -> Result<Admission<'_, W>, BlockError> {
        let ticket = self.with(|state| {
            state.reserve_queue(device)?;
            let queue = state.devices.get_mut(&device).unwrap();
            let ticket = queue.next;
            queue.next = queue
                .next
                .checked_add(1)
                .expect("block cache ticket exhausted");
            Ok::<_, BlockError>(ticket)
        })?;
        loop {
            let observed = self.wait.generation();
            if self.with(|state| state.devices.get(&device).unwrap().completed == ticket) {
                return Ok(Admission {
                    cache: self,
                    device,
                });
            }
            self.wait.wait(observed);
        }
    }

    fn count(&self, select: impl FnOnce(&mut Counters) -> &mut Counter) {
        self.count_by(1, select);
    }

    fn count_by(&self, n: usize, select: impl FnOnce(&mut Counters) -> &mut Counter) {
        if n == 0 {
            return;
        }
        self.with(|state| {
            state.sequence = state
                .sequence
                .checked_add(1)
                .expect("block cache sequence exhausted");
            let counter = select(&mut state.counters);
            counter.count += n as u64;
            counter.sequence = state.sequence;
        });
    }

    /// Native blocks in one device call: RUN_BYTES, and at least one block.
    fn run_limit(size: usize) -> usize {
        RUN_BYTES.checked_div(size).unwrap_or(1).max(1)
    }

    /// One device request for `count` consecutive blocks. A single block keeps
    /// the backend's write_block path; device_writes counts requests.
    fn device_write(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        count: usize,
        bytes: &[u8],
    ) -> Result<(), BlockError> {
        self.count(|c| &mut c.pending_writes);
        let result = if count == 1 {
            device.write_block(start, bytes)
        } else {
            device.write_blocks(start, count, bytes)
        };
        self.device_done();
        result
    }

    /// A device write counted pending has ended.
    fn device_done(&self) {
        self.with(|state| {
            state.sequence = state
                .sequence
                .checked_add(1)
                .expect("block cache sequence exhausted");
            state.counters.device_writes.count += 1;
            state.counters.device_writes.sequence = state.sequence;
            state.counters.pending_writes.count -= 1;
            state.counters.pending_writes.sequence = state.sequence;
        });
    }

    fn size(device: &dyn BlockDevice, block: u64, len: usize) -> Result<usize, BlockError> {
        if block >= device.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }
        let size = device.block_size();
        if size == 0 || len < size {
            return Err(BlockError::IoError);
        }
        Ok(size)
    }

    fn begin(&self, key: Key, size: usize) -> Result<Option<Charge>, BlockError> {
        self.with(|state| {
            state.remove(key);
            let Some(charge) = state.reserve_charge(size, self.bound, &self.resident) else {
                return Ok(None);
            };
            state.insert(key, BufferState::InFlight)?;
            Ok(Some(charge))
        })
    }

    // Admission still serializes the device when the cache budget prevents
    // retaining a copy. A reserved entry becomes visible only with a snapshot.
    fn finish(
        &self,
        key: Key,
        bytes: &[u8],
        charge: Option<Charge>,
        result: Result<(), BlockError>,
    ) -> Result<(), BlockError> {
        // No reservation means uncached I/O: do not allocate an index entry or
        // a snapshot. Device admission still serializes the operation.
        let Some(charge) = charge else { return result };
        let buffer = result.and_then(|()| Buffer::try_snapshot(bytes, charge));
        self.with(|state| {
            match buffer {
                Ok(buffer) => {
                    state.publish_clean(key, buffer);
                    Ok(())
                }
                Err(error) => {
                    state.remove(key);
                    Err(error)
                }
            }
        })
    }

    /// Read a native device block, or its clean copy.
    pub fn read(
        &self,
        device: &dyn BlockDevice,
        block: u64,
        bytes: &mut [u8],
    ) -> Result<(), BlockError> {
        self.read_verified(device, block, bytes, |_| true)
    }

    /// Read `count` consecutive native blocks under one admission. Resident
    /// Clean and Dirty copies are served from memory; each LBA-contiguous run
    /// of misses, up to RUN_BYTES, is one device call (E24 ledger 368, #3040).
    /// A failed run leaves its blocks unpublished and ends the read with the
    /// device's error, as a failed single-block miss does. A Failed write
    /// buffer returns IoError without device I/O, as in read_verified.
    pub fn read_blocks(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        count: usize,
        bytes: &mut [u8],
    ) -> Result<(), BlockError> {
        let size = device.block_size();
        let total = count.checked_mul(size).ok_or(BlockError::IoError)?;
        if size == 0 || bytes.len() < total {
            return Err(BlockError::IoError);
        }
        if start
            .checked_add(count as u64)
            .is_none_or(|end| end > device.num_blocks())
        {
            return Err(BlockError::OutOfBounds);
        }
        let identity = device.identity();
        let limit = Self::run_limit(size);
        let admission = self.enter(identity)?;
        let mut pressure = false;
        let mut result = Ok(());
        let mut i = 0;
        while i < count {
            // Copy the resident prefix, then measure the miss run behind it.
            let scan = self.with(|state| {
                let mut hits = 0;
                while i + hits < count {
                    let key = (identity, start + (i + hits) as u64);
                    state.touch(key);
                    match state.buffers.get(&key).map(|entry| &entry.status) {
                        Some(BufferState::Clean { buffer, .. } | BufferState::Dirty { buffer, .. }) => {
                            bytes[(i + hits) * size..][..size].copy_from_slice(buffer);
                            hits += 1;
                        }
                        Some(BufferState::Failed) => return Err(BlockError::IoError),
                        _ => break,
                    }
                }
                let first = i + hits;
                let mut misses = 0;
                while first + misses < count
                    && misses < limit
                    && !matches!(
                        state
                            .buffers
                            .get(&(identity, start + (first + misses) as u64))
                            .map(|entry| &entry.status),
                        Some(
                            BufferState::Clean { .. }
                                | BufferState::Dirty { .. }
                                | BufferState::Failed
                        )
                    )
                {
                    misses += 1;
                }
                Ok((hits, misses))
            });
            let (hits, misses) = match scan {
                Ok(scan) => scan,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            self.count_by(hits, |c| &mut c.hits);
            i += hits;
            if misses == 0 {
                continue;
            }
            self.count_by(misses, |c| &mut c.misses);
            let block = start + i as u64;
            let run = &mut bytes[i * size..(i + misses) * size];
            let read = if misses == 1 {
                device.read_block(block, run)
            } else {
                device.read_blocks(block, misses, run)
            };
            self.count(|c| &mut c.device_reads);
            if let Err(error) = read {
                result = Err(error);
                break;
            }
            for k in 0..misses {
                let key = (identity, block + k as u64);
                // Clean copies are optional for a completed run. Device
                // errors have already been returned above.
                let charge = self.begin(key, size).unwrap_or(None);
                pressure |= charge.is_none();
                let _ = self.finish(key, &bytes[(i + k) * size..][..size], charge, Ok(()));
            }
            i += misses;
        }
        drop(admission);
        if pressure {
            self.request_commits();
        }
        result
    }

    /// Verify the owner's native-block bytes on a miss before publishing Clean.
    /// The callback runs outside the state lock. Owners sharing an identity must
    /// agree on verification; hits reuse the previously accepted copy.
    pub fn read_verified(
        &self,
        device: &dyn BlockDevice,
        block: u64,
        bytes: &mut [u8],
        verify: impl FnOnce(&[u8]) -> bool,
    ) -> Result<(), BlockError> {
        self.read_block(device, block, bytes, true, verify)
    }

    /// Preserve device admission and resident hits without allocating a
    /// snapshot. Ext2 uses this for the sector merge after write preparation.
    pub fn read_for_update(
        &self,
        device: &dyn BlockDevice,
        block: u64,
        bytes: &mut [u8],
    ) -> Result<(), BlockError> {
        self.read_block(device, block, bytes, false, |_| true)
    }

    fn read_block(
        &self,
        device: &dyn BlockDevice,
        block: u64,
        bytes: &mut [u8],
        retain: bool,
        verify: impl FnOnce(&[u8]) -> bool,
    ) -> Result<(), BlockError> {
        let size = Self::size(device, block, bytes.len())?;
        let key = (device.identity(), block);
        // Pin this key while queued, including the InFlight -> Clean handoff.
        // The generation prevents a write ahead of us from transferring that pin
        // onto replacement bytes. Device admission still defines read/write order.
        let generation = self.with(|state| {
            state.buffers.get_mut(&key).map(|entry| {
                entry.waiters += 1;
                entry.generation
            })
        });
        let admission = match self.enter(key.0) {
            Ok(admission) => admission,
            Err(error) => {
                self.with(|state| {
                    if let Some(entry) = state.buffers.get_mut(&key) {
                        if generation == Some(entry.generation) {
                            entry.waiters -= 1;
                        }
                    }
                });
                return Err(error);
            }
        };
        let hit = self.with(|state| {
            if let Some(entry) = state.buffers.get_mut(&key) {
                if generation == Some(entry.generation) {
                    entry.waiters -= 1;
                }
            }
            state.touch(key);
            match state.buffers.get(&key).map(|entry| &entry.status) {
                Some(BufferState::Clean { buffer, .. } | BufferState::Dirty { buffer, .. }) => {
                    bytes[..size].copy_from_slice(buffer);
                    Ok(true)
                }
                Some(BufferState::Failed) => Err(BlockError::IoError),
                _ => Ok(false),
            }
        })?;
        if hit {
            self.count(|c| &mut c.hits);
            return Ok(());
        }
        self.count(|c| &mut c.misses);
        let charge = if retain { self.begin(key, size)? } else { None };
        let result = device.read_block(block, &mut bytes[..size]);
        self.count(|c| &mut c.device_reads);
        // Only completed device reads reach verification. Return the original
        // block error on failure, including a refusal before submission.
        let result = result.and_then(|()| {
            if verify(&bytes[..size]) {
                Ok(())
            } else {
                Err(BlockError::IoError)
            }
        });
        let pressure = retain && charge.is_none();
        let result = self.finish(key, &bytes[..size], charge, result);
        drop(admission);
        if pressure {
            self.request_commits();
        }
        result
    }

    /// WriteThrough completes the device write before returning. Hold publishes
    /// Dirty(group) bytes without writing media. A full dirty cache asks its
    /// holders for a commit and returns OutOfMemory; the caller may retry after
    /// that commit. Existing dirty bytes survive a refused write.
    pub fn write(
        &self,
        device: &dyn BlockDevice,
        group: WriteGroup,
        block: u64,
        bytes: &[u8],
    ) -> Result<(), BlockError> {
        if matches!(group, WriteGroup::Refused) {
            return Err(BlockError::IoError);
        }
        let size = Self::size(device, block, bytes.len())?;
        let key = (device.identity(), block);
        let admission = self.enter(key.0)?;
        let (result, pressure) = match group {
            WriteGroup::WriteThrough => {
                // A different writer cannot discard an unsubmitted transaction.
                if self.with(|state| {
                    matches!(
                        state.buffers.get(&key),
                        Some(Entry {
                            status: BufferState::Dirty { .. },
                            ..
                        })
                    )
                }) {
                    return Err(BlockError::IoError);
                }
                let charge = self.begin(key, size).unwrap_or(None);
                let pressure = charge.is_none();
                let result = self.device_write(device, block, 1, &bytes[..size]);
                // An optional cache copy cannot make a completed media write fail.
                let _ = self.finish(key, &bytes[..size], charge, result);
                (result, pressure)
            }
            WriteGroup::Hold(group) => {
                if group.device != key.0 {
                    return Err(BlockError::IoError);
                }
                let previous = *group.assisted_error.lock();
                let result = match previous {
                    Some(error) => Err(error),
                    None => self.stage(key, group, &bytes[..size]),
                };
                (result, result == Err(BlockError::OutOfMemory))
            }
            WriteGroup::Refused => unreachable!("refused before admission"),
        };
        drop(admission);
        if pressure {
            self.request_commits();
        }
        result
    }

    fn stage(&self, key: Key, group: Arc<HoldGroup>, bytes: &[u8]) -> Result<(), BlockError> {
        // A private dirty snapshot can be overwritten without another charge.
        let reused = self.with(|state| {
            if let Some(Entry {
                status:
                    BufferState::Dirty {
                        buffer,
                        group: owner,
                        ..
                    },
                ..
            }) = state.buffers.get_mut(&key)
            {
                if !Arc::ptr_eq(owner, &group) {
                    return Err(BlockError::IoError);
                }
                if let Some(buffer) = Arc::get_mut(buffer) {
                    let len = buffer.len;
                    buffer.bytes.as_mut_slice()[..len].copy_from_slice(bytes);
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        if reused {
            return Ok(());
        }
        // Evict before allocating the new payload, including for Hold writes.
        let charge = self.with(|state| state.reserve_charge(bytes.len(), self.bound, &self.resident))
            .ok_or(BlockError::OutOfMemory)?;
        let buffer = Buffer::try_snapshot(bytes, charge)?;
        let holder = group.clone();
        self.with(|state| {
            // A pinned snapshot of this group's bytes is replaced in place on
            // the group's chain; a new Dirty(group) key joins at its head.
            let linked = match state.buffers.get(&key) {
                Some(Entry { status: BufferState::Dirty { group: owner, staged_next, .. }, .. })
                    if Arc::ptr_eq(owner, &group) => Some(*staged_next),
                _ => None,
            };
            let mut staged = holder.staged.lock();
            let staged_next = linked.unwrap_or(staged.head);
            state.insert(key, BufferState::Dirty { buffer, group, staged_next })?;
            if linked.is_none() {
                staged.head = Some(key.1);
                staged.len += 1;
            }
            Ok(())
        })
    }

    /// Submit this device's dirty group as one FIFO operation. A flush queued
    /// behind it cannot split the batch. A failed block becomes Failed and the
    /// remaining blocks are still completed before the Batch reports IoError.
    pub fn submit(&self, device: &dyn BlockDevice, group: &WriteGroup) -> Batch {
        Batch {
            result: self.submit_group(device, group),
        }
    }

    fn submit_group(&self, device: &dyn BlockDevice, group: &WriteGroup) -> Result<(), BlockError> {
        let group = match group {
            WriteGroup::Hold(group) if group.device == device.identity() => group,
            _ => return Err(BlockError::IoError),
        };
        let _admission = self.enter(device.identity())?;
        let assisted_error = *group.assisted_error.lock();
        if let Some(error) = assisted_error {
            return Err(error);
        }
        self.submit_admitted(device, group)
    }

    /// Under pressure, help one ready peer without queueing behind that peer.
    /// The caller holds no cache admission. The helper takes only the peer's
    /// admission and leaves its mount state and barriers to the peer.
    pub fn relieve_publication_pressure(&self, publisher: &dyn BlockDevice) -> PressureWait {
        let identity = publisher.identity();
        let observed = self.wait.generation();
        let (ready, in_flight) = self.with(|state| {
            let mut in_flight = false;
            for &((device, _), ref entry) in state.buffers.range(Bound::Unbounded) {
                if device == identity {
                    continue;
                }
                match &entry.status {
                    BufferState::Dirty { group, .. } if group.ready_device.is_some() => {
                        let queue = state.devices.get_mut(&device).expect("staged cache device");
                        if queue.next == queue.completed {
                            queue.next = queue.next.checked_add(1).expect("block cache ticket exhausted");
                            return (Some(group.clone()), in_flight);
                        }
                    }
                    BufferState::InFlight => in_flight = true,
                    _ => {}
                }
            }
            (None, in_flight)
        });
        if let Some(group) = ready {
            let _admission = Admission { cache: self, device: group.device };
            let device = group.ready_device.as_ref().expect("ready cache group");
            if let Err(error) = self.submit_admitted(device.as_ref(), &group) {
                *group.assisted_error.lock() = Some(error);
            }
            PressureWait::Progress
        } else if in_flight {
            self.wait.wait_for_pressure(observed)
        } else {
            PressureWait::Unavailable
        }
    }

    fn submit_admitted(&self, device: &dyn BlockDevice, group: &HoldGroup) -> Result<(), BlockError> {
        // Staged buffers are device.block_size() bytes each (stage via size()).
        let size = device.block_size();
        let limit = Self::run_limit(size);
        #[cfg(test)] measurement::commit();
        let workspace = self.with(|state| {
            // The chain is left linked if the workspace is refused below.
            let mut staged = group.staged.lock();
            let count = staged.len;
            let mut buffers = Vec::new();
            buffers
                .try_reserve_exact(count)
                .map_err(|_| BlockError::OutOfMemory)?;
            // One run's contiguous copy, reserved before any entry changes state.
            let mut scratch = Vec::new();
            if count > 1 {
                scratch
                    .try_reserve_exact(count.min(limit) * size)
                    .map_err(|_| BlockError::OutOfMemory)?;
            }
            while let Some(block) = staged.head {
                let buffer = state.unstage(&mut staged, group);
                buffers.push(((group.device, block), buffer));
            }
            Ok::<_, BlockError>((buffers, scratch))
        });
        group.requested.store(false, Ordering::Relaxed);
        let Ok((mut buffers, mut scratch)) = workspace else {
            // A staged batch already owns its bytes. Drain it under the same
            // admission even if the optional coalescing workspace is refused.
            return self.submit_one_at_a_time(device, group);
        };
        // The chain is in staging order. Sorting the batch here, outside the
        // state lock and without allocating, gives it the LBA order a scan
        // of the index gave.
        buffers.sort_unstable_by_key(|(key, _)| *key);
        // Keys iterate in LBA order, so each run is a maximal contiguous slice
        // of at most `limit` blocks and takes one device call. A failed run
        // marks each of its entries Failed; later runs are still written.
        let mut result = Ok(());
        let mut rest = &buffers[..];
        while let Some((first, _)) = rest.first() {
            let len = 1 + rest
                .windows(2)
                .take(limit - 1)
                .take_while(|pair| pair[0].0 .1.checked_add(1) == Some(pair[1].0 .1))
                .count();
            let (run, tail) = rest.split_at(len);
            rest = tail;
            let written = if len == 1 {
                self.device_write(device, first.1, 1, &run[0].1)
            } else {
                scratch.clear();
                for (_, buffer) in run {
                    scratch.extend_from_slice(buffer);
                }
                self.device_write(device, first.1, len, &scratch)
            };
            self.finish_submitted(run, written);
            result = result.and(written);
        }
        result
    }

    fn submit_one_at_a_time(
        &self,
        device: &dyn BlockDevice,
        group: &HoldGroup,
    ) -> Result<(), BlockError> {
        // This admission keeps any stage for the device out, so the chain
        // changes only here. Sorting it in place keeps the LBA order without
        // the allocation this path exists to do without; its cost under the
        // state lock is paid only when that allocation was refused.
        self.with(|state| {
            let mut staged = group.staged.lock();
            staged.head = state.sort_staged(group.device, staged.head);
        });
        let mut result = Ok(());
        loop {
            let next = self.with(|state| {
                let mut staged = group.staged.lock();
                let block = staged.head?;
                Some(((group.device, block), state.unstage(&mut staged, group)))
            });
            let Some((key, buffer)) = next else { break };
            let written = self.device_write(device, key.1, 1, &buffer);
            self.with(|state| {
                if written.is_ok() {
                    state.remove(key);
                } else {
                    state.buffers.get_mut(&key).expect("submitted cache buffer").status =
                        BufferState::Failed;
                }
            });
            result = result.and(written);
        }
        result
    }

    fn finish_submitted(&self, buffers: &[(Key, Arc<Buffer>)], result: Result<(), BlockError>) {
        self.with(|state| {
            for (key, buffer) in buffers {
                if result.is_ok() {
                    state.publish_clean(*key, buffer.clone());
                } else {
                    state.buffers.get_mut(key).expect("submitted cache buffer").status = BufferState::Failed;
                }
            }
        });
    }

    /// Submit a prepared range directly when no cache capacity is reclaimable.
    /// Keep device ordering and retire old cache copies under that admission.
    pub fn write_uncached(&self, device: &dyn BlockDevice, start: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_direct(device, start, bytes, false)
    }

    /// Write one contiguous range through to the device before publishing its
    /// clean cache copies. A failed write can have reached the media in part,
    /// so subsequent reads must refill the range from the device.
    pub fn write_through_blocks(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        bytes: &[u8],
    ) -> Result<(), BlockError> {
        self.write_direct(device, start, bytes, true)
    }

    /// `write_uncached`, returning before the device completes the write
    /// when it can start one (`BlockDevice::start_write`): admitted in the
    /// device's order and with its stale cached copies retired before it
    /// starts, as `write_uncached`. `bytes`, at most the device's
    /// `max_single_write_bytes`, is not read after the call returns. A
    /// ticket goes to `finish_uncached`.
    pub fn start_uncached(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        bytes: &[u8],
    ) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        let (admission, _) = self.admit_direct(device, start, bytes)?;
        self.count(|c| &mut c.pending_writes);
        let started = device.start_write(start, bytes);
        if !matches!(started, Ok(Some(_))) {
            self.device_done();
        }
        drop(admission);
        started
    }

    /// Wait for a write `start_uncached` started; its result.
    pub fn finish_uncached(&self, device: &dyn BlockDevice, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        let result = device.finish_write(ticket);
        self.device_done();
        result
    }

    fn write_direct(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        bytes: &[u8],
        retain: bool,
    ) -> Result<(), BlockError> {
        let (admission, count) = self.admit_direct(device, start, bytes)?;
        let size = device.block_size();
        let identity = device.identity();
        self.device_write(device, start, count, bytes)?;
        let mut pressure = false;
        if retain {
            for (i, sector) in bytes.chunks_exact(size).enumerate() {
                let key = (identity, start + i as u64);
                let charge = self.begin(key, size).unwrap_or(None);
                pressure |= charge.is_none();
                let _ = self.finish(key, sector, charge, Ok(()));
            }
        }
        drop(admission);
        if pressure {
            self.request_commits();
        }
        Ok(())
    }

    /// The device's admission for a direct write of `bytes` at `start`, with
    /// the cache's copies of its sectors retired; the sectors it covers.
    fn admit_direct(
        &self,
        device: &dyn BlockDevice,
        start: u64,
        bytes: &[u8],
    ) -> Result<(Admission<'_, W>, usize), BlockError> {
        let size = device.block_size();
        if size == 0 || bytes.is_empty() || bytes.len() % size != 0 {
            return Err(BlockError::IoError);
        }
        let count = bytes.len() / size;
        if start.checked_add(count as u64).is_none_or(|end| end > device.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let identity = device.identity();
        let admission = self.enter(identity)?;
        self.with(|state| {
            let end = start + count as u64;
            if state.buffers.range(Bound::Included((identity, start)))
                .take_while(|(key, _)| *key < (identity, end))
                .any(|(_, entry)| matches!(entry.status, BufferState::Dirty { .. }))
            {
                return Err(BlockError::IoError);
            }
            // A write window can span thousands of sectors. Visit the
            // cache entries in its range, keeping empty sectors out of the
            // interrupt-masked section's work.
            loop {
                let key = state.buffers.range(Bound::Included((identity, start)))
                    .next()
                    .map(|(key, _)| *key)
                    .filter(|key| *key < (identity, end));
                let Some(key) = key else { break };
                state.remove(key);
            }
            Ok(())
        })?;
        Ok((admission, count))
    }

    /// Reserve the barrier before draining earlier requests, then wait for the
    /// synchronous device flush. Admission drops on errors as well as success.
    pub fn flush(&self, device: &dyn BlockDevice) -> Result<(), BlockError> {
        let _admission = self.enter(device.identity())?;
        let result = device.flush();
        self.count(|c| &mut c.flushes);
        result
    }

    /// Retire clean copies when a mounted backend is dropped. This prevents a
    /// later backend allocated at the same identity from seeing old media bytes.
    /// In-flight and transaction-owned buffers keep their completion state.
    pub fn discard_clean(&self, device: &dyn BlockDevice) {
        let identity = device.identity();
        self.with(|state| {
            use core::ops::Bound::{Excluded, Included};
            let mut lower = Included((identity, 0));
            loop {
                let Some(&(key, ref entry)) = state.buffers.range(lower).next() else { break };
                if key.0 != identity { break; }
                #[cfg(test)] measurement::discard_visit();
                let clean = matches!(entry.status, BufferState::Clean { .. });
                lower = Excluded(key);
                if clean {
                    #[cfg(test)] measurement::discard_visit();
                    // remove also retires this entry's exact LRU key. Neither
                    // index needs a scan over other device identities.
                    state.remove(key);
                }
            }
        });
    }

    /// Invalidate a changed physical range without inspecting unrelated cache
    /// entries. In-flight and transaction-owned entries retain their custody.
    pub fn discard_clean_range(&self, device: &dyn BlockDevice, start: u64, count: u64) {
        self.with(|state| {
            for block in start..start.saturating_add(count) {
                #[cfg(test)] measurement::discard_visit();
                let key = (device.identity(), block);
                if matches!(state.buffers.get(&key), Some(Entry { status: BufferState::Clean { .. }, .. })) {
                    state.remove(key);
                }
            }
        });
    }

    /// Give back the clean copies of `count` blocks from `start` by the
    /// shrinker's rule: an entry in use (pinned, or with a waiter), in flight
    /// or dirty stays. `POSIX_FADV_DONTNEED` over an ext2 file reaches here,
    /// because ext2's file data lives in this cache (`RAM_SHARE`), so a later
    /// read of the range goes to the device. Returns the entries dropped. It
    /// holds the state lock for the whole range, so callers pass bounded runs.
    pub fn release_clean_range(&self, device: &dyn BlockDevice, start: u64, count: u64) -> usize {
        let identity = device.identity();
        self.with(|state| {
            let mut released = 0;
            for block in start..start.saturating_add(count) {
                let key = (identity, block);
                let clean = matches!(state.buffers.get(&key), Some(Entry { status: BufferState::Clean { .. }, .. }));
                if clean && state.reclaimable(key).1.is_some() {
                    state.remove(key);
                    released += 1;
                }
            }
            released
        })
    }

    pub fn counters(&self) -> Counters {
        self.with(|state| state.counters)
    }

    /// The reclaim hook (E1 plan, 7.3): give back clean, unpinned entries from
    /// the LRU's cold end, up to `target_frames` frames, visiting at most
    /// `target_frames + SHRINK_BATCH` entries. A busy state lock returns 0
    /// at once; a shrink does not sleep or issue I/O. Dropping a frame-backed
    /// entry returns its block through frame_allocator::return_block, which
    /// takes the zone's lock with interrupts masked, as return_lease does
    /// outside atomic context (the slab layer's returns with its own lock
    /// held among them) and as the allocator's slow path does. The zone lock
    /// is innermost: its holders run buddy operations only, and do not
    /// allocate, reclaim or take this cache's lock (#3392 review).
    pub fn shrink(&self, target_frames: usize) -> usize {
        crate::arch_without_interrupts(|| {
            self.state.try_lock().map_or(0, |mut state| state.shrink(target_frames))
        })
    }

    /// The waiting step's walk of the cache (E3 plan 12.4, DEV-280) for a
    /// request that needs `target_frames` frames from blocks `usable`
    /// accepts by their first pfn (the zones the request can use). It visits
    /// entries from the LRU's cold end, at most as many as the cache held
    /// when it began, and drops each clean, unpinned, frame-backed entry
    /// with no waiter in those zones until `target_frames` are given back.
    /// An entry it passes (pinned, waited on, slab-backed or in another
    /// zone) moves to the newest end, so it costs the walk one visit and
    /// cannot hide the entries behind it. So the walk returns 0 only once it
    /// has visited every entry the cache held. It takes the state lock once
    /// per `WALK_BATCH` entries, waiting for it: a request that may wait has
    /// interrupts enabled, so it is not inside this cache, whose holders
    /// keep the lock with interrupts masked and wait for nothing it holds.
    /// claim-lint:ok: tools/block-host-tests/src/cache.rs a_waiting_walk_frees_the_node_behind_more_pinned_nodes_than_a_shrink_visits and a_waiting_walk_keeps_the_nodes_outside_its_requests_zones.
    pub fn reclaim_for_allocation(&self, target_frames: usize, usable: impl Fn(u64) -> bool) -> usize {
        let mut left = self.with(|state| state.buffers.len());
        let mut freed = 0;
        while freed < target_frames && left > 0 {
            let (given, visits) = self.with(|state| state.walk(target_frames - freed, left.min(WALK_BATCH), &usable));
            if visits == 0 {
                break;
            }
            freed += given;
            left -= visits;
        }
        freed
    }

    /// Give back the cache's clean, unpinned entries with no waiter, by the
    /// shrinker's rule but over the whole LRU. A suite's memory reading calls
    /// this first (DEV-139), so the reading counts memory the cache cannot
    /// give back and not entries it keeps by design. It waits for the state
    /// lock, and takes it once per `RELEASE_BATCH` entries.
    ///
    /// It returns how many entries it dropped and how many it kept. A kept
    /// entry (in use, in flight or dirty) could go at a later release and so
    /// offset a leak between two readings, so a reading needs 0 kept (the
    /// review of #3421). A dirty entry's holder is asked for a commit, as a
    /// full cache asks, so the entry can become clean before the next try.
    pub fn release_clean(&self) -> Release {
        let mut released = 0;
        loop {
            let (dropped, kept) = self.with(|state| {
                let (dropped, more) = state.release_clean(RELEASE_BATCH);
                (dropped, (!more).then(|| state.buffers.len()))
            });
            released += dropped;
            if let Some(kept) = kept {
                if kept != 0 {
                    self.request_commits();
                }
                return Release { released, kept };
            }
        }
    }

    /// Frames of clean bytes the cache could give back, at most: its charged
    /// bytes, which also count dirty, in-flight and pinned entries.
    pub fn reclaimable_frames(&self) -> usize {
        self.resident_bytes() / FRAME_BYTES
    }

    /// Heap bytes reserved for the directory's leaf records.
    #[cfg(test)]
    pub fn leaf_directory_bytes(&self) -> usize {
        self.with(|state| state.buffers.leaves.capacity() * core::mem::size_of::<CacheLeaf>())
    }

    /// Hold the state lock, as a caller inside the cache holds it.
    #[cfg(test)]
    pub fn hold_state(&self) -> impl Sized + '_ {
        self.state.lock()
    }
}

struct Admission<'a, W: Wait> {
    cache: &'a BufferCache<W>,
    device: usize,
}

impl<W: Wait> Drop for Admission<'_, W> {
    fn drop(&mut self) {
        self.cache
            .with(|state| state.devices.get_mut(&self.device).unwrap().completed += 1);
        self.cache.wait.wake_all();
    }
}
