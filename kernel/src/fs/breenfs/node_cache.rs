//! Immutable verified node store (breenfs design sections 1.2 and 2.2).
use super::{
    btree::{self, Error, Node, NodeStore, ReadCause, ReadFailure},
    commit,
    format::{BlockPtr, NodeHeader, Superblock, BLOCK_SIZE, NODE_SIZE},
};
use crate::block::{
    cache::{BufferCache, Wait},
    BlockDevice, BlockError,
};
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{
    mem::size_of,
    num::NonZeroUsize,
    ops::Deref,
    sync::atomic::{AtomicUsize, Ordering},
};
use spin::Mutex;

// The decoded caches share this fraction of usable physical RAM.
const DECODED_RAM_DIVISOR: usize = 128;
const MIN_NODE_CHARGE: usize = NODE_SIZE / 4;
#[cfg(any(target_os = "none", target_os = "breenix"))]
static DECODED_HEAP: CacheBudget = CacheBudget::new();

/// The system-wide decoded-node budget. A host test thread has one of its
/// own, so the cost bounds a host check measures do not depend on the
/// decoded nodes of the checks running beside it (as `metadata_ram_bytes`
/// keeps them independent of the runner's memory).
#[cfg(any(target_os = "none", target_os = "breenix"))]
fn charge_decoded_heap(bytes: usize, limit: usize) -> Option<CacheCharge> {
    DECODED_HEAP.charge(bytes, limit)
}
#[cfg(not(any(target_os = "none", target_os = "breenix")))]
fn charge_decoded_heap(bytes: usize, limit: usize) -> Option<CacheCharge> {
    extern crate std;
    std::thread_local! {
        static BUDGET: Arc<CacheBudget> = Arc::new(CacheBudget::new(None));
    }
    BUDGET.with(|budget| CacheCharge::shared(budget, bytes, limit))
}

pub(super) fn metadata_ram_bytes() -> usize {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    {
        let bytes = crate::memory::frame_allocator::memory_stats().total_bytes;
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    {
        #[cfg(test)]
        if let Some(bytes) = TEST_RAM.with(core::cell::Cell::get) {
            return bytes;
        }
        // Keep host measurements independent of the runner's memory.
        512 * 1024 * 1024
    }
}

#[cfg(test)]
std::thread_local! {
    static TEST_RAM: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
}
/// While the result lives, this thread's mounts size their node caches for
/// `bytes` of memory; 0 keeps no decoded node.
#[cfg(test)]
pub(super) fn test_ram(bytes: usize) -> impl Drop {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { TEST_RAM.with(|ram| ram.set(None)); } }
    TEST_RAM.with(|ram| assert!(ram.replace(Some(bytes)).is_none()));
    Reset
}

pub(super) struct CacheBudget {
    used: AtomicUsize,
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    on_drop: Option<fn(&Self)>,
}

impl CacheBudget {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    pub(super) const fn new() -> Self {
        Self { used: AtomicUsize::new(0) }
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    pub(super) fn new(on_drop: Option<fn(&Self)>) -> Self {
        Self { used: AtomicUsize::new(0), on_drop }
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    pub(super) fn charge(&'static self, bytes: usize, limit: usize) -> Option<CacheCharge> {
        CacheCharge::new(BudgetRef::Static(self), bytes, limit)
    }
}

#[cfg(not(any(target_os = "none", target_os = "breenix")))]
impl Drop for CacheBudget {
    fn drop(&mut self) {
        if let Some(on_drop) = self.on_drop {
            on_drop(self);
        }
    }
}

enum BudgetRef {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    Static(&'static CacheBudget),
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    Shared(Arc<CacheBudget>),
}

impl BudgetRef {
    fn counter(&self) -> &AtomicUsize {
        match self {
            #[cfg(any(target_os = "none", target_os = "breenix"))]
            Self::Static(budget) => &budget.used,
            #[cfg(not(any(target_os = "none", target_os = "breenix")))]
            Self::Shared(budget) => &budget.used,
        }
    }
}

pub(super) struct CacheCharge {
    budget: BudgetRef,
    bytes: usize,
}

impl CacheCharge {
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    pub(super) fn shared(budget: &Arc<CacheBudget>, bytes: usize, limit: usize) -> Option<Self> {
        Self::new(BudgetRef::Shared(Arc::clone(budget)), bytes, limit)
    }

    fn new(budget: BudgetRef, bytes: usize, limit: usize) -> Option<Self> {
        budget.counter()
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&total| total <= limit)
            })
            .ok()?;
        Some(Self { budget, bytes })
    }
}

