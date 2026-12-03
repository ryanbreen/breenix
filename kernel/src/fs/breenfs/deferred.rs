//! Disk-credit custody for the deferred namespace edit queue.
//!
//! The mount supplies installed capacity while holding admission exclusion.
//! Queued and sealed grants remain charged until install replaces that
//! capacity. A refused private attempt borrows a sealed batch and cannot
//! retire it or change its grant.

use super::{
    btree,
    format::{BLOCK_SIZE, NODE_SIZE},
    space::{Error, FreeIndex},
};
use alloc::collections::VecDeque;

const NODE_BLOCKS: u64 = (NODE_SIZE / BLOCK_SIZE) as u64;

/// Worst-case logical edit costs before pricing the batch's SPACE closure.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EditCredit {
    fs_nodes: u64,
    space_changes: u64,
    inode_ids: u64,
}

impl EditCredit {
    const fn new(points: u64, cuts: u64, inode_ids: u64) -> Self {
        let fs_nodes = 40 * points + 16 * cuts;
        Self {
            fs_nodes,
            // Full shared-copy allowance, plus the ROOT update.
            space_changes: 3
                * ((2 + btree::MAX_REFERENCES) * fs_nodes + 32 * points + 7056 * cuts + 1),
            inode_ids,
        }
    }

    pub const CREATE: Self = Self::new(4, 0, 1);
    pub const UNLINK: Self = Self::new(7, 1, 0);
    pub const MKDIR: Self = Self::new(4, 0, 1);
    pub const RMDIR: Self = Self::new(3, 1, 0);
    pub const RENAME: Self = Self::new(14, 1, 0);
    pub const LINK: Self = Self::new(4, 0, 0);
    pub const SYMLINK: Self = Self::new(5, 0, 1);
    pub const SETATTR: Self = Self::new(1, 0, 0);

    pub(super) fn fs_nodes(self) -> u64 {
        self.fs_nodes
    }

    pub(super) fn space_changes(self) -> u64 {
        self.space_changes
    }

    fn plus(self, other: Self) -> Option<Self> {
        Some(Self {
            fs_nodes: self.fs_nodes.checked_add(other.fs_nodes)?,
            space_changes: self.space_changes.checked_add(other.space_changes)?,
            inode_ids: self.inode_ids.checked_add(other.inode_ids)?,
        })
    }
}

/// A worker-certified bound covering the complete SPACE allocation stream,
/// including private nodes that become unreachable before install.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpaceBound {
    max_nodes: u64,
    level: u8,
    changes: u64,
    singleton: bool,
}

impl SpaceBound {
    /// Use only when the worker proved both closure bounds for this envelope.
    /// The installed node census by itself does not supply such a proof.
    pub fn certified(max_nodes: u64, level: u8, changes: u64) -> Option<Self> {
        (max_nodes > 0 && level < 8 && changes > 0).then_some(Self {
            max_nodes,
            level,
            changes,
            singleton: false,
        })
    }

    pub(super) fn singleton_namespace() -> Self {
        Self {
            max_nodes: 1,
            level: 0,
            changes: EditCredit::CREATE.space_changes(),
            singleton: true,
        }
    }

