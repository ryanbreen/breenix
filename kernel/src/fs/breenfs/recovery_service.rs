//! Bounded cleanup of the selected v1 checkpoint. Evaluation and replay use
//! identical allocations, edits, encoding and publication. The allocator
//! used by the evaluator reads simulated writes from its private overlay.
use super::{
    btree::{self, NodeStore},
    commit::{self, Committer, DeviceStore, PreparedCommit},
    format::{self, BlockPtr, Extent, Inode, Pending, Root, Superblock, BLOCK_SIZE, NODE_SIZE},
    ops::{key, TrimMark, ORPHAN_OBJECT},
    ordered::OrderedMap,
    reserve::{Ledger, PricedCut, SettledStep, StepKind, Stock},
    space,
    txn::{SpaceState, Transaction},
};
use crate::block::BlockDevice;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::cell::Cell;

const ROOT_OBJECT: u64 = 0xffff_ffff_ffff_ff10;
const PENDING_OBJECT: u64 = 0xffff_ffff_ffff_ff30;
const SLICE: usize = 16;
// The largest cleanup step. Each step first tries this many items and halves
// until the cut funds it, so a step depends only on its cut and a restart
// certifies the same handoff. Far above R one step reclaims 4,096 items, close
// to main's single-transaction reclaim (DEV-250(3)).
const MAX_STEP: usize = 4096;
// A streaming walk retains one decoded path and a single decoding's raw
// bytes and occupancy buffer. Trial caches are charged separately.
const WALK_SCRATCH: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    RecoverySpace,
    /// The caller's time cap ended evaluation before a certified handoff
    /// (DEV-251(1)): an uncertified cut, read-only for writers.
    Deadline,
    Limit,
    Pinned(u64),
    Stale,
    Invalid,
    Memory,
    Commit(commit::Error),
    Tree(btree::Error),
}

impl From<btree::Error> for Error {
    fn from(error: btree::Error) -> Self {
        match error {
            btree::Error::Read(e) if e.cause == btree::ReadCause::Allocation => Self::Memory,
            _ => Self::Tree(error),
        }
    }
}
impl From<format::Error> for Error {
    fn from(error: format::Error) -> Self {
        match error {
            format::Error::NoMemory => Self::Memory,
            _ => Self::Invalid,
        }
    }
}
impl From<space::Error> for Error {
    fn from(error: space::Error) -> Self {
        match error {
            space::Error::ENOSPC => Self::RecoverySpace,
            space::Error::Tree(error) => error.into(),
            _ => Self::Invalid,
        }
    }
}
impl From<super::txn::Error> for Error {
    fn from(error: super::txn::Error) -> Self {
        match error {
            super::txn::Error::Invalid => Self::Invalid,
            super::txn::Error::Tree(error) => error.into(),
            super::txn::Error::Space(error) => error.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub attempts: u64,
    pub items: u64,
    pub fetches: u64,
    pub peak_bytes: usize,
    /// The kernel heap's highest growth over its holding at the start of
    /// evaluation, sampled at each charge (DEV-250(4)). Host builds have no
    /// kernel heap to sample and report 0.
    pub heap_peak_bytes: usize,
}

/// Bytes the kernel heap's layers hold now. A host build has no kernel heap.
fn heap_held() -> usize {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    {
        crate::memory::kmem::heap_frames().0.saturating_mul(4096)
    }
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    {
        0
    }
}

// Retained buffers and transient scratch are charged separately. Each
// candidate starts a fresh scratch account, including an allowance for the
// bounded B-tree stack, range input, map chunk directories and encode stack.
struct Limits {
    attempts: u64,
    items: u64,
    fetches: u64,
    bytes: usize,
}
impl Limits {
    fn for_volume(blocks: u64) -> Self {
        // Each productive step advances the cleanup by at least one item.
        // A node can hold at most 778 items, and needs four blocks.
        // Charge each item for the trial fan-out, as well as its own step.
        // A settlement can walk the entire tree, so charge work and
        // transient allocations against the volume size per attempt.
        let attempts = blocks.saturating_mul(4096);
        let fetches = attempts.saturating_mul(blocks).saturating_mul(32);
        Self {
            attempts,
            fetches,
            items: fetches.saturating_mul(778),
            bytes: usize::try_from(blocks).unwrap_or(usize::MAX)
                .saturating_mul(128 * 1024),
        }
    }
}

struct Meter {
    limits: Limits,
    work: Cell<Work>,
    retained: Cell<usize>,
    scratch: Cell<usize>,
    limited: Cell<bool>,
    heap_base: usize,
}
impl Meter {
    fn new(blocks: u64) -> Self {
        Self {
            limits: Limits::for_volume(blocks),
            work: Cell::default(),
            retained: Cell::default(),
            scratch: Cell::default(),
            limited: Cell::default(),
            heap_base: heap_held(),
        }
    }

    fn sample_heap(&self) {
        let mut work = self.work.get();
        work.heap_peak_bytes = work.heap_peak_bytes.max(heap_held().saturating_sub(self.heap_base));
        self.work.set(work);
    }

    fn count(&self, attempts: u64, items: u64, fetches: u64) -> Result<(), Error> {
        let mut work = self.work.get();
        work.attempts = work.attempts.checked_add(attempts).ok_or(Error::Limit)?;
        work.items = work.items.checked_add(items).ok_or(Error::Limit)?;
        work.fetches = work.fetches.checked_add(fetches).ok_or(Error::Limit)?;
        if work.attempts > self.limits.attempts || work.items > self.limits.items || work.fetches > self.limits.fetches {
            self.limited.set(true);
            return Err(Error::Limit);
        }
        self.work.set(work);
        Ok(())
    }

    fn bytes(&self, cell: &Cell<usize>, extra: usize) -> Result<(), Error> {
        // Charges precede their allocations: this sees the previous one.
        self.sample_heap();
        let next = cell.get().checked_add(extra).ok_or(Error::Limit)?;
        let peak = self
            .scratch
            .get()
            .checked_add(self.retained.get())
            .and_then(|n| n.checked_add(extra))
            .ok_or(Error::Limit)?;
        if peak > self.limits.bytes {
            self.limited.set(true);
            return Err(Error::Limit);
        }
        cell.set(next);
        let mut work = self.work.get();
        work.peak_bytes = work.peak_bytes.max(peak);
        self.work.set(work);
        Ok(())
    }

    fn trial(&self) -> Result<(), Error> {
        self.scratch.set(0);
        self.limited.set(false);
        self.count(1, 0, 0)?;
        self.bytes(&self.scratch, WALK_SCRATCH)
    }

    fn as_tree(&self, result: Result<(), Error>) -> Result<(), btree::Error> {
        result.map_err(|_| btree::Error::Store)
    }
}

type Overlay = OrderedMap<u64, Vec<u8>>;
type PendingIndex = OrderedMap<u64, Pending>;

#[derive(Clone, Copy)]
struct Store<'a> {
    disk: &'a dyn BlockDevice,
    overlay: &'a Overlay,
    meter: &'a Meter,
}
impl NodeStore for Store<'_> {
    const METER_POINT_LOOKUPS: bool = true;

    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.fetch_work()?;
        if let Some(bytes) = self.overlay.get(&addr) {
            return format::copied(bytes).map_err(Into::into);
        }
        DeviceStore(self.disk).get(addr)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
    fn item_work(&self, count: u64) -> Result<(), btree::Error> {
        self.meter.as_tree(self.meter.count(0, count, 0))
    }
    fn fetch_work(&self) -> Result<(), btree::Error> {
        self.meter.as_tree(self.meter.count(0, 0, 1))
    }
    fn memory_work(&self, bytes: usize) -> Result<(), btree::Error> {
        self.meter
            .as_tree(self.meter.bytes(&self.meter.scratch, bytes))
    }
}