impl Drop for CacheCharge {
    fn drop(&mut self) {
        self.budget.counter().fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// A token naming the running thread; 0 only on hosts with no VFS. A no-wait
/// pass (E2 design 7.2) belongs to one thread: the commit worker reads the
/// frozen generation through the same mount's stores, with no mount lock, while
/// a foreground pass is running, and it must keep waiting on the device.
pub(crate) fn thread_token() -> usize {
    #[cfg(all(any(target_os = "none", target_os = "breenix"), not(test), target_arch = "x86_64"))]
    {
        crate::per_cpu::current_thread_id_lock_free()
            .and_then(|id| usize::try_from(id).ok())
            .map_or(usize::MAX, |id| id.wrapping_add(1).max(1))
    }
    #[cfg(all(any(target_os = "none", target_os = "breenix"), not(test), target_arch = "aarch64"))]
    {
        match crate::per_cpu_aarch64::current_thread_ptr() as usize {
            0 => usize::MAX,
            thread => thread,
        }
    }
    #[cfg(test)]
    {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        std::thread_local! {
            static TOKEN: usize = NEXT.fetch_add(1, Ordering::Relaxed);
        }
        TOKEN.with(|token| *token)
    }
    // Host builds without the VFS adapter run no passes.
    #[cfg(all(not(test), not(any(target_os = "none", target_os = "breenix"))))]
    {
        0
    }
}

/// The running no-wait pass of one foreground operation (E2 design 7.2).
/// While the thread that owns it holds its mount's state lock, the mount's
/// stores do not wait on the device: a node that is not in memory is
/// recorded and the read fails with `ReadCause::Deferred`. The operation then
/// reads the recorded nodes with the lock released into its `Held` set, which
/// it lends to each later pass, so that pass finds them even if the caches
/// evicted them.
#[derive(Default)]
struct Pass {
    owner: usize,
    held: Held,
    wanted: Vec<BlockPtr>,
    wanted_raw: Vec<(u64, u64)>,
}

/// The nodes one operation read with its mount lock released. It belongs to
/// the operation, not the mount: operations in flight at once each keep theirs.
#[derive(Default)]
pub struct Held {
    nodes: Vec<((u64, u64), Arc<Node>)>,
    // Keyed by address and the asking store's generation: one address can
    // hold different nodes in two views a read-only mount moves between.
    raw: Vec<((u64, u64), Vec<u8>)>,
}
impl Held {
    /// Keep a node read with the lock released for the operation's later passes.
    pub fn hold(&mut self, ptr: BlockPtr, node: Arc<Node>) -> Result<(), Error> {
        let key = (ptr.addr, ptr.generation);
        if let Err(index) = self.nodes.binary_search_by_key(&key, |(key, _)| *key) {
            self.nodes.try_reserve(1).map_err(|_| allocation(ptr.addr))?;
            self.nodes.insert(index, (key, node));
        }
        Ok(())
    }
    /// Keep raw node bytes read with the lock released (`NodeStore::get`)
    /// for a store at generation `ceiling`.
    pub fn hold_raw(&mut self, addr: u64, ceiling: u64, bytes: Vec<u8>) -> Result<(), Error> {
        if !self.raw.iter().any(|(held, _)| *held == (addr, ceiling)) {
            self.raw.try_reserve(1).map_err(|_| allocation(addr))?;
            self.raw.push(((addr, ceiling), bytes));
        }
        Ok(())
    }
    fn node(&self, ptr: BlockPtr) -> Option<Arc<Node>> {
        let index = self.nodes.binary_search_by_key(&(ptr.addr, ptr.generation), |(key, _)| *key).ok()?;
        Some(self.nodes[index].1.clone())
    }
    fn bytes(&self, addr: u64, ceiling: u64) -> Option<Vec<u8>> {
        let (_, bytes) = self.raw.iter().find(|(held, _)| *held == (addr, ceiling))?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(bytes.len()).ok()?;
        copy.extend_from_slice(bytes);
        Some(copy)
    }
}

/// The reads one pass could not make without the device.
#[derive(Default)]
pub struct Wanted {
    pub nodes: Vec<BlockPtr>,
    /// Raw node reads (`NodeStore::get`): the address and the generation
    /// ceiling of the store that asked.
    pub raw: Vec<(u64, u64)>,
}
impl Wanted {
    /// Add `other`'s reads to these.
    pub fn append(&mut self, other: Wanted) -> Result<(), Error> {
        self.nodes.try_reserve(other.nodes.len()).map_err(|_| allocation(0))?;
        self.raw.try_reserve(other.raw.len()).map_err(|_| allocation(0))?;
        self.nodes.extend(other.nodes);
        self.raw.extend(other.raw);
        Ok(())
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.raw.is_empty()
    }
    /// The newest generation these reads name.
    pub fn ceiling(&self) -> u64 {
        self.nodes.iter().map(|ptr| ptr.generation)
            .chain(self.raw.iter().map(|&(_, ceiling)| ceiling))
            .max().unwrap_or(0)
    }
}

fn allocation(addr: u64) -> Error {
    Error::Read(ReadFailure { cause: ReadCause::Allocation, addr })
}

#[cfg(test)]
pub(super) mod test_adoption {
    use super::*;
    use core::cell::{Cell, RefCell};

    type Start = alloc::boxed::Box<dyn FnOnce(&commit::PreparedCommit)>;
    std::thread_local! {
        static START: RefCell<Option<Start>> = const { RefCell::new(None) };
        static REJECT: Cell<Option<BlockPtr>> = const { Cell::new(None) };
        static VICTIM_VISITS: Cell<usize> = const { Cell::new(0) };
    }

    pub fn on_start(hook: impl FnOnce(&commit::PreparedCommit) + 'static) {
        START.with(|slot| assert!(slot.borrow_mut().replace(alloc::boxed::Box::new(hook)).is_none()));
    }

    pub fn reject(ptr: BlockPtr) {
        REJECT.with(|reject| reject.set(Some(ptr)));
    }

    pub(super) fn decode_pointer(mut ptr: BlockPtr) -> BlockPtr {
        REJECT.with(|reject| {
            if reject.get() == Some(ptr) {
                reject.set(None);
                ptr.csum ^= 1;
            }
        });
        ptr
    }

    pub(super) fn visit_victim() {
        VICTIM_VISITS.with(|visits| visits.set(visits.get() + 1));
    }

    pub(super) fn take_victim_visits() -> usize {
        VICTIM_VISITS.with(|visits| visits.replace(0))
    }

    pub(super) fn start(prepared: &commit::PreparedCommit) {
        let hook = START.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook(prepared);
        }
    }
}

/// A cache of verified durable decodings scoped to one mount.
pub struct DecodedNodes {
    limit: usize,
    state: Mutex<DecodedState>,
    pass: Mutex<Pass>,
    pub(super) adoption_decode_errors: AtomicUsize,
    // The owner of the running pass, read on a node miss without `pass`.
    owner: AtomicUsize,
}

#[derive(Default)]
struct DecodedState {
    cache: DecodedLru,
    // Only batches whose device writes may still lead to adoption. An entry
    // is registered at pre-write retirement, before its view can be installed.
    adopting: Vec<Weak<commit::PreparedCommit>>,
}

type Slot = NonZeroUsize;

#[derive(Clone, Copy, Default)]
struct Links {
    prev: Option<Slot>,
    next: Option<Slot>,
}

#[derive(Default)]
struct DecodedLru {
    entries: Vec<DecodedSlot>,
    buckets: Vec<Option<Slot>>,
    free: Option<Slot>,
    oldest: Option<Slot>,
    newest: Option<Slot>,
    table: Option<CacheCharge>,
    bytes: usize,
}

enum DecodedSlot {
    Resident(DecodedEntry),
    Free(Option<Slot>),
}

struct DecodedEntry {
    ptr: BlockPtr,
    node: Arc<Node>,
    lru: Links,
    bucket: Links,
    charge: CacheCharge,
}

fn table_slot_bytes() -> usize {
    size_of::<DecodedSlot>() + size_of::<Option<Slot>>()
}

impl DecodedLru {
    fn bucket(&self, ptr: BlockPtr) -> usize {
        // Mix the high bits of the block address back in: node addresses
        // often advance in steps of four, and many share a generation.
        let mixed = ptr.addr.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(27)
            ^ ptr.generation.wrapping_mul(0xd6e8_feb8_6659_fd93);
        (mixed % self.buckets.len() as u64) as usize
    }

