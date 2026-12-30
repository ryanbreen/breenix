//! In-memory copy-on-write transactions (design 2.5, commit step 1).
//!
//! Old node bytes stay in the backing store. Edits and the space-tree fixpoint
//! accumulate private writes; only a successful `settle` supplies a space root
//! to the later commit engine. An error poisons the transaction: discard it and
//! its unpublished FS roots. Reservation policy and device I/O are higher layers.
use super::preempt::preemption_point;
use super::{
    btree::{self, EditPool, Node, NodeStore, Planned},
    format::{self, BlockPtr, Extent, Free, Key, NodeHeader, Ref, Root},
    ordered::{NoMemory, OrderedMap, OrderedSet},
    reserve::Estimate,
    space::{self, Kind},
};
use alloc::{
    collections::VecDeque,
    sync::Arc,
    vec::Vec,
};
use core::cell::RefCell;

/// First address handed out by a scratch transaction. Real block numbers are
/// below 2^48 (format limit) and reservation scratch splits count down from
/// u64::MAX, so scratch addresses name neither (E24 coordinator 601(1)).
const SCRATCH_BASE: u64 = 1 << 62;

type Nodes = OrderedMap<u64, Arc<Node>>;
type PublicationReads = RefCell<Option<OrderedMap<u64, (BlockPtr, Arc<Node>)>>>;

fn read_private(node: &Arc<Node>, ptr: BlockPtr) -> Result<Arc<Node>, btree::Error> {
    if node.private_ptr() != ptr {
        return Err(btree::Error::InvalidNode.at_node(ptr.addr));
    }
    Ok(node.clone())
}

/// Generation N's private node and allocation state at freeze (E24
/// coordinator 597/601(1)). It is immutable once shared: N's preparation and
/// N+1's scratch view each layer their own private maps above it, so a
/// foreground reader never observes N's preparation edits in progress.
#[derive(Default)]
pub struct Frozen {
    nodes: Nodes,
    counts: OrderedMap<(u64, u64), u32>,
    allocated: OrderedSet<u64>,
    data_allocations: OrderedMap<u64, u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Tree(btree::Error),
    Space(space::Error),
}
impl From<btree::Error> for Error {
    fn from(value: btree::Error) -> Self {
        Self::Tree(value)
    }
}
impl From<space::Error> for Error {
    fn from(value: space::Error) -> Self {
        Self::Space(value)
    }
}
impl From<format::Error> for Error {
    fn from(error: format::Error) -> Self {
        match error {
            format::Error::NoMemory => Self::Tree(btree::Error::allocation(0)),
            _ => Self::Invalid,
        }
    }
}
/// The heap refused memory before the transaction changed (E1-15).
fn no_memory<T>(_: T) -> Error {
    Error::Tree(btree::Error::allocation(0))
}

/// The count edits one pass of settlement takes, and so the most runs whose
/// REFs it holds in memory: at most 1 KiB of checksums each (design 2.4).
///
/// Chosen by a sweep on Breenix (ARM64 QEMU, 4 processors, a BreenFS root).
/// Each bound ran bbench's `small-files 10000` and `walk 10000` three times,
/// about 64,000 edits. The row of 512 has the warm-up run as well, 87,000:
///
/// | bound     | ns per edit | longest pass | most SPACE nodes |
/// |-----------|-------------|--------------|------------------|
/// | 16        | 399         | 0.06 ms      | 128              |
/// | 64        | 345         | 0.08 ms      | 125              |
/// | 256       | 330         | 0.11 ms      | 119              |
/// | 512       | 336         | 0.25 ms      | 116              |
/// | 1024      | 320         | 0.40 ms      | 112              |
/// | 4096      | 345         | 1.72 ms      | 111              |
/// | 1,000,000 | 349         | 4.28 ms      | 111              |
///
/// Small passes copy more SPACE nodes, and from 256 on an edit costs about the
/// same. 512 is near the least of both. From 768 on, unlinking 10,000 files
/// needs more than the 256 KiB of heap that breenfs-host-tests allows it.
const COUNT_EDITS_PER_PASS: usize = 512;

/// Fixed transaction budget from the snapshot deletion contract.
pub const REAP_PER_COMMIT: usize = 16;

/// Mount-owned DEAD address index. Carry it into the next transaction after
/// publication instead of walking SPACE again. Dropping an aborted transaction
/// also discards its unpublished index changes; recovery rebuilds it from disk.
#[derive(Default)]
pub struct DeadNodes {
    addresses: OrderedSet<u64>,
}

impl DeadNodes {
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self { addresses: self.addresses.try_clone().map_err(no_memory)? })
    }
    pub fn count(&self) -> u64 {
        self.addresses.len() as u64
    }
}

/// Mount-owned space state carried from a settled transaction into the next
/// one, so no transaction walks FREE or PENDING on disk: the DEAD index, the
/// space-tree node count, the FREE index, the quarantine this mount wrote,
/// the end of the last data allocation (the goal for a file with no extent)
/// and, once the mount is exposed, the end of the last node allocation (the
/// goal for the next node).
#[derive(Default)]
pub struct SpaceState {
    dead: DeadNodes,
    space_nodes: u64,
    free: space::FreeIndex,
    quarantine: space::Quarantine,
    data_goal: u64,
    // Unset, each node takes design 2.5's best fit. Recovery's transactions
    // leave it unset, so their placement is a function of durable state
    // alone, the same on a cold reopen (DEV-271). The mounted writer sets it.
    node_goal: Option<u64>,
    // The device's oldest pinned generation (E2 design 7.1), kept current by
    // the mount's pin table: allocation-time promotion runs inside tree
    // edits, which take no bound argument. Unset outside a mount.
    reuse_bound: Option<alloc::sync::Arc<core::sync::atomic::AtomicU64>>,
    // An ordinary protected batch never runs service promotion or reaping.
    // It can only add DEAD addresses and the current PENDING generation.
    journal: Option<SpaceUndo>,
}
struct SpaceUndo {
    dead_added: Vec<u64>,
    data_goal: u64,
    node_goal: Option<u64>,
    space_nodes: u64,
    generation: u64,
}

impl SpaceState {
    /// A copy, for a preparation that may restart (DEV-88(3)).
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self {
            dead: self.dead.try_clone()?,
            space_nodes: self.space_nodes,
            free: self.free.try_clone()?,
            quarantine: self.quarantine.try_clone()?,
            data_goal: self.data_goal,
            node_goal: self.node_goal,
            reuse_bound: self.reuse_bound.clone(),
            journal: None,
        })
    }
    fn journal(&mut self, generation: u64) {
        self.free.journal();
        assert!(self.journal.replace(SpaceUndo {
            dead_added: Vec::new(),
            data_goal: self.data_goal,
            node_goal: self.node_goal,
            space_nodes: self.space_nodes,
            generation,
        }).is_none());
    }

    fn rollback(&mut self) -> Result<(), Error> {
        if let Some(undo) = self.journal.take() {
            self.free.rollback()?;
            for addr in undo.dead_added {
                self.dead.addresses.remove(&addr);
            }
            self.quarantine.discard_generation(undo.generation);
            self.data_goal = undo.data_goal;
            self.node_goal = undo.node_goal;
            self.space_nodes = undo.space_nodes;
        }
        Ok(())
    }

    fn accept(&mut self) {
        self.free.commit_journal();
        if let Some(journal) = self.journal.take() {
            self.dead.addresses.release_spare();
            self.quarantine.finish_journal(journal.generation);
        }
    }

    pub(super) fn recovery_dead_count(&self) -> u64 {
        self.dead.count()
    }
    pub(super) fn recovery_index_bytes(&self) -> Option<usize> {
        self.free.range_count().checked_mul(256)?
            .checked_add(self.dead.addresses.len().checked_mul(128)?)
    }
    pub(super) fn recovery_space_nodes(&self) -> u64 {
        self.space_nodes
    }
    /// A trial's nodes take the best fit (no node goal), so the trial places
    /// them from the durable cut alone (DEV-271).
    pub(super) fn recovery_seed(&self) -> Result<Self, Error> {
        Ok(Self {
            dead: self.dead.try_clone()?,
            space_nodes: self.space_nodes,
            data_goal: self.data_goal,
            ..Self::default()
        })
    }

    /// Only FREE moves into the trial. The installed DEAD state is still
    /// available for a retry, and PENDING is tracked by the service.
    fn borrow_recovery_free(&mut self, installed: &mut Self) {
        self.free = core::mem::take(&mut installed.free);
        self.free.journal();
    }

    pub(super) fn restore_recovery_free(&mut self, trial: &mut Self) -> Result<(), Error> {
        trial.free.rollback()?;
        self.free = core::mem::take(&mut trial.free);
        Ok(())
    }

    pub(super) fn accept_recovery_free(&mut self) {
        self.free.commit_journal();
    }
    pub fn free(&self) -> &space::FreeIndex {
        &self.free
    }
    pub fn quarantine(&self) -> &space::Quarantine {
        &self.quarantine
    }
}

/// What a transaction still has to write to SPACE for one run of blocks whose
/// reference count it changed. The run's present count is in
/// `Transaction::counts`; settlement compares it with `stored`, so several
/// changes to one run cost one edit, and changes that cancel cost none.
struct CountEdit {
    /// The count before this transaction's first change, which its REF item
    /// must still say at settlement. 0 for a run allocated here.
    stored: u32,
    /// The last release dropped a node whose own references stay counted, so
    /// at count 0 the node becomes DEAD, for the reaper to follow them, and
    /// not quarantined.
    keeps_outgoing: bool,
    /// For a run allocated here, what its REF item will hold: the kind, and
    /// the checksums of its data blocks. It has no REF item yet, and
    /// settlement claims its blocks from FREE.
    allocation: Option<(Kind, Vec<u32>)>,
    /// `carve` made this run from blocks that a stored run held, so
    /// settlement claims nothing from FREE for it.
    piece: bool,
    /// `carve` gave this run's blocks to its pieces and to PENDING, so its
    /// REF goes and its blocks are not quarantined again.
    carved: bool,
}
impl CountEdit {
    /// The first change of a run whose REF item says `stored`.
    fn of(stored: u32) -> Self {
        Self { stored, keeps_outgoing: false, allocation: None, piece: false, carved: false }
    }
    fn try_clone(&self) -> Result<Self, NoMemory> {
        let allocation = match &self.allocation {
            Some((kind, crcs)) => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(crcs.len()).map_err(|_| NoMemory)?;
                copy.extend_from_slice(crcs);
                Some((*kind, copy))
            }
            None => None,
        };
        Ok(Self { stored: self.stored, keeps_outgoing: self.keeps_outgoing, allocation,
            piece: self.piece, carved: self.carved })
    }
}

pub(crate) enum RootChange {
    Delete { id: u64 },
    Put { id: u64, value: Root },
}
impl RootChange {
    fn try_clone(&self) -> Result<Self, Error> {
        Ok(match self {
            Self::Delete { id } => Self::Delete { id: *id },
            Self::Put { id, value } => Self::Put { id: *id, value: value.try_clone()? },
        })
    }
}