/// How a schedule places its nodes and picks its steps. Each policy is a
/// function of the durable cut alone, so after a power cut between two of
/// its steps it certifies the ones that are left. BestFit is always tried
/// first, and KeepJoins only on a cut that BestFit cannot certify (#3576).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Design 2.5's placement, and PENDING runs in address order.
    BestFit,
    /// A node leaves whole the runs that a release will join, the releases
    /// that add the most node units come first, and a cleanup step may spend
    /// FREE that its own releases return later in the schedule.
    KeepJoins,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Orphan {
        root: u64,
        inode: u64,
        limit: usize,
    },
    Trim {
        root: u64,
        inode: u64,
        eof: u64,
        limit: usize,
    },
    Reap,
    Promote {
        count: usize,
    },
    Fence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub action: Action,
    pub generation: u64,
    pub space_root: BlockPtr,
    pub successor: BlockPtr,
    pub budget: SettledStep,
    pub item_edits: usize,
    pub fs_allocations: u64,
    pub space_allocations: u64,
    pub space_edits: u64,
    pub space_splits: u64,
    pub space_retirements: u64,
    pub ref_edits: u64,
    pub dead_edits: u64,
    pub ref_delta: i64,
    pub dead_delta: i64,
    pub pending_delta: i64,
    pub pending_changes: usize,
    pub promotion_bound: u64,
    pub placement: u64,
    pub free_credit: Stock,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub generation: u64,
    pub space_root: BlockPtr,
    pub space_nodes: u64,
    pub named_roots: usize,
    /// The highest writable FS root level at the step's starting cut.
    /// Cleanup only removes FS items, so no successor is taller.
    pub fs_height: u64,
}

/// Durable route appraisal is supplied by the caller. Slice 2 consumes a
/// price for each settled geometry, including a different successor shape.
pub trait Price {
    fn floor(&self, geometry: Geometry) -> Result<Stock, Error>;
}
impl<F: Fn(Geometry) -> Result<Stock, Error>> Price for F {
    fn floor(&self, geometry: Geometry) -> Result<Stock, Error> {
        self(geometry)
    }
}

pub struct Certificate {
    start: Superblock,
    policy: Policy,
    receipts: Vec<Receipt>,
    handoff: Superblock,
    first_deferred_reap: Option<Receipt>,
    work: Work,
}
impl Certificate {
    pub fn policy(&self) -> Policy {
        self.policy
    }
    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }
    pub fn handoff(&self) -> &Superblock {
        &self.handoff
    }
    /// The first optional reap after handoff, if it fits this cut. Its
    /// receipt is scoped to this generation and must be prepared again.
    pub fn first_deferred_reap(&self) -> Option<Receipt> {
        self.first_deferred_reap
    }

    pub fn work(&self) -> Work {
        self.work
    }
}

struct Census {
    state: SpaceState,
    policy: Policy,
    /// Shared only with the trial that is being prepared.
    pending: Arc<PendingIndex>,
    roots: Vec<u64>,
    named_roots: usize,
    index_bytes: usize,
}

fn stock(pair: (u64, u64)) -> Stock {
    Stock {
        blocks: pair.0,
        units: pair.1,
    }
}