    fn entry(&self, slot: Slot) -> &DecodedEntry {
        let DecodedSlot::Resident(entry) = &self.entries[slot.get() - 1] else {
            unreachable!("decoded node link points to a free slot");
        };
        entry
    }

    fn entry_mut(&mut self, slot: Slot) -> &mut DecodedEntry {
        let DecodedSlot::Resident(entry) = &mut self.entries[slot.get() - 1] else {
            unreachable!("decoded node link points to a free slot");
        };
        entry
    }

    fn find(&self, ptr: BlockPtr) -> Option<Slot> {
        if self.buckets.is_empty() {
            return None;
        }
        let mut current = self.buckets[self.bucket(ptr)];
        while let Some(slot) = current {
            let entry = self.entry(slot);
            if (entry.ptr.addr, entry.ptr.generation) == (ptr.addr, ptr.generation) {
                return Some(slot);
            }
            current = entry.bucket.next;
        }
        None
    }

    fn unlink_lru(&mut self, links: Links) {
        if let Some(prev) = links.prev {
            self.entry_mut(prev).lru.next = links.next;
        } else {
            self.oldest = links.next;
        }
        if let Some(next) = links.next {
            self.entry_mut(next).lru.prev = links.prev;
        } else {
            self.newest = links.prev;
        }
    }

    fn make_newest(&mut self, slot: Slot) {
        self.entry_mut(slot).lru = Links {
            prev: self.newest,
            next: None,
        };
        if let Some(previous) = self.newest {
            self.entry_mut(previous).lru.next = Some(slot);
        } else {
            self.oldest = Some(slot);
        }
        self.newest = Some(slot);
    }

    fn touch(&mut self, slot: Slot) {
        if self.newest != Some(slot) {
            self.unlink_lru(self.entry(slot).lru);
            self.make_newest(slot);
        }
    }

    fn push(&mut self, mut entry: DecodedEntry) {
        let bucket = self.bucket(entry.ptr);
        entry.bucket.next = self.buckets[bucket];
        let slot = if let Some(free) = self.free {
            let previous = core::mem::replace(&mut self.entries[free.get() - 1], DecodedSlot::Resident(entry));
            let DecodedSlot::Free(next) = previous else {
                unreachable!("decoded node free list points to a resident slot");
            };
            self.free = next;
            free
        } else {
            debug_assert!(self.entries.len() < self.buckets.len());
            self.entries.push(DecodedSlot::Resident(entry));
            Slot::new(self.entries.len()).unwrap()
        };
        if let Some(next) = self.buckets[bucket] {
            self.entry_mut(next).bucket.prev = Some(slot);
        }
        self.buckets[bucket] = Some(slot);
        self.make_newest(slot);
    }

