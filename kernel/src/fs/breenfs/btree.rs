//! Store-independent B-tree editing for the host writer and transactions.
//!
//! The default store hooks edit in place; transactions supply copy-on-write and
//! detached-node accounting. The caller supplies a private store and root.
//! A fallible store must provide rollback for allocation/put failures;
//! the root is published only after the buffered puts succeed.
use super::preempt::preemption_point;
use super::format::{self, BlockPtr, InternalEntry, Key, LeafItemHeader, NodeHeader, NODE_SIZE};
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

const HEADER: usize = 48;
const CAPACITY: usize = NODE_SIZE - HEADER;
const MAX_PAYLOAD: usize = 6144;
pub(super) const MAX_INTERNAL: usize = 441;
const MAX_HEIGHT: u8 = 8;
const UNKNOWN_PAYLOAD_BYTES: usize = usize::MAX;
/// The most references one FS node holds: an internal node's children, or a
/// leaf's EXTENT items, each a 21-byte slot and a 24-byte extent (at most
/// 363). Copying a shared node takes one reference to each (txn.rs `prepare`).
pub(super) const MAX_REFERENCES: u64 = {
    let extents = CAPACITY / (21 + 24);
    (if extents > MAX_INTERNAL { extents } else { MAX_INTERNAL }) as u64
};