fn generation(sb: &Superblock) -> Result<u64, Error> {
    sb.generation.checked_add(1).ok_or(Error::Invalid)
}

fn census(store: Store<'_>, sb: &Superblock, policy: Policy) -> Result<Census, Error> {
    store.meter.bytes(&store.meter.scratch, WALK_SCRATCH)?;
    let mut txn = Transaction::new_recovery(store, sb.space_root, generation(sb)?)?;
    let mut roots = Vec::new();
    let mut named_roots = 0;
    btree::visit_range(
        &store,
        sb.space_root,
        key(ROOT_OBJECT, format::ROOT, 1),
        key(ROOT_OBJECT, format::ROOT, u64::MAX),
        &mut |k, bytes| {
            let root = Root::decode(bytes)?;
            named_roots += usize::from(k.offset != 1);
            if root.flags & 1 == 0 {
                store.meter.bytes(&store.meter.retained, 64)?;
                roots.try_reserve(1).map_err(|_| Error::Memory)?;
                roots.push(k.offset);
            }
            Ok::<_, Error>(true)
        },
    )?;
    let mut pending = PendingIndex::new();
    btree::visit_range(
        &store,
        sb.space_root,
        key(PENDING_OBJECT, format::PENDING, 0),
        key(PENDING_OBJECT, format::PENDING, u64::MAX),
        &mut |k, bytes| {
            store.meter.bytes(&store.meter.retained, 128)?;
            pending
                .put(k.offset, Pending::decode(bytes)?)
                .map_err(|_| Error::Memory)?;
            Ok::<_, Error>(true)
        },
    )?;
    let state = txn.take_recovery_space()?;
    let index_bytes = state.recovery_index_bytes().ok_or(Error::Limit)?;
    // Index construction charged scratch before insertion. Transfer its
    // live account now that the census transaction is being dropped.
    store.meter.scratch.set(0);
    store.meter.bytes(&store.meter.retained, index_bytes)?;
    if state.free().capacity().0 != sb.free_blocks {
        return Err(Error::Invalid);
    }
    Ok(Census {
        state,
        policy,
        pending: Arc::try_new(pending).map_err(|_| Error::Memory)?,
        roots,
        named_roots,
        index_bytes,
    })
}

fn root(store: &impl NodeStore, space: BlockPtr, id: u64) -> Result<Root, Error> {
    let bytes =
        btree::search(store, space, key(ROOT_OBJECT, format::ROOT, id))?.ok_or(Error::Invalid)?;
    Ok(Root::decode(&bytes)?)
}

/// The highest level among the cut's writable FS roots.
fn fs_height(store: &impl NodeStore, sb: &Superblock, census: &Census) -> Result<u64, Error> {
    let mut height = 0;
    for &id in &census.roots {
        height = height.max(u64::from(root(store, sb.space_root, id)?.root.level));
    }
    Ok(height)
}

fn mandatory(
    store: &impl NodeStore,
    sb: &Superblock,
    roots: &[u64],
    cursor: &mut usize,
) -> Result<Option<Action>, Error> {
    while let Some(&id) = roots.get(*cursor) {
        let r = root(store, sb.space_root, id)?;
        let orphan = btree::range_limit(
            store,
            r.root,
            key(ORPHAN_OBJECT, format::ORPHAN, 0),
            key(ORPHAN_OBJECT, format::ORPHAN, u64::MAX),
            1,
        )?;
        let trim = btree::range_limit(
            store,
            r.root,
            key(ORPHAN_OBJECT, format::TRIM, 0),
            key(ORPHAN_OBJECT, format::TRIM, u64::MAX),
            1,
        )?;
        if let Some((k, bytes)) = orphan
            .first()
            .filter(|(k, _)| trim.first().is_none_or(|(t, _)| k.offset <= t.offset))
        {
            if !bytes.is_empty() {
                return Err(Error::Invalid);
            }
            return Ok(Some(Action::Orphan {
                root: id,
                inode: k.offset,
                limit: SLICE,
            }));
        }
        if let Some((k, bytes)) = trim.first() {
            let eof = u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| Error::Invalid)?);
            return Ok(Some(Action::Trim {
                root: id,
                inode: k.offset,
                eof,
                limit: SLICE,
            }));
        }
        *cursor += 1;
    }
    Ok(None)
}

