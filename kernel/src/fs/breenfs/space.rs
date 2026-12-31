//! Space-tree item operations from breenfs design sections 2.4 and 2.5.
//!
//! `FreeIndex` keeps the FREE items in memory in two orders: by start, to go on
//! from where the last allocation ended, and by length, to find the smallest
//! range that fits. So an allocation reads nothing of FREE from the disk. The
//! transaction later removes the chosen range from FREE with `claim`.
//!
//! Released space waits in PENDING until G+2 (design 2.5). `Quarantine` keeps
//! the runs each generation wrote, coalesced, so promotion deletes known keys
//! instead of reading PENDING. PENDING that a mount found on disk is promoted
//! by a streaming scan in batches of `PROMOTE_BATCH` records.
//!
//! This file only edits items of the tree whose root the caller passes. It does
//! no device I/O of its own and publishes no root: `txn.rs` decides what to allocate and
//! release, keeps the counts, allocates the space tree's own nodes and carries
//! the new root to the commit. An edit of several items that fails can leave
//! some of them made, so a store that can fail has to discard its copy of the
//! tree then, as a poisoned transaction does.
use super::preempt::preemption_point;
use super::{
    btree::{self, NodeStore},
    format::{self, BlockPtr, Free, Key, Pending, Ref},
    ordered::{NoMemory, OrderedMap, OrderedSet},
};
use alloc::vec::Vec;
use core::borrow::Borrow;

pub(super) const FREE_OBJECT: u64 = 0xffff_ffff_ffff_ff20;
const PENDING_OBJECT: u64 = 0xffff_ffff_ffff_ff30;