// Host measurement of the production decoder, isolated from parallel tests.
#[cfg(test)]
pub mod measurement {
    extern crate std;
    std::thread_local! {
        static ORPHANS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static PUBLICATION: core::cell::Cell<[[u64; 3]; 2]> = const { core::cell::Cell::new([[0; 3]; 2]) };
        static CHANGES: core::cell::RefCell<Option<alloc::vec::Vec<ChangeWork>>> = const { core::cell::RefCell::new(None) };
        static REFRESH_CALLS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static MUTATIONS: core::cell::Cell<[u64; 8]> = const { core::cell::Cell::new([0; 8]) };
        static DECODES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static LEAF_OCCUPANCIES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static NODE_CACHE: core::cell::Cell<[u64; 2]> = const { core::cell::Cell::new([0; 2]) };
        static ITEMS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static FS_RESERVATIONS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static SPACE_RESERVATIONS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static NODES: core::cell::RefCell<alloc::collections::BTreeSet<u64>> = const {
            core::cell::RefCell::new(alloc::collections::BTreeSet::new())
        };
        static HEIGHT: core::cell::Cell<u8> = const { core::cell::Cell::new(0) };
        static TREE_EDITS: core::cell::Cell<[u64; 2]> = const { core::cell::Cell::new([0; 2]) };
        static RECORDING: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        static HALVINGS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static READ_LEVELS: core::cell::Cell<[[u64; 8]; 2]> = const { core::cell::Cell::new([[0; 8]; 2]) };
    }
    std::thread_local! {
        static FINGER: core::cell::Cell<[u64; 2]> = const { core::cell::Cell::new([0; 2]) };
    }
    /// Finger lookups that found a finger and that did not (`Fingers::find`).
    pub fn take_fingers() -> [u64; 2] { FINGER.with(|n| n.replace([0; 2])) }
    pub(super) fn finger(hit: bool) {
        FINGER.with(|n| { let [hits, misses] = n.get(); n.set([hits + u64::from(hit), misses + u64::from(!hit)]); });
    }
    /// Traversal reads by tree (FS, SPACE) and node level (`read_node`).
    pub fn take_read_levels() -> [[u64; 8]; 2] { READ_LEVELS.with(|n| n.replace([[0; 8]; 2])) }
    pub(super) fn read_level(tree: u8, level: u8) {
        READ_LEVELS.with(|n| {
            let mut counts = n.get();
            counts[usize::from(tree.clamp(1, 2) - 1)][usize::from(level.min(7))] += 1;
            n.set(counts);
        });
    }
    /// Batches this thread retried as their first half because a plan found
    /// a full leaf group (`Files::batches`).
    pub fn take_halvings() -> u64 { HALVINGS.with(|n| n.replace(0)) }
    pub(crate) fn halving() { HALVINGS.with(|n| n.set(n.get() + 1)); }
    /// Whether this thread is inside measurement bookkeeping that allocates.
    /// Heap checks that count or refuse the filesystem's allocations skip
    /// these: they are the harness's, not the code under test.
    pub fn recording() -> bool { RECORDING.try_with(core::cell::Cell::get).unwrap_or(false) }
    /// Completed item edits (insert, replace or delete) per tree type, FS then
    /// SPACE, including edits of a private reservation copy of either tree.
    pub fn take_tree_edits() -> [u64; 2] { TREE_EDITS.with(|n| n.replace([0; 2])) }
    pub(super) fn tree_edit(tree: u8) {
        if let Some(index) = usize::from(tree).checked_sub(1).filter(|&i| i < 2) {
            TREE_EDITS.with(|n| { let mut counts = n.get(); counts[index] += 1; n.set(counts); });
        }
    }
    #[derive(Debug, Default)]
    pub struct EditCost {
        pub reads: u64,
        pub decoded: alloc::collections::BTreeMap<u64, u64>,
        pub encoded: alloc::collections::BTreeMap<u64, u64>,
        pub copies: u64,
        pub checksum_bytes: u64,
        pub slots: u64,
        pub leaf_weight_slots: u64,
    }
    std::thread_local! {
        static EDIT_COST: core::cell::RefCell<alloc::vec::Vec<EditCost>> = const { core::cell::RefCell::new(alloc::vec::Vec::new()) };
    }
    pub fn start_edit_cost() { EDIT_COST.with(|cost| cost.borrow_mut().push(EditCost::default())); }
    pub fn take_edit_cost() -> EditCost { EDIT_COST.with(|cost| cost.borrow_mut().pop().unwrap()) }
    pub(crate) fn edit_cost(f: impl Fn(&mut EditCost)) {
        EDIT_COST.with(|cost| {
            for cost in cost.borrow_mut().iter_mut() { f(cost); }
        });
    }
    #[derive(Clone, Copy, Debug)]
    pub struct ChangeWork { pub height: u8, pub reads: usize, pub writes: usize }
    pub(super) fn changed(work: ChangeWork) {
        CHANGES.with(|rows| { if let Some(rows) = rows.borrow_mut().as_mut() { rows.push(work); } });
    }
    pub fn take_changes() -> alloc::vec::Vec<ChangeWork> {
        CHANGES.with(|rows| rows.replace(Some(alloc::vec::Vec::new())).unwrap_or_default())
    }
    pub(crate) fn refresh_call() { REFRESH_CALLS.with(|n| n.set(n.get() + 1)); }
    pub fn take_refresh_calls() -> u64 { REFRESH_CALLS.with(|n| n.replace(0)) }
    // Reservations, granted/retained/returned blocks, inode writes, node writes,
    // node reads and VNode refresh visits. Host-only; no guest-path cost.
    pub(crate) fn mutation(index: usize, amount: u64) {
        MUTATIONS.with(|cell| { let mut n = cell.get(); n[index] += amount; cell.set(n); });
    }
    pub fn take_mutations() -> [u64; 8] { MUTATIONS.with(|cell| cell.replace([0; 8])) }
    std::thread_local! {
        static ALLOCATIONS_REFUSED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    /// While set, each block allocation a transaction on this thread makes
    /// finds no room in FREE, as on a full volume: space ENOSPC
    /// (DEV-268(2)).
    pub fn refuse_allocations(refused: bool) { ALLOCATIONS_REFUSED.with(|cell| cell.set(refused)); }
    pub(crate) fn allocations_refused() -> bool { ALLOCATIONS_REFUSED.with(core::cell::Cell::get) }
    std::thread_local! {
        static EARLIER_WALKS_REFUSED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    /// While set, each count of a tree's earlier-generation nodes on this
    /// thread (`earlier_nodes`) fails as a read of a cold internal node does
    /// when the heap refuses its decode: ENOMEM (#3586 review).
    pub fn refuse_earlier_walks(refused: bool) { EARLIER_WALKS_REFUSED.with(|cell| cell.set(refused)); }
    pub(super) fn earlier_walks_refused() -> bool { EARLIER_WALKS_REFUSED.with(core::cell::Cell::get) }
    // Materialized result payloads, decoder invocations and decoded item visits,
    // separately for FS and SPACE. Reset immediately before production fsync.
    pub fn orphan_visit() { ORPHANS.with(|n| n.set(n.get()+1)); }
    pub fn orphan_visits() -> u64 { ORPHANS.with(|n| n.get()) }
    pub fn publication_counts() -> [[u64; 3]; 2] { PUBLICATION.with(|c| c.get()) }
    pub fn take_publication() -> [[u64; 3]; 2] {
        PUBLICATION.with(|c| c.replace([[0; 3]; 2]))
    }
    pub(super) fn publication(tree: u8, column: usize, amount: u64) {
        PUBLICATION.with(|c| {
            let mut counts = c.get();
            counts[usize::from(tree - 1)][column] += amount;
            c.set(counts);
        });
    }
    pub fn take_decodes() -> u64 {
        DECODES.with(|count| count.replace(0))
    }
    pub(super) fn decoded() {
        DECODES.with(|count| count.set(count.get() + 1));
    }
    pub fn take_leaf_occupancies() -> u64 {
        LEAF_OCCUPANCIES.with(|count| count.replace(0))
    }
    pub(super) fn leaf_occupancy() {
        LEAF_OCCUPANCIES.with(|count| count.set(count.get() + 1));
    }
    pub fn take_node_cache() -> [u64; 2] {
        NODE_CACHE.with(|count| count.replace([0; 2]))
    }
    pub(crate) fn node_cache_lookup(hit: bool) {
        NODE_CACHE.with(|count| {
            let [lookups, misses] = count.get();
            count.set([lookups + 1, misses + u64::from(!hit)]);
        });
    }
    pub(super) fn node(addr: u64, level: u8) {
        RECORDING.with(|recording| recording.set(true));
        NODES.with(|nodes| { nodes.borrow_mut().insert(addr); });
        RECORDING.with(|recording| recording.set(false));
        HEIGHT.with(|height| height.set(height.get().max(level + 1)));
    }
    pub fn take_geometry() -> (usize, u8) {
        let nodes = NODES.with(|nodes| core::mem::take(&mut *nodes.borrow_mut()).len());
        (nodes, HEIGHT.with(|height| height.replace(0)))
    }
    pub(super) fn items(n: u64) { ITEMS.with(|count| count.set(count.get() + n)); }
    pub(super) fn reservation(space: bool) {
        let visit = |count: &core::cell::Cell<u64>| count.set(count.get() + 1);
        if space { SPACE_RESERVATIONS.with(visit); } else { FS_RESERVATIONS.with(visit); }
    }
    pub fn take_work() -> [u64; 4] {
        [take_decodes(), ITEMS.with(|n| n.replace(0)), FS_RESERVATIONS.with(|n| n.replace(0)),
            SPACE_RESERVATIONS.with(|n| n.replace(0))]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Store,
    Read(ReadFailure),
    Format(format::Error),
    InvalidNode,
    PayloadTooLarge,
    HeightLimit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadCause {
    Device,
    Ahci(crate::block::read_failure::AhciReadError),
    Driver(crate::block::read_failure::VirtioReadFailure),
    /// A loop device refused a caller that a kill has claimed, and issued
    /// no request (`BlockError::KillClaimed`).
    KillClaimed,
    Verification,
    Allocation,
    /// A no-wait pass found the node absent from memory and recorded it
    /// for a read with the mount lock released (E2 design 7.2). It maps to
    /// EAGAIN and is not recorded as a metadata failure.
    Deferred,
}
impl From<crate::block::BlockError> for ReadCause {
    fn from(error: crate::block::BlockError) -> Self {
        use crate::block::BlockError;
        match error {
            BlockError::AhciRead(error) => Self::Ahci(error),
            BlockError::VirtioRead(failure) => Self::Driver(failure),
            BlockError::OutOfMemory => Self::Allocation,
            BlockError::KillClaimed => Self::KillClaimed,
            _ => Self::Device,
        }
    }
}
impl ReadCause {
    pub(crate) fn pre_issue(self) -> bool {
        matches!(self, Self::Ahci(error) if error.pre_issue()) || self == Self::KillClaimed
    }

    /// Whether the request ended for want of memory, or in the wait for its
    /// turn, before the device took it. It says nothing about the device or
    /// what is on it, and can work when it is made again.
    pub(crate) fn refused(self) -> bool {
        match self {
            Self::Ahci(error) => error.refused(),
            Self::Driver(failure) => failure.pre_issue(),
            Self::KillClaimed | Self::Allocation => true,
            Self::Device | Self::Verification | Self::Deferred => false,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::KillClaimed => "io-context",
            cause if cause.pre_issue() => "pre-issue",
            Self::Driver(failure) if failure.memory_refused() => "allocation",
            Self::Driver(failure) if failure.context_refused() => "io-context",
            Self::Device | Self::Ahci(_) | Self::Driver(_) => "device-read",
            Self::Verification => "verification",
            Self::Allocation => "allocation",
            Self::Deferred => "deferred",
        }
    }
}
impl core::fmt::Display for ReadCause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.name())?;
        match self {
            Self::Ahci(error) => write!(f, " {error}")?,
            Self::Driver(failure) => write!(f, " {failure}")?,
            _ => {}
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadFailure {
    pub cause: ReadCause,
    pub addr: u64,
}
impl Error {
    pub fn at_node(self, addr: u64) -> Self {
        match self {
            Self::Read(_) => self,
            _ => Self::Read(ReadFailure { cause: ReadCause::Verification, addr }),
        }
    }
}
impl Error {
    /// The heap refused memory a step needs, before that step changed
    /// anything (E1-15). It maps to ENOMEM and is not a metadata failure.
    pub fn allocation(addr: u64) -> Self {
        Self::Read(ReadFailure { cause: ReadCause::Allocation, addr })
    }
}
impl From<format::Error> for Error {
    fn from(error: format::Error) -> Self {
        match error {
            format::Error::NoMemory => Self::allocation(0),
            _ => Self::Format(error),
        }
    }
}

/// Addresses name four-block nodes. `alloc` reserves a fresh, disjoint address;
/// `put` replaces the bytes at that address, and `get` returns its encoded node.
/// Allocation and reclamation policy belong to the caller, not the B-tree.
pub trait NodeStore {
    const METER_POINT_LOOKUPS: bool = false;
    fn get(&self, addr: u64) -> Result<Vec<u8>, Error>;
    /// Immutable stores may retain a verified decoding, keyed by the
    /// complete parent pointer. Mutable stores decode their current bytes.
    fn read_node(&self, ptr: BlockPtr) -> Result<Arc<Node>, Error> {
        decode_node(&self.get(ptr.addr)?, ptr)
    }
    fn put(&mut self, addr: u64, bytes: Vec<u8>) -> Result<(), Error>;
    fn alloc(&mut self) -> Result<u64, Error>;
    /// Recovery meters charge work before visiting or editing items.
    fn item_work(&self, _: u64) -> Result<(), Error> { Ok(()) }
    fn fetch_work(&self) -> Result<(), Error> { Ok(()) }
    fn memory_work(&self, _: usize) -> Result<(), Error> { Ok(()) }
    fn edit_work(&mut self, _: u8) -> Result<(), Error> { self.item_work(1) }
    /// The store's search fingers (`Fingers`), if it keeps them.
    fn fingers(&self) -> Option<Fingers<'_>> { None }

    /// In-memory transaction stores stage nodes with checksum-free pointers.
    /// Publication resolves these pointers and encodes each final node once.
    fn stages_decoded(&self) -> bool { false }
    /// Give the editor exclusive ownership of an unshared private node.
    /// A failed edit poisons the transaction holding such nodes.
    fn take_decoded(&mut self, ptr: BlockPtr) -> Result<Arc<Node>, Error> {
        self.read_node(ptr)
    }
    fn put_decoded(&mut self, _: Node) -> Result<(), Error> { Err(Error::Store) }
    /// Called for a successful item change. COW copies and rebalances do not
    /// alter item totals.
    fn item_changed(&mut self, _: Key, _: Option<&[u8]>, _: Option<&[u8]>) -> Result<(), Error> {
        Ok(())
    }
    /// Called top-down before modifying a node, including rebalance siblings.
    /// A transaction may replace its address/generation and transfer references.
    fn prepare_node(&mut self, _: &mut Node) -> Result<(), Error> { Ok(()) }
    /// The node's outgoing references have been transferred or removed already.
    fn retire(&mut self, _header: NodeHeader) -> Result<(), Error> {
        Ok(())
    }
    /// Stage a written node without a new allocation (DEV-79(3b)).
    fn put_decoded_arc(&mut self, node: Arc<Node>) -> Result<(), Error> {
        self.put_decoded(Arc::try_unwrap(node).unwrap_or_else(|node| (*node).clone()))
    }
    /// The reservation pool the next change draws on, if the store has one.
    fn take_pool(&mut self) -> Option<EditPool> { None }
    fn return_pool(&mut self, _: EditPool) {}
    /// How a change will treat `node` (see `plan`). `incremented`: the
    /// node's parent is a shared copy, which takes a reference to it first.
    /// A transaction also reads here what `prepare_node` will need.
    fn plan_node(&mut self, _: &Node, _: bool) -> Result<Planned, Error> {
        Ok(Planned { owned: false, increments: false, moves: false })
    }
    /// Give the store's own unshared copy of `ptr` room for `room` more
    /// entries. False if the store holds no such copy.
    fn reserve_owned(&mut self, _: BlockPtr, _: usize) -> Result<bool, Error> { Ok(false) }
    /// The store's own unshared node at `ptr`, which `take_decoded` hands
    /// over without a copy, if the store holds one. A planned merge reads it
    /// before taking it (`merge_needs`).
    fn unshared(&self, _: BlockPtr) -> Option<&Arc<Node>> { None }
    /// Before a planned merge copies `node`, a shared node no plan sized:
    /// read what `prepare_node` will need for it, and say whether moving it,
    /// and releasing it after the merge, fit the room the store reserved. A
    /// refusal leaves the store's contents unchanged.
    fn prepare_move(&mut self, _: &Node) -> Result<bool, Error> { Ok(false) }
}

pub struct Node {
    pub(super) header: NodeHeader,
    pub(super) items: Vec<(Key, Value)>,
    pub(super) children: Vec<InternalEntry>,
    // Read-only traversals do not need occupancy. An edit initializes this
    // length on demand, and exclusive edits maintain it thereafter.
    payload_bytes: AtomicUsize,
}
impl Clone for Node {
    fn clone(&self) -> Self {
        Self {
            header: self.header,
            items: self.items.clone(),
            children: self.children.clone(),
            payload_bytes: AtomicUsize::new(self.payload_bytes.load(Ordering::Relaxed)),
        }
    }
}
impl Node {
    pub(super) fn leaf_room(&self) -> Option<usize> {
        (self.header.level == 0).then(|| CAPACITY - self.used())
    }

    fn empty(header: NodeHeader) -> Self {
        Self { header, items: Vec::new(), children: Vec::new(), payload_bytes: AtomicUsize::new(0) }
    }

    pub(super) fn leaf(header: NodeHeader, items: Vec<(Key, Value)>) -> Self {
        debug_assert_eq!(header.level, 0);
        let payload_bytes = items.iter().map(|(_, value)| value.len()).sum();
        Self { header, items, children: Vec::new(), payload_bytes: AtomicUsize::new(payload_bytes) }
    }

    fn payload_bytes(&self) -> usize {
        let cached = self.payload_bytes.load(Ordering::Relaxed);
        if cached != UNKNOWN_PAYLOAD_BYTES {
            return cached;
        }
        #[cfg(test)]
        {
            measurement::leaf_occupancy();
            measurement::edit_cost(|cost| cost.leaf_weight_slots += self.items.len() as u64);
        }
        let bytes = self.items.iter().map(|(_, value)| value.len()).sum();
        // While the node is shared, its items are immutable. Any concurrent
        // initialization computes the same length.
        self.payload_bytes.store(bytes, Ordering::Relaxed);
        bytes
    }

    pub(super) fn replace_payload(&mut self, index: usize, value: Value) {
        let bytes = self.payload_bytes();
        let old = &mut self.items[index].1;
        *self.payload_bytes.get_mut() = bytes - old.len() + value.len();
        *old = value;
    }

    /// A copy whose item and child lists are allocated fallibly. The items
    /// share their values' buffers.
    pub fn try_clone(&self) -> Result<Self, Error> {
        let refused = |_| Error::allocation(self.header.addr);
        let mut items = Vec::new();
        items.try_reserve_exact(self.items.len()).map_err(refused)?;
        items.extend(self.items.iter().cloned());
        let mut children = Vec::new();
        children.try_reserve_exact(self.children.len()).map_err(refused)?;
        children.extend_from_slice(&self.children);
        Ok(Self { header: self.header, items, children,
            payload_bytes: AtomicUsize::new(self.payload_bytes.load(Ordering::Relaxed)) })
    }
}

/// An item's payload: a range of one shared, immutable buffer (DEV-88(2)).
/// A decoded leaf's items share one copy of its payload area, and a planned
/// change copies its new value before the operation's first change, so
/// neither a decode nor an edit allocates per item. Both the buffer and its
/// `Arc` are allocated fallibly.
#[derive(Clone)]
pub struct Value {
    bytes: Arc<Vec<u8>>,
    start: u32,
    end: u32,
}
impl Value {
    fn buffer(bytes: &[u8], addr: u64) -> Result<Arc<Vec<u8>>, Error> {
        let mut copy = Vec::new();
        copy.try_reserve_exact(bytes.len()).map_err(|_| Error::allocation(addr))?;
        copy.extend_from_slice(bytes);
        Arc::try_new(copy).map_err(|_| Error::allocation(addr))
    }
    /// A value holding its own copy of `bytes`.
    pub fn copy(bytes: &[u8]) -> Result<Self, Error> {
        let end = u32::try_from(bytes.len()).map_err(|_| Error::PayloadTooLarge)?;
        Ok(Self { bytes: Self::buffer(bytes, 0)?, start: 0, end })
    }
    fn range(bytes: &Arc<Vec<u8>>, start: usize, end: usize) -> Self {
        Self { bytes: bytes.clone(), start: start as u32, end: end as u32 }
    }
    /// The shared buffer's identity and size, for cache accounting.
    pub fn buffer_id(&self) -> (*const Vec<u8>, usize) {
        (Arc::as_ptr(&self.bytes), self.bytes.capacity())
    }
}
impl core::ops::Deref for Value {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[self.start as usize..self.end as usize]
    }
}
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl core::fmt::Debug for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        (**self).fmt(f)
    }
}

pub(crate) fn decode_node(bytes: &[u8], ptr: BlockPtr) -> Result<Arc<Node>, Error> {
    NodeHeader::decode(bytes)?;
    decode_verified_node::<true>(bytes, ptr)
}

// Only for bytes already CRC-verified by the mount's whole-node buffer cache.
// Edit-side loads can cache occupancy while decoding to avoid a separate walk.
pub(super) fn decode_verified_node<const CACHE_OCCUPANCY: bool>(
    bytes: &[u8], ptr: BlockPtr,
) -> Result<Arc<Node>, Error> {
    Arc::try_new(decode::<CACHE_OCCUPANCY>(bytes, ptr, NodeHeader::decode_verified(bytes)?)?)
        .map_err(|_| Error::allocation(ptr.addr))
}

// Bounds and parent identity belong to this traversal, not to the cached node.
// Recheck them even when the exact node/pointer was verified on an earlier path.
fn read_node<S: NodeStore>(
    store: &S,
    ptr: BlockPtr,
    root: bool,
    lower: Option<Key>,
    upper: Option<Key>,
) -> Result<Arc<Node>, Error> {
    #[cfg(test)]
    { measurement::mutation(6, 1); measurement::edit_cost(|c| c.reads += 1); }
    let node = store.read_node(ptr)?;
    #[cfg(test)]
    measurement::read_level(node.header.tree, node.header.level);
    check_bounds(&node, root, lower, upper)?;
    Ok(node)
}
pub(super) fn check_bounds(node: &Node, root: bool, lower: Option<Key>, upper: Option<Key>) -> Result<(), Error> {
    if (node.len() == 0 && !root)
        || (node.len() != 0
            && (lower.is_some_and(|k| node.key(0) < k)
                || upper.is_some_and(|k| node.key(node.len() - 1) >= k)))
    {
        return Err(Error::InvalidNode.at_node(node.header.addr));
    }
    Ok(())
}
impl Node {
    fn len(&self) -> usize {
        if self.header.level == 0 {
            self.items.len()
        } else {
            self.children.len()
        }
    }
    fn key(&self, i: usize) -> Key {
        if self.header.level == 0 {
            self.items[i].0
        } else {
            self.children[i].key
        }
    }
    fn weight(&self, i: usize) -> usize {
        if self.header.level == 0 {
            #[cfg(test)]
            measurement::edit_cost(|cost| cost.leaf_weight_slots += 1);
            21 + self.items[i].1.len()
        } else {
            37
        }
    }
    fn used(&self) -> usize {
        if self.header.level == 0 {
            #[cfg(test)]
            measurement::leaf_occupancy();
            21 * self.items.len() + self.payload_bytes()
        } else {
            37 * self.children.len()
        }
    }
    fn fits(&self) -> bool {
        self.used() <= CAPACITY && (self.header.level == 0 || self.len() <= MAX_INTERNAL)
    }
    pub(super) fn child(&self, i: usize) -> BlockPtr {
        let e = self.children[i];
        BlockPtr {
            addr: e.child_addr,
            generation: e.child_generation,
            csum: e.child_csum,
            level: self.header.level - 1,
        }
    }
    fn route(&self, key: Key) -> usize {
        self.children
            .partition_point(|e| e.key <= key)
            .saturating_sub(1)
    }
    pub(super) fn private_ptr(&self) -> BlockPtr {
        BlockPtr { addr: self.header.addr, generation: self.header.generation,
            level: self.header.level, csum: 0 }
    }
    pub(super) fn encode(&self) -> Result<(BlockPtr, Vec<u8>), Error> {
        let cached_bytes = self.payload_bytes();
        if cached_bytes > CAPACITY || !self.fits() || self.header.level >= MAX_HEIGHT {
            return Err(Error::InvalidNode);
        }
        #[cfg(test)]
        measurement::edit_cost(|c| {
            *c.encoded.entry(self.header.addr).or_default() += 1;
            c.slots += self.len() as u64;
        });
        let mut bytes = node_buffer(self.header.addr, 0u8)?;
        let header = NodeHeader { nitems: self.len() as u16, ..self.header };
        let mut payload_bytes = 0;
        if self.header.level == 0 {
            for (i, (key, value)) in self.items.iter().enumerate() {
                let data_len = value.len();
                payload_bytes += data_len;
                // fits() reserved space for the cached count and the item headers.
                if payload_bytes > cached_bytes {
                    return Err(Error::InvalidNode);
                }
                let tail = NODE_SIZE - payload_bytes;
                bytes[tail..tail + data_len].copy_from_slice(value);
                bytes[HEADER + i * 21..HEADER + (i + 1) * 21].copy_from_slice(
                    &LeafItemHeader {
                        key: *key,
                        data_off: tail as u16,
                        data_len: data_len as u16,
                    }
                    .encode(),
                );
            }
        } else {
            for (i, entry) in self.children.iter().enumerate() {
                bytes[HEADER + i * 37..HEADER + (i + 1) * 37].copy_from_slice(&entry.encode());
            }
        }
        if payload_bytes != cached_bytes {
            return Err(Error::InvalidNode);
        }
        header.encode(&mut bytes)?;
        Ok((
            BlockPtr {
                addr: self.header.addr,
                generation: self.header.generation,
                level: self.header.level,
                csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            },
            bytes,
        ))
    }
}

fn node_buffer<T: Copy>(addr: u64, initial: T) -> Result<Vec<T>, Error> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(NODE_SIZE).map_err(|_| Error::Read(ReadFailure {
        addr,
        cause: ReadCause::Allocation,
    }))?;
    buffer.resize(NODE_SIZE, initial);
    Ok(buffer)
}