/// Read-only node view accepted by the B-tree and space readers.
pub struct View<'a, S> {
    base: &'a S,
    nodes: &'a Nodes,
    frozen: Option<&'a Nodes>,
    reads: &'a PublicationReads,
    // A planned operation's copies of shared nodes, identical to the nodes
    // they copy, so its own reads need no device read (DEV-79(3b)).
    pool: Option<&'a EditPool>,
    // The transaction's search fingers at its node stamp (`Transaction::view`).
    fingers: Option<(&'a btree::FingerSlots, u64)>,
}
impl<S> View<'_, S> {
    fn private(&self, addr: u64) -> Option<&Arc<Node>> {
        self.nodes.get(&addr).or_else(|| self.frozen.and_then(|nodes| nodes.get(&addr)))
    }
}
impl<S: NodeStore> NodeStore for View<'_, S> {
    const METER_POINT_LOOKUPS: bool = S::METER_POINT_LOOKUPS;

    fn read_node(&self, ptr: BlockPtr) -> Result<Arc<Node>, btree::Error> {
        if let Some(node) = self.private(ptr.addr) {
            self.base.fetch_work()?;
            return read_private(node, ptr);
        }
        if let Some(copy) = self.pool.and_then(|pool| pool.copy(ptr)) {
            return Ok(copy.clone());
        }
        if let Some((key, node)) = self.reads.borrow().as_ref().and_then(|reads| reads.get(&ptr.addr)) {
            if *key == ptr { self.base.fetch_work()?; return Ok(node.clone()); }
        }
        let node = self.base.read_node(ptr)?;
        if let Some(reads) = self.reads.borrow_mut().as_mut() {
            // Recovery retains these decodings for the lifetime of its
            // candidate. Charge them here, rather than charging a streaming
            // read whose decoding dies when its path unwinds.
            self.base.memory_work(64 * 1024)?;
            // A cache: a refused entry is only read again later.
            let _ = reads.put(ptr.addr, (ptr, node.clone()));
        }
        Ok(node)
    }
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        if let Some(node) = self.private(addr) {
            self.base.fetch_work()?;
            return node.encode().map(|(_, bytes)| bytes);
        }
        self.base.get(addr)
    }
    fn item_work(&self, count: u64) -> Result<(), btree::Error> { self.base.item_work(count) }
    fn fingers(&self) -> Option<btree::Fingers<'_>> {
        self.fingers.map(|(slots, stamp)| btree::Fingers { slots, stamp })
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
}

enum Backing<'a, S> {
    Borrowed(&'a S),
    Owned(S),
}
impl<S> Backing<'_, S> {
    fn get(&self) -> &S {
        match self {
            Self::Borrowed(base) => base,
            Self::Owned(base) => base,
        }
    }
}

pub struct Transaction<'a, S> {
    base: Backing<'a, S>,
    generation: u64,
    original_space: BlockPtr,
    space_root: BlockPtr,
    space_nodes: u64,
    original_space_nodes: u64,
    // Preparation reads each immutable node at most once even when the
    // working set is larger than the mounted reader's bounded cache.
    reads: PublicationReads,
    free_delta: i64,
    nodes: Nodes,
    // Moves whenever a node `view` resolves can change: an insert into or
    // removal from `nodes`, an in-place change of one of its nodes, a
    // freeze, or a replaced base. A search finger taken at another stamp is
    // not followed (btree::Fingers).
    node_stamp: u64,
    fingers: btree::FingerSlots,
    allocated: OrderedSet<u64>,
    allocated_blocks: u64,
    space_allocated_blocks: u64,
    data_allocations: OrderedMap<u64, u64>,
    counts: OrderedMap<(u64, u64), u32>,
    count_edits: OrderedMap<(u64, u64), CountEdit>,
    // Runs allocated by this transaction whose count is back to 0
    // (metadata_estimate).
    released_new: u64,
    root_changes: VecDeque<RootChange>,
    // This generation's releases not yet written to PENDING, coalesced.
    staged: OrderedMap<u64, u64>,
    // PENDING made allocatable in this transaction (the FREE index already
    // has it); settlement applies the SPACE edits.
    promotion: Option<space::Promotion>,
    promoted: bool,
    recovery: Option<RecoveryWork>,
    failure: Option<Error>,
    // Counts successful changes, so a caller can tell whether an error came
    // before or after an operation's first change (E1-15 review C1).
    changes: u64,
    next_root_id: u64,
    state: SpaceState,
    reaped: usize,
    // Freeze (601(1)) moves the four private maps above into this shared,
    // immutable layer; the maps above then hold only later private changes.
    frozen: Option<Arc<Frozen>>,
    // A scratch fork names nodes with fake addresses; settle refuses it:
    // N+1 allocates no real block while N is in flight (601(1)).
    scratch: Option<u64>,
    // A scratch fork starts with an empty DEAD index; this records whether
    // the frozen generation's index held any node (`dead_pending`).
    frozen_dead: bool,
    // What a planned operation's edits draw on (DEV-79(3b)).
    pool: Option<EditPool>,
    // Data reference changes the planned operation makes: its own
    // increments and releases and its EXTENT edits' releases. Each can open
    // a count edit and a count entry (review C2).
    planned_counts: usize,
}
/// Private settlement observations and limits for one recovery candidate.
#[derive(Default)]
pub struct RecoveryWork {
    limit: u64,
    edit_limit: u64,
    pub space_edits: u64,
    pub splits: u64,
    pub retirements: u64,
    pub ref_edits: u64,
    pub dead_edits: u64,
    pub ref_delta: i64,
    pub dead_delta: i64,
    pub pending_delta: i64,
    pub pending: OrderedMap<u64, Option<format::Pending>>,
    pub released: Vec<(u64, u64)>,
    /// The cut's PENDING runs, when nodes take a place that keeps the runs
    /// they will join whole (`FreeIndex::choose_joining`, #3576).
    joins: Option<Arc<OrderedMap<u64, format::Pending>>>,
}

/// Tree geometry for the caller's reservation policy.
pub struct ReservationPaths {
    pub uncopied_fs_nodes: u64,
    pub private_fs_root: bool,
    pub fs_height: u64,
    pub space_height: u64,
    pub space_nodes: u64,
    /// A node an edit copies may be shared: another root or a DEAD node can
    /// reference it. The copy then takes a reference to each child or data
    /// extent (`prepare`), up to btree::MAX_REFERENCES deferred count edits.
    pub shared: bool,
}
impl ReservationPaths {
    /// SPACE changes owed for the references that `copies` copied nodes take
    /// when they may be shared: one deferred count edit per child or data extent,
    /// at most btree::MAX_REFERENCES a node, each settled in at most three
    /// changes (metadata_estimate). Estimate::blocks caps the total at the
    /// whole-tree bound of design 2.8.
    pub fn shared_copy_changes(&self, copies: u64) -> Option<u64> {
        if !self.shared { return Some(0); }
        copies.checked_mul(3 * btree::MAX_REFERENCES)
    }
}
impl<'a, S: NodeStore> Transaction<'a, S> {
    fn blank(base: Backing<'a, S>, generation: u64, space_root: BlockPtr, state: SpaceState) -> Self {
        Self {
            base,
            generation,
            original_space: space_root,
            space_root,
            space_nodes: state.space_nodes,
            original_space_nodes: state.space_nodes,
            reads: RefCell::new(None),
            free_delta: 0,
            nodes: OrderedMap::new(),
            node_stamp: 0,
            fingers: btree::FingerSlots::default(),
            allocated: OrderedSet::new(),
            allocated_blocks: 0,
            space_allocated_blocks: 0,
            data_allocations: OrderedMap::new(),
            counts: OrderedMap::new(),
            count_edits: OrderedMap::new(),
            released_new: 0,
            root_changes: VecDeque::new(),
            staged: OrderedMap::new(),
            promotion: None,
            promoted: false,
            recovery: None,
            failure: None,
            changes: 0,
            next_root_id: 0,
            state,
            reaped: 0,
            frozen: None,
            scratch: None,
            frozen_dead: false,
            pool: None,
            planned_counts: 0,
        }
    }
    /// Start the first transaction without inventing a durable generation 0.
    /// Block 20 is already private to generation 1; its REF and the remaining
    /// FREE range seed the SPACE tree and the FREE index.
    pub fn format(base: S, uuid: [u8; 16], total: u64) -> Result<Self, Error> {
        if !(16384..=1 << 48).contains(&total) {
            return Err(Error::Invalid);
        }
        let entries = [
            (
                Key {
                    object: 20,
                    item_type: format::REF,
                    offset: 4,
                },
                format::Ref {
                    refcount: 1,
                    kind: 2,
                    alloc_generation: 1,
                    crcs: Vec::new(),
                }
                .encode()?,
            ),
            (
                Key {
                    object: 0xffff_ffff_ffff_ff20,
                    item_type: format::FREE,
                    offset: 24,
                },
                format::copied(&format::Free { length: total - 28 }.encode())?,
            ),
        ];
        let mut items = Vec::new();
        items.try_reserve_exact(entries.len()).map_err(no_memory)?;
        for (key, value) in entries { items.push((key, btree::Value::copy(&value)?)); }
        let node = Arc::try_new(Node::leaf(
            NodeHeader { tree: 2, fs_uuid: uuid, addr: 20, generation: 1,
                ..NodeHeader::default() },
            items,
        )).map_err(no_memory)?;
        let root = node.private_ptr();
        let mut state = SpaceState { space_nodes: 1, ..SpaceState::default() };
        state.free.insert(24, total - 28)?;
        let mut txn = Self::blank(Backing::Owned(base), 1, root, state);
        txn.nodes.put(20, node).map_err(no_memory)?;
        txn.nodes_changed();
        txn.allocated.try_insert(20).map_err(no_memory)?;
        txn.allocated_blocks = 4;
        txn.counts.put((20, 4), 1).map_err(no_memory)?;
        Ok(txn)
    }
    pub fn new(base: &'a S, space_root: BlockPtr, generation: u64) -> Result<Self, Error> {
        Self::with_backing(Backing::Borrowed(base), space_root, generation, None)
    }
    /// Own a read-only store so an adapter can retain a transaction between calls.
    pub fn new_owned(base: S, space_root: BlockPtr, generation: u64) -> Result<Self, Error> {
        Self::with_backing(Backing::Owned(base), space_root, generation, None)
    }
    /// Build the recovery indices using bounded streaming SPACE scans.
    pub fn new_recovery(base: S, space_root: BlockPtr, generation: u64) -> Result<Self, Error> {
        let (free, quarantine) = space::open(&base, space_root)?;
        let state = SpaceState {
            dead: DeadNodes { addresses: space::stream_dead(&base, space_root)? },
            space_nodes: btree::reservation_nodes(&base, space_root, None, 0)?,
            free,
            quarantine,
            data_goal: 0,
            node_goal: None,
            reuse_bound: None,
            journal: None,
        };
        Self::new_owned_continuing(base, space_root, generation, state)
    }