fn edit_inode(
    txn: &mut Transaction<'_, Store<'_>>,
    meter: &Meter,
    sb: &Superblock,
    action: Action,
) -> Result<usize, Error> {
    let (id, ino, eof, limit) = match action {
        Action::Orphan { root, inode, limit } => (root, inode, None, limit),
        Action::Trim {
            root,
            inode,
            eof,
            limit,
        } => (root, inode, Some(eof), limit),
        _ => return Err(Error::Invalid),
    };
    let mut r = root(&txn.view(), sb.space_root, id)?;
    let inode_key = key(ino, format::INODE, 0);
    let bytes = btree::search(&txn.view(), r.root, inode_key)?.ok_or(Error::Invalid)?;
    let mut inode = Inode::decode(&bytes)?;
    let block = BLOCK_SIZE as u64;
    let old_blocks = inode.nblocks;
    let stop = match eof {
        Some(eof) if inode.size == eof && inode.mode & 0o170000 == 0o100000 => eof
            .div_ceil(block)
            .checked_mul(block)
            .ok_or(Error::Invalid)?,
        Some(_) => return Err(Error::Invalid),
        None if inode.nlink == 0 => 0,
        None => return Err(Error::Invalid),
    };
    let lower = stop.saturating_sub(255 * block);
    let mut batch = Vec::new();
    let entry = core::mem::size_of::<(format::Key, Option<Extent>)>();
    meter.bytes(&meter.scratch, limit.saturating_add(1).saturating_mul(entry))?;
    batch
        .try_reserve_exact(limit + 1)
        .map_err(|_| Error::Memory)?;
    btree::visit_range(
        &txn.view(),
        r.root,
        key(ino, format::EXTENT, lower),
        key(ino, format::EXTENT, u64::MAX),
        &mut |k, bytes| {
            let extent = Extent::decode(bytes)?;
            let end = k
                .offset
                .checked_add(u64::from(extent.num_blocks) * block)
                .ok_or(Error::Invalid)?;
            if end > stop {
                batch.push((k, Some(extent)));
            }
            Ok::<_, Error>(batch.len() <= limit)
        },
    )?;
    if eof.is_none() && batch.len() <= limit {
        btree::visit_range(
            &txn.view(),
            r.root,
            key(ino, format::XATTR, 0),
            key(ino, format::XATTR, u64::MAX),
            &mut |k, _| {
                batch.push((k, None));
                Ok::<_, Error>(batch.len() <= limit)
            },
        )?;
    }
    let final_batch = batch.len() <= limit;
    let mut item_edits = batch.len().min(limit);
    for (k, extent) in batch.into_iter().take(limit) {
        if let Some(mut e) = extent {
            let keep = stop.saturating_sub(k.offset) / block;
            inode.nblocks = inode
                .nblocks
                .checked_sub(u64::from(e.num_blocks) - keep)
                .ok_or(Error::Invalid)?;
            if keep != 0 {
                e.num_blocks = u32::try_from(keep).map_err(|_| Error::Invalid)?;
                txn.recovery_shrink(&mut r.root, k, Some(&e.encode()))?;
                continue;
            }
        }
        txn.recovery_shrink(&mut r.root, k, None)?;
    }

    let trim = key(ORPHAN_OBJECT, format::TRIM, ino);
    if eof.is_none() && item_edits == 0 {
        for k in [key(ino, format::INLINE, 0), trim] {
            if btree::search(&txn.view(), r.root, k)?.is_some() {
                txn.recovery_shrink(&mut r.root, k, None)?;
                item_edits += 1;
            }
        }
        txn.recovery_shrink(&mut r.root, inode_key, None)?;
        txn.recovery_shrink(&mut r.root, key(ORPHAN_OBJECT, format::ORPHAN, ino), None)?;
        item_edits += 2;
    } else {
        if inode.nblocks != old_blocks {
            txn.recovery_shrink(&mut r.root, inode_key, Some(&inode.encode()))?;
            item_edits += 1;
        }
        if eof.is_some() && final_batch {
            txn.recovery_shrink(&mut r.root, trim, None)?;
            item_edits += 1;
        }
    }
    txn.update_root(id, r)?;
    Ok(item_edits)
}

// A prepared candidate temporarily owns the journaled FREE index. Install
// accepts it. A speculative candidate must return it before the next trial.
struct Candidate {
    prepared: PreparedCommit,
    state: SpaceState,
    pending: Vec<(u64, Option<Pending>)>,
    index_bytes: usize,
    released: Vec<(u64, u64)>,
    receipt: Receipt,
}

fn prepare(
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    action: Action,
    price: &impl Price,
    ledger: &Ledger,
) -> Result<Candidate, Error> {
    let mut slot = None;
    prepare_into(store, sb, census, action, price, ledger, &mut slot)?;
    slot.ok_or(Error::Invalid)
}

/// `prepare`, with the candidate stored in the caller's slot on success; a refusal
/// leaves `slot` as it was. The trial builds the candidate there, so a
/// producer on the boot stack holds no second copy of it in its frame.
fn prepare_into(
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    action: Action,
    price: &impl Price,
    ledger: &Ledger,
    slot: &mut Option<Candidate>,
) -> Result<(), Error> {
    store.meter.trial()?;
    let state = census.state.recovery_seed()?;
    let mut txn = trial_transaction(store, sb, state)?;
    txn.begin_recovery(sb.global_reserve / 4)?;
    if census.policy == Policy::KeepJoins {
        txn.recovery_keep_joins(census.pending.clone())?;
    }
    txn.borrow_recovery_free(&mut census.state);
    let result = prepare_trial(store, sb, census, action, price, ledger, &mut txn, slot);
    if result.is_err() {
        txn.restore_recovery_free(&mut census.state)?;
    }
    result
}

/// A trial's transaction, on the heap. Out of line: built in place, it
/// would stay in `prepare`'s frame while the trial's commit preparation
/// runs below it, on the boot stack under the root mount's evaluation.
#[inline(never)]
fn trial_transaction<'s>(store: Store<'s>, sb: &Superblock, state: SpaceState)
    -> Result<Box<Transaction<'s, Store<'s>>>, Error>
{
    let txn = Transaction::new_owned_continuing(store, sb.space_root, generation(sb)?, state)?;
    Box::try_new(txn).map_err(|_| Error::Memory)
}