#[cfg(test)]
#[test]
fn encode_rejects_wrong_leaf_payload_bytes() {
    let mut leaf = new_leaf(1, [0; 16], 1, Key::default(), b"x").unwrap();
    let node = Arc::get_mut(&mut leaf).unwrap();
    node.header.addr = NODE_SIZE as u64;
    for wrong_count in [0, 2] {
        *node.payload_bytes.get_mut() = wrong_count;
        assert!(
            matches!(node.encode(), Err(Error::InvalidNode)),
            "encode accepted a cached count of {wrong_count} for a one-byte payload",
        );
    }
}

fn decode<const CACHE_OCCUPANCY: bool>(
    bytes: &[u8], ptr: BlockPtr, header: NodeHeader,
) -> Result<Node, Error> {
    #[cfg(test)]
    measurement::decoded();
    if bytes.len() != NODE_SIZE { return Err(Error::InvalidNode); }
    #[cfg(test)]
    measurement::node(header.addr, header.level);
    #[cfg(test)]
    {
        measurement::publication(header.tree, 1, 1);
        measurement::publication(header.tree, 2, u64::from(header.nitems));
    }
    let n = usize::from(header.nitems);
    #[cfg(test)]
    measurement::edit_cost(|c| {
        *c.decoded.entry(ptr.addr).or_default() += 1;
        c.slots += n as u64;
    });
    #[cfg(test)]
    measurement::items(n as u64);
    if header.addr != ptr.addr
        || header.generation != ptr.generation
        || header.level != ptr.level
        || ptr.csum != u32::from_le_bytes(bytes[8..12].try_into().unwrap())
        || header.level >= MAX_HEIGHT
        || !(1..=2).contains(&header.tree)
        || header.generation == 0
        || (n == 0 && header.level != 0)
        || (header.level > 0 && n > MAX_INTERNAL)
    {
        return Err(Error::InvalidNode);
    }
    let width = if header.level == 0 { 21 } else { 37 };
    let end = HEADER + n * width;
    if end > NODE_SIZE {
        return Err(Error::InvalidNode);
    }
    let mut used = node_buffer(header.addr, false)?;
    used[..end].fill(true);
    let mut node = Node::empty(header);
    let reserved = if header.level == 0 { node.items.try_reserve_exact(n) }
        else { node.children.try_reserve_exact(n) };
    reserved.map_err(|_| Error::allocation(header.addr))?;
    // A leaf's payloads lie after its item headers: one copy of that
    // area backs each item (DEV-88(2)).
    let payloads = if header.level == 0 && n != 0 {
        if CACHE_OCCUPANCY {
            #[cfg(test)]
            measurement::leaf_occupancy();
        } else {
            *node.payload_bytes.get_mut() = UNKNOWN_PAYLOAD_BYTES;
        }
        Some(Value::buffer(&bytes[end..], header.addr)?)
    } else {
        None
    };
    for i in 0..n {
        let start = HEADER + i * width;
        let key = Key::decode(&bytes[start..start + 17])?;
        if i > 0 && node.key(i - 1) >= key {
            return Err(Error::InvalidNode);
        }
        if header.level == 0 {
            let h = LeafItemHeader::decode(&bytes[start..start + 21])?;
            let lo = usize::from(h.data_off);
            let hi = lo + usize::from(h.data_len);
            if usize::from(h.data_len) > MAX_PAYLOAD
                || lo < end
                || hi > NODE_SIZE
                || used[lo..hi].iter().any(|v| *v)
            {
                return Err(Error::InvalidNode);
            }
            used[lo..hi].fill(true);
            let payloads = payloads.as_ref().ok_or(Error::InvalidNode)?;
            node.items.push((key, Value::range(payloads, lo - end, hi - end)));
            if CACHE_OCCUPANCY {
                *node.payload_bytes.get_mut() += hi - lo;
            }
        } else {
            let entry = InternalEntry::decode(&bytes[start..start + 37])?;
            if entry.child_generation > header.generation {
                return Err(Error::InvalidNode);
            }
            node.children.push(entry);
        }
    }
    if bytes.iter().zip(used).any(|(v, u)| !u && *v != 0) {
        return Err(Error::InvalidNode);
    }
    Ok(node)
}

fn entry(key: Key, ptr: BlockPtr) -> InternalEntry {
    InternalEntry {
        key,
        child_addr: ptr.addr,
        child_generation: ptr.generation,
        child_csum: ptr.csum,
    }
}
fn same_tree(parent: &Node, child: &Node) -> Result<(), Error> {
    if child.header.tree != parent.header.tree || child.header.fs_uuid != parent.header.fs_uuid {
        return Err(Error::InvalidNode);
    }
    Ok(())
}

/// Make a root leaf holding one item. The leaf is built before its address
/// is allocated, so a refusal leaves the store unchanged (DEV-79(3b)).
pub fn create_with<S: NodeStore>(
    store: &mut S,
    tree: u8,
    fs_uuid: [u8; 16],
    generation: u64,
    key: Key,
    value: &[u8],
) -> Result<BlockPtr, Error> {
    if !(1..=2).contains(&tree) || generation == 0 {
        return Err(Error::InvalidNode);
    }
    if value.len() > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge);
    }
    if !store.stages_decoded() {
        let mut root = create(store, tree, fs_uuid, generation)?;
        insert(store, &mut root, key, value)?;
        return Ok(root);
    }
    let node = new_leaf(tree, fs_uuid, generation, key, value)?;
    place_leaf(store, node, key, value)
}
/// `create_with`'s root leaf, built before its address is allocated, so a
/// caller can make the new tree's allocations before its first change
/// (DEV-79(3b)).
pub fn new_leaf(tree: u8, fs_uuid: [u8; 16], generation: u64, key: Key, value: &[u8]) -> Result<Arc<Node>, Error> {
    let refused = Error::allocation(0);
    let mut items = Vec::new();
    items.try_reserve_exact(1).map_err(|_| refused)?;
    items.push((key, Value::copy(value)?));
    Arc::try_new(Node::leaf(
        NodeHeader { tree, fs_uuid, generation, addr: 0, level: 0, nitems: 0 },
        items,
    )).map_err(|_| refused)
}
/// Give `new_leaf`'s node its address and stage it as a tree's root.
pub fn place_leaf<S: NodeStore>(store: &mut S, mut node: Arc<Node>, key: Key, value: &[u8]) -> Result<BlockPtr, Error> {
    #[cfg(test)]
    let tree = node.header.tree;
    let addr = store.alloc()?;
    Arc::get_mut(&mut node).ok_or(Error::Store)?.header.addr = addr;
    let ptr = node.private_ptr();
    store.put_decoded_arc(node)?;
    store.item_changed(key, None, Some(value))?;
    #[cfg(test)]
    measurement::tree_edit(tree);
    Ok(ptr)
}

/// Make an empty root leaf. The format's item-type/payload semantics are a layer
/// above this generic tree; here both FS and SPACE trees use the same machinery.
pub fn create<S: NodeStore>(
    store: &mut S,
    tree: u8,
    fs_uuid: [u8; 16],
    generation: u64,
) -> Result<BlockPtr, Error> {
    if !(1..=2).contains(&tree) || generation == 0 {
        return Err(Error::InvalidNode);
    }
    let node = Node::empty(NodeHeader {
        tree,
        fs_uuid,
        generation,
        addr: store.alloc()?,
        level: 0,
        nitems: 0,
    });
    let ptr = if store.stages_decoded() {
        let ptr = node.private_ptr();
        store.put_decoded(node)?;
        ptr
    } else {
        let (ptr, bytes) = node.encode()?;
        store.put(ptr.addr, bytes)?;
        ptr
    };
    Ok(ptr)
}

/// Fingers a store keeps for each transaction (DEV-334(3)A).
pub const FINGERS: usize = 4;

/// A search finger: the lowest internal node a descent from `root` passed
/// through, and the bounds the descent checked it against. A descent from
/// the same root reaches that node for any key in `lower..upper` (each
/// ancestor routed by keys at or below `lower`, and `upper` is the nearest
/// next key on the path), so while the nodes under the root are unchanged a
/// search for such a key starts there. It names the node by pointer and
/// holds no reference to it, so a private node's owner sees it unshared.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Finger {
    root: BlockPtr,
    /// The store's node stamp when the descent ran (`Fingers::stamp`).
    stamp: u64,
    node: BlockPtr,
    lower: Option<Key>,
    upper: Option<Key>,
}

impl Finger {
    fn covers(&self, first: Key, last: Key) -> bool {
        self.lower.is_none_or(|lower| lower <= first) && self.upper.is_none_or(|upper| last < upper)
    }
}

/// A transaction's search fingers (`Finger`), replaced oldest first.
#[derive(Default)]
pub struct FingerSlots {
    slots: core::cell::Cell<[Option<Finger>; FINGERS]>,
    next: core::cell::Cell<usize>,
}

/// The fingers of a store whose nodes change only with `stamp`: a store
/// moves its stamp whenever a node it resolves changes, so a finger taken
/// at another stamp is not followed.
pub struct Fingers<'a> {
    pub slots: &'a FingerSlots,
    pub stamp: u64,
}

impl Fingers<'_> {
    /// A finger under `root` whose node holds the keys `first..=last`.
    fn find(&self, root: BlockPtr, first: Key, last: Key) -> Option<Finger> {
        let found = self.slots.slots.get().into_iter().flatten()
            .find(|finger| finger.root == root && finger.stamp == self.stamp && finger.covers(first, last));
        #[cfg(test)]
        measurement::finger(found.is_some());
        found
    }
    fn record(&self, root: BlockPtr, node: BlockPtr, lower: Option<Key>, upper: Option<Key>) {
        let finger = Finger { root, stamp: self.stamp, node, lower, upper };
        let mut slots = self.slots.slots.get();
        if slots.contains(&Some(finger)) {
            return;
        }
        let next = self.slots.next.get() % FINGERS;
        slots[next] = Some(finger);
        self.slots.slots.set(slots);
        self.slots.next.set(next + 1);
    }
}

/// Where a point search starts: at a finger's node, or at the root.
fn search_start<S: NodeStore>(
    store: &S,
    fingers: Option<&Fingers<'_>>,
    root: BlockPtr,
    key: Key,
) -> Result<(Arc<Node>, Option<Key>), Error> {
    if let Some(finger) = fingers.and_then(|fingers| fingers.find(root, key, key)) {
        return Ok((read_node(store, finger.node, false, finger.lower, finger.upper)?, finger.upper));
    }
    Ok((read_node(store, root, true, None, None)?, None))
}