    /// Continue a mount from its preceding transaction's settled space state
    /// at this space root. This constructor walks no part of SPACE.
    pub fn new_owned_continuing(
        base: S,
        space_root: BlockPtr,
        generation: u64,
        state: SpaceState,
    ) -> Result<Self, Error> {
        Self::with_backing(Backing::Owned(base), space_root, generation, Some(state))
    }
    fn with_backing(
        base: Backing<'a, S>,
        space_root: BlockPtr,
        generation: u64,
        continuation: Option<SpaceState>,
    ) -> Result<Self, Error> {
        let h = base.get().read_node(space_root)?.header;
        if h.tree != 2
            || h.addr != space_root.addr
            || h.generation != space_root.generation
            || h.level != space_root.level
            || generation <= h.generation
        {
            return Err(Error::Invalid);
        }
        let state = match continuation {
            Some(state) => state,
            None => {
                let (free, quarantine) = space::open(base.get(), space_root)?;
                SpaceState {
                    dead: DeadNodes { addresses: space::dead_nodes(base.get(), space_root)? },
                    space_nodes: btree::reservation_nodes(base.get(), space_root, None, 0)?,
                    free,
                    quarantine,
                    data_goal: 0,
                    node_goal: None,
                    reuse_bound: None,
                    journal: None,
                }
            }
        };
        Ok(Self::blank(base, generation, space_root, state))
    }
    /// The read-only store beneath this transaction's private nodes.
    pub fn base(&self) -> &S {
        self.base.get()
    }
    /// A node `view` resolves may change (`node_stamp`).
    fn nodes_changed(&mut self) {
        self.node_stamp = self.node_stamp.wrapping_add(1);
    }
    pub fn base_mut(&mut self) -> &mut S {
        self.nodes_changed();
        match &mut self.base {
            Backing::Owned(base) => base,
            Backing::Borrowed(_) => panic!("only an owned transaction can replace its store"),
        }
    }
    pub fn view(&self) -> View<'_, S> {
        View {
            base: self.base.get(),
            nodes: &self.nodes,
            reads: &self.reads,
            frozen: self.frozen.as_deref().map(|frozen| &frozen.nodes),
            pool: self.pool.as_ref(),
            fingers: (!S::METER_POINT_LOOKUPS).then_some((&self.fingers, self.node_stamp)),
        }
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Freeze this generation's private state (E24 coordinator 597/601(1)).
    /// Moves its node, count and allocation maps into one shared immutable
    /// layer, a constant number of pointer moves, and returns N+1's scratch
    /// transaction over that layer and `base`, the published N-1 store. This
    /// transaction keeps preparing N above the same layer; neither side can
    /// change what the other reads. The scratch fork allocates fake addresses
    /// only, has no FREE index and refuses publication work.
    pub fn fork(&mut self, base: S) -> Result<Transaction<'a, S>, Error> {
        self.healthy()?;
        if self.frozen.is_some() || self.scratch.is_some() {
            return Err(Error::Invalid);
        }
        // Refuse before any map moves.
        let generation = self.generation.checked_add(1).ok_or(Error::Invalid)?;
        let mut frozen = Arc::try_new(Frozen::default()).map_err(no_memory)?;
        let layer = Arc::get_mut(&mut frozen).expect("a new frozen layer is unshared");
        layer.nodes = core::mem::take(&mut self.nodes);
        self.nodes_changed();
        layer.counts = core::mem::take(&mut self.counts);
        layer.allocated = core::mem::take(&mut self.allocated);
        layer.data_allocations = core::mem::take(&mut self.data_allocations);
        self.frozen = Some(frozen.clone());
        let state = SpaceState { space_nodes: self.original_space_nodes, ..SpaceState::default() };
        let mut scratch = Transaction::blank(Backing::Owned(base), generation, self.original_space, state);
        scratch.next_root_id = self.next_root_id;
        scratch.frozen = Some(frozen);
        scratch.scratch = Some(SCRATCH_BASE);
        scratch.frozen_dead = self.dead_pending();
        Ok(scratch)
    }
    /// Freeze as `fork` does, and also return the transaction N's preparation
    /// edits (DEV-88(3)). This transaction stays N's immutable seed: the
    /// preparation copies its unfrozen state (count edits, staged releases, ROOT
    /// changes, promotion and the space state) before any map moves, and
    /// shares the frozen layer, so a refused preparation is discarded whole
    /// and `restart_copy` makes the next one from the seed.
    pub fn fork_restartable(&mut self, scratch: S, preparation: S) -> Result<(Self, Self), Error> {
        let mut copy = self.copy_unfrozen(preparation, false)?;
        let scratch = self.fork(scratch)?;
        copy.frozen = self.frozen.clone();
        Ok((scratch, copy))
    }
    /// A fresh preparation of this seed, which `fork_restartable` froze or
    /// `next_generation` opened (DEV-88(3)): its private maps are empty or in
    /// the shared frozen layer, so only the unfrozen state is copied.
    pub fn restart_copy(&self, base: S) -> Result<Self, Error> {
        if !self.nodes.is_empty() || !self.counts.is_empty() || !self.allocated.is_empty()
            || !self.data_allocations.is_empty()
        {
            return Err(Error::Invalid);
        }
        let mut copy = self.copy_unfrozen(base, false)?;
        copy.frozen = self.frozen.clone();
        Ok(copy)
    }
    /// Isolate an exact admission trial from the materialized open view.
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn admission_copy(&self, base: S) -> Result<Self, Error> {
        self.publishable()?;
        let mut copy = self.copy_unfrozen(base, false)?;
        copy.frozen = self.frozen.clone();
        copy.nodes = self.nodes.try_clone().map_err(no_memory)?;
        copy.counts = self.counts.try_clone().map_err(no_memory)?;
        copy.allocated = self.allocated.try_clone().map_err(no_memory)?;
        copy.data_allocations = self.data_allocations.try_clone().map_err(no_memory)?;
        Ok(copy)
    }

    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn admission_allocated(&self) -> u64 {
        self.allocated_blocks
    }

    /// The foreground scratch fork never reads the physical allocator.
    /// Move that allocator into the attempt and keep only its sparse journal.
    pub fn journaled_restart(&mut self, base: S) -> Result<Self, Error> {
        if !self.nodes.is_empty() || !self.counts.is_empty() || !self.allocated.is_empty()
            || !self.data_allocations.is_empty() || self.state.journal.is_some()
        {
            return Err(Error::Invalid);
        }
        let mut copy = self.copy_unfrozen(base, true)?;
        copy.frozen = self.frozen.clone();
        copy.state = core::mem::take(&mut self.state);
        copy.state.journal(self.generation);
        Ok(copy)
    }

    pub fn restore_journal(&mut self, attempt: &mut Self) -> Result<(), Error> {
        attempt.state.rollback()?;
        self.state = core::mem::take(&mut attempt.state);
        Ok(())
    }

    pub fn finish_journal(&mut self) {
        self.state.accept();
    }

    /// Everything but the four private maps and the frozen layer, copied
    /// fallibly. The copy reads `base` where the seed read its own store.
    fn copy_unfrozen(&self, base: S, transfer_state: bool) -> Result<Self, Error> {
        self.healthy()?;
        if self.scratch.is_some() {
            return Err(Error::Invalid);
        }
        let mut root_changes = VecDeque::new();
        root_changes.try_reserve_exact(self.root_changes.len()).map_err(no_memory)?;
        for change in &self.root_changes {
            root_changes.push_back(change.try_clone()?);
        }
        let promotion = self.promotion.as_ref().map(space::Promotion::try_clone).transpose()?;
        let state = if transfer_state { SpaceState::default() } else { self.state.try_clone()? };
        let mut copy = Self::blank(Backing::Owned(base), self.generation, self.original_space, state);
        copy.space_root = self.space_root;
        copy.space_nodes = self.space_nodes;
        copy.original_space_nodes = self.original_space_nodes;
        copy.free_delta = self.free_delta;
        copy.allocated_blocks = self.allocated_blocks;
        copy.space_allocated_blocks = self.space_allocated_blocks;
        copy.count_edits = self.count_edits.try_clone_with(CountEdit::try_clone).map_err(no_memory)?;
        copy.released_new = self.released_new;
        copy.root_changes = root_changes;
        copy.staged = self.staged.try_clone().map_err(no_memory)?;
        copy.promotion = promotion;
        copy.promoted = self.promoted;
        copy.changes = self.changes;
        copy.next_root_id = self.next_root_id;
        copy.reaped = self.reaped;
        copy.frozen_dead = self.frozen_dead;
        Ok(copy)
    }
    /// Whether a DEAD node still holds references to its children, so a live
    /// node can be shared with it even when only one root remains.
    pub(super) fn dead_pending(&self) -> bool {
        self.state.dead.count() != 0 || self.frozen_dead
    }
    fn private_node(&self, addr: u64) -> Option<&Arc<Node>> {
        self.nodes.get(&addr)
            .or_else(|| self.frozen.as_ref().and_then(|frozen| frozen.nodes.get(&addr)))
    }
    fn known_count(&self, start: u64, length: u64) -> Option<u32> {
        self.counts.get(&(start, length)).copied()
            .or_else(|| self.frozen.as_ref().and_then(|frozen| frozen.counts.get(&(start, length)).copied()))
    }
    fn is_allocated(&self, addr: u64) -> bool {
        self.allocated.contains(&addr)
            || self.frozen.as_ref().is_some_and(|frozen| frozen.allocated.contains(&addr))
    }
    fn data_length(&self, start: u64) -> Option<u64> {
        self.data_allocations.get(&start).copied()
            .or_else(|| self.frozen.as_ref().and_then(|frozen| frozen.data_allocations.get(&start).copied()))
    }
    fn publishable(&self) -> Result<(), Error> {
        if self.scratch.is_some() { Err(Error::Invalid) } else { self.healthy() }
    }
    pub(super) fn reservation_paths(
        &self,
        root: BlockPtr,
        ino: u64,
        uncopied: Option<u64>,
    ) -> Result<ReservationPaths, Error> {
        let view = self.view();
        let space_nodes = self.space_nodes;
        Ok(ReservationPaths {
            uncopied_fs_nodes: if let Some(count) = uncopied {
                count
            } else if self.owns_leaf(root) {
                0
            } else {
                let mut count = 0;
                btree::object_nodes(&view, root, (ino, ino), self.generation, &mut |_| { count += 1; true })?;
                count
            },
            private_fs_root: root.generation == self.generation
                && self.known_count(root.addr, 4) == Some(1),
            fs_height: u64::from(root.level),
            space_height: u64::from(self.space_root.level),
            space_nodes,
            // Files::reservation_paths knows the other roots.
            shared: self.dead_pending(),
        })
    }
    /// Read each node that can hold `ino`'s keys, leaves included, which
    /// `reservation_paths` only counts.
    pub(super) fn read_paths(&self, root: BlockPtr, ino: u64) -> Result<(), Error> {
        btree::reservation_nodes(&self.view(), root, Some(ino), self.generation)?;
        Ok(())
    }
    pub fn space_node_count(&self) -> u64 {
        self.space_nodes
    }
    /// The live SPACE root's level and node count.
    pub fn space_geometry(&self) -> (u64, u64) {
        (u64::from(self.space_root.level), self.space_nodes)
    }
    pub(super) fn free_capacity(&self) -> (u64, u64) {
        self.state.free.capacity()
    }
    /// The live FREE stock where this transaction holds a FREE index. A
    /// scratch fork (`fork`) holds no index and returns no stock.
    pub(super) fn live_free(&self) -> Option<(u64, u64)> {
        self.scratch.is_none().then(|| self.state.free.capacity())
    }
    /// Whether this is a scratch fork (`fork`): N+1 over frozen N, whose
    /// changes are replayed onto N's installed trees.
    pub(super) fn is_scratch(&self) -> bool {
        self.scratch.is_some()
    }

    /// Certify one create or non-last unlink when the installed FS and SPACE trees
    /// are both private-to-the-root leaves. The SPACE leaf has room for all
    /// potential new FS addresses, the old FS leaf and both addresses from
    /// copying SPACE. Each has at most one REF or PENDING item, at 37 bytes
    /// including its slot. End allocations cannot add FREE slots, and the
    /// existing ROOT update keeps its size. No split means SPACE COW stops
    /// after its one old-address replacement.
    pub fn certify_single_leaf_namespace(
        &self,
        fs_root: BlockPtr,
    ) -> Result<(Option<super::deferred::SpaceBound>, bool), Error> {
        use super::deferred::{EditCredit, SpaceBound};

        self.publishable()?;
        if self.changes != 0 || fs_root.level != 0 || self.space_root.level != 0
            || self.space_nodes != 1 || self.dead_pending()
        {
            return Ok((None, false));
        }
        let view = self.view();
        let ownership = space::reference(&view, self.space_root, fs_root.addr, 4)?;
        let Some(reference) = ownership else { return Err(Error::Invalid) };
        if reference.kind != Kind::FsNode as u8 {
            return Err(Error::Invalid);
        }
        let leaf = view.read_node(self.space_root)?;
        let credit = EditCredit::CREATE;
        let needed = (credit.fs_nodes() as usize + 3) * (21 + 16);
        if reference.refcount != 1 || leaf.leaf_room().is_none_or(|room| room < needed) {
            return Ok((None, false));
        }
        Ok((Some(SpaceBound::singleton_namespace()),
            leaf.leaf_room().is_some_and(|room| room >= 2 * needed)))
    }
    /// Blocks already allocated plus the unchanged design-2.8 bound for work
    /// still deferred to publication. Include the mounted ROOT's final update
    /// and FS edits for orphan cleanup; no unused split paths are retained.
    /// A count edit settles in at most three SPACE item changes (a FREE split and
    /// its REF, or the REF and its PENDING run); one this transaction
    /// allocated and released again settles in a FREE split and a PENDING run,
    /// so it counts twice.
    ///
    /// `orphan_fs` is the FS nodes the cleanup of `orphan_count` orphans can
    /// copy (Files::orphan_fs_nodes): twelve per orphan per level, or fewer
    /// under the trees' topology bound (DEV-286(c)). The SPACE changes keep
    /// the per-orphan count, which the SPACE term caps by its own topology,
    /// so SPACE is priced as before.
    pub(super) fn metadata_estimate(&self, root: BlockPtr, orphan_count: u64, orphan_fs: u64)
        -> Result<Estimate, Error>
    {
        let orphan_levels = orphan_count.checked_mul(3 * 4 * (u64::from(root.level) + 2))
            .ok_or(space::Error::ENOSPC)?;
        let fs_levels = orphan_fs.min(orphan_levels);
        let deferred = (self.count_edits.len() as u64)
            .checked_add(self.released_new)
            .and_then(|n| n.checked_add(self.root_changes.len() as u64))
            .and_then(|n| n.checked_add(u64::from(self.promotion.is_some())))
            .ok_or(space::Error::ENOSPC)?;
        let changes = deferred.checked_add(1)
            .and_then(|n| n.checked_add(orphan_levels))
            .and_then(|n| n.checked_mul(3)).ok_or(space::Error::ENOSPC)?;
        Ok(Estimate {
            data_blocks: self.allocated_blocks,
            fs_levels,
            space_changes: changes,
            space_height: u64::from(self.space_root.level),
            space_nodes: self.space_nodes,
            ..Estimate::default()
        })
    }
    pub(super) fn begin_preparation(&self) {
        if self.reads.borrow().is_none() {
            self.reads.replace(Some(OrderedMap::new()));
        }
    }
    pub(super) fn free_blocks(&self, base: u64) -> Option<u64> {
        base.checked_add_signed(self.free_delta)
    }
    /// Private decoded nodes after settlement, including the frozen layer.
    pub fn writes(&self) -> impl Iterator<Item = (&u64, &Arc<Node>)> + '_ {
        let frozen = self.frozen.as_deref().map(|frozen| &frozen.nodes);
        frozen.into_iter().flatten()
            .filter(|(addr, _)| !self.nodes.contains_key(addr))
            .chain(self.nodes.iter())
    }
    fn healthy(&self) -> Result<(), Error> {
        self.failure.map_or(Ok(()), Err)
    }
    /// Successful changes so far. Mutating methods report through `result`;
    /// update_root and delete_root count their own change.
    pub fn changes(&self) -> u64 {
        self.changes
    }
    /// An operation failed after it changed this transaction: discard it,
    /// as any error inside an edit already does.
    pub fn poison(&mut self) {
        self.failure.get_or_insert(Error::Invalid);
    }
    pub fn poisoned(&self) -> bool {
        self.failure.is_some()
    }
    /// Room for one ROOT change, taken before the edit the record follows.
    pub fn reserve_root_change(&mut self) -> Result<(), Error> {
        self.healthy()?;
        self.root_changes.try_reserve(1).map_err(no_memory)
    }
    fn result<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        match result {
            Ok(value) => {
                self.changes += 1;
                Ok(value)
            }
            Err(error) => {
                let error = *self.failure.get_or_insert(error);
                Err(error)
            }
        }
    }
    fn count(&mut self, start: u64, length: u64) -> Result<u32, Error> {
        let known = self.known_count(start, length).is_some();
        let count = self.references(start, length)?;
        if !known { self.counts.put((start, length), count).map_err(no_memory)?; }
        Ok(count)
    }
    /// The references that items and nodes hold to a run.
    pub fn references(&self, start: u64, length: u64) -> Result<u32, Error> {
        if let Some(count) = self.known_count(start, length) {
            return Ok(count);
        }
        let original = View { base: self.base.get(), nodes: &OrderedMap::new(),
            frozen: None, reads: &self.reads, pool: None, fingers: None };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _step = crate::profile::Step::enter(crate::profile::CK_COUNT);
        Ok(space::reference(&original, self.original_space, start, length)?.ok_or(Error::Invalid)?.refcount)
    }
    fn reserve(&mut self, length: u64, kind: Kind, crcs: &[u32]) -> Result<u64, Error> {
        self.reserve_extent(length, kind, crcs, None, false)
            .map(|(start, _)| start)
    }
    /// Choose blocks from the FREE index, near `goal` when one is given. FREE
    /// is preferred: the eligible quarantine becomes allocatable only when FREE
    /// cannot hold the request (design 2.5 reuse rule). A short data run then takes
    /// the largest range. Settlement claims the chosen range from FREE.
    fn reserve_extent(
        &mut self,
        length: u64,
        kind: Kind,
        crcs: &[u32],
        goal: Option<u64>,
        short_data: bool,
    ) -> Result<(u64, u64), Error> {
        if let Some(work) = &self.recovery {
            if kind == Kind::Data
                || self.allocated_blocks.checked_add(length).is_none_or(|n| n > work.limit)
            {
                return Err(space::Error::ENOSPC.into());
            }
        }
        if !space::valid_shape(length, kind as u8, 1, crcs.len()) {
            return Err(Error::Space(space::Error::Invalid));
        }
        if self.recovery.is_some() {
            self.base.get().memory_work(96 * 1024)?;
        }
        // The count edit's CRC copy is taken before the FREE index changes.
        let mut edit_crcs = Vec::new();
        edit_crcs.try_reserve_exact(crcs.len().min(length as usize)).map_err(no_memory)?;
        let (start, length) = if let Some(next) = self.scratch.as_mut() {
            // N+1 while N is in flight: a view-only address. Record the same
            // custody and count edit as a real allocation, so reservation debt still
            // counts it; replay onto N's published view allocates.
            let start = *next;
            *next = next.checked_add(length).ok_or(Error::Invalid)?;
            (start, length)
        } else {
            #[cfg(test)]
            if btree::measurement::allocations_refused() { return Err(space::Error::ENOSPC.into()); }
            // On the exposed mount a node follows the mount's last node, so
            // one commit's copies go out in one write and their space edits
            // stay in the same SPACE leaves, instead of each copy taking the
            // smallest hole anywhere on the volume (DEV-264(3)). Recovery
            // has no node goal and keeps the best fit (DEV-271).
            let node_goal = self.state.node_goal
                .filter(|_| kind != Kind::Data && length == space::NODE_BLOCKS);
            let choose = |free: &space::FreeIndex, short: bool| match node_goal {
                Some(node_goal) => free.choose_node(node_goal),
                None => free.choose(length, goal, short),
            };
            let mut choice = match self.recovery.as_ref().and_then(|work| work.joins.as_deref()) {
                Some(pending) if length == space::NODE_BLOCKS => self.state.free.choose_joining(pending),
                _ => choose(&self.state.free, false),
            };
            if choice.is_none() && self.recovery.is_none() {
                self.promote_eligible(u64::MAX)?;
                choice = choose(&self.state.free, short_data);
            }
            let (start, chosen) = choice.ok_or(space::Error::ENOSPC)?;
            self.state.free.remove(start, chosen)?;
            if kind == Kind::Data {
                self.state.data_goal = start.checked_add(chosen).ok_or(Error::Invalid)?;
            } else if node_goal.is_some() {
                self.state.node_goal = Some(start.checked_add(chosen).ok_or(Error::Invalid)?);
            }
            (start, chosen)
        };
        let crcs = &crcs[..crcs.len().min(length as usize)];
        self.counts.put((start, length), 1).map_err(no_memory)?;
        if kind == Kind::Data { self.data_allocations.put(start, length).map_err(no_memory)?; }
        self.allocated_blocks = self.allocated_blocks.checked_add(length).ok_or(Error::Invalid)?;
        if kind == Kind::SpaceNode {
            self.space_allocated_blocks = self.space_allocated_blocks.checked_add(length).ok_or(Error::Invalid)?;
        }
        self.allocated.try_insert(start).map_err(no_memory)?;
        edit_crcs.extend_from_slice(crcs);
        let count_edit = CountEdit { allocation: Some((kind, edit_crcs)), ..CountEdit::of(0) };
        if self.count_edits.put((start, length), count_edit).map_err(no_memory)?.is_some() {
            return Err(Error::Invalid);
        }
        Ok((start, length))
    }
    /// Make PENDING released at or before G-2 allocatable, once per
    /// transaction: the FREE index gains it now, SPACE at settlement.
    fn promote_eligible(&mut self, bound: u64) -> Result<(), Error> {
        if self.promoted || self.recovery.is_some() || self.scratch.is_some() || self.state.journal.is_some() {
            return Ok(());
        }
        let original = View { base: self.base.get(), nodes: &OrderedMap::new(),
            frozen: None, reads: &self.reads, pool: None, fingers: None };
        let shared = self.state.reuse_bound.as_ref()
            .map_or(u64::MAX, |bound| bound.load(core::sync::atomic::Ordering::SeqCst));
        // A refused promotion leaves FREE and the quarantine as they were
        // (review C5), and a later allocation of this transaction may
        // promote again.
        let promotion = self.state.quarantine.promote(&original, self.original_space,
            self.generation, &mut self.state.free, bound.min(shared))?;
        self.promoted = true;
        if !promotion.is_empty() {
            self.promotion = Some(promotion);
        }
        Ok(())
    }
    /// The initial reference belongs to the caller and is transferred to its
    /// new EXTENT item. Additional items naming that REF need `increment` first.
    pub fn allocate_data(&mut self, crcs: &[u32]) -> Result<u64, Error> {
        self.allocate_data_run(crcs, None).and_then(|(start, length)| {
            if length == crcs.len() as u64 { Ok(start) } else { Err(Error::Invalid) }
        })
    }
    /// `allocate_data_run` in the smallest free range that holds the run, not
    /// near a goal: on a full volume the ranges that hold a node stay whole.
    pub fn allocate_data_fitting(&mut self, crcs: &[u32]) -> Result<(u64, u64), Error> {
        self.healthy()?;
        let result = self.reserve_extent(crcs.len() as u64, Kind::Data, crcs, None, true);
        self.result(result)
    }

    /// Replace a data run by its `kept` pieces, each `(offset, blocks)` in
    /// the run in ascending order, and release the blocks between them. Each
    /// piece starts with the one reference of the item the caller then puts
    /// in place of an item of the run. The caller replaces all of those, so
    /// the run's own count reaches zero.
    pub fn carve(&mut self, start: u64, length: u64, kept: &[(u64, u64)]) -> Result<(), Error> {
        self.healthy()?;
        let result = (|| {
            let crcs = match self.count_edits.get(&(start, length)) {
                Some(CountEdit { allocation: Some((Kind::Data, crcs)), piece: true, .. }) => {
                    let mut copy = Vec::new();
                    copy.try_reserve_exact(crcs.len()).map_err(no_memory)?;
                    copy.extend_from_slice(crcs);
                    copy
                }
                Some(CountEdit { allocation: Some(_), .. }) => return Err(Error::Invalid),
                _ => space::reference(&self.view(), self.space_root, start, length)?
                    .filter(|r| r.kind == Kind::Data as u8).ok_or(Error::Invalid)?.crcs,
            };
            let before = self.count(start, length)?;
            let mut at = 0;
            for &(offset, blocks) in kept {
                let stop = offset.checked_add(blocks).filter(|&stop| offset >= at && blocks != 0 && stop <= length)
                    .ok_or(Error::Invalid)?;
                if offset != at { self.stage(start + at, offset - at)?; }
                let mut own = Vec::new();
                own.try_reserve_exact(blocks as usize).map_err(no_memory)?;
                own.extend_from_slice(crcs.get(offset as usize..stop as usize).ok_or(Error::Invalid)?);
                self.counts.put((start + offset, blocks), 1).map_err(no_memory)?;
                let piece = CountEdit { allocation: Some((Kind::Data, own)), piece: true, ..CountEdit::of(0) };
                if self.count_edits.put((start + offset, blocks), piece).map_err(no_memory)?.is_some() {
                    return Err(Error::Invalid);
                }
                at = stop;
            }
            if at != length { self.stage(start + at, length - at)?; }
            self.count_edits.try_get_or_insert_with((start, length), || CountEdit::of(before))
                .map_err(no_memory)?.carved = true;
            Ok(())
        })();
        self.result(result)
    }
    /// Reserve one physical data run, which may cover only a prefix. Record
    /// its actual length so settlement and EXTENT ownership agree. `goal` is
    /// the block that would continue the file's existing data; without one the
    /// run follows this mount's last data allocation.
    pub fn allocate_data_run(&mut self, crcs: &[u32], goal: Option<u64>) -> Result<(u64, u64), Error> {
        self.healthy()?;
        let goal = goal.or((self.state.data_goal != 0).then_some(self.state.data_goal));
        let result = self.reserve_extent(crcs.len() as u64, Kind::Data, crcs, goal, true);
        self.result(result)
    }
    /// Allocate the journal region: one contiguous run of `length` blocks,
    /// held by a JOURNAL REF (v2 design 2). The superblock is its only
    /// reference.
    pub fn allocate_journal(&mut self, length: u64) -> Result<u64, Error> {
        self.healthy()?;
        let result = self.reserve_extent(length, Kind::Journal, &[], None, false);
        let (start, got) = self.result(result)?;
        if got != length { return Err(Error::Invalid); }
        Ok(start)
    }
    pub fn increment(&mut self, start: u64, length: u64) -> Result<(), Error> {
        self.healthy()?;
        let result = (|| {
            let before = self.count(start, length)?;
            let count = before.checked_add(1).ok_or(space::Error::EMLINK)?;
            self.counts.put((start, length), count).map_err(no_memory)?;
            self.count_edits.try_get_or_insert_with((start, length), || CountEdit::of(before))
                .map_err(no_memory)?;
            Ok(())
        })();
        self.result(result)
    }
    /// `children` retains outgoing FS references as DEAD for the later reaper.
    /// A COW copy/structural transfer passes false: its replacement owns them.
    pub fn release(&mut self, start: u64, length: u64, children: bool) -> Result<(), Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::ReplayLap::start();
        let released = self.release_counted(start, length, children);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::DR_FREE);
        released
    }
    fn release_counted(&mut self, start: u64, length: u64, children: bool) -> Result<(), Error> {
        self.healthy()?;
        let result = (|| {
            let before = self.count(start, length)?;
            let count = before.checked_sub(1).ok_or(Error::Invalid)?;
            self.counts.put((start, length), count).map_err(no_memory)?;
            if count == 0 && children {
                if let Some(undo) = &mut self.state.journal {
                    undo.dead_added.try_reserve(1).map_err(no_memory)?;
                }
                let new = space::index_memory(|| self.state.dead.addresses.try_insert(start)).map_err(no_memory)?;
                if new {
                    if let Some(undo) = &mut self.state.journal { undo.dead_added.push(start); }
                }
            }
            let count_edit = self.count_edits.try_get_or_insert_with((start, length),
                || CountEdit::of(before)).map_err(no_memory)?;
            count_edit.keeps_outgoing = children;
            if count == 0 && count_edit.allocation.is_some() {
                self.released_new += 1;
            }
            Ok(())
        })();
        self.result(result)
    }
    pub fn dead_nodes(&self) -> &DeadNodes {
        &self.state.dead
    }
    fn settled(&self) -> Result<(), Error> {
        self.publishable()?;
        if !self.count_edits.is_empty() || !self.root_changes.is_empty() || !self.staged.is_empty()
            || self.promotion.is_some()
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    /// A copy of the settled space state, to continue the mount from it.
    pub fn space_state(&self) -> Result<SpaceState, Error> {
        self.settled()?;
        let mut state = self.state.try_clone()?;
        state.space_nodes = self.space_nodes;
        Ok(state)
    }
    /// Exact SPACE charge of a settled private attempt. Retired allocations
    /// still debit this generation and are included in the total.
    pub fn settled_space_blocks(&self) -> Result<u64, Error> {
        self.settled()?;
        Ok(self.space_allocated_blocks)
    }
    /// Validate the continuing store before transferring the allocator.
    pub(super) fn continue_with(&mut self, base: S, space_root: BlockPtr, generation: u64) -> Result<Self, Error> {
        let mut next = Self::new_owned_continuing(base, space_root, generation, SpaceState::default())?;
        next.state = self.take_space_state()?;
        next.space_nodes = next.state.space_nodes;
        next.original_space_nodes = next.state.space_nodes;
        Ok(next)
    }

    pub(crate) fn take_space_state(&mut self) -> Result<SpaceState, Error> {
        self.settled()?;
        let mut state = core::mem::take(&mut self.state);
        state.space_nodes = self.space_nodes;
        Ok(state)
    }
    pub(crate) fn data_is_live(&self, start: u64) -> bool {
        self.data_length(start).is_some_and(|length|
            self.known_count(start, length).is_some_and(|count| count != 0))
    }
    /// Allocations made by this generation that still have an incoming REF.
    pub(crate) fn live_data(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let frozen = self.frozen.as_deref().map(|frozen| &frozen.data_allocations);
        frozen.into_iter().flatten()
            .filter(|(start, _)| !self.data_allocations.contains_key(start))
            .chain(self.data_allocations.iter())
            .filter_map(|(&start, &length)| {
                preemption_point();
                self.data_is_live(start).then_some((start, length))
            })
    }
    pub fn dead_count(&self) -> u64 {
        self.state.dead.count()
    }
    /// Reserve SPACE COW/split work for the remaining node budget. Reaping is
    /// snapshot deletion work and may draw on the global reserve (design 2.8).
    /// The mount retains this grant through publication, like its other grants.
    /// The mount reserves these blocks for its grant, after this SPACE read
    /// and outside its shared ledger's lock.
    pub fn reap_reservation_blocks(&self) -> Result<u64, Error> {
        self.publishable()?;
        // An internal node has at most 441 references; removing one can change
        // REF plus DEAD/PENDING. Include removal of the reaped DEAD itself.
        let changes = ((REAP_PER_COMMIT - self.reaped) as u64) * (2 * 441 + 2);
        Ok(Estimate {
            space_changes: changes,
            space_height: u64::from(self.space_root.level),
            space_nodes: self.space_nodes,
            ..Estimate::default()
        }
        .blocks()?)
    }
    /// Reap the lowest-address DEAD node. Stop on an empty index or exhausted
    /// transaction budget; settle preserves that budget.
    pub fn reap_step(&mut self) -> Result<Option<u64>, Error> {
        self.publishable()?;
        if self.reaped == REAP_PER_COMMIT {
            return Ok(None);
        }
        let result = (|| {
            self.settle()?;
            let Some(&addr) = self.state.dead.addresses.first() else {
                return Ok(None);
            };
            let node = if let Some(node) = self.private_node(addr) {
                node.clone()
            } else {
                let bytes = self.base.get().get(addr)?;
                let h = NodeHeader::decode(&bytes)?;
                btree::decode_node(&bytes, BlockPtr { addr, generation: h.generation,
                    level: h.level, csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()) })?
            };
            let h = node.header;
            let space = self.view().read_node(self.space_root)?.header;
            if h.tree != 1 || h.addr != addr || h.fs_uuid != space.fs_uuid
                || h.generation > self.generation || h.level >= 8
            {
                return Err(Error::Invalid);
            }
            for (start, length) in outgoing(&node)? {
                self.base.get().item_work(1)?;
                preemption_point();
                self.release(start, length, h.level != 0)?;
            }
            let mut root = self.space_root;
            space::reap(&mut EditStore { txn: self, tree: 2 }, &mut root, addr)?;
            self.space_root = root;
            self.stage(addr, 4)?;
            self.state.dead.addresses.remove(&addr);
            self.reaped += 1;
            Ok(Some(addr))
        })();
        self.result(result)
    }
    fn prepare(&mut self, node: &mut Node) -> Result<(), Error> {
        let header = node.header;
        let private = header.generation == self.generation && self.is_allocated(header.addr);
        if !private && header.generation >= self.generation {
            return Err(Error::Invalid);
        }
        let count = self.count(header.addr, 4)?;
        if count == 0 {
            return Err(Error::Invalid);
        }
        if private && count == 1 {
            return Ok(());
        }
        // Ancestors call this before descending. Their increments must be in
        // the effective counts before a child decides whether it is shared.
        if count > 1 {
            if header.tree != 1 {
                return Err(Error::Invalid);
            }
            each_outgoing(node, |start, length| {
                self.base.get().item_work(1)?;
                preemption_point();
                self.increment(start, length)
            })?;
        }
        let kind = node_kind(header.tree)?;
        let addr = self.reserve(4, kind, &[])?;
        self.release(header.addr, 4, false)?;
        node.header.addr = addr;
        node.header.generation = self.generation;
        Ok(())
    }
    /// What `prepare` will do with `node`, reading now each count it will
    /// need (DEV-79(3b)). `incremented`: a shared parent's copy takes a
    /// reference to this node before its own prepare. Only the count cache
    /// changes.
    fn plan_node(&mut self, node: &Node, incremented: bool) -> Result<Planned, Error> {
        let header = node.header;
        let private = header.generation == self.generation && self.is_allocated(header.addr);
        if !private && header.generation >= self.generation {
            return Err(Error::Invalid);
        }
        let count = self.count(header.addr, 4)?.checked_add(u32::from(incremented)).ok_or(Error::Invalid)?;
        if count == 0 {
            return Err(Error::Invalid);
        }
        let increments = count > 1;
        if increments {
            if header.tree != 1 {
                return Err(Error::Invalid);
            }
            each_outgoing(node, |start, length| self.count(start, length).map(|_| ()))?;
        }
        Ok(Planned {
            owned: private && count == 1 && self.nodes.contains_key(&header.addr),
            increments,
            moves: !(private && count == 1),
        })
    }
    /// Room for `room` more entries in this transaction's own unshared copy
    /// of `ptr`, without changing its contents.
    fn reserve_owned(&mut self, ptr: BlockPtr, room: usize) -> Result<bool, Error> {
        if self.known_count(ptr.addr, 4) != Some(1) {
            return Ok(false);
        }
        self.nodes_changed();
        let Some(node) = self.nodes.get_mut(&ptr.addr) else { return Ok(false); };
        if node.private_ptr() != ptr {
            return Ok(false);
        }
        let Some(node) = Arc::get_mut(node) else { return Ok(false); };
        let reserved = if ptr.level == 0 { node.items.try_reserve(room) } else { node.children.try_reserve(room) };
        reserved.map_err(no_memory)?;
        Ok(true)
    }
    pub fn create_tree(&mut self, uuid: [u8; 16]) -> Result<BlockPtr, Error> {
        self.healthy()?;
        let generation = self.generation;
        let result = btree::create(&mut EditStore { txn: self, tree: 1 }, 1, uuid, generation)
            .map_err(Error::from);
        self.result(result)
    }
    /// A new FS tree whose root leaf holds one item (not an EXTENT), built
    /// before its address is allocated.
    pub fn create_tree_with(&mut self, uuid: [u8; 16], key: Key, value: &[u8]) -> Result<BlockPtr, Error> {
        self.healthy()?;
        if key.item_type == format::EXTENT {
            return Err(Error::Invalid);
        }
        // The leaf, and the room its address takes in the maps and the FREE
        // index, come before the tree is created (DEV-79(3b)).
        let node = btree::new_leaf(1, uuid, self.generation, key, value)?;
        self.reserve_allocations(1)?;
        let result = btree::place_leaf(&mut EditStore { txn: self, tree: 1 }, node, key, value)
            .map_err(Error::from);
        self.result(result)
    }
    /// Room for `n` new node addresses: each adds a count, a custody entry, a
    /// count edit and a node-map entry, and can split a FREE range in two. Eligible
    /// PENDING is promoted now when FREE cannot supply them (`reserve_planned`).
    fn reserve_allocations(&mut self, n: usize) -> Result<(), Error> {
        if self.scratch.is_none() && !self.state.free.can_supply(4, n as u64) {
            self.promote_eligible(u64::MAX)?;
        }
        self.counts.reserve_inserts(n).map_err(no_memory)?;
        self.allocated.reserve_inserts(n).map_err(no_memory)?;
        self.count_edits.reserve_inserts(n).map_err(no_memory)?;
        self.nodes.reserve_inserts(n).map_err(no_memory)?;
        if self.scratch.is_none() {
            self.state.free.reserve_ranges(2 * n)?;
        }
        Ok(())
    }
    /// Read the count of the allocation at `start` into the transaction's
    /// cache, so a later `increment` or `release` of it makes no read
    /// (DEV-79(3b)). A refusal leaves the transaction healthy and unchanged.
    pub fn read_count(&mut self, start: u64, length: u64) -> Result<(), Error> {
        self.healthy()?;
        self.count(start, length).map(|_| ())
    }
    /// Insert into an FS tree. EXTENT insertion transfers a caller-owned data
    /// reference; replacement of a different REF releases the old reference.
    pub fn insert(&mut self, root: &mut BlockPtr, key: Key, value: &[u8]) -> Result<Option<btree::Value>, Error> {
        self.change(root, key, Some(value), false)
    }
    pub fn delete(&mut self, root: &mut BlockPtr, key: Key) -> Result<Option<btree::Value>, Error> {
        self.change(root, key, None, false)
    }
    /// Remove one local inode's complete key range. The worker calls this on
    /// a private attempt so a refused cut cannot change a visible root.
    pub fn cut_inode(&mut self, root: &mut BlockPtr, inode: u64) -> Result<(), Error> {
        self.publishable()?;
        let start = Key { object: inode, item_type: 0, offset: 0 };
        let end = Key { object: inode.checked_add(1).ok_or(Error::Invalid)?, ..start };
        let result = btree::cut_range(&mut EditStore { txn: self, tree: 1 }, *root, start, end)
            .map_err(Error::from);
        *root = self.result(result)?;
        Ok(())
    }
    /// Plan one FS-tree change of an operation, against `root` as it stands
    /// before the operation's first change (DEV-79(3b)). Reads, copies and
    /// counts it needs are taken now; the transaction is unchanged.
    pub fn plan_change(&mut self, root: BlockPtr, key: Key, value: Option<&[u8]>) -> Result<(), Error> {
        self.healthy()?;
        if key.item_type == format::EXTENT {
            let previous = btree::search_in(&self.view(), root, key, |_, old| old.map(|old| extent_ref(old)).transpose())??;
            let new = value.map(extent_ref).transpose()?;
            for (start, length) in previous.into_iter().chain(new) {
                self.count(start, length)?;
            }
            // `change` releases a replaced item's different reference.
            if previous.is_some() && previous != new {
                self.planned_counts += 1;
            }
        }
        let mut pool = self.pool.take().unwrap_or_default();
        let result = btree::plan(&mut EditStore { txn: self, tree: 1 }, &mut pool, root, key, value);
        self.pool = Some(pool);
        result.map_err(Error::from)
    }
    /// Plan a batch of FS-tree changes of one operation, in ascending key
    /// order with no EXTENT item, as `change_batch` makes them (DEV-316(3)).
    /// False when a leaf group is full (`btree::plan_batch`): the caller
    /// drops the plan and makes the operation as smaller batches.
    pub fn plan_batch(&mut self, root: BlockPtr, batch: &dyn btree::Batch) -> Result<bool, Error> {
        self.healthy()?;
        if (0..batch.len()).any(|i| batch.key(i).item_type == format::EXTENT) {
            return Err(Error::Invalid);
        }
        let mut pool = self.pool.take().unwrap_or_default();
        let result = btree::plan_batch(&mut EditStore { txn: self, tree: 1 }, &mut pool, root, batch);
        self.pool = Some(pool);
        result.map_err(Error::from)
    }
    /// Make a planned batch of FS-tree changes, one walk per leaf group. It
    /// counts as one change per item, as each `insert` or `delete` would.
    pub fn change_batch(&mut self, root: &mut BlockPtr, batch: &dyn btree::Batch) -> Result<(), Error> {
        self.healthy()?;
        let result = (|| {
            if (0..batch.len()).any(|i| batch.key(i).item_type == format::EXTENT) {
                return Err(Error::Invalid);
            }
            btree::change_batch(&mut EditStore { txn: self, tree: 1 }, root, batch).map_err(Error::from)
        })();
        let result = self.result(result);
        if result.is_ok() {
            self.changes += (batch.len() as u64).saturating_sub(1);
        }
        result
    }
    /// Delete items of one FS tree, `keys` strictly ascending, one walk per
    /// leaf group, then release `extents`, the data references of the EXTENT
    /// items among them, as `delete` releases each. It counts the changes
    /// the deletes and releases one at a time would count. Unplanned, as
    /// `delete` is: commit reclaims orphans with it (DEV-319(3)).
    pub fn delete_batch(&mut self, root: &mut BlockPtr, keys: &[Key], extents: &[(u64, u64)]) -> Result<(), Error> {
        self.healthy()?;
        let result = (|| {
            if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(Error::Invalid);
            }
            btree::change_batch(&mut EditStore { txn: self, tree: 1 }, root, &Deletes(keys))?;
            for &(start, length) in extents {
                self.release(start, length, false)?;
            }
            Ok(())
        })();
        let result = self.result(result);
        if result.is_ok() {
            self.changes += (keys.len() as u64).saturating_sub(1);
        }
        result
    }
    /// Plan an operation's own `increment` or `release` of the data
    /// allocation at `start`: read its count now, and add the count edit and
    /// count entry it can open for `reserve_planned` (review C2).
    pub fn plan_count_change(&mut self, start: u64, length: u64) -> Result<(), Error> {
        self.healthy()?;
        self.count(start, length)?;
        self.planned_counts += 1;
        Ok(())
    }
    /// After an operation's changes are planned: make sure the FREE index can
    /// supply each node address they can take, promoting eligible PENDING
    /// now rather than inside a change.
    pub fn reserve_planned(&mut self) -> Result<(), Error> {
        self.healthy()?;
        let demand = self.pool.as_ref().map(EditPool::demand).unwrap_or_default();
        if self.scratch.is_none() && !self.state.free.can_supply(4, demand.addresses) {
            self.promote_eligible(u64::MAX)?;
        }
        // Room in the transaction's maps (DEV-88(1)): a new address adds a
        // count, an allocation and a count edit, and can split a FREE range in two;
        // each reference a copy takes or a node a change releases can open a
        // count edit; each written node is a node-map entry. Counts of existing
        // nodes are already cached by planning.
        let count = |n: u64| usize::try_from(n).map_err(|_| Error::Invalid);
        let (addresses, count_edits, writes) = (count(demand.addresses)?,
            count(demand.addresses + demand.increments + demand.releases)?, count(demand.writes)?);
        // A data reference change can open a count edit, and a count entry when
        // its count came from the frozen layer.
        let data = self.planned_counts;
        let (counts, count_edits) = (addresses.checked_add(data).ok_or(Error::Invalid)?,
            count_edits.checked_add(data).ok_or(Error::Invalid)?);
        self.counts.reserve_inserts(counts).map_err(no_memory)?;
        self.allocated.reserve_inserts(addresses).map_err(no_memory)?;
        self.count_edits.reserve_inserts(count_edits).map_err(no_memory)?;
        self.nodes.reserve_inserts(writes).map_err(no_memory)?;
        if self.scratch.is_none() {
            self.state.free.reserve_ranges(2 * addresses)?;
        }
        Ok(())
    }
    /// Room for the DEAD index entry, the count edit and the count entry that
    /// releasing a ROOT's tree can add, taken before the release (snapshot
    /// delete).
    pub fn reserve_root_release(&mut self) -> Result<(), Error> {
        self.healthy()?;
        space::index_memory(|| self.state.dead.addresses.reserve_inserts(1)).map_err(no_memory)?;
        self.count_edits.reserve_inserts(1).map_err(no_memory)?;
        // A count read from frozen N is not in this map: the release writes
        // a new entry (review M1).
        self.counts.reserve_inserts(1).map_err(no_memory)?;
        Ok(())
    }
    /// Room for the count edit that taking a reference to a ROOT's tree opens
    /// (snapshot create), taken before the increment.
    pub fn reserve_root_reference(&mut self) -> Result<(), Error> {
        self.healthy()?;
        self.count_edits.reserve_inserts(1).map_err(no_memory)?;
        Ok(())
    }
    /// The planned operation ended: drop its copies, keep the pool's buffers.
    pub fn end_planned(&mut self) {
        self.planned_counts = 0;
        if let Some(pool) = self.pool.as_mut() {
            pool.clear();
        }
    }
    /// Give back an idle edit pool's kept shells and spares (the cache
    /// release): the next plan allocates them again, fallibly. A pool that
    /// holds a plan stays.
    pub fn release_idle_pool(&mut self) {
        if self.pool.as_ref().is_some_and(EditPool::idle) {
            self.pool = None;
        }
    }
    /// The shells and spares the edit pool keeps.
    #[cfg(test)]
    pub fn pool_kept(&self) -> usize {
        self.pool.as_ref().map_or(0, EditPool::kept)
    }
    // Only writer-produced private root leaves qualify. Disk-backed nodes still
    // use the full B-tree decoder; check the complete pointer and CRC here too.
    fn owns_leaf(&self, root: BlockPtr) -> bool {
        root.level == 0 && root.generation == self.generation
            && self.known_count(root.addr, 4) == Some(1)
            && self.private_node(root.addr).is_some()
    }
    fn change(
        &mut self,
        root: &mut BlockPtr,
        key: Key,
        value: Option<&[u8]>,
        shrinking: bool,
    ) -> Result<Option<btree::Value>, Error> {
        self.healthy()?;
        let result = (|| {
            // The old value is shared, not copied (DEV-79(3b)).
            let (tree, old) = btree::search_in(&self.view(), *root, key, |tree, old| (tree, old.cloned()))?;
            if tree != 1 {
                return Err(Error::Invalid);
            }
            if old.as_deref() == value {
                return Ok(old);
            }
            let previous_extent = if key.item_type == format::EXTENT {
                old.as_deref().map(extent_ref).transpose()?
            } else {
                None
            };
            let new_extent = if key.item_type == format::EXTENT {
                value.map(extent_ref).transpose()?
            } else {
                None
            };
            if let Some((start, length)) = new_extent {
                if self.count(start, length)? == 0 {
                    return Err(Error::Invalid);
                }
            }
            drop(old);
            let mut store = EditStore { txn: self, tree: 1 };
            let old = match value {
                _ if shrinking => btree::shrink(&mut store, root, key, value)?,
                Some(value) => btree::insert(&mut store, root, key, value)?,
                None => btree::delete(&mut store, root, key)?,
            };
            if previous_extent != new_extent {
                if let Some((start, length)) = previous_extent {
                    self.release(start, length, false)?;
                }
            }
            Ok(old)
        })();
        self.result(result)
    }
    /// Queue a ROOT record after editing its FS tree. Its pointer's incoming
    /// reference has already been transferred by COW (or by create_tree).
    pub fn update_root(&mut self, id: u64, value: Root) -> Result<(), Error> {
        self.healthy()?;
        self.root_changes.try_reserve(1).map_err(no_memory)?;
        self.check_root(&value)?;
        self.update_checked_root(id, value)
    }
    /// That `value` encodes as a ROOT record. An operation that records a
    /// ROOT after another change checks it before that change (DEV-79(3b)),
    /// then records it with `update_checked_root`, which does not allocate.
    pub fn check_root(&self, value: &Root) -> Result<(), Error> {
        let encoded = value.encode().map_err(Error::from)?;
        Root::decode(&encoded).map(|_| ()).map_err(Error::from)
    }
    /// Record a ROOT that `check_root` accepted, into the room
    /// `reserve_root_change` took.
    pub fn update_checked_root(&mut self, id: u64, value: Root) -> Result<(), Error> {
        self.healthy()?;
        self.root_changes.try_reserve(1).map_err(no_memory)?;
        let next = id.checked_add(1).ok_or(Error::Invalid);
        self.next_root_id = self.next_root_id.max(self.result(next)?);
        self.root_changes.push_back(RootChange::Put { id, value });
        self.changes += 1;
        Ok(())
    }
    pub fn delete_root(&mut self, id: u64) -> Result<(), Error> {
        self.healthy()?;
        self.root_changes.try_reserve(1).map_err(no_memory)?;
        self.root_changes.push_back(RootChange::Delete { id });
        self.changes += 1;
        Ok(())
    }
    pub fn next_root_id(&self) -> u64 {
        self.next_root_id
    }
    /// Bound later promotions of this mount's transactions by the
    /// device's oldest pinned generation (E2 design 7.1).
    pub fn set_reuse_bound(&mut self, bound: alloc::sync::Arc<core::sync::atomic::AtomicU64>) {
        self.state.reuse_bound = Some(bound);
    }
    /// Place nodes after the mount's last node from here on (DEV-264(3)).
    /// Only the mounted, exposed writer calls this; recovery's transactions
    /// keep design 2.5's best fit (DEV-271).
    pub fn place_nodes_together(&mut self) {
        self.state.node_goal.get_or_insert(0);
    }
    /// Enable bounded, FREE-only recovery preparation on a fresh transaction.
    pub fn begin_recovery(&mut self, max_units: u64) -> Result<(), Error> {
        self.publishable()?;
        if self.allocated_blocks != 0 || self.state.journal.is_some() || self.recovery.is_some() {
            return Err(Error::Invalid);
        }
        self.recovery = Some(RecoveryWork {
            limit: max_units.checked_mul(4).ok_or(Error::Invalid)?,
            edit_limit: max_units.checked_mul(8).and_then(|n| n.checked_add(4 * (63_954 + 1 + 64)))
                .ok_or(Error::Invalid)?,
            ..RecoveryWork::default()
        });
        self.begin_preparation();
        Ok(())
    }

    /// Place this trial's nodes so that the runs of `pending`, the cut's own,
    /// still join what they adjoin.
    pub(super) fn recovery_keep_joins(&mut self, pending: Arc<OrderedMap<u64, format::Pending>>) -> Result<(), Error> {
        self.recovery.as_mut().ok_or(Error::Invalid)?.joins = Some(pending);
        Ok(())
    }

    pub(super) fn recovery_free(&self) -> &space::FreeIndex {
        &self.state.free
    }

    pub(super) fn borrow_recovery_free(&mut self, installed: &mut SpaceState) {
        self.state.borrow_recovery_free(installed);
    }

    pub(super) fn restore_recovery_free(&mut self, installed: &mut SpaceState) -> Result<(), Error> {
        installed.restore_recovery_free(&mut self.state)
    }

    pub(super) fn recovery_shrink(
        &mut self, root: &mut BlockPtr, key: Key, value: Option<&[u8]>,
    ) -> Result<(), Error> {
        if self.recovery.is_none() { return Err(Error::Invalid); }
        self.change(root, key, value, true)?.ok_or(Error::Invalid)?;
        Ok(())
    }

    pub(super) fn recovery_promote(
        &mut self, runs: &[(u64, format::Pending)], reader: u64,
    ) -> Result<(), Error> {
        if self.recovery.is_none() || runs.is_empty() || runs.len() > 16 {
            return Err(Error::Invalid);
        }
        let limit = self.generation.checked_sub(2).ok_or(Error::Invalid)?.min(reader);
        let mut root = self.space_root;
        for &(start, pending) in runs {
            if pending.released_generation > limit { return Err(Error::Invalid); }
            let result = space::promote_selected(
                &mut EditStore { txn: self, tree: 2 }, &mut root, start, pending,
            );
            self.result(result.map_err(Error::from))?;
        }
        self.space_root = root;
        let result = self.settle_changes();
        self.result(result)?;
        // Allocation and SPACE settlement are finished. Only now
        // can the selected releases affect the installed FREE index.
        for &(start, pending) in runs {
            self.state.free.insert(start, pending.length)?;
        }
        Ok(())
    }

    pub(super) fn recovery_work(&self) -> Result<&RecoveryWork, Error> {
        self.settled()?;
        self.recovery.as_ref().ok_or(Error::Invalid)
    }

    pub(super) fn recovery_index_bytes(&self) -> Option<usize> {
        self.state.recovery_index_bytes()
    }

    /// The service owns an exact installed pending-run index. It carries the
    /// FREE and DEAD indices forward but needs no duplicate quarantine history.
    pub(super) fn take_recovery_space(&mut self) -> Result<SpaceState, Error> {
        let mut state = self.take_space_state()?;
        state.quarantine = space::Quarantine::default();
        Ok(state)
    }

    pub(super) fn recovery_placement(&self) -> Result<u64, Error> {
        self.settled()?;
        let mut hash = 0u64;
        // The allocator removes each address from the installed FREE index
        // as it is selected. Recovery credits promotions after the final
        // allocation, so no address in this set could use those credits.
        for &addr in &self.allocated {
            self.base.get().item_work(1)?;
            hash = hash.rotate_left(7) ^ addr;
        }
        Ok(hash)
    }

    pub(super) fn recovery_allocations(&self) -> (u64, u64) {
        (self.allocated_blocks / 4, self.space_allocated_blocks / 4)
    }

    /// Make PENDING released at or before G-2 FREE in this transaction
    /// (design 2.5 reuse rule): the FREE index at once, SPACE at settlement.
    /// Releases after `bound`, the device's oldest pinned generation, stay
    /// PENDING (E2 design 7.1); `u64::MAX` when no reader holds a pin.
    pub fn promote_pending(&mut self, bound: u64) -> Result<(), Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _step = crate::profile::Step::enter(crate::profile::CK_SETTLE);
        self.publishable()?;
        let result = self.promote_eligible(bound);
        self.result(result)
    }
    /// Read after prepare_commit has staged PENDING promotion and settled
    /// the remaining releases into the real SPACE tree.
    pub(super) fn pending_summary(&self) -> space::PendingSummary {
        self.state.quarantine.summary()
    }
    /// Quarantine a range released in this generation; settlement writes the
    /// coalesced runs to PENDING.
    fn stage(&mut self, start: u64, length: u64) -> Result<(), Error> {
        if let Some(work) = &mut self.recovery {
            work.released.try_reserve(1).map_err(no_memory)?;
            work.released.push((start, length));
        }
        Ok(space::insert_run(&mut self.staged, start, length)?)
    }
    /// Bring SPACE up to date with this transaction's counts, allocations,
    /// releases, promotion and ROOT changes (design 2.5, commit step 1), and
    /// return its root for the commit. Everything it writes is a private node:
    /// until a superblock names the new root, a crash finds the last
    /// commit's tree, whose blocks this transaction has not reused.
    pub fn settle(&mut self) -> Result<BlockPtr, Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _step = crate::profile::Step::enter(crate::profile::CK_SETTLE);
        self.publishable()?;
        let result = self.settle_changes();
        self.result(result)?;
        #[cfg(test)]
        self.check_space_state();
        Ok(self.space_root)
    }
    fn settle_changes(&mut self) -> Result<(), Error> {
        const ROOT_OBJECT: u64 = 0xffff_ffff_ffff_ff10;
        let generation = self.generation;
        loop {
            preemption_point();
            let mut root = self.space_root;
            if let Some(promotion) = self.promotion.take() {
                // First, so a range chosen from promoted space is FREE
                // in SPACE before a count edit claims it.
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _step = crate::profile::Step::enter(crate::profile::CK_SET_PROMOTE);
                promotion.apply(&mut EditStore { txn: self, tree: 2 }, &mut root)?;
            } else if let Some(change) = self.root_changes.pop_front() {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _step = crate::profile::Step::enter(crate::profile::CK_SET_ROOTS);
                let key = |id| Key { object: ROOT_OBJECT, item_type: format::ROOT, offset: id };
                let mut store = EditStore { txn: self, tree: 2 };
                match change {
                    RootChange::Delete { id } => { btree::delete(&mut store, &mut root, key(id))?; }
                    RootChange::Put { id, value } => {
                        btree::insert(&mut store, &mut root, key(id), &value.encode()?)?;
                    }
                }
            } else if !self.count_edits.is_empty() {
                self.settle_count_edits(&mut root)?;
            } else if !self.staged.is_empty() {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _step = crate::profile::Step::enter(crate::profile::CK_SET_RUNS);
                // Promotion during these edits only touches older generations.
                let mut runs = self.state.quarantine.take_generation(generation)?;
                let mut staged = core::mem::take(&mut self.staged);
                let result = runs.write(&mut EditStore { txn: self, tree: 2 }, &mut root, generation,
                    &mut staged);
                // The runs go back into the room take_generation took.
                self.state.quarantine.put_generation(generation, runs)?;
                result?;
            } else {
                return Ok(());
            }
            self.space_root = root;
        }
    }
    /// Write the lowest-addressed `COUNT_EDITS_PER_PASS` count edits to SPACE.
    ///
    /// Copying a SPACE node to edit it releases one node and allocates another
    /// (Rodeh 2008, reference-counted shadowing), so a pass opens new count
    /// edits while it works. An edit is therefore taken out of `count_edits`
    /// with the count its run has at that moment, and that count is what the
    /// pass writes. A later change of the same run opens a new edit whose
    /// `stored` is the count written here. The passes end because a
    /// transaction copies each node at most once.
    fn settle_count_edits(&mut self, root: &mut BlockPtr) -> Result<(), Error> {
        struct Run {
            start: u64,
            length: u64,
            count: u32,
            edit: CountEdit,
        }
        let taken = self.count_edits.len().min(COUNT_EDITS_PER_PASS);
        let mut runs: Vec<Run> = Vec::new();
        runs.try_reserve(taken).map_err(no_memory)?;
        for _ in 0..taken {
            preemption_point();
            let Some(((start, length), edit)) = self.count_edits.pop_first() else { break };
            self.base.get().item_work(1)?;
            let count = self.known_count(start, length).ok_or(Error::Invalid)?;
            if edit.allocation.is_some() || count != edit.stored {
                runs.push(Run { start, length, count, edit });
            }
        }
        {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_SET_CLAIM);
            let claims = runs.iter().filter(|run| run.edit.allocation.is_some() && !run.edit.piece)
                .map(|run| (run.start, run.length));
            space::claim_all(&mut EditStore { txn: self, tree: 2 }, root, claims)?;
        }
        let mut changes = space::ReferenceChanges::with_room(runs.len()).map_err(no_memory)?;
        {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_SET_READ);
            for Run { start, length, count, edit } in runs {
                preemption_point();
                let allocated = edit.allocation.is_some();
                let reference = match edit.allocation {
                    Some((kind, crcs)) => Ref {
                        refcount: count, kind: kind as u8, alloc_generation: self.generation, crcs,
                    },
                    None => {
                        let stored = space::reference(&self.view(), *root, start, length)?
                            .ok_or(Error::Invalid)?;
                        if stored.refcount != edit.stored
                            || (count < edit.stored && stored.alloc_generation > self.generation)
                        {
                            return Err(Error::Invalid);
                        }
                        // `put` refuses a second reference to a SPACE node.
                        Ref { refcount: count, ..stored }
                    }
                };
                if count != 0 {
                    // Every item of a carved run names one of its pieces.
                    if edit.carved { return Err(Error::Invalid); }
                    changes.put(start, length, &reference)?;
                    continue;
                }
                if !allocated {
                    changes.remove(start, length)?;
                }
                if edit.carved {
                    // `carve` staged what its pieces do not hold.
                } else if !edit.keeps_outgoing {
                    self.stage(start, length)?;
                } else if reference.kind == Kind::FsNode as u8 {
                    changes.mark_dead(start)?;
                } else {
                    return Err(Error::Invalid);
                }
            }
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _step = crate::profile::Step::enter(crate::profile::CK_SET_REF);
        Ok(changes.apply(&mut EditStore { txn: self, tree: 2 }, root)?)
    }
    /// Host oracle after each settlement: the FREE index equals the FREE
    /// items, and each quarantine run this mount wrote is stored as such.
    /// It compares in step, with no vector, so host heap measurements are
    /// not charged for the oracle's own copies.
    #[cfg(test)]
    fn check_space_state(&self) {
        // This host check reads SPACE through the heap too. Under a check that
        // refuses allocations it compares only what it could read.
        let refused = |error: &Error| matches!(error, Error::Tree(btree::Error::Read(btree::ReadFailure {
            cause: btree::ReadCause::Allocation, .. })));
        let view = self.view();
        let generation = self.generation;
        let mut indexed = self.state.free.ranges();
        let free = |offset| Key { object: 0xffff_ffff_ffff_ff20, item_type: format::FREE, offset };
        let visited = btree::visit_range(&view, self.space_root, free(0), free(u64::MAX), &mut |key, bytes| {
            let stored = (key.offset, Free::decode(bytes)?.length);
            assert_eq!(indexed.next(), Some(stored), "FREE index diverged from SPACE at generation {generation}");
            Ok::<_, Error>(true)
        });
        match visited {
            Err(error) if refused(&error) => return,
            visited => visited.unwrap(),
        }
        assert_eq!(indexed.next(), None, "FREE index has ranges SPACE lacks at generation {generation}");
        for (start, length, released) in self.state.quarantine.runs() {
            let key = Key { object: 0xffff_ffff_ffff_ff30, item_type: format::PENDING, offset: start };
            let bytes = match btree::search(&view, self.space_root, key).map_err(Error::from) {
                Err(error) if refused(&error) => return,
                found => found.unwrap(),
            }.unwrap_or_else(|| panic!("quarantine run {start}+{length} is not in PENDING"));
            assert_eq!(format::Pending::decode(&bytes).unwrap(),
                format::Pending { length, released_generation: released });
        }
    }
}
fn node_kind(tree: u8) -> Result<Kind, Error> {
    match tree {
        1 => Ok(Kind::FsNode),
        2 => Ok(Kind::SpaceNode),
        _ => Err(Error::Invalid),
    }
}
/// Deletes of keys in ascending order, as one B-tree batch.
struct Deletes<'a>(&'a [Key]);
impl btree::Batch for Deletes<'_> {
    fn len(&self) -> usize { self.0.len() }
    fn key(&self, i: usize) -> Key { self.0[i] }
    fn value(&self, _: usize) -> Option<&[u8]> { None }
}
pub(super) fn extent_ref(bytes: &[u8]) -> Result<(u64, u64), Error> {
    if bytes.len() != 24 {
        return Err(Error::Invalid);
    }
    let e = Extent::decode(bytes)?;
    Ok((e.phys_start, u64::from(e.phys_len)))
}
fn outgoing(node: &Node) -> Result<Vec<(u64, u64)>, Error> {
    let mut out = Vec::new();
    if node.header.level != 0 {
        out.try_reserve_exact(node.children.len()).map_err(no_memory)?;
        out.extend(node.children.iter().map(|entry| (entry.child_addr, 4)));
        return Ok(out);
    }
    let extents = node.items.iter().filter(|(key, _)| key.item_type == format::EXTENT);
    out.try_reserve_exact(extents.clone().count()).map_err(no_memory)?;
    for (_, bytes) in extents {
        out.push(extent_ref(bytes)?);
    }
    Ok(out)
}
/// Visit a node's outgoing references in place, with no list to allocate.
fn each_outgoing(node: &Node, mut visit: impl FnMut(u64, u64) -> Result<(), Error>) -> Result<(), Error> {
    if node.header.level != 0 {
        for entry in &node.children {
            visit(entry.child_addr, 4)?;
        }
        return Ok(());
    }
    for (_, bytes) in node.items.iter().filter(|(key, _)| key.item_type == format::EXTENT) {
        let (start, length) = extent_ref(bytes)?;
        visit(start, length)?;
    }
    Ok(())
}
/// A planning error leaves the transaction healthy and unchanged.
fn unchanged(error: Error) -> btree::Error {
    match error {
        Error::Tree(error) | Error::Space(space::Error::Tree(error)) => error,
        _ => btree::Error::Store,
    }
}
struct EditStore<'t, 'a, S> {
    txn: &'t mut Transaction<'a, S>,
    tree: u8,
}
impl<S: NodeStore> btree::RangeStore for EditStore<'_, '_, S> {
    fn detach_subtree(&mut self, ptr: BlockPtr) -> Result<(), btree::Error> {
        let result = self.txn.release(ptr.addr, 4, true);
        self.bridge(result)
    }