#[allow(clippy::too_many_arguments)]
fn prepare_trial(
    store: Store<'_>,
    sb: &Superblock,
    census: &Census,
    action: Action,
    price: &impl Price,
    ledger: &Ledger,
    txn: &mut Transaction<'_, Store<'_>>,
    slot: &mut Option<Candidate>,
) -> Result<(), Error> {
    let fs_height = fs_height(&txn.view(), sb, census)?;
    let geometry = |generation, space_root, space_nodes| Geometry {
        generation,
        space_root,
        space_nodes,
        named_roots: census.named_roots,
        fs_height,
    };
    let before = PricedCut {
        generation: sb.generation,
        free: ledger.uncharged(stock(txn.free_capacity())),
        deletion_floor: price.floor(geometry(
            sb.generation,
            sb.space_root,
            txn.space_node_count(),
        ))?,
    };
    let mut item_edits = 0;
    let mut promotion_bound = 0;
    match action {
        Action::Orphan { .. } | Action::Trim { .. } => {
            item_edits = edit_inode(txn, store.meter, sb, action)?
        }
        Action::Reap => {
            txn.reap_step()?.ok_or(Error::Invalid)?;
        }
        Action::Promote { count } => {
            let mut runs = [(
                0,
                Pending {
                    length: 0,
                    released_generation: 0,
                },
            ); SLICE];
            let runs = runs.get_mut(..count).ok_or(Error::Invalid)?;
            let selected = select_releases(store.meter, census, txn, runs)?;
            for (_, pending) in &runs[..selected] {
                promotion_bound = promotion_bound.max(pending.released_generation);
            }
            txn.recovery_promote(&runs[..selected], promotion_bound)?;
        }
        Action::Fence => {}
    }
    // Settled here, a step that does not fit is a space refusal and the caller
    // tries a smaller one; `prepare` would report it as an I/O error.
    txn.settle()?;
    let mut committer = Committer::new(sb.clone());
    let frozen = committer.freeze().map_err(Error::Commit)?;
    let data = OrderedMap::<u64, Vec<u8>>::new();
    let prepared = frozen
        .prepare(
            store.disk,
            txn,
            &data,
            TrimMark {
                pending: false,
                seen: sb.ro_compat & format::RO_COMPAT_TRIM != 0,
                // An edited inode keeps the flags and ACL markers it was read
                // with, under their bits.
                incompat: 0,
            },
            &OrderedMap::new(),
        )
        .map_err(Error::Commit)?;
    let next = prepared.superblock();
    let after = PricedCut {
        generation: next.generation,
        free: ledger.uncharged(stock(txn.free_capacity())),
        deletion_floor: price.floor(geometry(
            next.generation,
            next.space_root,
            txn.space_node_count(),
        ))?,
    };
    let (units, space_allocations) = txn.recovery_allocations();
    let peak = Stock {
        blocks: 4 * units,
        units,
    };
    if txn.free_capacity().0 != next.free_blocks {
        return Err(Error::Invalid);
    }
    if matches!(action, Action::Promote { .. })
        && (!after.free.covers(before.free) || after.free == before.free)
    {
        return Err(Error::RecoverySpace);
    }
    let budget = SettledStep {
        before,
        after,
        peak,
        kind: if before.free.covers(before.deletion_floor) {
            StepKind::Ordinary
        } else if census.policy == Policy::KeepJoins
            && matches!(action, Action::Orphan { .. } | Action::Trim { .. } | Action::Reap)
        {
            StepKind::Repaid
        } else {
            StepKind::Rebuild
        },
    };
    budget.check()?;
    // Price the actual starting ranges, including private nodes retired
    // during SPACE closure. Promotion itself cannot supply these addresses.
    let placement = txn.recovery_placement()?;
    let credit = |end: u64, debit: u64, start: u64| {
        end.checked_add(debit)
            .and_then(|n| n.checked_sub(start))
            .ok_or(Error::Invalid)
    };
    let free_credit = Stock {
        blocks: credit(after.free.blocks, peak.blocks, before.free.blocks)?,
        units: credit(after.free.units, peak.units, before.free.units)?,
    };
    let work = txn.recovery_work()?;
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(work.pending.len())
        .map_err(|_| Error::Memory)?;
    pending.extend(work.pending.iter().filter_map(|(&key, &value)| {
        (census.pending.get(&key).copied() != value).then_some((key, value))
    }));
    let mut released = Vec::new();
    released
        .try_reserve_exact(work.released.len())
        .map_err(|_| Error::Memory)?;
    released.extend_from_slice(&work.released);
    let receipt = Receipt {
        action,
        generation: sb.generation,
        space_root: sb.space_root,
        successor: next.space_root,
        budget,
        item_edits,
        fs_allocations: units - space_allocations,
        space_allocations,
        space_edits: work.space_edits,
        space_splits: work.splits,
        space_retirements: work.retirements,
        ref_edits: work.ref_edits,
        dead_edits: work.dead_edits,
        ref_delta: work.ref_delta,
        dead_delta: work.dead_delta,
        pending_delta: work.pending_delta,
        pending_changes: pending.len(),
        promotion_bound,
        placement,
        free_credit,
    };
    let index_bytes = txn.recovery_index_bytes().ok_or(Error::Limit)?;
    let state = txn.take_recovery_space()?;
    *slot = Some(Candidate {
        prepared,
        state,
        pending,
        index_bytes,
        released,
        receipt,
    });
    Ok(())
}

/// The PENDING runs of one promotion, as `census.policy` picks them: exactly
/// `runs.len()` by address, or at most that many by the units they add.
#[inline(never)]
fn select_releases(
    meter: &Meter,
    census: &Census,
    txn: &Transaction<'_, Store<'_>>,
    runs: &mut [(u64, Pending)],
) -> Result<usize, Error> {
    let bound = txn.generation().saturating_sub(2);
    if census.policy == Policy::KeepJoins {
        let selected = space::best_releases(txn.recovery_free(), &census.pending, bound, runs,
            || meter.count(0, 1, 0))?;
        return if selected == 0 { Err(Error::RecoverySpace) } else { Ok(selected) };
    }
    let mut selected = 0;
    for (&start, &pending) in census.pending.iter() {
        meter.count(0, 1, 0)?;
        if pending.released_generation > bound {
            continue;
        }
        runs[selected] = (start, pending);
        selected += 1;
        if selected == runs.len() {
            return Ok(selected);
        }
    }
    Err(Error::Invalid)
}