    fn remove(&mut self, slot: Slot) {
        let previous = core::mem::replace(&mut self.entries[slot.get() - 1], DecodedSlot::Free(self.free));
        let DecodedSlot::Resident(entry) = previous else {
            unreachable!("decoded node removal points to a free slot");
        };
        self.free = Some(slot);
        self.unlink_lru(entry.lru);
        if let Some(prev) = entry.bucket.prev {
            self.entry_mut(prev).bucket.next = entry.bucket.next;
        } else {
            let bucket = self.bucket(entry.ptr);
            self.buckets[bucket] = entry.bucket.next;
        }
        if let Some(next) = entry.bucket.next {
            self.entry_mut(next).bucket.prev = entry.bucket.prev;
        }
        self.bytes -= entry.charge.bytes;
    }

    fn evict(&mut self) -> bool {
        let Some(slot) = self.oldest else {
            return false;
        };
        #[cfg(test)]
        test_adoption::visit_victim();
        self.remove(slot);
        true
    }
}

fn decoded_bytes(node: &Node) -> usize {
    // Include Vec capacity, Arc headers and alignment as well as the payloads.
    let bytes = size_of::<Node>()
        + 128
        + node.children.capacity() * size_of::<super::format::InternalEntry>()
        + node.items.capacity() * size_of::<(super::format::Key, super::btree::Value)>()
        + payload_buffers(node);
    bytes.max(MIN_NODE_CHARGE)
}

// A decoded leaf's items share one payload buffer (btree::Value). Charge each
// buffer once, with its Arc header, as adjacent items that share it appear.
fn payload_buffers(node: &Node) -> usize {
    let mut last = None;
    let mut bytes = 0;
    for (_, value) in &node.items {
        let (id, capacity) = value.buffer_id();
        if last != Some(id) {
            bytes += capacity.next_multiple_of(16) + 32 + size_of::<Vec<u8>>();
            last = Some(id);
        }
    }
    bytes
}

impl DecodedNodes {
    pub fn new(ram: usize) -> Self {
        Self {
            limit: ram / DECODED_RAM_DIVISOR,
            state: Mutex::default(),
            pass: Mutex::default(),
            adoption_decode_errors: AtomicUsize::new(0),
            owner: AtomicUsize::new(0),
        }
    }

    /// Start a no-wait pass on the current thread, lending it the
    /// operation's `held` nodes. The caller holds the mount's state lock
    /// until `end_pass`, so passes of one mount do not overlap.
    pub fn begin_pass(&self, held: Held) {
        let token = thread_token();
        let mut pass = self.pass.lock();
        pass.owner = token;
        pass.held = held;
        self.owner.store(token, Ordering::Release);
    }
    /// End the current pass: return the operation's held nodes and what the
    /// pass could not read from memory.
    pub fn end_pass(&self) -> (Wanted, Held) {
        self.owner.store(0, Ordering::Release);
        let mut pass = self.pass.lock();
        pass.owner = 0;
        let wanted = Wanted {
            nodes: core::mem::take(&mut pass.wanted),
            raw: core::mem::take(&mut pass.wanted_raw),
        };
        (wanted, core::mem::take(&mut pass.held))
    }
    fn in_pass(&self) -> bool {
        let owner = self.owner.load(Ordering::Acquire);
        owner != 0 && owner == thread_token()
    }
    fn held(&self, ptr: BlockPtr) -> Option<Arc<Node>> {
        self.pass.lock().held.node(ptr)
    }
    fn held_raw(&self, addr: u64, ceiling: u64) -> Option<Vec<u8>> {
        self.pass.lock().held.bytes(addr, ceiling)
    }
    /// Record a read the pass could not make from memory.
    fn defer(&self, ptr: Option<BlockPtr>, addr: u64, ceiling: u64) -> Error {
        let mut pass = self.pass.lock();
        let recorded = match ptr {
            Some(ptr) if !pass.wanted.contains(&ptr) => {
                pass.wanted.try_reserve(1).map(|()| pass.wanted.push(ptr))
            }
            None if !pass.wanted_raw.contains(&(addr, ceiling)) => {
                pass.wanted_raw.try_reserve(1).map(|()| pass.wanted_raw.push((addr, ceiling)))
            }
            _ => Ok(()),
        };
        match recorded {
            Ok(()) => Error::Read(ReadFailure { cause: ReadCause::Deferred, addr }),
            Err(_) => allocation(addr),
        }
    }

    fn get(&self, ptr: BlockPtr) -> Option<Result<Arc<Node>, Error>> {
        let mut state = self.state.lock();
        let cache = &mut state.cache;
        let slot = cache.find(ptr);
        #[cfg(test)]
        btree::measurement::node_cache_lookup(slot.is_some());
        let slot = slot?;
        cache.touch(slot);
        let entry = cache.entry(slot);
        // The cache key names the incarnation. An exact pointer still has to
        // match the checksum and level that were verified on admission.
        Some(if entry.ptr == ptr {
            Ok(entry.node.clone())
        } else {
            Err(Error::InvalidNode.at_node(ptr.addr))
        })
    }

