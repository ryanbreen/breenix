//! Pure block reservation accounting from design section 2.8.
//!
//! The mount supplies its current free-block count under its write lock. Grants
//! are settled to the work still owed after an operation, returning unused
//! capacity immediately. The retained part stays outstanding until durable or
//! discarded. Admission changes no trees and performs no allocation or I/O;
//! callers must reserve before mutation and retain the debt through publication.
use super::space::Error;

/// Host-only captures of refusals and allocation grants (E24 ledger 403/408, #3047).
#[cfg(test)]
pub mod observation {
    extern crate std;

    std::thread_local! {
        static REFUSAL: core::cell::Cell<Option<[u64; 5]>> = const { core::cell::Cell::new(None) };
        static WRITE_GRANT: core::cell::Cell<Option<[u64; 5]>> = const { core::cell::Cell::new(None) };
    }

    pub fn take() -> Option<[u64; 5]> {
        REFUSAL.with(|cell| cell.take())
    }

    pub(super) fn record(values: [u64; 5]) {
        REFUSAL.with(|cell| cell.set(Some(values)));
    }

    pub fn take_write_grant() -> Option<[u64; 5]> {
        WRITE_GRANT.with(|cell| cell.take())
    }

    pub(super) fn record_write_grant(values: [u64; 5]) {
        WRITE_GRANT.with(|cell| cell.set(Some(values)));
    }
}

/// Operation costs in blocks and nodes, before charging four blocks per node.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Estimate {
    pub data_blocks: u64,
    /// Distinct FS-path nodes not already copied in the transaction.
    pub uncopied_fs_nodes: u64,
    /// Levels on the affected FS paths, allowing one split at each level.
    pub fs_levels: u64,
    /// Space-item changes, including three per allocated node or extent.
    pub space_changes: u64,
    /// Space root's level (a leaf has height 0).
    pub space_height: u64,
    pub space_nodes: u64,
}

impl Estimate {
    pub fn blocks(self) -> Result<u64, Error> {
        // Wide intermediates retain the smaller bound even when the other
        // branch of min(changes * (height + 1), 2 * nodes + height) exceeds u64.
        let height = u128::from(self.space_height);
        let space_paths = u128::from(self.space_changes) * (height + 1);
        let space_tree = 2 * u128::from(self.space_nodes) + height;
        let fs_nodes = u128::from(self.uncopied_fs_nodes) + u128::from(self.fs_levels);
        let blocks = u128::from(self.data_blocks) + 4 * fs_nodes + 4 * space_paths.min(space_tree);
        u64::try_from(blocks).map_err(|_| Error::ENOSPC)
    }
}

/// Only operations that free space may consume the global reserve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Allocate,
    Unlink,
    Rmdir,
    /// Shrinking a file; an extension uses Allocate.
    Truncate,
    RemoveXattr,
    DeleteSnapshot,
}

/// Gross FREE blocks and allocatable four-block node units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stock {
    pub blocks: u64,
    pub units: u64,
}

impl Stock {
    pub(super) fn covers(self, required: Self) -> bool {
        self.blocks >= required.blocks && self.units >= required.units
    }
}

/// Installed FREE with competing claims charged once and the deletion floor
/// priced from this cut's settled SPACE and route dependencies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PricedCut {
    pub generation: u64,
    pub free: Stock,
    pub deletion_floor: Stock,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepKind {
    Ordinary,
    /// The verified suffix from this step restores the floor.
    Rebuild,
    /// A funded prefix of the protected deletion, with a certified suffix
    /// through the productive promotion and the remaining roots' floor.
    DeletionRoute(u64),
}

/// The counter check for a privately prepared step, including the combined
/// successor when maintenance shares a publication with ordinary work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettledStep {
    pub before: PricedCut,
    pub after: PricedCut,
    /// Actual allocation demand funded from starting FREE before credit.
    pub peak: Stock,
    pub kind: StepKind,
    /// The durable ROOT ID whose deletion suffix owns the held stock.
    pub deletion_in_progress: Option<u64>,
}

impl SettledStep {
    /// Check before publishing or exposing the candidate. A refusal leaves
    /// the installed cut and queued work available for the next attempt.
    pub fn check(self) -> Result<(), Error> {
        if !self.before.free.covers(self.peak) {
            return Err(Error::ENOSPC);
        }
        let allowed = match self.kind {
            StepKind::DeletionRoute(id) => self.deletion_in_progress.is_none_or(|owner| owner == id),
            _ if self.before.free.covers(self.before.deletion_floor) => {
                self.after.free.covers(self.after.deletion_floor)
            }
            StepKind::Rebuild => {
                self.deletion_in_progress.is_none()
                    && self.after.free.covers(self.before.free)
                    && self.before.deletion_floor.covers(self.after.deletion_floor)
            }
            StepKind::Ordinary => false,
        };
        if allowed { Ok(()) } else { Err(Error::ENOSPC) }
    }
}

/// A grant is consumed by release on its issuing ledger. It is intentionally
/// neither Copy nor Clone, so one grant cannot be returned twice.
#[derive(Debug)]
#[must_use = "retain the grant until its transaction is durable or discarded"]
pub struct Grant {
    blocks: u64,
    settled: bool,
}

impl Grant {
    pub fn blocks(&self) -> u64 {
        self.blocks
    }
}