/// Install the candidate in `slot`. Out of line, like the producers below,
/// so evaluate keeps one candidate slot in its frame.
#[inline(never)]
fn advance_overlay(
    census: &mut Census,
    slot: &mut Option<Candidate>,
    overlay: &mut Overlay,
    meter: &Meter,
) -> Result<Superblock, Error> {
    let candidate = slot.take().ok_or(Error::Invalid)?;
    for &(start, length) in &candidate.released {
        while let Some((&addr, _)) = overlay.range(start..start + length).next() {
            overlay.remove(&addr);
            meter.retained.set(meter.retained.get() - 2 * NODE_SIZE);
        }
    }
    for (ptr, bytes) in candidate.prepared.encoded_nodes() {
        meter.bytes(&meter.retained, 2 * NODE_SIZE)?;
        if overlay
            .put(ptr.addr, format::copied(bytes)?)
            .map_err(|_| Error::Memory)?
            .is_some()
        {
            return Err(Error::Invalid);
        }
    }
    stage_index(census, &candidate, meter)?;
    install(census, candidate, meter)
}

fn stage_index(census: &mut Census, candidate: &Candidate, meter: &Meter) -> Result<(), Error> {
    let fresh = candidate
        .pending
        .iter()
        .filter(|(start, pending)| pending.is_some() && !census.pending.contains_key(start))
        .count();
    meter.bytes(&meter.retained, fresh.checked_mul(128).ok_or(Error::Limit)?)?;
    Arc::get_mut(&mut census.pending)
        .ok_or(Error::Invalid)?
        .reserve_inserts(fresh)
        .map_err(|_| Error::Memory)?;
    // FREE is already charged as retained at the old size. Reserve the
    // difference before installing any index growth.
    meter.bytes(&meter.scratch, candidate.index_bytes.saturating_sub(census.index_bytes))?;
    Ok(())
}

fn install(census: &mut Census, candidate: Candidate, meter: &Meter) -> Result<Superblock, Error> {
    // The trial that shared the index ended with its transaction.
    let index = Arc::get_mut(&mut census.pending).ok_or(Error::Invalid)?;
    for (start, pending) in candidate.pending {
        if let Some(pending) = pending {
            index.insert_reserved(start, pending);
        } else if index.remove(&start).is_some() {
            meter.retained.set(meter.retained.get() - 128);
        }
    }
    census.state = candidate.state;
    census.state.accept_recovery_free();
    meter
        .retained
        .set(meter.retained.get() - census.index_bytes + candidate.index_bytes);
    census.index_bytes = candidate.index_bytes;
    Ok(candidate.prepared.superblock().clone())
}

#[inline(never)]
fn discard(census: &mut Census, slot: &mut Option<Candidate>) -> Result<(), Error> {
    if let Some(mut candidate) = slot.take() {
        census.state.restore_recovery_free(&mut candidate.state)?;
    }
    Ok(())
}

/// Candidate producers write through the caller's `slot`. Evaluate runs
/// on the boot stack under the root mount (64 KiB). Returned by value,
/// each of its eight producer calls held a separate candidate slot, and
/// its frame was 20928 bytes; with one slot it is 7600 (ARM64 release).
#[inline(never)]
fn retry(
    slot: &mut Option<Candidate>,
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    action: Action,
    price: &impl Price,
) -> Result<(), Error> {
    let ledger = Ledger::new(sb.global_reserve);
    match prepare_into(store, sb, census, action, price, &ledger, slot) {
        Ok(()) => {}
        Err(_) if store.meter.limited.get() => return Err(Error::Limit),
        Err(Error::RecoverySpace) => *slot = None,
        Err(error) => return Err(error),
    }
    Ok(())
}

#[inline(never)]
fn fence(
    slot: &mut Option<Candidate>,
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    price: &impl Price,
    ledger: &Ledger,
) -> Result<(), Error> {
    prepare_into(store, sb, census, Action::Fence, price, ledger, slot)
}

#[inline(never)]
fn promotion(
    slot: &mut Option<Candidate>,
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    price: &impl Price,
) -> Result<(), Error> {
    *slot = None;
    let threshold = sb.generation.saturating_sub(1);
    let mut count = 0;
    for pending in census.pending.values() {
        store.meter.count(0, 1, 0)?;
        count += usize::from(pending.released_generation <= threshold);
        if count == SLICE {
            break;
        }
    }
    while count != 0 {
        retry(slot, store, sb, census, Action::Promote { count }, price)?;
        if slot.is_some() {
            return Ok(());
        }
        count /= 2;
    }
    Ok(())
}

/// A fence, when a release that it makes eligible funds the promotion after it.
#[inline(never)]
fn matured_promotion(
    slot: &mut Option<Candidate>,
    store: Store<'_>,
    sb: &Superblock,
    census: &mut Census,
    price: &impl Price,
    ledger: &Ledger,
) -> Result<(), Error> {
    let mut matures = false;
    for p in census.pending.values() {
        store.meter.count(0, 1, 0)?;
        if p.released_generation == sb.generation {
            matures = true;
            break;
        }
    }
    if matures {
        fence(slot, store, sb, census, price, ledger)?;
        let checkpoint = slot.as_ref().ok_or(Error::Invalid)?.prepared.superblock().clone();
        discard(census, slot)?;
        promotion(slot, store, &checkpoint, census, price)?;
        if slot.is_some() {
            discard(census, slot)?;
            fence(slot, store, sb, census, price, ledger)?;
        }
    }
    Ok(())
}