pub fn search<S: NodeStore>(store: &S, root: BlockPtr, key: Key) -> Result<Option<Vec<u8>>, Error> {
    let fingers = store.fingers();
    let (mut node, mut upper) = search_start(store, fingers.as_ref(), root, key)?;
    while node.header.level > 0 {
        if S::METER_POINT_LOOKUPS {
            store.item_work(u64::from(node.len().max(1).ilog2()) + 2)?;
        }
        let i = node.route(key);
        if key < node.key(0) {
            return Ok(None);
        }
        let lower = Some(node.key(i));
        upper = node.children.get(i + 1).map(|e| e.key).or(upper);
        let ptr = node.child(i);
        let child = read_node(store, ptr, false, lower, upper)?;
        same_tree(&node, &child)?;
        if child.header.level == 1 {
            if let Some(fingers) = &fingers { fingers.record(root, ptr, lower, upper); }
        }
        node = child;
    }
    if S::METER_POINT_LOOKUPS {
        store.item_work(u64::from(node.len().max(1).ilog2()) + 1)?;
    }
    let Ok(i) = node.items.binary_search_by_key(&key, |e| e.0) else {
        return Ok(None);
    };
    #[cfg(test)]
    measurement::publication(node.header.tree, 0, 1);
    Ok(Some(format::copied(&node.items[i].1)?))
}

/// The generation that wrote the leaf `key` belongs in.
pub fn leaf_generation<S: NodeStore>(store: &S, root: BlockPtr, key: Key) -> Result<u64, Error> {
    let mut node = read_node(store, root, true, None, None)?;
    let mut upper = None;
    while node.header.level > 0 {
        let i = node.route(key);
        upper = node.children.get(i + 1).map(|e| e.key).or(upper);
        let child = read_node(store, node.child(i), false, Some(node.key(i)), upper)?;
        same_tree(&node, &child)?;
        node = child;
    }
    Ok(node.header.generation)
}

/// Look `key` up without copying its value (DEV-79(3b)). `found` sees the
/// root's tree and the item's payload, if present.
pub fn search_in<S: NodeStore, R>(
    store: &S,
    root: BlockPtr,
    key: Key,
    found: impl FnOnce(u8, Option<&Value>) -> R,
) -> Result<R, Error> {
    let fingers = store.fingers();
    let (mut node, mut upper) = search_start(store, fingers.as_ref(), root, key)?;
    let tree = node.header.tree;
    while node.header.level > 0 {
        if S::METER_POINT_LOOKUPS {
            store.item_work(u64::from(node.len().max(1).ilog2()) + 2)?;
        }
        let i = node.route(key);
        if key < node.key(0) {
            return Ok(found(tree, None));
        }
        let lower = Some(node.key(i));
        upper = node.children.get(i + 1).map(|e| e.key).or(upper);
        let ptr = node.child(i);
        let child = read_node(store, ptr, false, lower, upper)?;
        same_tree(&node, &child)?;
        if child.header.level == 1 {
            if let Some(fingers) = &fingers { fingers.record(root, ptr, lower, upper); }
        }
        node = child;
    }
    if S::METER_POINT_LOOKUPS {
        store.item_work(u64::from(node.len().max(1).ilog2()) + 1)?;
    }
    let item = node.items.binary_search_by_key(&key, |e| e.0).ok().map(|i| &node.items[i].1);
    Ok(found(tree, item))
}

/// Read and count the nodes of a whole tree, for the space bound.
pub(super) fn tree_nodes<S: NodeStore>(store: &S, root: BlockPtr) -> Result<u64, Error> {
    #[cfg(test)]
    measurement::reservation(true);
    let node = store.read_node(root)?;
    let mut count = 1;
    for i in 0..node.children.len() {
        preemption_point();
        count += tree_nodes(store, node.child(i))?;
    }
    Ok(count)
}

/// Read each node whose key range can hold a key in `lower..=upper`, and the
/// node on either side of them at each level, which a merge can need: what
/// an edit of those keys reads.
pub(super) fn read_range_nodes<S: NodeStore>(store: &S, root: BlockPtr, lower: Key, upper: Key) -> Result<(), Error> {
    let node = store.read_node(root)?;
    let (from, through) = child_range(&node, lower, upper);
    for i in from.saturating_sub(1)..(through + 1).min(node.children.len()) {
        preemption_point();
        read_range_nodes(store, node.child(i), lower, upper)?;
    }
    Ok(())
}

/// The children that can hold a key in `lower..=upper`: child i can when its
/// first key is at most `upper` and the next child's is at least `lower`, so
/// from the last one starting below `lower` up to the last one starting at
/// or below `upper`. The children are sorted, so two binary searches find them.
fn child_range(node: &Node, lower: Key, upper: Key) -> (usize, usize) {
    let below = node.children.partition_point(|child| child.key < lower);
    (below.saturating_sub(1), node.children.partition_point(|child| child.key <= upper))
}

/// Each node from a generation other than `generation` whose key range can
/// hold the items of an object in `first..=last`, by address: the nodes a
/// sorted apply of keys of those objects can copy (BreenFS v2 design 7.1).
/// Leaves are named by their parents' pointers and are not read. `each`
/// returns false to stop the walk, which then returns false.
pub(super) fn object_nodes<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    (first, last): (u64, u64),
    generation: u64,
    each: &mut dyn FnMut(u64) -> bool,
) -> Result<bool, Error> {
    let lower = Key { object: first, item_type: 0, offset: 0 };
    let upper = Key { object: last, item_type: u8::MAX, offset: u64::MAX };
    range_nodes(store, root, lower, upper, generation, each)
}

/// `object_nodes` for the keys in `lower..=upper`.
pub(super) fn range_nodes<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
    generation: u64,
    each: &mut dyn FnMut(u64) -> bool,
) -> Result<bool, Error> {
    if root.generation != generation && !each(root.addr) {
        return Ok(false);
    }
    if root.level == 0 {
        return Ok(true);
    }
    let node = store.read_node(root)?;
    let (from, through) = child_range(&node, lower, upper);
    for i in from..through {
        preemption_point();
        if !range_nodes(store, node.child(i), lower, upper, generation, each)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A tree's nodes from generations before `generation`, while they stay
/// within `budget` (an empty result past it). A leaf counts by its parent's pointer, so only internal
/// nodes are read: about one read per 441 nodes counted.
pub(super) fn earlier_nodes<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    generation: u64,
    budget: u64,
) -> Result<Option<u64>, Error> {
    fn walk<S: NodeStore>(store: &S, ptr: BlockPtr, generation: u64, budget: u64, count: &mut u64)
        -> Result<bool, Error>
    {
        *count += u64::from(ptr.generation != generation);
        if *count > budget { return Ok(false); }
        if ptr.level == 0 { return Ok(true); }
        let node = store.read_node(ptr)?;
        for i in 0..node.children.len() {
            preemption_point();
            if !walk(store, node.child(i), generation, budget, count)? { return Ok(false); }
        }
        Ok(true)
    }
    #[cfg(test)]
    if measurement::earlier_walks_refused() {
        return Err(Error::Read(ReadFailure { cause: ReadCause::Allocation, addr: root.addr }));
    }
    let mut count = 0;
    Ok(walk(store, root, generation, budget, &mut count)?.then_some(count))
}

/// A growing item can add at most one child to the existing internal root.
pub(super) fn may_grow_root<S: NodeStore>(store: &S, root: BlockPtr, growing_items: usize) -> Result<bool, Error> {
    Ok(root.level == 0 || store.read_node(root)?.children.len() + growing_items > MAX_INTERNAL)
}

#[derive(Clone, Copy)]
pub struct RootGrowth {
    level: u64,
    first_split: u64,
}
impl RootGrowth {
    pub fn read<S: NodeStore>(store: &S, root: BlockPtr) -> Result<Self, Error> {
        let level = u64::from(root.level);
        let first_split = if level == 0 { 1 } else {
            (MAX_INTERNAL + 1 - store.read_node(root)?.children.len()) as u64
        };
        Ok(Self { level, first_split })
    }
    /// Each growing edit adds at most one child at the current root. A
    /// split starts a two-child root, even after a prior level collapsed.
    pub fn level_after(self, edits: u64) -> u64 {
        let mut level = self.level;
        if edits >= self.first_split {
            level += 1 + (edits - self.first_split) / (MAX_INTERNAL as u64 - 1);
        }
        level.min(u64::from(MAX_HEIGHT - 1))
    }
}

/// Bound the installed SPACE topology when preparation starts with a leaf
/// or a one-level tree. `growth_bytes` bounds the additional leaf payload
/// (including slots). A split of SPACE items leaves both halves at least
/// quarter full: each item weighs less than a quarter of the node. Below
/// that occupancy, a leaf merges or is redistributed with a sibling.
/// Charge the old leaves separately for any sparse leaves they can leave.
/// If this cannot exclude a second internal level, keep the general path.
pub fn shallow_space_bound(level: u64, nodes: u64, growth_bytes: u64) -> Option<u64> {
    if level > 1 { return None; }
    let old_leaves = nodes - level;
    let payload = old_leaves * CAPACITY as u64 + growth_bytes;
    let leaves = old_leaves + payload / (CAPACITY as u64 / 4);
    (leaves <= MAX_INTERNAL as u64).then_some(leaves + 1)
}

/// Return items in an inclusive key range, visiting only intersecting branches.
pub fn range<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
) -> Result<Vec<(Key, Vec<u8>)>, Error> {
    range_limit(store, root, lower, upper, usize::MAX)
}

/// Read at most `limit` items, stopping before visiting later branches.
/// Resuming at the successor key re-descends from the durable root.
pub fn range_limit<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
    limit: usize,
) -> Result<Vec<(Key, Vec<u8>)>, Error> {
    let mut out = Vec::new();
    if limit != 0 {
        let allocation_failure = Error::Read(ReadFailure {
            addr: root.addr,
            cause: ReadCause::Allocation,
        });
        visit_range(store, root, lower, upper, &mut |key, bytes| {
            preemption_point();
            #[cfg(test)]
            measurement::publication(if key.item_type < 0x80 { 1 } else { 2 }, 0, 1);
            out.try_reserve(1).map_err(|_| allocation_failure)?;
            let mut value = Vec::new();
            value.try_reserve_exact(bytes.len()).map_err(|_| allocation_failure)?;
            value.extend_from_slice(bytes);
            out.push((key, value));
            Ok::<_, Error>(out.len() < limit)
        })?;
    }
    Ok(out)
}

/// Visit an inclusive range once, stopping as soon as the sink refuses an item.
/// This call retains its ancestors; a later call resumes from its current root.
/// The sink's error type keeps caller errors distinct from B-tree failures.
pub fn visit_range<S: NodeStore, E: From<Error>>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
    visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, E>,
) -> Result<(), E> {
    visit_range_ordered(store, root, lower, upper, false, visit)
}

/// Visit the upper end of an inclusive range first.
pub(super) fn visit_range_reverse<S: NodeStore, E: From<Error>>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
    visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, E>,
) -> Result<(), E> {
    visit_range_ordered(store, root, lower, upper, true, visit)
}

fn visit_range_ordered<S: NodeStore, E: From<Error>>(
    store: &S,
    root: BlockPtr,
    lower: Key,
    upper: Key,
    reverse: bool,
    visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, E>,
) -> Result<(), E> {
    // The walk recurses once per level, and each level's frame stays live
    // below it: up to MAX_HEIGHT of them, on the boot stack during mount
    // recovery. So the recursive frame holds no error value. A failure is
    // written once to `failed` and the walk returns false; the child read
    // and a leaf's visits run out of line.
    #[inline(never)]
    fn child<S: NodeStore, E: From<Error>>(
        store: &S,
        node: &Node,
        i: usize,
        next: Option<Key>,
        failed: &mut Option<E>,
    ) -> Option<Arc<Node>> {
        let read = read_node(store, node.child(i), false, Some(node.children[i].key), next)
            .and_then(|child| same_tree(node, &child).map(|()| child));
        read.map_err(|error| *failed = Some(error.into())).ok()
    }
    #[inline(never)]
    fn leaf<S: NodeStore, E: From<Error>>(
        store: &S,
        node: &Node,
        lower: Key,
        upper: Key,
        reverse: bool,
        visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, E>,
        failed: &mut Option<E>,
    ) -> bool {
        let start = node.items.partition_point(|(key, _)| *key < lower);
        let end = node.items.partition_point(|(key, _)| *key <= upper);
        for step in 0..end - start {
            preemption_point();
            let i = if reverse { end - 1 - step } else { start + step };
            #[cfg(test)] measurement::edit_cost(|c| c.slots += 1);
            let (key, bytes) = &node.items[i];
            let visited = store.item_work(1).map_err(E::from).and_then(|()| visit(*key, bytes));
            match visited {
                Ok(true) => {}
                Ok(false) => return false,
                Err(error) => {
                    *failed = Some(error);
                    return false;
                }
            }
        }
        true
    }
    #[allow(clippy::too_many_arguments)]
    fn walk<S: NodeStore, E: From<Error>>(
        store: &S,
        node: Arc<Node>,
        bound: Option<Key>,
        lower: Key,
        upper: Key,
        reverse: bool,
        visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, E>,
        failed: &mut Option<E>,
    ) -> bool {
        preemption_point();
        if let Err(error) = store.item_work(2 * (u64::from(node.len().max(1).ilog2()) + 1)) {
            *failed = Some(error.into());
            return false;
        }
        if node.header.level == 0 {
            return leaf(store, &node, lower, upper, reverse, visit, failed);
        }
        let start = node.route(lower);
        let end = node.children.partition_point(|entry| entry.key <= upper);
        for step in 0..end.saturating_sub(start) {
            preemption_point();
            let i = if reverse { end - 1 - step } else { start + step };
            let next = node.children.get(i + 1).map(|e| e.key).or(bound);
            let Some(child) = child(store, &node, i, next, failed) else { return false };
            if !walk(store, child, next, lower, upper, reverse, visit, failed) {
                return false;
            }
        }
        true
    }
    if lower <= upper {
        // A range inside one finger's node is the walk below that node.
        let finger = store.fingers().and_then(|fingers| fingers.find(root, lower, upper));
        let (node, bound) = match finger {
            Some(finger) => (read_node(store, finger.node, false, finger.lower, finger.upper)?, finger.upper),
            None => (read_node(store, root, true, None, None)?, None),
        };
        let mut failed = None;
        walk(store, node, bound, lower, upper, reverse, visit, &mut failed);
        if let Some(error) = failed {
            return Err(error);
        }
    }
    Ok(())
}