    fn insert(&self, ptr: BlockPtr, node: &Arc<Node>) {
        let bytes = decoded_bytes(node);
        self.insert_locked(&mut self.state.lock().cache, ptr, node, bytes);
    }

    fn insert_locked(&self, cache: &mut DecodedLru, ptr: BlockPtr, node: &Arc<Node>, bytes: usize) {
        let slots = self.limit / (MIN_NODE_CHARGE + table_slot_bytes());
        let table_bytes = slots * table_slot_bytes();
        if bytes > self.limit - table_bytes || slots == 0 {
            return;
        }
        if cache.table.is_none() {
            let Some(charge) = charge_decoded_heap(table_bytes, self.limit) else {
                return;
            };
            let mut entries = Vec::new();
            let mut buckets = Vec::new();
            if entries.try_reserve_exact(slots).is_err() || buckets.try_reserve_exact(slots).is_err() {
                return;
            }
            buckets.resize(slots, None);
            cache.entries = entries;
            cache.buckets = buckets;
            cache.table = Some(charge);
        }
        if cache.find(ptr).is_some() {
            return;
        }
        let charge = loop {
            if cache.bytes + bytes <= self.limit - table_bytes
                && (cache.free.is_some() || cache.entries.len() < slots)
            {
                if let Some(charge) = charge_decoded_heap(bytes, self.limit) {
                    break charge;
                }
            }
            // Both this mount and the shared budget can be under pressure.
            if !cache.evict() {
                return;
            }
        };
        cache.push(DecodedEntry {
            ptr,
            node: node.clone(),
            lru: Links::default(),
            bucket: Links::default(),
            charge,
        });
        cache.bytes += bytes;
    }

    pub fn retire_overwritten(&self, prepared: &Arc<commit::PreparedCommit>) {
        self.retire_overwritten_with_tracking(prepared, true);
    }

    pub fn retire_overwritten_untracked(&self, prepared: &Arc<commit::PreparedCommit>) {
        self.retire_overwritten_with_tracking(prepared, false);
    }

    fn retire_overwritten_with_tracking(&self, prepared: &Arc<commit::PreparedCommit>, track: bool) {
        let mut state = self.state.lock();
        for batch in &state.adopting {
            if let Some(batch) = batch.upgrade() {
                batch.stamp_overwritten_by(prepared);
            }
        }
        let cache = &mut state.cache;
        let mut current = cache.oldest;
        while let Some(slot) = current {
            let entry = cache.entry(slot);
            current = entry.lru.next;
            if prepared.overwrites_node(entry.ptr.addr) {
                cache.remove(slot);
            }
        }
        // If the heap refuses to track this batch, keep the device miss path.
        if track && state.adopting.try_reserve(1).is_ok() {
            state.adopting.push(Arc::downgrade(prepared));
        }
    }

    pub fn finish_adoption(&self, prepared: &commit::PreparedCommit) {
        self.state
            .lock()
            .adopting
            .retain(|batch| !core::ptr::eq(batch.as_ptr(), prepared));
    }

    /// After install and wake, with no mount exclusion held. The encoder
    /// computed the checksum on these bytes. Allocation refusal leaves the
    /// device miss path, while a rejected encoding is a filesystem diagnostic.
    pub fn adopt_committed(&self, prepared: &commit::PreparedCommit) {
        #[cfg(test)]
        test_adoption::start(prepared);
        let tracked = self
            .state
            .lock()
            .adopting
            .iter()
            .any(|batch| core::ptr::eq(batch.as_ptr(), prepared));
        for encoded in prepared.adoption_nodes() {
            super::preempt::preemption_point();
            let ptr = encoded.ptr;
            #[cfg(test)]
            let ptr = test_adoption::decode_pointer(ptr);
            match btree::decode_verified_node::<true>(&encoded.bytes, ptr) {
                Ok(node) if tracked => {
                    let bytes = decoded_bytes(&node);
                    let mut state = self.state.lock();
                    if !encoded.was_overwritten() {
                        self.insert_locked(&mut state.cache, ptr, &node, bytes);
                    }
                }
                Ok(_) | Err(Error::Read(ReadFailure { cause: ReadCause::Allocation, .. })) => {}
                Err(error) => {
                    let total = self
                        .adoption_decode_errors
                        .fetch_add(1, Ordering::Relaxed)
                        .wrapping_add(1);
                    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
                    log::error!("[breenfs] adoption decode node={} generation={} error={:?} count={}",
                        ptr.addr, ptr.generation, error, total);
                    #[cfg(not(any(test, target_os = "none", target_os = "breenix")))]
                    let _ = (error, total);
                }
            }
        }
        self.finish_adoption(prepared);
    }