/// Restart does one topology walk and four typed range walks. Charge each
/// leaf item at most once, plus one action per actual PENDING item for its
/// second scan. Account for four routing probes per node
/// and the extra root fetch when opening the reconstructed transaction.
/// The skipped roots of the original scan need three probes each at restart:
/// the SPACE lookup and two empty marker ranges, each at most eight nodes.
fn restart_fits(limits: &Limits, now: Work, total: Work, nodes: u64, pending_items: usize, skipped_roots: usize) -> bool {
    let skipped_fetches = 24 * skipped_roots as u64;
    let Some(items) = nodes.checked_mul(778 + 4 * 20)
        .and_then(|items| items.checked_add(pending_items as u64))
        .and_then(|items| items.checked_add(20 * skipped_fetches))
    else {
        return false;
    };
    let Some(fetches) = nodes.checked_mul(5)
        .and_then(|fetches| fetches.checked_add(1 + skipped_fetches))
    else {
        return false;
    };
    total
        .items
        .checked_sub(now.items)
        .and_then(|n| n.checked_add(items))
        .is_some_and(|n| n <= limits.items)
        && total
            .fetches
            .checked_sub(now.fetches)
            .and_then(|n| n.checked_add(fetches))
            .is_some_and(|n| n <= limits.fetches)
}

/// D10-1R (DEV-250(2e), DEV-259(3a)): the price of a cut with one ROOT is
/// R0, recovery's first COW edit at the cut's tree heights, the floor the
/// writer's cleanup service keeps. The writable mount, this evaluator's
/// handoff, and the full checker's RS1 test that one predicate. Below R0 a
/// step may not lower FREE, or only as `Policy::KeepJoins` allows, and the
/// handoff needs R0.
pub fn single_root_price(geometry: Geometry) -> Result<Stock, Error> {
    Ok(super::reserve::single_root_service_floor(
        geometry.fs_height,
        u64::from(geometry.space_root.level),
    )?)
}

/// The ROOT ID when `sb` holds exactly one ROOT item. The walk reads the
/// ROOT key range of SPACE and stops at a second ROOT.
pub fn single_root(device: &dyn BlockDevice, sb: &Superblock) -> Result<Option<u64>, Error> {
    let mut found = (0, None);
    btree::visit_range(
        &DeviceStore(device),
        sb.space_root,
        key(ROOT_OBJECT, format::ROOT, 0),
        key(ROOT_OBJECT, format::ROOT, u64::MAX),
        &mut |k, _| {
            found = (found.0 + 1, Some(k.offset));
            Ok::<_, Error>(found.0 < 2)
        },
    )?;
    Ok(if found.0 == 1 { found.1 } else { None })
}

/// `evaluate_within` with no time cap: the full checker's classification.
pub fn evaluate(
    device: &dyn BlockDevice,
    selected: &Superblock,
    price: &impl Price,
) -> Result<Certificate, Error> {
    evaluate_within(device, selected, price, &|| false)
}

/// Certify `selected` with the first policy that can: `certify` with
/// BestFit and, when no BestFit schedule restores the price, with KeepJoins.
pub fn evaluate_within(
    device: &dyn BlockDevice,
    selected: &Superblock,
    price: &impl Price,
    expired: &dyn Fn() -> bool,
) -> Result<Certificate, Error> {
    match certify(device, selected, price, Policy::BestFit, expired) {
        Err(Error::RecoverySpace) => certify(device, selected, price, Policy::KeepJoins, expired),
        result => result,
    }
}