/// Memory planned changes draw on instead of the heap (DEV-79(3b)). `plan`
/// fills it before the first change of an operation: owned copies of the
/// shared nodes the changes can modify, with room for their growth; empty
/// node shells for each node a change writes; spare nodes with room for the
/// upper half of a split; each new item value; and room in the staged-write
/// list. A change that runs with a pool makes no heap request while the pool
/// holds what it needs; one that finds the pool short (a planning defect)
/// falls back to the heap, which can still refuse it.
#[derive(Default)]
pub struct EditPool {
    copies: Vec<Arc<Node>>,
    shells: Vec<Arc<Node>>,
    // Spare leaves (item room) and internal nodes (child room).
    spares: [Vec<Node>; 2],
    values: Vec<Value>,
    writes: Vec<StagedWrite>,
    // Planned item removal per node address, summed over an operation's
    // changes, so a later change on the same node sees the earlier ones.
    shrink: Vec<(u64, usize)>,
    // Planned growth per node address, summed the same way.
    room: Vec<(u64, usize)>,
    demand: Demand,
    // What the operation's changes planned so far need: shells, then spare
    // leaves and internal nodes with the room each must have.
    want_shells: usize,
    want_spares: [(usize, usize); 2],
}
/// Shells and spares an idle pool keeps for the next operation.
const KEPT_SHELLS: usize = 16;
const KEPT_SPARES: [usize; 2] = [2, 5];
/// What an operation's planned changes ask of the transaction's own state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Demand {
    /// New node addresses: copies, split halves and new roots.
    pub addresses: u64,
    /// References a shared copy takes (one per child or data extent).
    pub increments: u64,
    /// Nodes released by copy, merge or root collapse.
    pub releases: u64,
    /// Nodes the changes stage into the transaction's node map.
    pub writes: u64,
}
impl EditPool {
    /// The operation ended: drop its copies and values, and keep a few
    /// shells and spares for the next one.
    pub fn clear(&mut self) {
        self.copies.clear();
        self.values.clear();
        self.shrink.clear();
        self.room.clear();
        self.demand = Demand::default();
        self.want_shells = 0;
        self.want_spares = [(0, 0); 2];
        self.shells.truncate(KEPT_SHELLS);
        for (spares, kept) in self.spares.iter_mut().zip(KEPT_SPARES) {
            spares.truncate(kept);
        }
    }
    /// Between operations: no plan, copy, value or staged write, only the
    /// shells and spares `clear` kept. It checks the plan's room, `shrink`,
    /// `demand`, `want_spares`, `copies`, `values`, `writes` and
    /// `want_shells`, not only its room: a plan that only removes items
    /// (`shrink`, `demand`, `want_spares`) is not idle, whether or not the
    /// lock hold that made it applies it (#3724 review Nit 6).
    pub fn idle(&self) -> bool {
        !self.planned() && self.shrink.is_empty() && self.demand == Demand::default()
            && self.want_spares == [(0, 0); 2] && self.copies.is_empty() && self.values.is_empty()
            && self.writes.is_empty() && self.want_shells == 0
    }
    /// The shells and spares the pool keeps.
    #[cfg(test)]
    pub fn kept(&self) -> usize {
        self.shells.len() + self.spares.iter().map(Vec::len).sum::<usize>()
    }
    /// Hold `count` more shells than the operation's earlier changes asked for.
    fn want_shells(&mut self, count: usize, refused: Error) -> Result<(), Error> {
        self.want_shells += count;
        let more = self.want_shells.saturating_sub(self.shells.len());
        self.shells.try_reserve(more).map_err(|_| refused)?;
        while self.shells.len() < self.want_shells {
            self.shells.push(Arc::try_new(Node::empty(NodeHeader::default())).map_err(|_| refused)?);
        }
        Ok(())
    }
    /// Hold `count` more spares of `kind` (0 leaf, 1 internal), each with
    /// room for `room` entries.
    fn want_spares(&mut self, kind: usize, count: usize, room: usize, refused: Error) -> Result<(), Error> {
        let (wanted, needed) = &mut self.want_spares[kind];
        *wanted += count;
        *needed = (*needed).max(room);
        let (wanted, needed) = (*wanted, *needed);
        let spares = &mut self.spares[kind];
        for spare in spares.iter_mut() {
            let entries = if kind == 0 { spare.items.capacity() } else { spare.children.capacity() };
            if entries < needed {
                let grown = if kind == 0 { spare.items.try_reserve_exact(needed) }
                    else { spare.children.try_reserve_exact(needed) };
                grown.map_err(|_| refused)?;
            }
        }
        spares.try_reserve(wanted.saturating_sub(spares.len())).map_err(|_| refused)?;
        while spares.len() < wanted {
            let mut spare = Node::empty(NodeHeader::default());
            let room = if kind == 0 { spare.items.try_reserve_exact(needed) }
                else { spare.children.try_reserve_exact(needed) };
            room.map_err(|_| refused)?;
            spares.push(spare);
        }
        Ok(())
    }
    pub fn demand(&self) -> Demand {
        self.demand
    }
    /// Whether an operation's plan is installed: each planned change
    /// records the room it reserved for each node it can change.
    fn planned(&self) -> bool {
        !self.room.is_empty()
    }
    /// Hold one more spare of `level` with room for `room` entries.
    fn add_spare(&mut self, level: u8, room: usize) -> Result<(), ()> {
        let spares = &mut self.spares[usize::from(level != 0)];
        spares.try_reserve(1).map_err(|_| ())?;
        let mut spare = Node::empty(NodeHeader::default());
        let reserved = if level == 0 { spare.items.try_reserve_exact(room) }
            else { spare.children.try_reserve_exact(room) };
        reserved.map_err(|_| ())?;
        spares.push(spare);
        Ok(())
    }
    /// Whether a spare of `level` with room for `room` entries is held.
    fn has_spare(&self, level: u8, room: usize) -> bool {
        self.spares[usize::from(level != 0)].iter().any(|node| if level == 0 {
            node.items.capacity() >= room
        } else {
            node.children.capacity() >= room
        })
    }
    fn take_copy(&mut self, ptr: BlockPtr) -> Option<Arc<Node>> {
        let i = self.copies.iter().position(|node| node.header.addr == ptr.addr
            && node.header.generation == ptr.generation && node.header.level == ptr.level)?;
        Some(self.copies.swap_remove(i))
    }
    /// The planned copy of the node at `ptr`, for a read inside a change.
    pub(super) fn copy(&self, ptr: BlockPtr) -> Option<&Arc<Node>> {
        self.copies.iter().find(|node| node.header.addr == ptr.addr
            && node.header.generation == ptr.generation && node.header.level == ptr.level)
    }
    fn take_value(&mut self, value: &[u8]) -> Option<Value> {
        let i = self.values.iter().position(|planned| **planned == *value)?;
        Some(self.values.swap_remove(i))
    }
    fn take_spare(&mut self, level: u8, room: usize) -> Option<Node> {
        let spares = &mut self.spares[usize::from(level != 0)];
        let i = spares.iter().position(|node| if level == 0 {
            node.items.capacity() >= room
        } else {
            node.children.capacity() >= room
        })?;
        Some(spares.swap_remove(i))
    }
    /// Add `room` entries to the operation's planned growth of the node at
    /// `addr`, returning the total.
    fn add_room(&mut self, addr: u64, room: usize) -> Result<usize, Error> {
        if let Some(entry) = self.room.iter_mut().find(|(a, _)| *a == addr) {
            entry.1 += room;
            return Ok(entry.1);
        }
        self.room.try_reserve(1).map_err(|_| Error::allocation(addr))?;
        self.room.push((addr, room));
        Ok(room)
    }
    fn shrink(&self, addr: u64) -> usize {
        self.shrink.iter().find(|(a, _)| *a == addr).map_or(0, |(_, n)| *n)
    }
    fn add_shrink(&mut self, addr: u64, amount: usize) -> Result<(), Error> {
        if let Some(entry) = self.shrink.iter_mut().find(|(a, _)| *a == addr) {
            entry.1 += amount;
            return Ok(());
        }
        self.shrink.try_reserve(1).map_err(|_| Error::allocation(addr))?;
        self.shrink.push((addr, amount));
        Ok(())
    }
}
/// #3724 review Nit 6: a plan that only removes items holds no room entry,
/// and the cache release must keep it.
#[cfg(test)]
#[test]
fn a_removal_only_plan_is_not_idle() {
    let mut pool = EditPool::default();
    assert!(pool.idle());
    pool.add_shrink(0x1000, 1).unwrap();
    pool.demand.releases = 1;
    assert!(!pool.idle(), "a removal-only plan read as idle");
    pool.clear();
    assert!(pool.idle());
}
type StagedWrite = (u64, BlockPtr, Arc<Node>, Option<Vec<u8>>);

/// The links one changed node leaves in its parent: no link (emptied), one, or
/// two after a split.
#[derive(Clone, Copy)]
struct Links {
    entries: [InternalEntry; 2],
    len: usize,
}
impl Links {
    const EMPTY: Self = Self { entries: [InternalEntry {
        key: Key { object: 0, item_type: 0, offset: 0 },
        child_addr: 0, child_generation: 0, child_csum: 0 }; 2], len: 0 };
    fn push(&mut self, link: InternalEntry) {
        self.entries[self.len] = link;
        self.len += 1;
    }
    fn push_front(&mut self, link: InternalEntry) {
        self.entries[1] = self.entries[0];
        self.entries[0] = link;
        self.len += 1;
    }
    fn iter(&self) -> impl Iterator<Item = InternalEntry> + '_ {
        self.entries[..self.len].iter().copied()
    }
}