/// PENDING records a streaming promotion holds at once.
pub const PROMOTE_BATCH: usize = 64;
/// Free ranges examined on each side of an allocation goal before falling
/// back to the best fit by length.
const GOAL_PROBE: usize = 16;
/// Blocks in one FS or SPACE node allocation (design 2.4).
pub(super) const NODE_BLOCKS: u64 = 4;
/// Free ranges `choose_joining` examines before it falls back to the best
/// fit, and the runs it follows on each side of one.
const JOIN_PROBE: usize = 64;
const JOIN_STEPS: usize = 16;
/// A free range of this many blocks takes the node cursor when it leaves
/// its range: room for sixteen nodes, so one commit's copies share a write.
const NODE_CLUSTER: u64 = 16 * NODE_BLOCKS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    ENOSPC,
    EMLINK,
    Invalid,
    Tree(btree::Error),
}
impl From<btree::Error> for Error {
    fn from(value: btree::Error) -> Self {
        Self::Tree(value)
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
impl From<NoMemory> for Error {
    fn from(_: NoMemory) -> Self {
        Self::Tree(btree::Error::allocation(0))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    FsNode = 1,
    SpaceNode = 2,
    Data = 3,
    /// The journal region (format::REF_KIND_JOURNAL; v2 design 2).
    Journal = 4,
}

fn key(object: u64, item_type: u8, offset: u64) -> Key {
    Key {
        object,
        item_type,
        offset,
    }
}
fn end(start: u64, length: u64) -> Result<u64, Error> {
    if length == 0 {
        return Err(Error::Invalid);
    }
    start.checked_add(length).ok_or(Error::Invalid)
}
fn valid_ref(length: u64, r: &Ref) -> bool {
    r.refcount != 0 && r.alloc_generation != 0 && valid_shape(length, r.kind, r.refcount, r.crcs.len())
}
/// The lengths, counts and checksum counts a REF of `kind` may have (2.4).
pub(super) fn valid_shape(length: u64, kind: u8, refcount: u32, crcs: usize) -> bool {
    match kind {
        1 => length == 4 && crcs == 0,
        2 => length == 4 && crcs == 0 && refcount == 1,
        3 => (1..=256).contains(&length) && crcs as u64 == length,
        4 => (1..=format::JOURNAL_MAX_BLOCKS).contains(&length) && crcs == 0 && refcount == 1,
        _ => false,
    }
}

/// Read one exact physical allocation, including its per-block data checksums.
pub fn reference<S: NodeStore>(
    store: &S,
    root: BlockPtr,
    start: u64,
    length: u64,
) -> Result<Option<Ref>, Error> {
    end(start, length)?;
    let Some(bytes) = btree::search(store, root, key(start, format::REF, length))? else {
        return Ok(None);
    };
    let r = Ref::decode(&bytes)?;
    if !valid_ref(length, &r) {
        return Err(Error::Invalid);
    }
    Ok(Some(r))
}

/// REF and DEAD items to write or remove, as one B-tree batch. The caller adds
/// runs in ascending order of their start; a run's REF comes before its DEAD
/// mark, as their keys do.
pub struct ReferenceChanges(Vec<(Key, Option<Vec<u8>>)>);
impl ReferenceChanges {
    /// Room for `runs` runs, each with a REF and a DEAD change.
    pub fn with_room(runs: usize) -> Result<Self, NoMemory> {
        let mut changes = Vec::new();
        changes.try_reserve_exact(runs.checked_mul(2).ok_or(NoMemory)?).map_err(|_| NoMemory)?;
        Ok(Self(changes))
    }
    fn add(&mut self, key: Key, value: Option<Vec<u8>>) -> Result<(), Error> {
        self.0.try_reserve(1).map_err(|_| NoMemory)?;
        self.0.push((key, value));
        Ok(())
    }
    /// The run's REF becomes `r`.
    pub fn put(&mut self, start: u64, length: u64, r: &Ref) -> Result<(), Error> {
        if !valid_ref(length, r) {
            return Err(Error::Invalid);
        }
        self.add(key(start, format::REF, length), Some(r.encode()?))
    }
    /// The run's REF, which `reference` found, goes away.
    pub fn remove(&mut self, start: u64, length: u64) -> Result<(), Error> {
        self.add(key(start, format::REF, length), None)
    }
    /// The FS node at `addr` has no reference left, but its own references
    /// still count until it is reaped (design 2.6).
    pub fn mark_dead(&mut self, addr: u64) -> Result<(), Error> {
        self.add(key(addr, format::DEAD, NODE_BLOCKS), Some(Vec::new()))
    }
    /// Make the changes, one walk of the tree for each leaf they fall in.
    pub fn apply<S: NodeStore>(&self, store: &mut S, root: &mut BlockPtr) -> Result<(), Error> {
        Ok(btree::change_batch(store, root, self)?)
    }
}
impl btree::Batch for ReferenceChanges {
    fn len(&self) -> usize { self.0.len() }
    fn key(&self, i: usize) -> Key { self.0[i].0 }
    fn value(&self, i: usize) -> Option<&[u8]> { self.0[i].1.as_deref() }
}

/// Add `[start, start + length)` to disjoint runs keyed by start, merging it
/// with the run that ends at `start` and the run that begins at its end.
pub fn insert_run(runs: &mut OrderedMap<u64, u64>, start: u64, length: u64) -> Result<(), Error> {
    let mut first = start;
    let mut stop = end(start, length)?;
    // The merged run's room comes before its neighbours are removed.
    runs.reserve_inserts(1)?;
    if let Some((&s, &l)) = runs.range(..=start).next_back() {
        let e = end(s, l)?;
        if e > start {
            return Err(Error::Invalid);
        }
        if e == start {
            runs.remove(&s);
            first = s;
        }
    }
    if let Some((&s, &l)) = runs.range(start + 1..).next() {
        if s < stop {
            return Err(Error::Invalid);
        }
        if s == stop {
            runs.remove(&s);
            stop = end(s, l)?;
        }
    }
    runs.put(first, stop - first)?;
    Ok(())
}

fn free_record(key: Key, bytes: &[u8]) -> Result<(u64, u64), Error> {
    if key.object != FREE_OBJECT || key.item_type != format::FREE || bytes.len() != 8 {
        return Err(Error::Invalid);
    }
    let length = Free::decode(bytes)?.length;
    end(key.offset, length)?;
    Ok((key.offset, length))
}
fn pending_record(key: Key, bytes: &[u8]) -> Result<(u64, u64, u64), Error> {
    if key.object != PENDING_OBJECT || key.item_type != format::PENDING || bytes.len() != 16 {
        return Err(Error::Invalid);
    }
    let p = Pending::decode(bytes)?;
    end(key.offset, p.length)?;
    if p.released_generation == 0 {
        return Err(Error::Invalid);
    }
    Ok((key.offset, p.length, p.released_generation))
}

fn free_key(start: u64) -> Key {
    key(FREE_OBJECT, format::FREE, start)
}
fn pending_key(start: u64) -> Key {
    key(PENDING_OBJECT, format::PENDING, start)
}

/// Add unowned space and coalesce adjacent FREE items (design invariant A2).
pub fn add_free<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    start: u64,
    length: u64,
) -> Result<(), Error> {
    let mut start = start;
    let mut stop = end(start, length)?;
    let mut left = None;
    let mut right = None;
    // FREE is ordered by physical start and already coalesced. Only the
    // predecessor and successor can overlap or adjoin a returned range.
    btree::visit_range_reverse(store, *root, free_key(0), free_key(start), &mut |key, bytes| {
        let (addr, length) = free_record(key, bytes)?;
        let end = end(addr, length)?;
        if end > start { return Err(Error::Invalid); }
        if end == start { left = Some(addr); }
        Ok(false)
    })?;
    btree::visit_range(store, *root, free_key(start + 1), free_key(u64::MAX), &mut |key, bytes| {
        let (addr, length) = free_record(key, bytes)?;
        if addr < stop { return Err(Error::Invalid); }
        if addr == stop { right = Some((addr, end(addr, length)?)); }
        Ok(false)
    })?;
    if let Some(addr) = left {
        btree::delete(store, root, free_key(addr))?;
        start = addr;
    }
    if let Some((addr, end)) = right {
        btree::delete(store, root, free_key(addr))?;
        stop = end;
    }
    btree::insert(store, root, free_key(start), &Free { length: stop - start }.encode())?;
    Ok(())
}

/// Remove `[start, start + length)` from the one FREE item that contains it,
/// keeping the remainders on either side. The range was chosen from the
/// transaction's FreeIndex, which mirrors FREE item for item.
pub fn claim<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    start: u64,
    length: u64,
) -> Result<(), Error> {
    claim_all(store, root, &[(start, length)])
}

/// Claim allocations, in ascending order and disjoint, as `claim` claims
/// each: each must lie inside one FREE item. Adjacent allocations inside
/// the same item are one edit of it (DEV-319(3)).
pub fn claim_all<S: NodeStore, C: Borrow<(u64, u64)>>(
    store: &mut S,
    root: &mut BlockPtr,
    claims: impl IntoIterator<Item = C>,
) -> Result<(), Error> {
    let mut claims = claims.into_iter().map(|claim| *claim.borrow()).peekable();
    while let Some((start, length)) = claims.next() {
        preemption_point();
        let mut stop = end(start, length)?;
        let mut found = None;
        btree::visit_range_reverse(store, *root, free_key(0), free_key(start), &mut |key, bytes| {
            found = Some(free_record(key, bytes)?);
            Ok::<_, Error>(false)
        })?;
        let (addr, available) = found.ok_or(Error::Invalid)?;
        let item_end = end(addr, available)?;
        if item_end < stop {
            return Err(Error::Invalid);
        }
        while let Some(&(next, length)) = claims.peek() {
            let next_stop = end(next, length)?;
            if next < stop {
                return Err(Error::Invalid);
            }
            if next != stop || next_stop > item_end {
                break;
            }
            stop = next_stop;
            claims.next();
        }
        claim_range(store, root, start, stop, addr, item_end)?;
    }
    Ok(())
}

/// Take `[start, stop)` out of the FREE item `[addr, item_end)` holding it.
fn claim_range<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    start: u64,
    stop: u64,
    addr: u64,
    item_end: u64,
) -> Result<(), Error> {
    if addr < start {
        btree::insert(store, root, free_key(addr), &Free { length: start - addr }.encode())?;
    } else {
        btree::delete(store, root, free_key(addr))?;
    }
    if stop < item_end {
        btree::insert(store, root, free_key(stop), &Free { length: item_end - stop }.encode())?;
    }
    Ok(())
}