    pub fn fits(self, credit: EditCredit, capacity: Capacity) -> bool {
        self.price(credit).is_some_and(|demand| capacity.covers(demand))
    }
    pub(super) fn price(self, credit: EditCredit) -> Option<Capacity> {
        if credit.space_changes > self.changes
            || (self.singleton && credit != EditCredit::CREATE && credit != EditCredit::LINK
                && credit != EditCredit::SETATTR)
        {
            return None;
        }
        let level = u128::from(self.level);
        let paths = u128::from(credit.space_changes) * (level + 1);
        let closure = 2 * u128::from(self.max_nodes) + level;
        let nodes = u64::try_from(u128::from(credit.fs_nodes) + paths.min(closure)).ok()?;
        Some(Capacity {
            blocks: nodes.checked_mul(NODE_BLOCKS)?,
            units: nodes,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Capacity {
    pub blocks: u64,
    pub units: u64,
}

impl Capacity {
    /// Use the installed FREE index, before any private allocation or
    /// promotion for the next generation. Protect the disk global reserve.
    pub fn installed(free: &FreeIndex, reserve_blocks: u64) -> Self {
        let (blocks, units) = free.capacity();
        Self {
            blocks: blocks.saturating_sub(reserve_blocks),
            units: units.saturating_sub(reserve_blocks.div_ceil(NODE_BLOCKS)),
        }
    }

    pub fn after_legacy(self, charged: u64) -> Self {
        self.less(Self { blocks: charged, units: charged.div_ceil(NODE_BLOCKS) })
    }

    fn less(self, held: Self) -> Self {
        Self {
            blocks: self.blocks.saturating_sub(held.blocks),
            units: self.units.saturating_sub(held.units),
        }
    }

    fn covers(self, demand: Self) -> bool {
        self.blocks >= demand.blocks && self.units >= demand.units
    }
}

struct Batch<T> {
    records: VecDeque<T>,
    credit: EditCredit,
    charged: Capacity,
    space: Option<SpaceBound>,
}

impl<T> Batch<T> {
    fn with_slots(slots: usize) -> Result<Self, Error> {
        let mut records = VecDeque::new();
        records
            .try_reserve_exact(slots)
            .map_err(|_| btree::Error::allocation(0))?;
        Ok(Self {
            records,
            credit: EditCredit::default(),
            charged: Capacity::default(),
            space: None,
        })
    }
}

/// One open suffix and at most one sealed prefix. Both lists have reserved
/// record slots before use, so append and seal need no heap allocation.
pub struct EditQueue<T> {
    open: Batch<T>,
    sealed: Batch<T>,
    slots: usize,
    exact_pending: bool,
}

/// The result of testing an edit's credits under admission exclusion.
pub enum Admission<T> {
    Queued,
    /// This caller owns the exact gate. It must drain the queue outside
    /// exclusion and keep the gate closed through the foreground edit.
    DrainThenExact(T),
    /// Another exact caller owns the gate. Retry admission after it opens.
    Wait(T),
}

impl<T> EditQueue<T> {
    pub fn with_slots(slots: usize) -> Result<Self, Error> {
        Ok(Self {
            open: Batch::with_slots(slots)?,
            sealed: Batch::with_slots(slots)?,
            slots,
            exact_pending: false,
        })
    }

    /// Return custody with the record on pressure or when a shape is
    /// uncertified. The caller must drain under an admission barrier before
    /// entering the exact legacy path.
    pub fn append(
        &mut self,
        record: T,
        credit: EditCredit,
        capacity: Capacity,
        space: Option<SpaceBound>,
        inode_tickets: u64,
    ) -> Result<(), T> {
        let Some((combined, demand)) = self.grant(credit, capacity, space, inode_tickets) else {
            return Err(record);
        };
        self.open.charged = demand;
        self.open.credit = combined;
        self.open.space = space;
        self.open.records.push_back(record);
        Ok(())
    }

    pub fn can_append(
        &self,
        credit: EditCredit,
        capacity: Capacity,
        space: Option<SpaceBound>,
        inode_tickets: u64,
    ) -> bool {
        self.grant(credit, capacity, space, inode_tickets).is_some()
    }

    fn grant(
        &self,
        credit: EditCredit,
        capacity: Capacity,
        space: Option<SpaceBound>,
        inode_tickets: u64,
    ) -> Option<(EditCredit, Capacity)> {
        let combined = self.open.credit.plus(credit)?;
        if self.open.space.is_some() && self.open.space != space {
            return None;
        }
        let demand = space?.price(combined)?;
        if self.exact_pending
            || self.open.records.len() == self.slots
            || !capacity.less(self.sealed.charged).covers(demand)
            || combined.inode_ids > inode_tickets
        {
            return None;
        }
        Some((combined, demand))
    }

    /// Close admission in the same critical section as a refused append.
    /// No new suffix can overtake the exact caller after that refusal.
    pub fn admit_or_drain(
        &mut self,
        record: T,
        credit: EditCredit,
        capacity: Capacity,
        space: Option<SpaceBound>,
        inode_tickets: u64,
    ) -> Admission<T> {
        match self.append(record, credit, capacity, space, inode_tickets) {
            Ok(()) => Admission::Queued,
            Err(record) if self.begin_exact() => Admission::DrainThenExact(record),
            Err(record) => Admission::Wait(record),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.open.records.is_empty() && self.sealed.records.is_empty()
    }

    pub fn charged_blocks(&self) -> u64 {
        self.sealed.charged.blocks + self.open.charged.blocks
    }

    pub fn open(&self) -> impl ExactSizeIterator<Item = &T> {
        self.open.records.iter()
    }

    pub fn open_for_update(&mut self) -> Option<&mut T> {
        if self.exact_pending { return None; }
        self.open.records.front_mut()
    }

    pub fn seal(&mut self) -> bool {
        if !self.sealed.records.is_empty() || self.open.records.is_empty() {
            return false;
        }
        core::mem::swap(&mut self.open, &mut self.sealed);
        true
    }

    /// Close admission before the caller drops exclusion to request a
    /// worker drain. Other exact callers wait for the current owner's turn.
    pub fn begin_exact(&mut self) -> bool {
        if self.exact_pending {
            return false;
        }
        self.exact_pending = true;
        true
    }

    /// The exact caller can proceed only after the commit worker retired
    /// both batches. The admission gate stays closed through the legacy call.
    pub fn exact_ready(&self) -> bool {
        self.exact_pending && self.open.records.is_empty() && self.sealed.records.is_empty()
    }

    pub fn end_exact(&mut self) {
        assert!(self.exact_ready());
        self.exact_pending = false;
    }

    /// The exact caller left before reaching the foreground mutation, for
    /// example because its wait was interrupted. The sealed worker still
    /// owns its full prefix and its credits.
    pub fn cancel_exact(&mut self) {
        assert!(self.exact_pending);
        self.exact_pending = false;
    }

    /// Borrowing the prefix allows an attempt to restart without returning
    /// or re-reserving its credits, or consuming the logical edits.
    pub fn sealed(&self) -> impl ExactSizeIterator<Item = &T> {
        self.sealed.records.iter()
    }

    /// Capacity for a competing allocator after accounting for both batches.
    pub fn uncharged(&self, capacity: Capacity) -> Capacity {
        capacity.less(self.sealed.charged).less(self.open.charged)
    }

    /// Drop a successfully installed prefix and its charge together, while
    /// the caller replaces the installed counters under admission exclusion.
    /// The worker supplies an empty preallocated list and reclaims the
    /// retired list's contents after releasing the lock.
    pub fn retire(&mut self, spare: &mut VecDeque<T>) {
        assert!(spare.is_empty() && spare.capacity() >= self.slots);
        self.sealed.credit = EditCredit::default();
        self.sealed.charged = Capacity::default();
        self.sealed.space = None;
        core::mem::swap(&mut self.sealed.records, spare);
    }
}