/// How a transaction will treat one node a planned change reaches.
/// What a planned merge no plan sized needs (`merge_needs`): room for
/// `entries` in the left node, and a spare of that room for its split.
struct MergeNeeds {
    entries: usize,
    grow: bool,
    spare: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct Planned {
    /// The node is the store's own unshared copy: the change takes it.
    pub owned: bool,
    /// Changing it takes a reference to each of its children (a shared copy).
    pub increments: bool,
    /// Changing it gives it a new address and releases the old one.
    pub moves: bool,
}

struct Edit<'a, S> {
    store: &'a mut S,
    pool: Option<EditPool>,
    writes: Vec<StagedWrite>,
    empty_root: Option<NodeHeader>,
    #[cfg(test)]
    reads: core::cell::Cell<usize>,
    #[cfg(test)]
    writes_count: usize,
}
impl<S: NodeStore> Edit<'_, S> {
    fn staged(&self, addr: u64) -> Option<&StagedWrite> {
        self.writes.iter().find(|write| write.0 == addr)
    }
    fn unstage(&mut self, addr: u64) {
        if let Some(i) = self.writes.iter().position(|write| write.0 == addr) {
            self.writes.swap_remove(i);
        }
    }
    fn load(
        &self,
        ptr: BlockPtr,
        root: bool,
        lower: Option<Key>,
        upper: Option<Key>,
    ) -> Result<Arc<Node>, Error> {
        #[cfg(test)]
        { self.reads.set(self.reads.get() + 1); measurement::edit_cost(|c| c.reads += 1); }
        let node = if let Some((_, staged, node, _)) = self.staged(ptr.addr) {
            if *staged != ptr { return Err(Error::InvalidNode); }
            node.clone()
        } else if let Some(copy) = self.pool.as_ref().and_then(|pool| pool.copy(ptr)) {
            copy.clone()
        } else {
            self.store.read_node(ptr)?
        };
        check_bounds(&node, root, lower, upper)?;
        Ok(node)
    }
    fn take(
        &mut self,
        ptr: BlockPtr,
        root: bool,
        lower: Option<Key>,
        upper: Option<Key>,
    ) -> Result<Arc<Node>, Error> {
        #[cfg(test)]
        { self.reads.set(self.reads.get() + 1); measurement::edit_cost(|c| c.reads += 1); }
        let node = match self.pool.as_mut().and_then(|pool| pool.take_copy(ptr)) {
            Some(copy) => copy,
            None => self.store.take_decoded(ptr)?,
        };
        check_bounds(&node, root, lower, upper)?;
        Ok(node)
    }
    // An unplanned edit's copy of a shared node (a preparation's): fallible,
    // so a refusal fails the edit and not the kernel.
    fn own(node: Arc<Node>) -> Result<Node, Error> {
        // Initialize the count on the shared node, so later edits can also
        // reuse it if this edit takes a private copy.
        node.payload_bytes();
        Arc::try_unwrap(node).or_else(|node| {
            #[cfg(test)] measurement::edit_cost(|c| { c.copies += 1; c.slots += node.len() as u64; });
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let mut lap = crate::profile::ReplayLap::start();
            let copy = node.try_clone();
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::DR_CLONES);
            copy
        })
    }
    fn value(&mut self, value: &[u8]) -> Result<Value, Error> {
        match self.pool.as_mut().and_then(|pool| pool.take_value(value)) { Some(value) => Ok(value), None => Value::copy(value) }
    }
    fn spare(&mut self, level: u8, room: usize) -> Node {
        self.pool.as_mut().and_then(|pool| pool.take_spare(level, room))
            .unwrap_or_else(|| Node::empty(NodeHeader::default()))
    }
    fn save(&mut self, node: Node) -> Result<InternalEntry, Error> {
        #[cfg(test)]
        { self.writes_count += 1; }
        let (ptr, bytes) = if self.store.stages_decoded() {
            (node.private_ptr(), None)
        } else {
            let (ptr, bytes) = node.encode()?;
            (ptr, Some(bytes))
        };
        let link = entry(if node.len() == 0 { Key::default() } else { node.key(0) }, ptr);
        let node = match self.pool.as_mut().and_then(|pool| pool.shells.pop()) {
            Some(mut shell) => {
                // A shell is an unshared empty node, so replacing it drops only empty vectors.
                *Arc::get_mut(&mut shell).ok_or(Error::Store)? = node;
                shell
            }
            None => Arc::try_new(node).map_err(|_| Error::allocation(ptr.addr))?,
        };
        if let Some(i) = self.writes.iter().position(|write| write.0 == ptr.addr) {
            self.writes[i] = (ptr.addr, ptr, node, bytes);
        } else {
            self.writes.try_reserve(1).map_err(|_| Error::allocation(ptr.addr))?;
            self.writes.push((ptr.addr, ptr, node, bytes));
        }
        Ok(link)
    }
    // Pick the closest byte balance among legal cuts. The payload bound ensures
    // an overflowing leaf can be divided into two nonempty nodes that fit.
    fn split(&mut self, node: &mut Node, right_addr: u64) -> Result<Node, Error> {
        let total = node.used();
        let mut left = 0;
        let mut best = None;
        for i in 1..node.len() {
            left += node.weight(i - 1);
            let right = total - left;
            if left <= CAPACITY
                && right <= CAPACITY
                && (node.header.level == 0 || (i <= MAX_INTERNAL && node.len() - i <= MAX_INTERNAL))
            {
                let score = left.abs_diff(right);
                if best.is_none_or(|(_, old, _)| score < old) {
                    best = Some((i, score, left));
                }
            }
        }
        let (cut, _, left_used) = best.ok_or(Error::InvalidNode)?;
        let moved = node.len() - cut;
        let mut right = self.spare(node.header.level, moved);
        right.header = NodeHeader { addr: right_addr, ..node.header };
        let addr = node.header.addr;
        if node.header.level == 0 {
            right.items.try_reserve(moved).map_err(|_| Error::allocation(addr))?;
            right.items.extend(node.items.drain(cut..));
            *node.payload_bytes.get_mut() = left_used - 21 * cut;
            *right.payload_bytes.get_mut() = total - left_used - 21 * moved;
        } else {
            right.children.try_reserve(moved).map_err(|_| Error::allocation(addr))?;
            right.children.extend(node.children.drain(cut..));
        }
        Ok(right)
    }
    fn pack(&mut self, mut node: Node, root: bool) -> Result<Links, Error> {
        let mut links = Links::EMPTY;
        if node.len() == 0 {
            if root {
                self.empty_root = Some(node.header);
            } else {
                self.store.retire(node.header)?;
            }
            return Ok(links);
        }
        let right = if node.fits() {
            None
        } else {
            let addr = self.store.alloc()?;
            Some(self.split(&mut node, addr)?)
        };
        links.push(self.save(node)?);
        if let Some(right) = right {
            links.push(self.save(right)?);
        }
        Ok(links)
    }
    /// Merge or re-split the child at `i` with a neighbour if it is under a
    /// quarter full. `next` is the key of the batch's next change, if any.
    fn rebalance(&mut self, parent: &mut Node, i: usize, upper: Option<Key>, next: Option<Key>) -> Result<(), Error> {
        if parent.len() < 2 {
            return Ok(());
        }
        let child = self.load(
            parent.child(i),
            false,
            Some(parent.key(i)),
            parent.children.get(i + 1).map(|e| e.key).or(upper),
        )?;
        same_tree(parent, &child)?;
        if child.used() >= CAPACITY / 4 {
            return Ok(());
        }
        let left_i = if i == 0 { 0 } else { i - 1 };
        let sibling_i = if i == 0 { 1 } else { i - 1 };
        // A refusal after a planned FS-tree change's first change must not
        // fail it (DEV-275(2), review M1). A merge its plan did not size
        // takes its heap requests here, before it changes anything, and
        // draws on the transaction only within the room the plan reserved;
        // otherwise the child stays under a quarter full, as recovery's
        // shrinking deletes leave a node.
        let sibling_ptr = parent.child(sibling_i);
        let sibling_upper = parent.children.get(sibling_i + 1).map(|e| e.key).or(upper);
        // A batch's later group was sized against its leaf as the tree stood
        // before the batch (`leaf_group`): a leaf does not merge with the
        // right neighbour that the batch's next change lands in.
        if child.header.level == 0 && i == 0
            && next.is_some_and(|key| sibling_upper.is_none_or(|upper| key < upper))
        {
            return Ok(());
        }
        let mut items_room = Vec::new();
        let mut children_room = Vec::new();
        let mut copied = None;
        if parent.header.tree == 1 && self.pool.as_ref().is_some_and(EditPool::planned) {
            let held = self.pool.as_ref().is_some_and(|pool| pool.copy(sibling_ptr).is_some())
                || self.store.unshared(sibling_ptr).is_some();
            if !held {
                // A shared sibling no plan sized: copy it now, if moving it
                // fits the room the transaction reserved.
                let Some(shared) = refused(self.load(sibling_ptr, false, Some(parent.key(sibling_i)), sibling_upper))?
                else { return Ok(()); };
                same_tree(parent, &shared)?;
                if refused(self.store.prepare_move(&shared))? != Some(true) {
                    return Ok(());
                }
                let Ok(copy) = shared.try_clone() else { return Ok(()); };
                copied = Some(copy);
            }
            let needs = {
                let held = self.pool.as_ref().and_then(|pool| pool.copy(sibling_ptr))
                    .or_else(|| self.store.unshared(sibling_ptr));
                let sibling: &Node = match (&copied, held) {
                    (Some(copy), _) => copy,
                    (None, Some(node)) => node,
                    (None, None) => return Ok(()),
                };
                merge_needs(sibling, &child, i == 0, self.pool.as_ref())
            };
            let level = child.header.level;
            if needs.grow {
                let room = if level == 0 { items_room.try_reserve_exact(needs.entries) }
                    else { children_room.try_reserve_exact(needs.entries) };
                if room.is_err() { return Ok(()); }
            }
            if needs.spare && self.pool.as_mut().is_none_or(|pool| pool.add_spare(level, needs.entries).is_err()) {
                return Ok(());
            }
        }
        let taken = if copied.is_some() {
            None
        } else {
            let sibling = self.take(sibling_ptr, false, Some(parent.key(sibling_i)), sibling_upper)?;
            same_tree(parent, &sibling)?;
            Some(sibling)
        };
        // Retire this intermediate staging entry before taking its payloads.
        // It has already been checked above and will be replaced or retired.
        self.unstage(parent.child(i).addr);
        let child = Self::own(child)?;
        let sibling = match (copied, taken) {
            (Some(copy), _) => copy,
            (None, Some(sibling)) => Self::own(sibling)?,
            (None, None) => return Err(Error::Store),
        };
        let (mut left, mut right) = if i == 0 { (child, sibling) } else { (sibling, child) };
        self.store.prepare_node(&mut left)?;
        self.store.prepare_node(&mut right)?;
        let mut links = Links::EMPTY;
        let addr = left.header.addr;
        // The room taken above for a merge no plan sized.
        if items_room.capacity() != 0 {
            items_room.append(&mut left.items);
            core::mem::swap(&mut left.items, &mut items_room);
        }
        if children_room.capacity() != 0 {
            children_room.append(&mut left.children);
            core::mem::swap(&mut left.children, &mut children_room);
        }
        left.items.try_reserve(right.items.len()).map_err(|_| Error::allocation(addr))?;
        left.children.try_reserve(right.children.len()).map_err(|_| Error::allocation(addr))?;
        left.items.append(&mut right.items);
        left.children.append(&mut right.children);
        *left.payload_bytes.get_mut() += core::mem::take(right.payload_bytes.get_mut());
        if !left.fits() {
            let right_addr = right.header.addr;
            let split = self.split(&mut left, right_addr)?;
            // The emptied right node's buffers go back to the pool.
            self.return_spare(right);
            links.push(self.save(split)?);
        } else {
            self.store.retire(right.header)?;
            self.return_spare(right);
        }
        links.push_front(self.save(left)?);
        parent.children.splice(left_i..left_i + 2, links.iter());
        Ok(())
    }
    fn return_spare(&mut self, mut node: Node) {
        if let Some(pool) = self.pool.as_mut() {
            node.items.clear();
            node.children.clear();
            *node.payload_bytes.get_mut() = 0;
            let spares = &mut pool.spares[usize::from(node.header.level != 0)];
            if spares.len() < spares.capacity() {
                spares.push(node);
            }
        }
    }
    /// The change below `node` of the group of `batch` that starts at
    /// `start` (`leaf_group`): the links that replace it in its parent, the
    /// first key's old value and how many of the batch's changes it made.
    fn change(
        &mut self,
        node: Arc<Node>,
        root: bool,
        upper: Option<Key>,
        batch: &dyn Batch,
        start: usize,
        shrinking: bool,
    ) -> Result<(Links, Option<Value>, usize), Error> {
        let mut want = Want { batch, start, applied: 0, shrinking, old: None, failed: None };
        let mut links = Links::EMPTY;
        if self.descend(node, root, upper, &mut want, &mut links) {
            return Ok((links, want.old, want.applied));
        }
        // `descend` returns false only with `want.failed` set.
        Err(want.failed.unwrap_or(Error::InvalidNode))
    }
    /// `change`'s recursion, one call per level; writes `node`'s links in
    /// its parent to `links`. Each level's frame stays live below it, up to
    /// MAX_HEIGHT of them, on the boot stack during mount recovery, so this
    /// frame holds the level's node and its child's links once, and no old
    /// value or error: those go to `want`, and a failure returns false.
    /// Each level's own work runs out of line.
    fn descend(&mut self, node: Arc<Node>, root: bool, upper: Option<Key>, want: &mut Want<'_>,
        links: &mut Links) -> bool
    {
        let mut slot = None;
        if !self.enter(node, &mut slot, &mut want.failed) {
            return false;
        }
        let Some(node) = slot.as_mut() else { return false };
        if node.header.level == 0 {
            if !self.change_leaf(node, upper, want) {
                return false;
            }
        } else {
            let i = node.route(want.batch.key(want.start));
            let next = node.children.get(i + 1).map(|e| e.key).or(upper);
            let Some(child) = self.take_child(node, i, next, &mut want.failed) else { return false };
            let mut below = Links::EMPTY;
            if !self.descend(child, false, next, want, &mut below)
                || !self.relink(node, i, &below, upper, want)
            {
                return false;
            }
        }
        self.leave(&mut slot, root, links, &mut want.failed)
    }
    /// A level's own copy of `node` in `slot`, its work counted and its
    /// edit prepared.
    #[inline(never)]
    fn enter(&mut self, node: Arc<Node>, slot: &mut Option<Node>, failed: &mut Option<Error>) -> bool {
        let entered = Self::own(node).and_then(|mut node| {
            self.store.item_work(u64::from(node.len().max(1).ilog2()) + 1)?;
            self.store.prepare_node(&mut node)?;
            Ok(node)
        });
        *slot = noted(entered, failed);
        slot.is_some()
    }
    /// The changed node's links in its parent (`pack`).
    #[inline(never)]
    fn leave(&mut self, slot: &mut Option<Node>, root: bool, links: &mut Links, failed: &mut Option<Error>) -> bool {
        let Some(node) = slot.take() else { return false };
        noted(self.pack(node, root), failed).map(|packed| *links = packed).is_some()
    }
    /// The changes in a leaf: the group of the batch that starts at
    /// `want.start` (`leaf_group`, `upper` the leaf's bound). The first
    /// key's old value goes to `want.old`, the group's length to `want.applied`.
    #[inline(never)]
    fn change_leaf(&mut self, node: &mut Node, upper: Option<Key>, want: &mut Want<'_>) -> bool {
        // A last change is a group of one, so it reads no slot weight.
        let end = if want.batch.len() == want.start + 1 {
            want.start + 1
        } else {
            leaf_group(node, want.batch, want.start, upper).end
        };
        // A batch of one reports its change after the walk (`edit_tree`).
        let report = want.batch.len() > 1;
        for i in want.start..end {
            let (key, value) = (want.batch.key(i), want.batch.value(i));
            let changed = self.change_item(node, key, value, want.shrinking).and_then(|old| {
                if report {
                    self.store.item_changed(key, old.as_deref(), value)?;
                }
                Ok(old)
            });
            match changed {
                Ok(old) if i == want.start => want.old = old,
                Ok(_) => {}
                Err(error) => {
                    want.failed = Some(error);
                    return false;
                }
            }
        }
        want.applied = end - want.start;
        true
    }
    /// One key's change in a leaf, returning its old value.
    fn change_item(&mut self, node: &mut Node, key: Key, value: Option<&[u8]>, shrinking: bool)
        -> Result<Option<Value>, Error>
    {
        match node.items.binary_search_by_key(&key, |e| e.0) {
            Ok(i) => {
                let old = Some(node.items[i].1.clone());
                if let Some(value) = value {
                    if shrinking && value.len() > node.items[i].1.len() {
                        Err(Error::InvalidNode)
                    } else {
                        self.value(value).map(|value| { node.replace_payload(i, value); old })
                    }
                } else {
                    let (_, value) = node.items.remove(i);
                    *node.payload_bytes.get_mut() -= value.len();
                    Ok(old)
                }
            }
            Err(i) => match value {
                Some(_) if shrinking => Err(Error::InvalidNode),
                Some(value) => node.items.try_reserve(1).map_err(|_| Error::allocation(node.header.addr))
                    .and_then(|()| self.value(value))
                    .map(|value| {
                        *node.payload_bytes.get_mut() += value.len();
                        node.items.insert(i, (key, value));
                        None
                    }),
                None => Ok(None),
            },
        }
    }
    /// The child at `i` of the internal node `node`, taken for the edit.
    #[inline(never)]
    fn take_child(&mut self, node: &Node, i: usize, next: Option<Key>, failed: &mut Option<Error>)
        -> Option<Arc<Node>>
    {
        let child = self.take(node.child(i), false, Some(node.key(i)), next)
            .and_then(|child| same_tree(node, &child).map(|()| child));
        noted(child, failed)
    }
    /// Replace the child at `i` with the links its change returned, then
    /// rebalance a child that was not split or emptied.
    #[inline(never)]
    fn relink(&mut self, node: &mut Node, i: usize, links: &Links, upper: Option<Key>, want: &mut Want<'_>) -> bool {
        let replaced = links.len;
        let done = want.start + want.applied;
        let next = (done < want.batch.len()).then(|| want.batch.key(done));
        let relinked = node.children.try_reserve(replaced.saturating_sub(1))
            .map_err(|_| Error::allocation(node.header.addr))
            .and_then(|()| {
                node.children.splice(i..i + 1, links.iter());
                if replaced == 1 && !want.shrinking { self.rebalance(node, i, upper, next) } else { Ok(()) }
            });
        noted(relinked, &mut want.failed).is_some()
    }
}