pub(super) fn index_memory<T>(run: impl FnOnce() -> T) -> T {
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    return super::checkpoint::persistent(run);
    #[cfg(not(any(test, target_os = "none", target_os = "breenix")))]
    run()
}

pub(super) fn index_credit_in_use() -> bool {
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    return super::checkpoint::using_credit();
    #[cfg(not(any(test, target_os = "none", target_os = "breenix")))]
    false
}

/// The worker owns the frozen index exclusively. Record inverse changes
/// before making another change, so preparation can return it to the seed
/// without copying either ordering of the installed index.
enum FreeUndo {
    Put(u64, u64),
    Take(u64),
}

/// The COW nodes that a range holds, and so what it counts for in FREE.
fn node_units(length: u64) -> u64 {
    length / NODE_BLOCKS
}

/// The FREE items of a space tree, by start and by length. Insertion coalesces
/// with the immediate neighbors only, exactly as `add_free` does on disk, and
/// removal splits one range as `claim` does, so the index and the FREE items
/// stay equal item for item. Both maps are reservable ordered maps
/// (DEV-88(1)): each change takes its room before it moves a range.
#[derive(Default)]
pub struct FreeIndex {
    by_start: OrderedMap<u64, u64>,
    by_length: OrderedSet<(u64, u64)>,
    blocks: u64,
    node_units: u64,
    undo: Option<Vec<FreeUndo>>,
}
impl FreeIndex {
    /// A copy, for a preparation that may restart (DEV-88(3)).
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self {
            by_start: self.by_start.try_clone()?,
            by_length: self.by_length.try_clone()?,
            blocks: self.blocks,
            node_units: self.node_units,
            undo: None,
        })
    }
    pub(super) fn journal(&mut self) {
        assert!(self.undo.replace(Vec::new()).is_none());
    }
    pub(super) fn commit_journal(&mut self) {
        if self.undo.take().is_some() {
            self.by_start.release_spare();
            self.by_length.release_spare();
        }
    }
    pub(super) fn rollback(&mut self) -> Result<(), Error> {
        let Some(undo) = self.undo.take() else { return Ok(()) };
        for change in undo.into_iter().rev() {
            match change {
                FreeUndo::Put(start, length) => {
                    self.reserve_ranges(1)?;
                    self.put(start, length)?;
                }
                FreeUndo::Take(start) => {
                    self.take(start).ok_or(Error::Invalid)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn range_count(&self) -> usize { self.by_start.len() }

    /// An isolated node consumes exactly one unit when taken from a run end.
    pub fn capacity(&self) -> (u64, u64) {
        (self.blocks, self.node_units)
    }
    /// Ranges a reservation still covers.
    pub fn reserved(&self) -> usize {
        self.by_start.reserved().min(self.by_length.reserved())
    }
    /// Room for `ranges` more ranges, taken before a change moves any.
    pub fn reserve_ranges(&mut self, ranges: usize) -> Result<(), Error> {
        if let Some(undo) = &mut self.undo {
            // At most one removal and two pieces, or two merges and one
            // replacement. Keep room for restoring removed keys as well.
            undo.try_reserve(ranges.checked_mul(3).ok_or(Error::Invalid)?)
                .map_err(|_| Error::from(NoMemory))?;
        }
        index_memory(|| {
            self.by_start.reserve_inserts(ranges)?;
            self.by_length.reserve_inserts(ranges)?;
            Ok::<_, NoMemory>(())
        })?;
        Ok(())
    }
    // Callers reserve first, so this cannot be refused.
    fn put(&mut self, start: u64, length: u64) -> Result<(), Error> {
        self.by_start.put(start, length)?;
        self.by_length.try_insert((length, start))?;
        self.blocks += length;
        self.node_units += node_units(length);
        if let Some(undo) = &mut self.undo { undo.push(FreeUndo::Take(start)); }
        Ok(())
    }
    fn take(&mut self, start: u64) -> Option<u64> {
        let length = self.by_start.remove(&start)?;
        self.by_length.remove(&(length, start));
        self.blocks -= length;
        self.node_units -= node_units(length);
        if let Some(undo) = &mut self.undo { undo.push(FreeUndo::Put(start, length)); }
        Some(length)
    }
    /// Append a FREE item read in key order at mount. Items must not overlap.
    fn push(&mut self, start: u64, length: u64) -> Result<(), Error> {
        end(start, length)?;
        if let Some((&s, &l)) = self.by_start.last_key_value() {
            if end(s, l)? > start {
                return Err(Error::Invalid);
            }
        }
        self.reserve_ranges(1)?;
        self.put(start, length)
    }
    /// Return unowned space (promotion), coalescing as `add_free` does.
    pub fn insert(&mut self, start: u64, length: u64) -> Result<(), Error> {
        let mut first = start;
        let mut stop = end(start, length)?;
        self.reserve_ranges(1)?;
        if let Some((&s, &l)) = self.by_start.range(..=start).next_back() {
            let e = end(s, l)?;
            if e > start {
                return Err(Error::Invalid);
            }
            if e == start {
                self.take(s);
                first = s;
            }
        }
        if let Some((&s, &l)) = self.by_start.range(start + 1..).next() {
            if s < stop {
                return Err(Error::Invalid);
            }
            if s == stop {
                self.take(s);
                stop = end(s, l)?;
            }
        }
        self.put(first, stop - first)
    }
    /// Remove an allocation from the one range that contains it.
    pub fn remove(&mut self, start: u64, length: u64) -> Result<(), Error> {
        let stop = end(start, length)?;
        let (&s, &l) = self.by_start.range(..=start).next_back().ok_or(Error::Invalid)?;
        let range_end = end(s, l)?;
        if range_end < stop {
            return Err(Error::Invalid);
        }
        // Both pieces' room comes before the range is taken.
        self.reserve_ranges(2)?;
        self.take(s);
        if s < start {
            self.put(s, start - s)?;
        }
        if stop < range_end {
            self.put(stop, range_end - stop)?;
        }
        Ok(())
    }
    /// Whether `count` successive allocations of `length` blocks can each be
    /// chosen from this index (DEV-79(3b)): each takes `length` from a range
    /// that holds at least that much.
    pub fn can_supply(&self, length: u64, count: u64) -> bool {
        if length == NODE_BLOCKS {
            return count <= self.node_units;
        }
        let mut supplied = 0u64;
        for &(range, _) in self.by_length.iter().rev() {
            preemption_point();
            if range < length { break; }
            supplied = supplied.saturating_add(range / length);
            if supplied >= count { return true; }
        }
        count == 0
    }
    /// Choose `length` blocks. With a goal, the run starting at the goal, else
    /// the nearest range after it that fits, else the nearest before it, each
    /// within GOAL_PROBE ranges. Otherwise the smallest range that fits, lowest
    /// address first. `short` falls back to the largest range.
    ///
    /// A goal inside a range would split it in two. It is taken only when
    /// both pieces left free can still hold a node: otherwise sparse writes
    /// could turn the node-sized ranges into smaller holes while most of the
    /// space is free, and settlement could not copy a node
    /// (tests/space.rs goal_inside_a_free_range_leaves_room_for_nodes).
    pub fn choose(&self, length: u64, goal: Option<u64>, short: bool) -> Option<(u64, u64)> {
        if length == 0 {
            return None;
        }
        if let Some(goal) = goal {
            if let Some((&s, &l)) = self.by_start.range(..=goal).next_back() {
                let room = s.checked_add(l).and_then(|e| e.checked_sub(goal));
                let node_sized = |piece: u64| piece == 0 || piece >= NODE_BLOCKS;
                if room.is_some_and(|room| room >= length
                    && (goal == s || (node_sized(goal - s) && node_sized(room - length))))
                {
                    return Some((goal, length));
                }
            }
            let after = self.by_start.range(goal.saturating_add(1)..).take(GOAL_PROBE)
                .find(|&(_, &l)| { preemption_point(); l >= length });
            if let Some((&s, _)) = after {
                return Some((s, length));
            }
            let before = self.by_start.range(..goal).rev().take(GOAL_PROBE)
                .find(|&(_, &l)| { preemption_point(); l >= length });
            if let Some((&s, &l)) = before {
                return Some((s + l - length, length));
            }
        }
        if let Some(&(_, s)) = self.by_length.range((length, 0)..).next() {
            return Some((s, length));
        }
        if short {
            let &(largest, _) = self.by_length.last()?;
            let &(l, s) = self.by_length.range((largest, 0)..).next()?;
            return Some((s, l));
        }
        None
    }
    /// Choose one node near `goal`, the end of the mount's last node: the free
    /// range starting at the goal; else the nearest range of at least
    /// NODE_CLUSTER blocks within GOAL_PROBE ranges after the goal, then
    /// before it; else the smallest such range; else the smallest range that
    /// fits. Each choice is a range's first node, so it uses exactly one node
    /// unit and leaves no new hole, and successive nodes fill one range, so a
    /// commit's copies are written together (DEV-264(3)).
    pub fn choose_node(&self, goal: u64) -> Option<(u64, u64)> {
        if self.by_start.get(&goal).is_some_and(|&l| l >= NODE_BLOCKS) {
            return Some((goal, NODE_BLOCKS));
        }
        let cluster = |&(_, &l): &(&u64, &u64)| { preemption_point(); l >= NODE_CLUSTER };
        let near = self.by_start.range(goal.saturating_add(1)..).take(GOAL_PROBE).find(cluster)
            .or_else(|| self.by_start.range(..goal).rev().take(GOAL_PROBE).find(cluster));
        if let Some((&s, _)) = near {
            return Some((s, NODE_BLOCKS));
        }
        if let Some(&(_, s)) = self.by_length.range((NODE_CLUSTER, 0)..).next() {
            return Some((s, NODE_BLOCKS));
        }
        self.choose(NODE_BLOCKS, None, false)
    }
    /// Choose one node so that the free node units fall by exactly one, both
    /// now and once every run of `pending` is FREE: the smallest range that
    /// has such a position, lowest address first. Taking a range's first
    /// node, as the best fit does, can cost a second unit when a release will
    /// join the range there (#3576): 4 blocks from the start of a free
    /// (48, 7) next to a pending (47, 1) leave no unit of the two that the
    /// joined run would hold. A range's possible positions are its two ends
    /// and the first and last ones that keep a joined run's node boundary.
    /// Without one among JOIN_PROBE ranges it is the best fit.
    pub fn choose_joining(&self, pending: &OrderedMap<u64, Pending>) -> Option<(u64, u64)> {
        for &(length, start) in self.by_length.range((NODE_BLOCKS, 0)..).take(JOIN_PROBE) {
            preemption_point();
            let (left, right) = self.joined(pending, start, start + length);
            let rest = length - NODE_BLOCKS;
            let to = |edge: u64| (NODE_BLOCKS - edge % NODE_BLOCKS) % NODE_BLOCKS;
            let offsets = [Some(0), Some(rest), Some(to(left)), rest.checked_sub(to(right))];
            for offset in offsets.into_iter().flatten().filter(|&offset| offset <= rest) {
                let units = |left: u64, right: u64| (left + offset) / NODE_BLOCKS + (rest - offset + right) / NODE_BLOCKS;
                if units(0, 0) + 1 == length / NODE_BLOCKS
                    && units(left, right) + 1 == (left + length + right) / NODE_BLOCKS
                {
                    return Some((start + offset, NODE_BLOCKS));
                }
            }
        }
        self.choose(NODE_BLOCKS, None, false)
    }
    /// The blocks that adjoin `[start, stop)` on its left and its right once
    /// `pending` is FREE too, through at most JOIN_STEPS runs on each side.
    fn joined(&self, pending: &OrderedMap<u64, Pending>, start: u64, stop: u64) -> (u64, u64) {
        let (mut low, mut high) = (start, stop);
        for _ in 0..JOIN_STEPS {
            let free = self.by_start.range(..low).next_back().map(|(&s, &l)| (s, l));
            let released = pending.range(..low).next_back().map(|(&s, p)| (s, p.length));
            let Some((s, _)) = [free, released].into_iter().flatten()
                .find(|&(s, l)| s.checked_add(l) == Some(low)) else { break };
            low = s;
        }
        for _ in 0..JOIN_STEPS {
            let Some(length) = self.by_start.get(&high).copied()
                .or_else(|| pending.get(&high).map(|p| p.length)) else { break };
            let Some(next) = high.checked_add(length) else { break };
            high = next;
        }
        (start - low, high - stop)
    }
    /// Select a data allocation that leaves the queued edits' blocks and
    /// complete node units intact. Prefer the normal placement, then try
    /// taking the same length from a run end before shortening the request.
    pub fn choose_preserving(
        &self,
        length: u64,
        goal: Option<u64>,
        short: bool,
        held: (u64, u64),
    ) -> Option<(u64, u64)> {
        let blocks = self.blocks.checked_sub(held.0)?;
        let units = self.node_units.checked_sub(held.1)?;
        if let Some((start, length)) = self.choose(length, goal, false) {
            let (&base, &run) = self.by_start.range(..=start).next_back()?;
            let before = start - base;
            let after = run - before - length;
            if length <= blocks && run / NODE_BLOCKS - before / NODE_BLOCKS - after / NODE_BLOCKS <= units {
                return Some((start, length));
            }
        }
        let mut best = None;
        for &(run, start) in self.by_length.iter().rev() {
            preemption_point();
            let fits = units.saturating_mul(NODE_BLOCKS).saturating_add(run % NODE_BLOCKS);
            let take = length.min(blocks).min(run).min(fits);
            if take == length && take != 0 {
                return Some((start, take));
            }
            if short && take != 0 && best.is_none_or(|(_, previous)| take > previous) {
                best = Some((start, take));
            }
        }
        best
    }
    /// The ranges in address order (host oracles).
    pub fn ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.by_start.iter().map(|(&s, &l)| (s, l))
    }
}

/// A chain of adjoining FREE and eligible PENDING runs: the node units that
/// releasing its `records` PENDING runs, from `first` on, adds to FREE.
#[derive(Clone, Copy, Default)]
struct Chain {
    gain: u64,
    records: usize,
    first: u64,
}

/// Fill `runs` with the PENDING runs released at or before `bound` whose
/// promotion adds the most node units to `free`, and return how many: whole
/// chains of adjoining runs, largest gain first. A chain longer than `runs`
/// is cut there, and a run that adds no unit is left out. The runs are in
/// address order. `item` is called for each run read.
pub fn best_releases<E>(
    free: &FreeIndex,
    pending: &OrderedMap<u64, Pending>,
    bound: u64,
    runs: &mut [(u64, Pending)],
    mut item: impl FnMut() -> Result<(), E>,
) -> Result<usize, E> {
    const KEPT: usize = 16;
    let mut best = [Chain::default(); KEPT];
    let mut kept = 0;
    let mut close = |chain: Chain, blocks: u64, units: u64| {
        let chain = Chain { gain: (blocks / NODE_BLOCKS).saturating_sub(units), ..chain };
        if chain.records == 0 || chain.gain == 0 { return; }
        // Address order breaks a tie, and chains arrive in it.
        let at = best[..kept].iter()
            .position(|other| (other.gain, chain.records) < (chain.gain, other.records))
            .unwrap_or(kept);
        if at == KEPT { return; }
        kept = (kept + 1).min(KEPT);
        best[at..kept].rotate_right(1);
        best[at] = chain;
    };
    let eligible = |p: &Pending| p.released_generation <= bound;
    let mut ranges = free.ranges().peekable();
    let mut released = pending.iter().filter(|(_, p)| eligible(p)).map(|(&s, p)| (s, p.length)).peekable();
    let (mut chain, mut blocks, mut units, mut stop) = (Chain::default(), 0, 0, 0);
    loop {
        let from_free = match (ranges.peek(), released.peek()) {
            (Some(range), Some(run)) => range.0 < run.0,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let Some((start, length)) = (if from_free { ranges.next() } else { released.next() }) else { break };
        preemption_point();
        item()?;
        if start != stop || (!from_free && chain.records == runs.len()) {
            close(chain, blocks, units);
            (chain, blocks, units) = (Chain::default(), 0, 0);
        }
        stop = start.saturating_add(length);
        blocks += length;
        if from_free {
            units += length / NODE_BLOCKS;
        } else {
            if chain.records == 0 { chain.first = start; }
            chain.records += 1;
        }
    }
    close(chain, blocks, units);
    let mut filled = 0;
    for chain in &best[..kept] {
        if chain.records > runs.len() - filled { continue; }
        let found = pending.range(chain.first..).filter(|(_, p)| eligible(p)).take(chain.records);
        for (&start, &run) in found {
            runs[filled] = (start, run);
            filled += 1;
        }
    }
    runs[..filled].sort_unstable_by_key(|&(start, _)| start);
    Ok(filled)
}

/// A fixed-size account of an installed generation's quarantine.
#[derive(Clone, Copy, Default)]
pub struct PendingSummary {
    blocks: u128,
    /// The nodes that these ranges hold, each by itself.
    units: u64,
    /// The ranges they are stored as.
    runs: u64,
    oldest: u64,
    newest: u64,
}
impl PendingSummary {
    /// At mount, reuse the records already read by recovery.
    pub fn from_items(items: &[(Key, Vec<u8>)]) -> Result<Self, Error> {
        let mut summary = Self::default();
        for (key, bytes) in items {
            preemption_point();
            if key.object != PENDING_OBJECT || key.item_type != format::PENDING {
                continue;
            }
            let (_, length, generation) = pending_record(*key, bytes)?;
            summary.include_run(length, generation);
        }
        Ok(summary)
    }
    fn include_run(&mut self, length: u64, generation: u64) {
        self.include(length, node_units(length), 1, generation);
    }
    fn include(&mut self, blocks: u64, units: u64, runs: u64, generation: u64) {
        self.blocks += u128::from(blocks);
        self.units += units;
        self.runs += runs;
        self.oldest = if self.oldest == 0 { generation } else { self.oldest.min(generation) };
        self.newest = self.newest.max(generation);
    }
    pub fn promotion_generation(self) -> Result<Option<u64>, Error> {
        if self.newest == 0 {
            return Ok(None);
        }
        self.newest.checked_add(2).map(Some).ok_or(Error::Invalid)
    }
    /// The blocks that come back to FREE by themselves, as two more commits
    /// end. While a reader pins a generation older than `bound` allows, some
    /// may not, and then none is promised.
    pub fn returning(self, bound: u64) -> u64 {
        if self.newest > bound { 0 } else { u64::try_from(self.blocks).unwrap_or(0) }
    }
    /// Those of them that come back as whole nodes. A promotion counts each range
    /// with the same function (`FreeIndex::put`), and one that joins another range
    /// holds as many nodes at least.
    pub fn returning_in_nodes(self, bound: u64) -> u64 {
        if self.newest > bound { 0 } else { NODE_BLOCKS * self.units }
    }
    /// The most blocks that those two commits take for their own copies of the SPACE
    /// tree, of `height` and `nodes` (design 2.8): each copies a path for each change,
    /// and all of its nodes at most. They give back as many, but not to FREE.
    /// A range takes up to four changes, and a commit makes four of its own.
    pub fn commits_take(self, height: u64, nodes: u64) -> u64 {
        let paths = self.runs.saturating_mul(4).saturating_add(8).saturating_mul(height + 1);
        paths.min(2 * (2 * nodes + height)).saturating_mul(4)
    }
    pub fn census(self) -> Option<(u64, u64)> {
        Some((u64::try_from(self.blocks).ok()?, self.oldest))
    }
}

/// Last publication needed to include the current PENDING ranges in FREE.
/// This observes the quarantine; promotion still goes through the transaction.
/// Admission snapshots this bound once, rather than chasing later releases.
#[cfg(test)]
pub fn pending_promotion_generation<S: NodeStore>(
    store: &S,
    root: BlockPtr,
) -> Result<Option<u64>, Error> {
    let mut summary = PendingSummary::default();
    btree::visit_range(store, root, pending_key(0), pending_key(u64::MAX), &mut |key, bytes| {
        preemption_point();
        let (_, length, generation) = pending_record(key, bytes)?;
        summary.include_run(length, generation);
        Ok::<_, Error>(true)
    })?;
    summary.promotion_generation()
}

/// Read FREE into an index and summarize PENDING, streaming, when a mount opens
/// its first transaction, retaining a fixed-size summary of PENDING.
pub fn open<S: NodeStore>(store: &S, root: BlockPtr) -> Result<(FreeIndex, Quarantine), Error> {
    let mut free = FreeIndex::default();
    let mut found = PendingSummary::default();
    btree::visit_range(store, root, free_key(0), pending_key(u64::MAX), &mut |key, bytes| {
        preemption_point();
        if key.object == FREE_OBJECT {
            let (start, length) = free_record(key, bytes)?;
            store.memory_work(256)?;
            free.push(start, length)?;
        } else {
            let (_, length, generation) = pending_record(key, bytes)?;
            found.include_run(length, generation);
        }
        Ok::<_, Error>(true)
    })?;
    let quarantine = Quarantine {
        released: OrderedMap::new(),
        found: (found.newest != 0).then_some(found),
    };
    Ok((free, quarantine))
}

/// One generation's stored PENDING runs and their total length.
#[derive(Default)]
pub struct Released {
    blocks: u64,
    /// The nodes that the runs hold (`node_units`).
    units: u64,
    runs: OrderedMap<u64, u64>,
}
impl Released {
    pub fn try_clone(&self) -> Result<Self, NoMemory> {
        Ok(Self { blocks: self.blocks, units: self.units, runs: self.runs.try_clone()? })
    }
    /// Write staged releases of `generation` as PENDING runs, each merged
    /// with the stored run it adjoins: at most two item edits per staged run.
    pub fn write<S: NodeStore>(
        &mut self,
        store: &mut S,
        root: &mut BlockPtr,
        generation: u64,
        staged: &mut OrderedMap<u64, u64>,
    ) -> Result<(), Error> {
        loop {
            // The merged run's room comes before the staged run leaves its map.
            index_memory(|| self.runs.reserve_inserts(1))?;
            let Some((start, length)) = staged.pop_first() else { break };
            preemption_point();
            let stop = end(start, length)?;
            let left = self.runs.range(..start).next_back().map(|(&s, &l)| (s, l));
            if let Some((s, l)) = left {
                if end(s, l)? > start {
                    return Err(Error::Invalid);
                }
            }
            if let Some((&s, _)) = self.runs.range(start..).next() {
                if s < stop {
                    return Err(Error::Invalid);
                }
            }
            let mut first = start;
            let mut last = stop;
            if let Some(right) = self.runs.remove(&stop) {
                if btree::delete(store, root, pending_key(stop))?.is_none() {
                    return Err(Error::Invalid);
                }
                last = end(stop, right)?;
                self.units -= node_units(right);
            }
            if let Some((s, l)) = left.filter(|&(s, l)| s + l == start) {
                self.runs.remove(&s);
                first = s;
                self.units -= node_units(l);
            }
            let run = Pending { length: last - first, released_generation: generation };
            btree::insert(store, root, pending_key(first), &run.encode())?;
            self.runs.put(first, last - first)?;
            self.units += node_units(last - first);
            self.blocks = self.blocks.checked_add(length).ok_or(Error::Invalid)?;
        }
        Ok(())
    }
}

/// PENDING as this mount wrote it, by released generation: each generation's
/// runs exactly as stored, coalesced. `found` summarizes PENDING that was on
/// disk when the mount opened; those records are not held in memory.
#[derive(Default)]
pub struct Quarantine {
    released: OrderedMap<u64, Released>,
    found: Option<PendingSummary>,
}
impl Quarantine {
    /// A copy, for a preparation that may restart (DEV-88(3)).
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self { released: self.released.try_clone_with(Released::try_clone)?, found: self.found })
    }
    pub fn summary(&self) -> PendingSummary {
        let mut summary = self.found.unwrap_or_default();
        for (&generation, released) in &self.released {
            summary.include(released.blocks, released.units, released.runs.len() as u64, generation);
        }
        summary
    }
    /// Stored PENDING runs written by this mount, as (start, length, released).
    pub fn runs(&self) -> impl Iterator<Item = (u64, u64, u64)> + '_ {
        self.released.iter().flat_map(|(&g, r)| r.runs.iter().map(move |(&s, &l)| (s, l, g)))
    }
    /// Make the PENDING released at or before `generation - 2` allocatable:
    /// add it to `free` now and return the SPACE edits for settlement.
    /// `base` is the transaction's starting space tree; found records are
    /// streamed from it, and the ones not yet eligible are summarized.
    /// `bound` is the device's oldest pinned generation (design E2 7.1): a
    /// block released by commit R is reachable from R-1 and older, so only
    /// releases at or before the oldest pin are promoted. `u64::MAX` means no
    /// reader holds a pin.
    pub fn promote<S: NodeStore>(
        &mut self,
        base: &S,
        root: BlockPtr,
        generation: u64,
        free: &mut FreeIndex,
        bound: u64,
    ) -> Result<Promotion, Error> {
        let mut promotion = Promotion::default();
        let Some(limit) = generation.checked_sub(2).map(|limit| limit.min(bound)) else {
            return Ok(promotion);
        };
        // Count the ranges this promotion adds to `free`, then move them into
        // a copy of `free` that replaces it only once both scans of the found
        // records have finished. A refusal, including a read refused in the
        // second scan, leaves the quarantine and the FREE index as they were
        // (DEV-88(1), review C5). The copy takes again the room earlier
        // callers reserved in `free`, so the swap keeps their reservations.
        let found_limit = self.found.filter(|found| found.oldest <= limit)
            .map(|found| limit.min(found.newest));
        let mut ranges = self.released.range(..=limit)
            .map(|(_, released)| released.runs.len()).sum::<usize>();
        if let Some(found_limit) = found_limit {
            btree::visit_range(base, root, pending_key(0), pending_key(u64::MAX), &mut |key, bytes| {
                preemption_point();
                let (_, _, released) = pending_record(key, bytes)?;
                ranges += usize::from(released <= found_limit);
                Ok::<_, Error>(true)
            })?;
        }
        let mut staged = free.try_clone()?;
        staged.reserve_ranges(ranges.checked_add(free.reserved()).ok_or(Error::Invalid)?)?;
        for (_, released) in self.released.range(..=limit) {
            for (&start, &length) in &released.runs {
                preemption_point();
                staged.insert(start, length)?;
            }
        }
        let mut found_after = self.found;
        if let (Some(found), Some(found_limit)) = (self.found, found_limit) {
            // Records this mount wrote are newer than the found ones (mount generation).
            let mut waiting = PendingSummary::default();
            btree::visit_range(base, root, pending_key(0), pending_key(u64::MAX), &mut |key, bytes| {
                preemption_point();
                let (start, length, released) = pending_record(key, bytes)?;
                if released <= found_limit {
                    staged.insert(start, length)?;
                } else if released <= found.newest {
                    waiting.include_run(length, released);
                }
                Ok::<_, Error>(true)
            })?;
            promotion.found_limit = Some(found_limit);
            found_after = (waiting.newest != 0).then_some(waiting);
        }
        // The eligible generations' runs move to the promotion whole: a
        // copy would be one buffer in proportion to the runs. split_off
        // takes its room first, so a refusal here also leaves both as they were.
        let later = self.released.split_off(&limit.saturating_add(1))?;
        promotion.released = core::mem::replace(&mut self.released, later);
        *free = staged;
        self.found = found_after;
        Ok(promotion)
    }
    pub(super) fn finish_journal(&mut self, generation: u64) {
        if let Some(released) = self.released.get_mut(&generation) {
            released.runs.release_spare();
        }
        self.released.release_spare();
    }

    pub(super) fn discard_generation(&mut self, generation: u64) {
        self.released.remove(&generation);
    }

    /// Detach one generation's runs while the transaction writes to them.
    /// The room to put them back is taken first.
    pub fn take_generation(&mut self, generation: u64) -> Result<Released, Error> {
        index_memory(|| self.released.reserve_inserts(1))?;
        Ok(self.released.remove(&generation).unwrap_or_default())
    }
    /// Put back what `take_generation` detached, into the room it took.
    pub fn put_generation(&mut self, generation: u64, released: Released) -> Result<(), Error> {
        if !released.runs.is_empty() {
            self.released.put(generation, released)?;
        }
        Ok(())
    }
}