    pub fn clear(&self) {
        let cache = core::mem::take(&mut self.state.lock().cache);
        drop(cache);
    }
}

/// A view with a generation ceiling and optional unpublished buffers.
/// The raw buffer cache remains view-private because its key only records an
/// address. Decoded entries belong to the mount and carry the node generation.
pub struct CachedNodeStore<'a, W: Wait> {
    cache: Retained<'a, BufferCache<W>>,
    device: NodeDevice<'a>,
    fs_uuid: [u8; 16],
    generation: u64,
    // Only preparation reads these private buffers. Once publication drops
    // them the installed view uses its mount's decoded cache and the device.
    pending: Option<Weak<commit::PreparedCommit>>,
    decoded: Arc<DecodedNodes>,
}

impl<'a, W: Wait> CachedNodeStore<'a, W> {
    pub fn with_pending(mut self, pending: &Arc<commit::PreparedCommit>) -> Self {
        self.pending = Some(Arc::downgrade(pending));
        self
    }
    pub fn clear_pending(&mut self) {
        self.pending = None;
    }
    /// Another view of the same generation, cache, device and pending
    /// buffers, for a restarted replay of the view this store backs
    /// (DEV-88(3)). It clones shared handles and makes no heap request.
    pub fn sibling(&self) -> Self {
        Self {
            cache: self.cache.clone(),
            device: NodeDevice {
                device: self.device.device.clone(),
                total_blocks: self.device.total_blocks,
                identity: view_identity(),
            },
            fs_uuid: self.fs_uuid,
            generation: self.generation,
            pending: self.pending.clone(),
            decoded: self.decoded.clone(),
        }
    }
    /// `durable` is the superblock selected by read-only recovery. The device
    /// must remain unchanged while this read-only mount is in use.
    pub fn new(
        cache: &'a BufferCache<W>,
        device: &'a dyn BlockDevice,
        durable: &Superblock,
    ) -> Result<Self, Error> {
        Ok(Self {
            cache: Retained::Borrowed(cache),
            device: NodeDevice {
                device: Retained::Borrowed(device),
                total_blocks: durable.total_blocks,
                identity: view_identity(),
            },
            fs_uuid: durable.fs_uuid,
            generation: durable.generation,
            pending: None,
            decoded: Arc::try_new(DecodedNodes::new(metadata_ram_bytes())).map_err(|_| allocation(0))?,
        })
    }
    /// Borrow the system-wide cache while retaining the mount's device.
    pub fn with_device(
        cache: &'a BufferCache<W>,
        device: Arc<dyn BlockDevice>,
        durable: &Superblock,
        decoded: Arc<DecodedNodes>,
    ) -> Self {
        Self {
            cache: Retained::Borrowed(cache),
            device: NodeDevice {
                device: Retained::Shared(device),
                total_blocks: durable.total_blocks,
                identity: view_identity(),
            },
            fs_uuid: durable.fs_uuid,
            generation: durable.generation,
            pending: None,
            decoded,
        }
    }
    /// Retain the mount's device and shared cache without self-references.
    pub fn new_owned(
        cache: Arc<BufferCache<W>>,
        device: Arc<dyn BlockDevice>,
        durable: &Superblock,
        decoded: Arc<DecodedNodes>,
    ) -> Self {
        Self {
            cache: Retained::Shared(cache),
            device: NodeDevice {
                device: Retained::Shared(device),
                total_blocks: durable.total_blocks,
                identity: view_identity(),
            },
            fs_uuid: durable.fs_uuid,
            generation: durable.generation,
            pending: None,
            decoded,
        }
    }
}