/// One `Edit::change`: the batch and the first of its changes the recursion
/// carries down (the key it routes by), and where the leaf leaves the first
/// key's old value, how many changes it made, and any level its failure.
struct Want<'v> {
    batch: &'v dyn Batch,
    start: usize,
    applied: usize,
    shrinking: bool,
    old: Option<Value>,
    failed: Option<Error>,
}

/// Changes of one tree in strictly ascending key order, each the key's new
/// value, or no value to delete (DEV-316(3)). A single change is a batch of one.
pub trait Batch {
    fn len(&self) -> usize;
    fn key(&self, i: usize) -> Key;
    fn value(&self, i: usize) -> Option<&[u8]>;
}
/// One change as a batch.
struct One<'v> {
    key: Key,
    value: Option<&'v [u8]>,
}
impl Batch for One<'_> {
    fn len(&self) -> usize { 1 }
    fn key(&self, _: usize) -> Key { self.key }
    fn value(&self, _: usize) -> Option<&[u8]> { self.value }
}

/// The changes of a batch one walk makes in one leaf.
struct LeafGroup {
    /// One past the group's last change.
    end: usize,
    /// Item bytes the group's deletes and smaller values free.
    shrink: usize,
    /// The leaf's size, not its bound, ended the group: later changes of
    /// the batch land in the same leaf.
    full: bool,
}
/// The group of `batch` that starts at `start` and lands in `leaf`, whose
/// upper bound is `upper`: the following changes whose keys stay below it,
/// while the leaf the group leaves can still split into two nodes that fit:
/// each item is at most `21 + MAX_PAYLOAD` bytes, so a leaf of at most
/// `2 * CAPACITY - (21 + MAX_PAYLOAD)` bytes has a cut with both halves
/// within CAPACITY. The first change belongs to it, as a single change
/// does. Planning computes it on the tree before the batch and the change
/// on the tree as the earlier groups left it. They agree for a planned
/// batch: a plan refuses a full group (`plan_batch`), so no group lands in a
/// leaf an earlier group split, and a leaf does not merge with a right
/// neighbour that holds the batch's next change (`Edit::rebalance`), so no
/// group lands in a leaf an earlier group merged (#3660 review).
fn leaf_group(leaf: &Node, batch: &dyn Batch, start: usize, upper: Option<Key>) -> LeafGroup {
    let weight = |i: usize| batch.value(i).map_or(0, |value| 21 + value.len());
    let old = |key: Key| leaf.items.binary_search_by_key(&key, |e| e.0).ok().map(|i| leaf.weight(i));
    let first = old(batch.key(start));
    let mut group = LeafGroup {
        end: start + 1,
        shrink: first.map_or(0, |old| old.saturating_sub(weight(start))),
        full: false,
    };
    if batch.len() == start + 1 {
        return group;
    }
    let limit = 2 * CAPACITY - (21 + MAX_PAYLOAD);
    let mut used = leaf.used() + weight(start).saturating_sub(first.unwrap_or(0));
    while group.end < batch.len() {
        let (i, key) = (group.end, batch.key(group.end));
        if key <= batch.key(i - 1) || upper.is_some_and(|upper| key >= upper) {
            break;
        }
        let (old, new) = (old(key), weight(i));
        let grown = used + new.saturating_sub(old.unwrap_or(0));
        if grown > limit {
            group.full = true;
            break;
        }
        used = grown;
        group.shrink += old.map_or(0, |old| old.saturating_sub(new));
        group.end += 1;
    }
    group
}

/// The value of `result`; an error is stored in the failure slot instead.
fn noted<T>(result: Result<T, Error>, failed: &mut Option<Error>) -> Option<T> {
    result.map_err(|error| *failed = Some(error)).ok()
}

/// What merging `child` with `sibling` needs beyond what the plan reserved:
/// room in the left node of the pair for both, and a spare for the split of
/// a pair too large for one node. Plans size the neighbours each change has
/// in the tree before the operation; an earlier change of the same
/// operation can remove or merge away one of them, so the sibling can be
/// one no plan sized (DEV-275(2), review M1).
fn merge_needs(sibling: &Node, child: &Node, child_left: bool, pool: Option<&EditPool>) -> MergeNeeds {
    let (left, right) = if child_left { (child, sibling) } else { (sibling, child) };
    let level = child.header.level;
    let (entries, room) = if level == 0 {
        (left.items.len() + right.items.len(), left.items.capacity())
    } else {
        (left.children.len() + right.children.len(), left.children.capacity())
    };
    let fits = if level == 0 {
        left.used() + right.used() <= CAPACITY
    } else {
        entries <= MAX_INTERNAL && 37 * entries <= CAPACITY
    };
    let spare = !fits && !pool.is_some_and(|pool| pool.has_spare(level, entries));
    MergeNeeds { entries, grow: room < entries, spare }
}

/// Map a memory refusal to `Ok(Option::default())` and pass other errors through.
fn refused<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Read(ReadFailure { cause: ReadCause::Allocation, .. })) => Ok(None),
        Err(error) => Err(error),
    }
}

fn child_ptr(link: InternalEntry, level: u8) -> BlockPtr {
    BlockPtr { addr: link.child_addr, generation: link.child_generation,
        csum: link.child_csum, level }
}

fn change<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    key: Key,
    value: Option<&[u8]>,
    shrinking: bool,
) -> Result<Option<Value>, Error> {
    edit_batch(store, root, &One { key, value }, shrinking)
}

/// Make `batch`'s changes, one walk per leaf group (`leaf_group`), and
/// return the first change's old value. An FS tree (tree 1) or the space
/// tree (tree 2) takes a batch of more than one; each of its changes is
/// reported (`NodeStore::item_changed`) as the leaf makes it (DEV-319(3)).
fn edit_batch<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    batch: &dyn Batch,
    shrinking: bool,
) -> Result<Option<Value>, Error> {
    let mut pool = store.take_pool();
    let writes = pool.as_mut().map(|pool| core::mem::take(&mut pool.writes)).unwrap_or_default();
    let mut edit = Edit {
        store,
        pool,
        writes,
        empty_root: None,
        #[cfg(test)]
        reads: core::cell::Cell::new(0),
        #[cfg(test)]
        writes_count: 0,
    };
    let result = (|| {
        let (old, mut done) = edit_tree(&mut edit, root, batch, 0, shrinking)?;
        while done < batch.len() {
            preemption_point();
            done += edit_tree(&mut edit, root, batch, done, shrinking)?.1;
        }
        Ok(old)
    })();
    let Edit { store, pool, mut writes, .. } = edit;
    if let Some(mut pool) = pool {
        writes.clear();
        pool.writes = writes;
        store.return_pool(pool);
    }
    result
}

/// One walk: the leaf group of `batch` that starts at `start`. Returns the
/// first change's old value and the group's length.
fn edit_tree<S: NodeStore>(
    edit: &mut Edit<'_, S>,
    root: &mut BlockPtr,
    batch: &dyn Batch,
    start: usize,
    shrinking: bool,
) -> Result<(Option<Value>, usize), Error> {
    let original = edit.take(*root, true, None, None)?;
    let header = original.header;
    if batch.len() > 1 && header.tree != 1 && header.tree != 2 {
        return Err(Error::InvalidNode);
    }
    edit.store.edit_work(header.tree)?;
    let (links, old, applied) = edit.change(original, true, None, batch, start, shrinking)?;
    let mut new_root = match links.len {
        0 => {
            let empty = Node::empty(NodeHeader {
                level: 0,
                ..edit.empty_root.take().ok_or(Error::InvalidNode)?
            });
            let link = edit.save(empty)?;
            child_ptr(link, 0)
        }
        1 => child_ptr(links.entries[0], root.level),
        _ => {
            if root.level + 1 >= MAX_HEIGHT {
                return Err(Error::HeightLimit);
            }
            let mut node = edit.spare(root.level + 1, 2);
            node.header = NodeHeader {
                addr: edit.store.alloc()?,
                level: root.level + 1,
                generation: links.entries[0].child_generation,
                ..header
            };
            node.children.try_reserve(2).map_err(|_| Error::allocation(node.header.addr))?;
            node.children.extend(links.iter());
            child_ptr(edit.save(node)?, root.level + 1)
        }
    };
    let new_root_generation = new_root.generation;
    loop {
        let node = edit.load(new_root, true, None, None)?;
        if node.header.level == 0 || node.len() != 1
            || (shrinking && node.header.generation != new_root_generation)
        {
            break;
        }
        edit.store.retire(node.header)?;
        new_root = node.child(0);
    }
    #[cfg(test)]
    measurement::changed(measurement::ChangeWork {
        height: root.level + 1, reads: edit.reads.get(), writes: edit.writes_count,
    });
    while let Some((addr, _, node, bytes)) = edit.writes.pop() {
        if let Some(bytes) = bytes {
            edit.store.put(addr, bytes)?;
        } else {
            edit.store.put_decoded_arc(node)?;
        }
    }
    if batch.len() == 1 {
        edit.store.item_changed(batch.key(start), old.as_deref(), batch.value(start))?;
    }
    #[cfg(test)]
    measurement::tree_edit(header.tree);
    *root = new_root;
    Ok((old, applied))
}

/// Make a batch of FS-tree changes, one walk per leaf group (DEV-316(3)).
/// Each value is at most MAX_PAYLOAD; `plan_batch` plans the same groups.
pub fn change_batch<S: NodeStore>(store: &mut S, root: &mut BlockPtr, batch: &dyn Batch) -> Result<(), Error> {
    if (0..batch.len()).any(|i| batch.value(i).is_some_and(|value| value.len() > MAX_PAYLOAD)) {
        return Err(Error::PayloadTooLarge);
    }
    if batch.len() != 0 {
        edit_batch(store, root, batch, false)?;
    }
    Ok(())
}

/// Insert or replace a payload, returning its previous value.
pub fn insert<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    key: Key,
    value: &[u8],
) -> Result<Option<Value>, Error> {
    if value.len() > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge);
    }
    change(store, root, key, Some(value), false)
}

/// Remove a key, returning the optional previous value.
pub fn delete<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    key: Key,
) -> Result<Option<Value>, Error> {
    change(store, root, key, None, false)
}