/// SPACE edits of one transaction's promotion: known runs to move from
/// PENDING to FREE, and the bound up to which found records are promoted.
#[derive(Default)]
pub struct Promotion {
    released: OrderedMap<u64, Released>,
    found_limit: Option<u64>,
}
impl Promotion {
    /// A copy, for a preparation that may restart (DEV-88(3)).
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self { released: self.released.try_clone_with(Released::try_clone)?, found_limit: self.found_limit })
    }
    pub fn is_empty(&self) -> bool {
        self.released.is_empty() && self.found_limit.is_none()
    }
    /// Apply to the transaction's space tree. Found records are visited in
    /// batches of PROMOTE_BATCH, so the heap holds a bounded number of them.
    pub fn apply<S: NodeStore>(self, store: &mut S, root: &mut BlockPtr) -> Result<(), Error> {
        let mut generations = self.released;
        let mut runs = OrderedMap::new();
        loop {
            let Some((start, length)) = runs.pop_first() else {
                match generations.pop_first() {
                    Some((_, released)) => { runs = released.runs; continue; }
                    None => break,
                }
            };
            preemption_point();
            let old = btree::delete(store, root, pending_key(start))?.ok_or(Error::Invalid)?;
            if pending_record(pending_key(start), &old)?.1 != length {
                return Err(Error::Invalid);
            }
            add_free(store, root, start, length)?;
        }
        let Some(limit) = self.found_limit else {
            return Ok(());
        };
        let mut cursor = 0;
        loop {
            let mut batch = Vec::new();
            batch.try_reserve_exact(PROMOTE_BATCH)
                .map_err(|_| Error::Tree(btree::Error::allocation(cursor)))?;
            btree::visit_range(store, *root, pending_key(cursor), pending_key(u64::MAX), &mut |key, bytes| {
                preemption_point();
                let (start, length, released) = pending_record(key, bytes)?;
                if released <= limit {
                    batch.push((start, length));
                }
                Ok::<_, Error>(batch.len() < PROMOTE_BATCH)
            })?;
            let Some(&(last, _)) = batch.last() else {
                return Ok(());
            };
            for (start, length) in batch {
                preemption_point();
                btree::delete(store, root, pending_key(start))?;
                add_free(store, root, start, length)?;
            }
            cursor = last.checked_add(1).ok_or(Error::Invalid)?;
        }
    }
}