impl<W: Wait> NodeStore for CachedNodeStore<'_, W> {
    fn read_node(&self, ptr: BlockPtr) -> Result<Arc<Node>, Error> {
        if ptr.generation == 0 || ptr.generation > self.generation {
            return Err(Error::InvalidNode.at_node(ptr.addr));
        }
        if let Some(pending) = self.pending.as_ref().and_then(Weak::upgrade).filter(|p| p.is_pending()) {
            if let Some(bytes) = pending.node(ptr.addr) {
                // A failed publication can leave these bytes off disk.
                let decoded = if self.decoded.in_pass() {
                    btree::decode_verified_node::<false>(bytes, ptr)
                } else {
                    btree::decode_verified_node::<true>(bytes, ptr)
                };
                return decoded.map_err(|error| error.at_node(ptr.addr));
            }
            if pending.overwrites_node(ptr.addr) {
                return Err(Error::InvalidNode.at_node(ptr.addr));
            }
        }
        if let Some(node) = self.decoded.get(ptr) {
            return node;
        }
        if self.decoded.in_pass() {
            // No-wait pass (design 7.2): not BufferCache::read_verified,
            // whose admission ticket queues even a hit behind another
            // thread's in-flight request (ruling DEV-53(3)). A resident copy
            // was verified when the cache accepted it.
            if let Some(node) = self.decoded.held(ptr) {
                return Ok(node);
            }
            let Some(buffer) = self.cache.pin(&self.device, ptr.addr) else {
                return Err(self.decoded.defer(Some(ptr), ptr.addr, ptr.generation));
            };
            let node = btree::decode_verified_node::<false>(&buffer, ptr).map_err(|error| error.at_node(ptr.addr))?;
            self.decoded.insert(ptr, &node);
            return Ok(node);
        }
        // The view's buffer cache verifies UUID/address/generation and CRC.
        // Decode verifies the exact pointer and the complete node layout.
        let node = btree::decode_verified_node::<true>(&self.get(ptr.addr)?, ptr)
            .map_err(|error| error.at_node(ptr.addr))?;
        if !checkpoint_scope() { self.decoded.insert(ptr, &node); }
        Ok(node)
    }
    fn get(&self, addr: u64) -> Result<Vec<u8>, Error> {
        #[cfg(test)]
        btree::measurement::edit_cost(|c| c.copies += 1);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(NODE_SIZE).map_err(|_| {
            Error::Read(ReadFailure {
                cause: ReadCause::Allocation,
                addr,
            })
        })?;
        bytes.resize(NODE_SIZE, 0);
        if let Some(pending) = self.pending.as_ref().and_then(Weak::upgrade).filter(|p| p.is_pending()) {
            if let Some(node) = pending.node(addr) {
                bytes.copy_from_slice(node);
                return Ok(bytes);
            }
        }
        if self.decoded.in_pass() {
            if let Some(held) = self.decoded.held_raw(addr, self.generation) {
                return Ok(held);
            }
            let Some(buffer) = self.cache.pin(&self.device, addr) else {
                return Err(self.decoded.defer(None, addr, self.generation));
            };
            bytes.copy_from_slice(&buffer[..NODE_SIZE]);
            return Ok(bytes);
        }
        if checkpoint_scope() {
            self.device.read_block(addr, &mut bytes).map_err(|error| Error::Read(ReadFailure {
                cause: error.into(), addr,
            }))?;
            let valid = NodeHeader::decode(&bytes).is_ok_and(|header| {
                header.addr == addr && header.generation > 0 && header.generation <= self.generation
                    && header.fs_uuid == self.fs_uuid
            });
            return if valid { Ok(bytes) } else {
                Err(Error::Read(ReadFailure { cause: ReadCause::Verification, addr }))
            };
        }
        read_verified_node(&self.cache, &self.device, &self.fs_uuid, self.generation, addr, bytes)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), Error> {
        Err(Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, Error> {
        Err(Error::Store)
    }
}

impl<W: Wait> Drop for CachedNodeStore<'_, W> {
    fn drop(&mut self) {
        self.cache.discard_clean(&self.device);
    }
}

fn checkpoint_scope() -> bool {
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    return super::checkpoint::is_funded();
    #[cfg(not(any(test, target_os = "none", target_os = "breenix")))]
    false
}

/// Read node `addr` through `cache` into `bytes` (NODE_SIZE), verifying
/// UUID, address, generation (at most `generation`) and CRC on a miss.
fn read_verified_node<W: Wait>(
    cache: &BufferCache<W>,
    device: &NodeDevice<'_>,
    fs_uuid: &[u8; 16],
    generation: u64,
    addr: u64,
    mut bytes: Vec<u8>,
) -> Result<Vec<u8>, Error> {
    let verification_failed = core::cell::Cell::new(false);
    cache
        .read_verified(device, addr, &mut bytes, |node| {
            // decode checks the magic and CRC-32C of bytes 12..16383.
            let valid = NodeHeader::decode(node).is_ok_and(|header| {
                header.addr == addr
                    && header.generation > 0
                    && header.generation <= generation
                    && header.fs_uuid == *fs_uuid
            });
            verification_failed.set(!valid);
            valid
        })
        .map_err(|error| {
            Error::Read(ReadFailure {
                cause: if verification_failed.get() {
                    ReadCause::Verification
                } else {
                    error.into()
                },
                addr,
            })
        })?;
    Ok(bytes)
}

impl<'a, W: Wait> CachedNodeStore<'a, W> {
    /// A handle that reads into this view's caches with no mount lock held
    /// (E2 design 7.2 step 2), for nodes of generations up to `ceiling`.
    pub fn fetcher(&self, ceiling: u64) -> NodeFetcher<'a, W> {
        NodeFetcher {
            cache: self.cache.clone(),
            device: NodeDevice {
                device: self.device.device.clone(),
                total_blocks: self.device.total_blocks,
                identity: self.device.identity,
            },
            fs_uuid: self.fs_uuid,
            generation: ceiling.max(self.generation),
            view_generation: self.generation,
            decoded: self.decoded.clone(),
        }
    }
}