/// A mount's reservations; synchronization belongs to the mount write lock.
pub struct Ledger {
    global_reserve: u64,
    outstanding: u64,
    // Outstanding blocks of grants whose generation is already installed:
    // its allocations have left free_blocks, so admission charges them no
    // longer. Each is still released one at a time (E24 coordinator 601(4)).
    retired: u64,
    settled_candidate: bool,
}

impl Ledger {
    /// Use the filesystem's global_reserve from its superblock (design 2.8).
    pub fn new(global_reserve: u64) -> Self {
        Self {
            global_reserve,
            outstanding: 0,
            retired: 0,
            settled_candidate: false,
        }
    }

    pub fn outstanding(&self) -> u64 {
        self.outstanding
    }

    // What admission charges: grants whose blocks free_blocks still counts.
    pub(super) fn charged(&self) -> u64 {
        self.outstanding - self.retired
    }

    /// Unprivileged availability for f_bavail, in filesystem blocks.
    pub fn available(&self, free_blocks: u64) -> u64 {
        free_blocks
            .saturating_sub(self.global_reserve)
            .saturating_sub(self.charged())
    }

    /// The installed free count already excludes what `blocks` of
    /// outstanding grants funded (x11c M3). Call with that install.
    pub fn retire(&mut self, blocks: u64) {
        self.retired = self.retired.checked_add(blocks)
            .filter(|&retired| retired <= self.outstanding)
            .expect("retired more than the outstanding grants");
    }

    /// Release a grant whose blocks `retire` already covered.
    pub fn release_retired(&mut self, grant: Grant) {
        self.retired = self.retired.checked_sub(grant.blocks)
            .expect("released more than the retired grants");
        self.release(grant);
    }

    /// Charge a precomputed estimate before the operation changes anything.
    /// free_blocks must include blocks backing outstanding grants: callers
    /// must not subtract the same granted blocks a second time here.
    pub fn reserve(
        &mut self,
        free_blocks: u64,
        blocks: u64,
        operation: Operation,
    ) -> Result<Grant, Error> {
        #[cfg(test)]
        super::btree::measurement::mutation(0, 1);
        let available = match operation {
            Operation::Allocate => self.available(free_blocks),
            Operation::Unlink
            | Operation::Rmdir
            | Operation::Truncate
            | Operation::RemoveXattr
            | Operation::DeleteSnapshot => free_blocks.saturating_sub(self.charged()),
        };
        if blocks > available {
            #[cfg(test)]
            observation::record([
                free_blocks,
                self.global_reserve,
                self.outstanding,
                blocks,
                self.available(free_blocks),
            ]);
            return Err(Error::ENOSPC);
        }
        let outstanding = self.outstanding.checked_add(blocks).ok_or(Error::ENOSPC)?;
        #[cfg(test)]
        if operation == Operation::Allocate {
            observation::record_write_grant([
                free_blocks, self.global_reserve, outstanding, blocks, available,
            ]);
        }
        #[cfg(test)]
        super::btree::measurement::mutation(1, blocks);
        self.outstanding = outstanding;
        Ok(Grant { blocks, settled: false })
    }

    /// Admission of a privately settled candidate through the gross ledger.
    /// `free_blocks` is the raw ledger input, as in `reserve`. The step's
    /// starting stock must match the installed cut after competing claims.
    /// The caller supplies the installed generation and current FREE count
    /// under the mount write lock, and holds the grant through install or
    /// abandonment. Equal stock after a fence does not renew an old receipt.
    pub fn reserve_settled(
        &mut self,
        installed_generation: u64,
        free_blocks: u64,
        blocks: u64,
        operation: Operation,
        step: SettledStep,
    ) -> Result<Grant, Error> {
        if self.settled_candidate
            || step.before.generation != installed_generation
            || free_blocks.checked_sub(self.charged()) != Some(step.before.free.blocks)
        {
            return Err(Error::ENOSPC);
        }
        step.check()?;
        let mut grant = self.reserve(free_blocks, blocks, operation)?;
        grant.settled = true;
        self.settled_candidate = true;
        Ok(grant)
    }

    /// Keep only the operation's remaining transaction debt. Admission already
    /// funded this amount; settlement cannot enlarge a grant.
    pub fn settle(&mut self, grant: &mut Grant, blocks: u64) -> Result<(), Error> {
        let unused = grant.blocks.checked_sub(blocks).ok_or(Error::ENOSPC)?;
        self.outstanding = self.outstanding.checked_sub(unused)
            .expect("reservation settled on the wrong ledger");
        #[cfg(test)]
        {
            super::btree::measurement::mutation(2, blocks);
            super::btree::measurement::mutation(3, unused);
        }
        grant.blocks = blocks;
        Ok(())
    }

    /// Return the exact grant after a durable commit or a discarded transaction.
    /// The grant must come from this ledger; release changes no free-block count.
    pub fn release(&mut self, grant: Grant) {
        if grant.settled {
            assert!(core::mem::replace(&mut self.settled_candidate, false));
        }
        #[cfg(test)]
        super::btree::measurement::mutation(3, grant.blocks);
        self.outstanding = self
            .outstanding
            .checked_sub(grant.blocks)
            .expect("reservation released to the wrong ledger");
    }
}