/// Apply exactly the selected PENDING records to SPACE. The service keeps
/// these runs out of its allocation index until the final head has settled.
pub(super) fn promote_selected<S: NodeStore>(
    store: &mut S, root: &mut BlockPtr, start: u64, pending: Pending,
) -> Result<(), Error> {
    let old = btree::delete(store, root, pending_key(start))?.ok_or(Error::Invalid)?;
    if Pending::decode(&old)? != pending { return Err(Error::Invalid); }
    add_free(store, root, start, pending.length)
}

/// The recovery census keeps only DEAD addresses while streaming REF keys.
pub(super) fn stream_dead<S: NodeStore>(store: &S, root: BlockPtr) -> Result<OrderedSet<u64>, Error> {
    let mut dead = OrderedSet::new();
    btree::visit_range(store, root, key(0, 0, 0),
        key(0xffff_ffff_ffff_ff0f, u8::MAX, u64::MAX), &mut |k, value| {
            preemption_point();
            if k.item_type == format::DEAD {
                if k.offset != 4 || !value.is_empty() { return Err(Error::Invalid); }
                store.memory_work(128)?;
                dead.try_insert(k.object)?;
            }
            Ok::<_, Error>(true)
        })?;
    Ok(dead)
}

/// Collect the DEAD address index once when opening a mount. REF and DEAD keys
/// are interleaved by address; stop before ROOT/FREE/PENDING's object ranges.
pub fn dead_nodes<S: NodeStore>(store: &S, root: BlockPtr) -> Result<OrderedSet<u64>, Error> {
    let mut dead = OrderedSet::new();
    for (k, value) in btree::range(
        store,
        root,
        key(0, 0, 0),
        key(0xffff_ffff_ffff_ff0f, u8::MAX, u64::MAX),
    )? {
        preemption_point();
        if k.item_type == format::DEAD {
            if k.offset != 4 || !value.is_empty() {
                return Err(Error::Invalid);
            }
            dead.try_insert(k.object)?;
        }
    }
    Ok(dead)
}

/// Retire a DEAD node after its outgoing references have been released. The
/// caller's transaction makes both changes atomic and quarantines the node's
/// four blocks; reuse still waits for G+2.
pub fn reap<S: NodeStore>(
    store: &mut S,
    root: &mut BlockPtr,
    addr: u64,
) -> Result<(), Error> {
    let dead = key(addr, format::DEAD, 4);
    if btree::search(store, *root, dead)?.as_deref() != Some(&[]) {
        return Err(Error::Invalid);
    }
    btree::delete(store, root, dead)?;
    Ok(())
}