    fn remove_leaf_item(&mut self, key: Key, value: &[u8]) -> Result<(), btree::Error> {
        if key.item_type != format::EXTENT {
            return Ok(());
        }
        let result = extent_ref(value).and_then(|(start, length)| self.txn.release(start, length, false));
        self.bridge(result)
    }
}
impl<S: NodeStore> EditStore<'_, '_, S> {
    fn bridge<T>(&mut self, result: Result<T, Error>) -> Result<T, btree::Error> {
        self.txn.result(result).map_err(|error| match error {
            Error::Tree(error) | Error::Space(space::Error::Tree(error)) => error,
            _ => btree::Error::Store,
        })
    }
}
impl<S: NodeStore> NodeStore for EditStore<'_, '_, S> {
    fn read_node(&self, ptr: BlockPtr) -> Result<Arc<btree::Node>, btree::Error> {
        self.txn.view().read_node(ptr)
    }
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.txn.view().get(addr)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn stages_decoded(&self) -> bool { true }
    fn take_decoded(&mut self, ptr: BlockPtr) -> Result<Arc<Node>, btree::Error> {
        if self.txn.known_count(ptr.addr, 4) == Some(1) {
            if let Some(node) = self.txn.nodes.remove(&ptr.addr) {
                self.txn.nodes_changed();
                self.txn.base.get().fetch_work()?;
                read_private(&node, ptr)?;
                return Ok(node);
            }
        }
        self.read_node(ptr)
    }
    fn put_decoded(&mut self, node: Node) -> Result<(), btree::Error> {
        // Mid-edit, a refusal leaves the tree half changed: it fails the
        // transaction, as any other error here does. A planned change
        // passes its pooled node instead (put_decoded_arc).
        let addr = node.header.addr;
        match Arc::try_new(node) {
            Ok(node) => self.put_decoded_arc(node),
            Err(_) => self.bridge(Err(Error::Tree(btree::Error::allocation(addr)))),
        }
    }
    fn put_decoded_arc(&mut self, node: Arc<Node>) -> Result<(), btree::Error> {
        let h = node.header;
        if h.generation != self.txn.generation || !self.txn.is_allocated(h.addr) {
            return self.bridge(Err(Error::Invalid));
        }
        #[cfg(test)]
        btree::measurement::mutation(5, 1);
        self.txn.nodes_changed();
        if self.txn.nodes.put(h.addr, node).is_err() {
            return self.bridge(Err(Error::Tree(btree::Error::allocation(h.addr))));
        }
        Ok(())
    }
    fn take_pool(&mut self) -> Option<EditPool> {
        self.txn.pool.take()
    }
    fn return_pool(&mut self, pool: EditPool) {
        self.txn.pool = Some(pool);
    }
    fn plan_node(&mut self, node: &Node, incremented: bool) -> Result<Planned, btree::Error> {
        self.txn.plan_node(node, incremented).map_err(unchanged)
    }
    fn reserve_owned(&mut self, ptr: BlockPtr, room: usize) -> Result<bool, btree::Error> {
        self.txn.reserve_owned(ptr, room).map_err(unchanged)
    }
    // What take_decoded hands over without a copy: a private node of count 1
    // that only this map holds.
    fn unshared(&self, ptr: BlockPtr) -> Option<&Arc<Node>> {
        if self.txn.known_count(ptr.addr, 4) != Some(1) {
            return None;
        }
        self.txn.nodes.get(&ptr.addr).filter(|node| node.private_ptr() == ptr && Arc::strong_count(node) == 1)
    }
    // A shared node of count 1 moves without reference increments: `prepare`
    // takes a new address (a count, an allocation and a count edit, and a FREE
    // range that can split in two) and releases the old one (a count edit), and a
    // merge can release the copy again (no new entry). Its count is read
    // now, as planning reads it; the rest must fit the room still reserved.
    fn prepare_move(&mut self, node: &Node) -> Result<bool, btree::Error> {
        let txn = &mut *self.txn;
        let header = node.header;
        if header.generation >= txn.generation {
            return Ok(false);
        }
        txn.read_count(header.addr, 4).map_err(unchanged)?;
        Ok(txn.known_count(header.addr, 4) == Some(1)
            && txn.counts.reserved() >= 1
            && txn.allocated.reserved() >= 1
            && txn.count_edits.reserved() >= 2
            && txn.nodes.reserved() >= 1
            && (txn.scratch.is_some()
                || (txn.state.free.can_supply(4, 1) && txn.state.free.reserved() >= 2)))
    }
    fn item_work(&self, count: u64) -> Result<(), btree::Error> {
        self.txn.base.get().item_work(count)
    }
    fn edit_work(&mut self, tree: u8) -> Result<(), btree::Error> {
        self.item_work(1)?;
        if let Some(work) = self.txn.recovery.as_mut().filter(|_| tree == 2) {
            if work.space_edits == work.edit_limit {
                return self.bridge(Err(space::Error::ENOSPC.into()));
            }
            work.space_edits += 1;
        }
        Ok(())
    }
    fn item_changed(&mut self, key: Key, old: Option<&[u8]>, new: Option<&[u8]>) -> Result<(), btree::Error> {
        if self.tree != 2 { return Ok(()); }
        if let Some(work) = &mut self.txn.recovery {
            let delta = i64::from(new.is_some()) - i64::from(old.is_some());
            match key.item_type {
                format::REF => { work.ref_edits += 1; work.ref_delta += delta; }
                format::DEAD => { work.dead_edits += 1; work.dead_delta += delta; }
                format::PENDING => {
                    work.pending_delta += delta;
                    let result = (|| {
                        let pending = new.map(format::Pending::decode).transpose()?;
                        work.pending.put(key.offset, pending).map_err(no_memory)
                    })();
                    if let Err(error) = result { return self.bridge(Err(error)); }
                }
                _ => {}
            }
        }
        if key.item_type != format::FREE { return Ok(()); }
        let length = |payload: Option<&[u8]>| {
            payload.map_or(Ok(0), |bytes| {
                let length = Free::decode(bytes)?.length;
                i64::try_from(length).map_err(|_| Error::Invalid)
            })
        };
        let result = (|| {
            let change = length(new)?.checked_sub(length(old)?).ok_or(Error::Invalid)?;
            self.txn.free_delta = self.txn.free_delta.checked_add(change).ok_or(Error::Invalid)?;
            Ok(())
        })();
        self.bridge(result)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        let result = (|| {
            let addr = self.txn.reserve(4, node_kind(self.tree)?, &[])?;
            // Only a new split node adds to the reachable topology. COW
            // internally calls reserve directly and replaces one node for one.
            if self.tree == 2 {
                self.txn.space_nodes += 1;
                if let Some(work) = &mut self.txn.recovery { work.splits += 1; }
            }
            Ok(addr)
        })();
        self.bridge(result)
    }
    fn prepare_node(&mut self, node: &mut Node) -> Result<(), btree::Error> {
        let result = self.txn.prepare(node);
        self.bridge(result)
    }
    fn retire(&mut self, header: NodeHeader) -> Result<(), btree::Error> {
        let result = (|| {
            self.txn.release(header.addr, 4, false)?;
            if self.tree == 2 {
                self.txn.space_nodes = self.txn.space_nodes.checked_sub(1).ok_or(Error::Invalid)?;
                if let Some(work) = &mut self.txn.recovery { work.retirements += 1; }
            }
            Ok(())
        })();
        self.bridge(result)
    }
}