/// Remove or shrink one existing payload without rebalancing its siblings.
pub fn shrink<S: NodeStore>(
    store: &mut S, root: &mut BlockPtr, key: Key, value: Option<&[u8]>,
) -> Result<Option<Value>, Error> {
    change(store, root, key, value, true)
}

/// Range cuts detach intact subtrees and visit only the two boundary paths.
/// A store must retain the detached children's references until reaping.
pub(super) trait RangeStore: NodeStore {
    fn detach_subtree(&mut self, ptr: BlockPtr) -> Result<(), Error>;
    fn remove_leaf_item(&mut self, key: Key, value: &[u8]) -> Result<(), Error>;
}

/// Remove the half-open key interval in a private, discardable transaction.
/// A failure can leave that attempt partly edited. No occupancy rebalancing
/// is needed for v1, but nonroots cannot be empty and root links transfer
/// ownership when the root collapses.
pub(super) fn cut_range<S: RangeStore>(
    store: &mut S,
    root: BlockPtr,
    start: Key,
    end: Key,
) -> Result<BlockPtr, Error> {
    if start >= end {
        return Ok(root);
    }
    let range = KeyInterval { start, end };
    let mut ptr = cut_node(store, root, None, None, None, range)?
        .map(|(_, ptr)| ptr)
        .ok_or(Error::InvalidNode)?;
    while ptr.level != 0 {
        let node = read_node(store, ptr, true, None, None)?;
        if node.children.len() != 1 {
            break;
        }
        let mut node = Edit::<S>::own(node)?;
        // If a new root previously had another incoming reference, taking
        // its only child adds an edge while that shared copy remains live.
        store.prepare_node(&mut node)?;
        store.retire(node.header)?;
        ptr = node.child(0);
    }
    Ok(ptr)
}

#[derive(Clone, Copy)]
struct KeyInterval {
    start: Key,
    end: Key,
}

fn cut_node<S: RangeStore>(
    store: &mut S,
    ptr: BlockPtr,
    parent: Option<&Node>,
    lower: Option<Key>,
    upper: Option<Key>,
    range: KeyInterval,
) -> Result<Option<(Key, BlockPtr)>, Error> {
    let source = store.take_decoded(ptr)?;
    if source.header.tree != 1 {
        return Err(Error::InvalidNode.at_node(ptr.addr));
    }
    check_bounds(&source, parent.is_none(), lower, upper)?;
    if let Some(parent) = parent {
        same_tree(parent, &source)?;
    }
    let mut node = Edit::<S>::own(source)?;
    store.prepare_node(&mut node)?;
    if ptr.level == 0 {
        let start = node.items.partition_point(|(key, _)| *key < range.start);
        let end = node.items.partition_point(|(key, _)| *key < range.end);
        for (key, value) in node.items.drain(start..end) {
            preemption_point();
            store.remove_leaf_item(key, &value)?;
            *node.payload_bytes.get_mut() -= value.len();
        }
    } else {
        // Work right to left so the upper fence is the original next
        // child's key, even when that next child is removed or rekeyed.
        let mut next = upper;
        for i in (0..node.children.len()).rev() {
            preemption_point();
            let key = node.children[i].key;
            let overlaps = key < range.end && next.is_none_or(|limit| limit > range.start);
            if overlaps {
                let child = node.child(i);
                let covered = key >= range.start && next.is_some_and(|limit| limit <= range.end);
                let replacement = if covered {
                    store.detach_subtree(child)?;
                    None
                } else {
                    cut_node(store, child, Some(&node), Some(key), next, range)?
                };
                match replacement {
                    Some((key, ptr)) => node.children[i] = entry(key, ptr),
                    None => { node.children.remove(i); }
                }
            }
            next = Some(key);
        }
    }
    if node.len() == 0 {
        if parent.is_some() {
            store.retire(node.header)?;
            return Ok(None);
        }
        node.header.level = 0;
    }
    // An empty root has no lower fence. Its link supplies only the pointer.
    let key = (node.len() != 0).then(|| node.key(0)).unwrap_or(range.start);
    let result = (key, node.private_ptr());
    store.put_decoded(node)?;
    Ok(Some(result))
}

/// Reserve, in `pool`, what one later change of `key` (insert of `value`, or
/// delete) can need, without changing the store (DEV-79(3b)). Call it for
/// each change of an operation, against the tree as it stands before
/// the operation, then run the changes with the pool installed. A refusal
/// here is an allocation error with the store unchanged.
///
/// A change can modify each node on its path, split each of them, merge a
/// child that falls below a quarter full with a neighbour, and add a root.
/// Earlier changes of the same operation replace nodes with private ones,
/// so each shared node a later change reaches is on its path or next to it
/// in the tree as planned; both neighbours are planned because an earlier
/// split can move which one is adjacent. An earlier change can also remove
/// or merge away a neighbour, so a later merge's partner can be one no plan
/// sized: such a merge takes its heap requests before it changes anything,
/// moves a shared node only within reserved room, and is left out otherwise
/// (`Edit::rebalance`).
pub fn plan<S: NodeStore>(
    store: &mut S,
    pool: &mut EditPool,
    root: BlockPtr,
    key: Key,
    value: Option<&[u8]>,
) -> Result<(), Error> {
    if value.is_some_and(|value| value.len() > MAX_PAYLOAD) {
        return Err(Error::PayloadTooLarge);
    }
    plan_group(store, pool, root, &One { key, value }, 0).map(|_| ())
}
/// `plan` for a batch `change_batch` makes (DEV-316(3)): one plan per leaf
/// group, each a single change's reservation with the group's growth and
/// shrink at its leaf, against the tree as it stands before the batch.
/// Returns false, with the pool to be dropped, when a group is full
/// (`LeafGroup::full`): the next group would land in a leaf the full one
/// split, which no plan against the tree before the batch can size, so the
/// caller makes the batch as smaller ones (#3660 review).
pub fn plan_batch<S: NodeStore>(
    store: &mut S,
    pool: &mut EditPool,
    root: BlockPtr,
    batch: &dyn Batch,
) -> Result<bool, Error> {
    if (0..batch.len()).any(|i| batch.value(i).is_some_and(|value| value.len() > MAX_PAYLOAD)) {
        return Err(Error::PayloadTooLarge);
    }
    let mut done = 0;
    while done < batch.len() {
        preemption_point();
        match plan_group(store, pool, root, batch, done)? {
            Some(end) => done = end,
            None => return Ok(false),
        }
    }
    Ok(true)
}
/// Plan the leaf group of `batch` that starts at `start`; returns its end,
/// or no end when the group is full.
fn plan_group<S: NodeStore>(
    store: &mut S,
    pool: &mut EditPool,
    root: BlockPtr,
    batch: &dyn Batch,
    start: usize,
) -> Result<Option<usize>, Error> {
    let key = batch.key(start);
    let refused = Error::allocation(root.addr);
    let height = usize::from(root.level);
    let writes = 3 * height + 4;
    // The staged-write list is emptied after each change; shells are used up.
    pool.writes.try_reserve(writes).map_err(|_| refused)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::ReplayLap::start();
    pool.want_shells(writes, refused)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::DR_SPARES);
    pool.demand.writes += writes as u64;
    let mut node = store.read_node(root)?;
    check_bounds(&node, true, None, None)?;
    let mut incremented = false;
    let mut upper = None;
    // Entries the node at the current level can take from a merged neighbour.
    let mut merge_room = 0;
    let mut spare_leaf = 1;
    let mut spare_internal = 2;
    let end = loop {
        let level = node.header.level;
        let planned = store.plan_node(&node, incremented)?;
        if level == 0 {
            // A batch's group adds at most one item per change.
            let group = leaf_group(&node, batch, start, upper);
            if group.full {
                return Ok(None);
            }
            let room = group.end - start;
            pool.add_shrink(node.header.addr, group.shrink)?;
            spare_leaf = spare_leaf.max(node.len() + room + merge_room);
            reserve_node(store, pool, node, planned, room + merge_room)?;
            break group.end;
        }
        if root.addr != node.header.addr {
            pool.add_shrink(node.header.addr, 37)?;
        }
        spare_internal = spare_internal.max(node.len() + 1 + merge_room);
        let i = node.route(key);
        let lower = Some(node.key(i));
        let child_upper = node.children.get(i + 1).map(|e| e.key).or(upper);
        let child = store.read_node(node.child(i))?;
        check_bounds(&child, false, lower, child_upper)?;
        same_tree(&node, &child)?;
        let this_change = if child.header.level == 0 {
            leaf_group(&child, batch, start, child_upper).shrink
        } else {
            37
        };
        let shrink = pool.shrink(child.header.addr) + this_change;
        let mut next_room = 0;
        if node.len() >= 2 && child.used().saturating_sub(shrink) < CAPACITY / 4 {
            let neighbours = [i.checked_sub(1), Some(i + 1).filter(|&j| j < node.len())];
            for j in neighbours.into_iter().flatten() {
                let sibling = store.read_node(node.child(j))?;
                same_tree(&node, &sibling)?;
                let sibling_planned = store.plan_node(&sibling, planned.increments)?;
                let len = sibling.len();
                if sibling.header.level == 0 {
                    spare_leaf = spare_leaf.max(len + child.len() + 1);
                } else {
                    spare_internal = spare_internal.max(len + child.len() + 1);
                }
                reserve_node(store, pool, sibling, sibling_planned, child.len() + 1)?;
                next_room = next_room.max(len);
                pool.demand.releases += 1;
            }
        }
        reserve_node(store, pool, node, planned, 1 + merge_room)?;
        merge_room = next_room;
        incremented = planned.increments;
        upper = child_upper;
        node = child;
    };
    pool.values.try_reserve(end - start).map_err(|_| refused)?;
    for i in start..end {
        if let Some(value) = batch.value(i) {
            pool.values.push(Value::copy(value)?);
        }
    }
    // Spares: a leaf split and a re-split after a leaf merge, and per internal
    // level a split and a re-split, plus a new root.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.skip();
    pool.want_spares(0, 2, spare_leaf + 1, refused)?;
    pool.want_spares(1, 2 * height + 1, spare_internal + 1, refused)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::DR_SPARES);
    // Split halves (two per level after a merge) and a new root take new
    // addresses; an emptied node and each collapsed root level release one.
    pool.demand.addresses += 2 * (height as u64 + 1) + 1;
    pool.demand.releases += height as u64 + 2;
    Ok(Some(end))
}

// Make one node changeable without a heap request. An owned node gains `room`
// more entries in place; a shared one is copied into the pool with that room.
fn reserve_node<S: NodeStore>(
    store: &mut S,
    pool: &mut EditPool,
    node: Arc<Node>,
    planned: Planned,
    room: usize,
) -> Result<(), Error> {
    let header = node.header;
    let refused = Error::allocation(header.addr);
    if planned.increments {
        pool.demand.increments += node.len() as u64;
    }
    if planned.moves {
        pool.demand.addresses += 1;
        pool.demand.releases += 1;
    }
    let ptr = BlockPtr { addr: header.addr, generation: header.generation, level: header.level, csum: 0 };
    // Room adds up over an operation's changes to the same node: an earlier
    // change's insert uses room this change cannot count on.
    let room = pool.add_room(header.addr, room).map_err(|_| refused)?;
    if let Some(i) = pool.copies.iter().position(|copy| copy.header.addr == ptr.addr
        && copy.header.generation == ptr.generation && copy.header.level == ptr.level)
    {
        let copy = Arc::get_mut(&mut pool.copies[i]).ok_or(Error::Store)?;
        let grown = if header.level == 0 { copy.items.try_reserve(room) } else { copy.children.try_reserve(room) };
        return grown.map_err(|_| refused);
    }
    if planned.owned {
        // The store's own entry must be the node's only other holder.
        drop(node);
        // A copy of the store's own node could go stale: an earlier change of
        // the operation edits that node in place, under the same address and
        // generation. If its room cannot be reserved in place, the change
        // falls back to its fallible heap requests.
        store.reserve_owned(ptr, room)?;
        return Ok(());
    }
    copy_into(pool, &node, room).map_err(|_| refused)
}

fn copy_into(pool: &mut EditPool, node: &Node, room: usize) -> Result<(), ()> {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::ReplayLap::start();
    let copied = copy_node_into(pool, node, room);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::DR_COPY);
    copied
}
fn copy_node_into(pool: &mut EditPool, node: &Node, room: usize) -> Result<(), ()> {
    #[cfg(test)] measurement::edit_cost(|c| { c.copies += 1; c.slots += node.len() as u64; });
    let (items, children) = if node.header.level == 0 { (room, 0) } else { (0, room) };
    let mut copy = Node::empty(node.header);
    copy.items.try_reserve_exact(node.items.len() + items).map_err(|_| ())?;
    copy.children.try_reserve_exact(node.children.len() + children).map_err(|_| ())?;
    copy.items.extend(node.items.iter().cloned());
    copy.children.extend_from_slice(&node.children);
    *copy.payload_bytes.get_mut() = node.payload_bytes();
    pool.copies.try_reserve(1).map_err(|_| ())?;
    pool.copies.push(Arc::try_new(copy).map_err(|_| ())?);
    Ok(())
}