/// Certify a schedule from the selected cut to the first cut holding its
/// price, R0 for one ROOT (DEV-259(3a)), without writing even a companion
/// slot (DEV-251(1)). A cut that already holds the price hands off with no
/// receipt; the mounted writer's cleanup service runs the remaining orphan
/// and TRIM work in bounded steps, each checked against R0. Below the
/// price, `expired` is polled before each trial, and
/// a cap reached before the handoff is `Deadline`. The optional DEAD tail
/// remains in the handoff census and goes through the same single-node
/// limit when serviced.
#[inline(never)]
pub fn certify(
    device: &dyn BlockDevice,
    selected: &Superblock,
    price: &impl Price,
    policy: Policy,
    expired: &dyn Fn() -> bool,
) -> Result<Certificate, Error> {
    if selected.ro_compat & !format::RO_COMPAT_KNOWN != 0 {
        return Err(Error::Invalid);
    }
    let meter = Meter::new(selected.total_blocks);
    let mut overlay = Overlay::new();
    let mut census = census(
        Store {
            disk: device,
            overlay: &overlay,
            meter: &meter,
        },
        selected,
        policy,
    )?;
    let ledger = Ledger::new(selected.global_reserve);
    let mut current = selected.clone();
    let mut receipts = Vec::new();
    let mut restart_cuts = Vec::new();
    let mut root_cursor = 0;
    let mut candidate = None;
    let first_deferred_reap = loop {
        if expired() {
            return Err(Error::Deadline);
        }
        let reader = Store {
            disk: device,
            overlay: &overlay,
            meter: &meter,
        };
        let must = mandatory(&reader, &current, &census.roots, &mut root_cursor)?;
        let free = stock(census.state.free().capacity());
        let floor = price.floor(Geometry {
            generation: current.generation,
            space_root: current.space_root,
            space_nodes: census.state.recovery_space_nodes(),
            named_roots: census.named_roots,
            fs_height: fs_height(&reader, &current, &census)?,
        })?;
        let terminal = Stock {
            blocks: floor.blocks.max(4),
            units: floor.units.max(1),
        };
        // DEV-251(1): hand off at the first cut holding the price, with or
        // without mandatory work left. On one ROOT the price is R0, which
        // the writer's service steps keep from here (DEV-259(3a)).
        if free.covers(terminal) {
            let deferred = if census.state.recovery_dead_count() == 0 {
                None
            } else {
                retry(&mut candidate, reader, &current, &mut census, Action::Reap, price)?;
                candidate.as_ref().map(|candidate| candidate.receipt)
            };
            break deferred;
        }
        // Keep room to convert eligible releases before approaching the last
        // allocatable run. This is a scheduling choice, not an admission floor.
        if policy == Policy::KeepJoins || free.units < current.global_reserve / 8 {
            promotion(&mut candidate, reader, &current, &mut census, price)?;
        }
        // KeepJoins waits for a release that pays before it spends FREE on
        // the next cleanup step.
        if candidate.is_none() && policy == Policy::KeepJoins {
            matured_promotion(&mut candidate, reader, &current, &mut census, price, &ledger)?;
        }
        if candidate.is_none() {
            if let Some(action) = must {
                let mut limit = MAX_STEP;
                while limit != 0 {
                    if expired() {
                        return Err(Error::Deadline);
                    }
                    let action = match action {
                        Action::Orphan { root, inode, .. } => Action::Orphan { root, inode, limit },
                        Action::Trim {
                            root, inode, eof, ..
                        } => Action::Trim {
                            root,
                            inode,
                            eof,
                            limit,
                        },
                        _ => return Err(Error::Invalid),
                    };
                    retry(&mut candidate, reader, &current, &mut census, action, price)?;
                    if candidate.is_some() {
                        break;
                    }
                    limit /= 2;
                }
            }
        }
        if candidate.is_none() && census.state.recovery_dead_count() != 0 {
            retry(&mut candidate, reader, &current, &mut census, Action::Reap, price)?;
        }
        if candidate.is_none() && policy == Policy::BestFit {
            promotion(&mut candidate, reader, &current, &mut census, price)?;
            if candidate.is_none() {
                matured_promotion(&mut candidate, reader, &current, &mut census, price, &ledger)?;
            }
        }
        // Below the price with no admissible step, no restoring schedule exists:
        // recovery space (DEV-250(2e)).
        let Some(receipt) = candidate.as_ref().map(|candidate| candidate.receipt) else {
            return Err(Error::RecoverySpace);
        };
        meter.bytes(
            &meter.retained,
            2 * (core::mem::size_of::<Receipt>() + core::mem::size_of::<(Work, u64, usize, usize)>()),
        )?;
        restart_cuts.try_reserve(1).map_err(|_| Error::Memory)?;
        receipts.try_reserve(1).map_err(|_| Error::Memory)?;
        receipts.push(receipt);
        current = advance_overlay(&mut census, &mut candidate, &mut overlay, &meter)?;
        restart_cuts.push((meter.work.get(), census.state.recovery_space_nodes(), census.pending.len(), root_cursor));
    };
    meter.sample_heap();
    let work = meter.work.get();
    if !restart_cuts
        .into_iter()
        .rev()
        .all(|(cut, nodes, pending_items, skipped_roots)| restart_fits(&meter.limits, cut, work, nodes, pending_items, skipped_roots))
    {
        return Err(Error::Limit);
    }
    Ok(Certificate {
        start: selected.clone(),
        policy,
        receipts,
        handoff: current,
        first_deferred_reap,
        work,
    })
}

/// Replay a checked schedule. A pinned device reader defers only the
/// promotion that needs its generation to advance. The caller retains the
/// last installed superblock on a publication error and reopens the device.
pub fn replay(
    device: &dyn BlockDevice,
    installed: &mut Superblock,
    certificate: &Certificate,
    reader_bound: impl Fn() -> u64,
    price: &impl Price,
    mut published: impl FnMut(&Superblock, &Receipt),
) -> Result<(), Error> {
    if installed != &certificate.start {
        return Err(Error::Stale);
    }
    let meter = Meter::new(installed.total_blocks);
    let overlay = Overlay::new();
    let store = Store {
        disk: device,
        overlay: &overlay,
        meter: &meter,
    };
    let mut census = census(store, installed, certificate.policy)?;
    let empty = OrderedMap::<u64, Vec<u8>>::new();
    let ledger = Ledger::new(installed.global_reserve);
    for receipt in &certificate.receipts {
        if receipt.promotion_bound > reader_bound() {
            return Err(Error::Pinned(receipt.promotion_bound));
        }
        let candidate = prepare(store, installed, &mut census, receipt.action, price, &ledger)?;
        if candidate.receipt != *receipt {
            return Err(Error::Stale);
        }
        stage_index(&mut census, &candidate, &meter)?;
        if receipt.promotion_bound > reader_bound() {
            return Err(Error::Pinned(receipt.promotion_bound));
        }
        candidate
            .prepared
            .write_direct(device, &empty)
            .map_err(Error::Commit)?;
        candidate.prepared.mark_installed();
        *installed = install(&mut census, candidate, &meter)?;
        published(installed, receipt);
    }
    Ok(())
}