/// Reads a pass's misses with the mount lock released into the view that
/// recorded them: its buffer-cache keyspace and the mount's decoded cache, as
/// the view's own reads would. It reads the device outside the cache's
/// admission queue, which is keyed by the view: a caller reading through the
/// view under the state lock must not queue behind this read (ruling
/// DEV-53(3)). The reader's generation pin keeps writes off these blocks.
/// The view's own drop retires its keyspace; dropping a fetcher leaves it.
pub struct NodeFetcher<'a, W: Wait> {
    cache: Retained<'a, BufferCache<W>>,
    device: NodeDevice<'a>,
    fs_uuid: [u8; 16],
    generation: u64,
    // Only nodes the view itself may read enter its keyspace.
    view_generation: u64,
    decoded: Arc<DecodedNodes>,
}
impl<W: Wait> NodeFetcher<'_, W> {
    pub fn read_node(&self, ptr: BlockPtr) -> Result<Arc<Node>, Error> {
        if ptr.generation == 0 || ptr.generation > self.generation {
            return Err(Error::InvalidNode.at_node(ptr.addr));
        }
        if let Some(node) = self.decoded.get(ptr) {
            return node;
        }
        let node = btree::decode_verified_node::<false>(&self.get(ptr.addr)?, ptr)
            .map_err(|error| error.at_node(ptr.addr))?;
        self.decoded.insert(ptr, &node);
        Ok(node)
    }
    pub fn get(&self, addr: u64) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(NODE_SIZE).map_err(|_| allocation(addr))?;
        bytes.resize(NODE_SIZE, 0);
        if let Some(buffer) = self.cache.pin(&self.device, addr) {
            bytes.copy_from_slice(&buffer[..NODE_SIZE]);
            return Ok(bytes);
        }
        self.device.read_block(addr, &mut bytes)
            .map_err(|error| Error::Read(ReadFailure { cause: error.into(), addr }))?;
        // decode checks the magic and CRC-32C of bytes 12..16383.
        let header = NodeHeader::decode(&bytes).ok().filter(|header| {
            header.addr == addr
                && header.generation > 0
                && header.generation <= self.generation
                && header.fs_uuid == self.fs_uuid
        }).ok_or(Error::Read(ReadFailure { cause: ReadCause::Verification, addr }))?;
        if header.generation <= self.view_generation {
            self.cache.adopt_clean(&self.device, addr, &bytes);
        }
        Ok(bytes)
    }
}

// A view's buffer-cache identity: unique in the process, and odd, so it cannot
// equal a device's identity, which is an aligned address. A dropped view's
// address can be reused; its identity is not.
static NEXT_VIEW: AtomicUsize = AtomicUsize::new(0);
fn view_identity() -> usize {
    (NEXT_VIEW.fetch_add(1, Ordering::Relaxed) << 1) | 1
}

// Keys retain the format's 4 KiB start address, including nodes not aligned to
// four blocks. Only read_block is exposed to the store; mutation is refused.
struct NodeDevice<'a> {
    device: Retained<'a, dyn BlockDevice + 'a>,
    total_blocks: u64,
    identity: usize,
}
impl BlockDevice for NodeDevice<'_> {
    fn identity(&self) -> usize {
        self.identity
    }
    fn read_block(&self, addr: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let total = commit::partition_blocks(&*self.device).map_err(|_| BlockError::IoError)?;
        if bytes.len() != NODE_SIZE
            || self.total_blocks > total
            || addr < 20
            || addr
                .checked_add(4)
                .is_none_or(|end| end > self.total_blocks.saturating_sub(4))
        {
            return Err(BlockError::OutOfBounds);
        }
        let sector = self.device.block_size();
        let start = addr
            .checked_mul((BLOCK_SIZE / sector) as u64)
            .ok_or(BlockError::OutOfBounds)?;
        // One device request per node miss (E24 ledger 372, #3040).
        self.device.read_blocks(start, NODE_SIZE / sector, bytes)
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
    fn block_size(&self) -> usize {
        NODE_SIZE
    }
    fn num_blocks(&self) -> u64 {
        // The last permissible start is total_blocks - 8 (before ring B).
        self.total_blocks.saturating_sub(7)
    }
    fn flush(&self) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
}

// The borrowed form remains useful for scoped host/core readers; the owned
// form lets an Any + 'static VFS backend retain exactly the same verified store.
enum Retained<'a, T: ?Sized> {
    Borrowed(&'a T),
    Shared(Arc<T>),
}
impl<T: ?Sized> Clone for Retained<'_, T> {
    fn clone(&self) -> Self {
        match self {
            Self::Borrowed(value) => Self::Borrowed(value),
            Self::Shared(value) => Self::Shared(value.clone()),
        }
    }
}
impl<T: ?Sized> Deref for Retained<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Self::Borrowed(value) => value,
            Self::Shared(value) => value,
        }
    }
}

#[cfg(test)]
#[test]
fn d4_eviction_visits_the_same_number_of_entries_at_4k_and_64k() {
    let node = Arc::new(Node::leaf(NodeHeader::default(), Vec::new()));
    assert_eq!(decoded_bytes(&node), MIN_NODE_CHARGE);

    let eviction = |count| {
        let cache = DecodedNodes::new(count * (MIN_NODE_CHARGE + table_slot_bytes()) * DECODED_RAM_DIVISOR);
        let pointer = |i| BlockPtr { addr: 20 + (i as u64) * 4, generation: 1, ..BlockPtr::default() };
        for i in 0..count {
            cache.insert(pointer(i), &node);
        }
        assert_eq!(cache.state.lock().cache.entries.len(), count);
        assert!(cache.get(pointer(0)).unwrap().is_ok());
        assert_eq!(test_adoption::take_victim_visits(), 0);

        cache.insert(pointer(count), &node);
        let visits = test_adoption::take_victim_visits();
        assert!(cache.get(pointer(0)).unwrap().is_ok());
        assert!(cache.get(pointer(1)).is_none());
        assert!(cache.get(pointer(count)).unwrap().is_ok());
        visits
    };
    assert_eq!(eviction(4096), eviction(65536), "entries inspected for one eviction");
}
