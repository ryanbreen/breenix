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

/// What an operation does to the free space, and so how far down it may go
/// (design 2.8). New data and new names stop at the room kept back, K. A
/// change that takes no more than it gives back may use half of it. What
/// makes room may use the rest, down to the floor recovery needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Allocate,
    /// A change that gives back, once it is durable, the blocks it takes: a
    /// write over blocks the file already holds alone, new attributes, or a
    /// rename.
    InPlace,
    /// Snapshot, writable clone or empty ROOT creation: main's ordinary
    /// gate, plus the hold on a volume holding one ROOT (DEV-250(4)).
    CreateRoot,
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

/// The D10-1R recovery space contract of a volume holding exactly one ROOT
/// (DEV-240(2)). Its floor is recovery's own need; there is no deletion route.
///
/// Four thresholds, each with one owner (DEV-257(1)): ordinary allocation
/// stops at the hold H (`Ledger::single_root_hold`), a change in place at
/// H/2, releases at R (`single_root_floor`), and the cleanup service at R0
/// (`single_root_service_floor`), with R0 <= R <= H/2.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SingleRoot {
    /// FREE of the open transaction, after its own private allocations.
    pub live: Stock,
    /// The floor this admission keeps: R, recovery's first COW edit plus one
    /// bounded cleanup step, for ordinary and release admission; R0 for a
    /// cleanup-service step.
    pub floor: Stock,
}

/// Items one bounded cleanup step releases (DEV-226): 16 extent or xattr
/// items of one inode (recovery_service's SLICE and the writer's TRIM_BATCH).
const CLEANUP_ITEMS: u64 = 16;

/// Leaf paths one bounded cleanup step edits: its 16 items, or the INODE,
/// INLINE and TRIM items and the ORPHAN record when it finalizes.
const CLEANUP_PATHS: u64 = CLEANUP_ITEMS + 4;

/// The nodes one transaction can copy on a tree of `height`, when `paths`
/// change paths reach each level below the root: a level holds at most
/// 441^(height - level) nodes, and a transaction copies each node once.
fn level_copies(height: u64, paths: u64) -> Result<u64, Error> {
    let fanout = super::btree::MAX_INTERNAL as u64;
    let mut nodes: u64 = 1;
    let mut width: u64 = 1;
    for _ in 0..height {
        width = width.saturating_mul(fanout);
        nodes = nodes.checked_add(paths.min(width)).ok_or(Error::ENOSPC)?;
    }
    Ok(nodes)
}

/// The D10-1R floor R (DEV-251(2)): recovery's first COW edit plus one
/// bounded cleanup step, from the step's own bound at the volume's tree
/// heights. It is a constant for each pair of heights and does not price the
/// SPACE tree's size, so a step that adds SPACE nodes at the same heights
/// does not raise it.
///
/// FS: the step's 20 paths each copy a node and a merge neighbour at each
/// level below the root, and its one insertion (the TRIM item) can split
/// each level and add a root. SPACE: each copied FS node and the first
/// edit's node add two records (allocation and release), each released item
/// one head, and the ROOT update one more, three item changes apiece, as
/// main's estimator counts them. Each change reaches its own SPACE leaf at
/// most, each copied SPACE node can split once, and the root can grow.
/// Counter arithmetic, without reading a tree.
pub fn single_root_floor(fs_height: u64, space_height: u64) -> Result<Stock, Error> {
    edit_floor(fs_height, space_height, CLEANUP_PATHS, CLEANUP_ITEMS)
}

/// The D10-1R service floor R0 (DEV-257(1)): recovery's first COW edit at
/// the volume's tree heights, priced as R prices the step, for one FS leaf
/// path that releases no item. Its owner is the cleanup service (TRIM,
/// reap and orphan steps), which may spend below R down to R0 but not
/// below it, under the per-step rule; ordinary allocation stops at H and
/// releases at R. With fewer paths and items than R's step, R0 is at most R.
pub fn single_root_service_floor(fs_height: u64, space_height: u64) -> Result<Stock, Error> {
    edit_floor(fs_height, space_height, 1, 0)
}

/// Counter arithmetic shared by R and R0: an edit of `paths` FS leaf paths
/// that releases `items` items, plus the first edit's node.
fn edit_floor(fs_height: u64, space_height: u64, paths: u64, items: u64) -> Result<Stock, Error> {
    let fs_nodes = level_copies(fs_height, 2 * paths)?
        .checked_add(fs_height + 2)
        .ok_or(Error::ENOSPC)?;
    let space_changes = fs_nodes.checked_add(1)
        .and_then(|nodes| nodes.checked_mul(6))
        .and_then(|changes| changes.checked_add(3 * items + 3))
        .ok_or(Error::ENOSPC)?;
    let space_nodes = level_copies(space_height, space_changes)?
        .checked_mul(2)
        .and_then(|nodes| nodes.checked_add(1))
        .ok_or(Error::ENOSPC)?;
    let units = fs_nodes.checked_add(space_nodes)
        .and_then(|nodes| nodes.checked_add(1))
        .ok_or(Error::ENOSPC)?;
    Ok(Stock {
        blocks: units.checked_mul(4).ok_or(Error::ENOSPC)?,
        units,
    })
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
    /// Below the floor, a cleanup step that spends FREE now for releases the
    /// certified suffix promotes (#3576).
    Repaid,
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
}

impl SettledStep {
    /// Check before publishing or exposing the candidate. A refusal leaves
    /// the installed cut and queued work available for the next attempt.
    pub fn check(self) -> Result<(), Error> {
        self.check_with_route(None)
    }

    fn check_with_route(self, route: Option<u64>) -> Result<(), Error> {
        if !self.before.free.covers(self.peak) {
            return Err(Error::ENOSPC);
        }
        let allowed = match self.kind {
            StepKind::DeletionRoute(id) => route == Some(id),
            _ if self.before.free.covers(self.before.deletion_floor) => {
                self.after.free.covers(self.after.deletion_floor)
            }
            StepKind::Rebuild => {
                route.is_none()
                    && self.after.free.covers(self.before.free)
                    && self.before.deletion_floor.covers(self.after.deletion_floor)
            }
            // The certificate proves the repayment. What is left funds
            // another step of this size, so the next promotion starts.
            StepKind::Repaid => route.is_none() && self.after.free.covers(self.peak),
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
    // The cleanup service's (`Ledger::to_service`).
    service: bool,
}

impl Grant {
    pub fn blocks(&self) -> u64 {
        self.blocks
    }
    /// Whether the cleanup service holds this grant.
    pub fn is_service(&self) -> bool {
        self.service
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
    // The share of `outstanding` and of `retired` that the cleanup service's
    // grants hold, counted per grant as each is marked, settled, retired and
    // released, so the service's charge is known apart from the total
    // (DEV-363(3b)).
    service: u64,
    service_retired: u64,
    // Grants of others than the cleanup service that were settled or released.
    ended: u64,
    settled_candidate: bool,
    deletion_route: Option<u64>,
}

impl Ledger {
    /// Use the filesystem's global_reserve from its superblock (design 2.8).
    pub fn new(global_reserve: u64) -> Self {
        Self {
            global_reserve,
            outstanding: 0,
            retired: 0,
            service: 0,
            service_retired: 0,
            ended: 0,
            settled_candidate: false,
            deletion_route: None,
        }
    }

    pub fn outstanding(&self) -> u64 {
        self.outstanding
    }

    /// The superblock's global reserve G, in blocks (design 2.8).
    pub fn global_reserve(&self) -> u64 {
        self.global_reserve
    }

    // What admission charges: grants whose blocks free_blocks still counts.
    pub(super) fn charged(&self) -> u64 {
        self.outstanding - self.retired
    }

    /// The part of `charged` the cleanup service's grants hold (trim, orphan
    /// deletion and reap steps): the charge an idle mount may keep after
    /// sync(2) (DEV-363(3b)). A larger charge is a grant no one released.
    pub fn service_charged(&self) -> u64 {
        self.service - self.service_retired
    }

    /// Moves on whenever an operation's grant gives something back, so that
    /// one who waits for room can tell others at work from a grant that stays.
    pub fn ended(&self) -> u64 {
        self.ended
    }

    /// Mark a grant this ledger issued as the cleanup service's.
    pub fn to_service(&mut self, mut grant: Grant) -> Grant {
        if !grant.service {
            self.service = self.service.checked_add(grant.blocks)
                .filter(|&service| service <= self.outstanding)
                .expect("a service grant this ledger did not issue");
            grant.service = true;
        }
        grant
    }

    /// Unprivileged availability for f_bavail, in filesystem blocks.
    pub fn available(&self, free_blocks: u64) -> u64 {
        self.limit(free_blocks, Operation::Allocate)
    }

    /// The largest grant an operation can have: what is free, less the grants
    /// that already count on it and the room kept back from this operation.
    pub fn limit(&self, free_blocks: u64, operation: Operation) -> u64 {
        let kept = match operation {
            Operation::Allocate | Operation::CreateRoot => self.global_reserve,
            Operation::InPlace => self.global_reserve / 2,
            Operation::Unlink
            | Operation::Rmdir
            | Operation::Truncate
            | Operation::RemoveXattr
            | Operation::DeleteSnapshot => 0,
        };
        free_blocks.saturating_sub(kept).saturating_sub(self.charged())
    }

    /// The installed free count already excludes what `blocks` of
    /// outstanding grants funded (x11c M3), `service` of them the cleanup
    /// service's. Call with that install.
    pub fn retire(&mut self, blocks: u64, service: u64) {
        self.retired = self.retired.checked_add(blocks)
            .filter(|&retired| retired <= self.outstanding)
            .expect("retired more than the outstanding grants");
        self.service_retired = self.service_retired.checked_add(service)
            .filter(|&retired| retired <= self.service && service <= blocks)
            .expect("retired more than the outstanding service grants");
    }

    /// Release a grant whose blocks `retire` already covered.
    pub fn release_retired(&mut self, grant: Grant) {
        self.retired = self.retired.checked_sub(grant.blocks)
            .expect("released more than the retired grants");
        if grant.service {
            self.service_retired = self.service_retired.checked_sub(grant.blocks)
                .expect("released more than the retired service grants");
        }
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
        let available = self.limit(free_blocks, operation);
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
        Ok(Grant { blocks, settled: false, service: false })
    }

    /// Start a certified deletion route. Its successor publications own the
    /// route until the first productive promotion restores the remaining floor.
    pub fn begin_deletion(&mut self, root: u64) -> Result<(), Error> {
        if self.deletion_route.is_some() || self.settled_candidate {
            return Err(Error::ENOSPC);
        }
        self.deletion_route = Some(root);
        Ok(())
    }

    /// Finish a route after its terminal cut installs, or cancel before its
    /// first publication.
    pub fn end_deletion(&mut self, root: u64) {
        assert_eq!(self.deletion_route, Some(root));
        assert!(!self.settled_candidate);
        self.deletion_route = None;
    }

    /// Retain the worst possible loss of whole runs for each granted block
    /// whose physical position is undecided. A one-block allocation can
    /// consume one unit, so charging only one unit per four blocks is unsafe.
    pub fn uncharged(&self, free: Stock) -> Stock {
        let charged = self.charged();
        Stock {
            blocks: free.blocks.saturating_sub(charged),
            units: free.units.saturating_sub(charged),
        }
    }

    fn unspent_blocks(&self, free_blocks: u64, contract: SingleRoot) -> u64 {
        let spent = free_blocks.saturating_sub(contract.live.blocks);
        self.charged().saturating_sub(spent)
    }

    /// The room kept back, K = max(G, 2R), as the hold H = K/4 in COW units
    /// (DEV-250(2)): a change in place may use half, which leaves R.
    pub fn single_root_hold(&self, contract: SingleRoot) -> u64 {
        (self.global_reserve / 4).max(contract.floor.units.saturating_mul(2))
    }

    /// Ordinary availability on a volume holding one ROOT, and f_bavail:
    /// main's block formula plus one unit guard. Granted blocks count four
    /// to a unit, so an ordinary grant leaves `U - units >= H` (DEV-250(2a)).
    /// Far above H this is main's figure less at most H's blocks.
    pub fn available_single_root(&self, free_blocks: u64, contract: SingleRoot) -> u64 {
        self.limit_single_root(free_blocks, contract, Operation::Allocate)
    }

    /// `limit` on a volume holding one ROOT: ordinary allocation, root
    /// creation included, stops at the hold, a change in place at half of it,
    /// and a release at the recovery floor.
    pub fn limit_single_root(&self, free_blocks: u64, contract: SingleRoot, operation: Operation) -> u64 {
        let hold = match operation {
            Operation::Allocate | Operation::CreateRoot => self.single_root_hold(contract),
            Operation::InPlace => self.single_root_hold(contract) / 2,
            Operation::Unlink
            | Operation::Rmdir
            | Operation::Truncate
            | Operation::RemoveXattr
            | Operation::DeleteSnapshot => return self.release_single_root(free_blocks, contract),
        };
        let guard = contract.live.units.saturating_sub(hold).saturating_mul(4)
            .saturating_sub(self.unspent_blocks(free_blocks, contract));
        self.limit(free_blocks, operation).min(guard)
    }

    /// The largest release or cleanup-service grant on a volume holding one
    /// ROOT. A release keeps main's exemption from the global reserve and
    /// may draw below the hold, down to the contract's floor in both blocks
    /// and node units: R for a release, which funds a released victim's
    /// first cleanup step (DEV-250(2b)), and R0 for a cleanup-service step
    /// (DEV-257(1)).
    pub fn release_single_root(&self, free_blocks: u64, contract: SingleRoot) -> u64 {
        let blocks = free_blocks.saturating_sub(self.charged()).saturating_sub(contract.floor.blocks);
        let units = contract.live.units.saturating_sub(contract.floor.units).saturating_mul(4);
        blocks.min(units.saturating_sub(self.unspent_blocks(free_blocks, contract)))
    }

    /// Admission on a volume holding one ROOT (`limit_single_root`). A
    /// refusal records the operation's own limit last.
    pub fn reserve_single_root(
        &mut self,
        free_blocks: u64,
        contract: SingleRoot,
        blocks: u64,
        operation: Operation,
    ) -> Result<Grant, Error> {
        let limit = self.limit_single_root(free_blocks, contract, operation);
        if blocks > limit {
            // A refused attempt counts as `reserve` counts its own.
            #[cfg(test)]
            {
                super::btree::measurement::mutation(0, 1);
                observation::record([free_blocks, self.global_reserve, self.outstanding, blocks, limit]);
            }
            return Err(Error::ENOSPC);
        }
        self.reserve(free_blocks, blocks, operation)
    }

    /// Admission of a privately settled candidate through the gross ledger.
    /// `free` is the raw ledger input, as in `reserve`. The step's
    /// starting stock must match the installed cut after competing claims.
    /// The caller supplies the installed generation and current FREE count
    /// under the mount write lock, and holds the grant through install or
    /// abandonment. Equal stock after a fence does not renew an old receipt.
    pub fn reserve_settled(
        &mut self,
        installed_generation: u64,
        free: Stock,
        blocks: u64,
        operation: Operation,
        step: SettledStep,
    ) -> Result<Grant, Error> {
        if self.settled_candidate
            || step.before.generation != installed_generation
            || self.charged() > free.blocks
            || self.uncharged(free) != step.before.free
        {
            return Err(Error::ENOSPC);
        }
        step.check_with_route(self.deletion_route)?;
        let mut grant = self.reserve(free.blocks, blocks.max(step.peak.blocks), operation)?;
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
        if grant.service {
            self.service = self.service.checked_sub(unused)
                .expect("service reservation settled on the wrong ledger");
        } else {
            self.ended += 1;
        }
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
        if grant.service {
            self.service = self.service.checked_sub(grant.blocks)
                .expect("service reservation released to the wrong ledger");
        } else {
            self.ended += 1;
        }
    }
}

/// DEV-363(3b): the cleanup service's charge follows its grants through
/// settle, retire and release, apart from the other grants' charge.
#[cfg(test)]
#[test]
fn the_service_charge_follows_its_grants() {
    let mut ledger = Ledger::new(0);
    let other = ledger.reserve(1000, 7, Operation::Allocate).unwrap();
    let service = ledger.reserve(1000, 20, Operation::Truncate).unwrap();
    let mut service = ledger.to_service(service);
    assert_eq!((ledger.charged(), ledger.service_charged()), (27, 20));
    ledger.settle(&mut service, 12).unwrap();
    assert_eq!((ledger.charged(), ledger.service_charged()), (19, 12));
    // One generation holds both grants; its install retires them.
    ledger.retire(19, 12);
    assert_eq!((ledger.charged(), ledger.service_charged()), (0, 0));
    let next = ledger.reserve(1000, 5, Operation::Unlink).unwrap();
    let next = ledger.to_service(next);
    assert_eq!((ledger.charged(), ledger.service_charged()), (5, 5));
    ledger.release_retired(service);
    ledger.release_retired(other);
    ledger.release(next);
    assert_eq!((ledger.outstanding(), ledger.charged(), ledger.service_charged()), (0, 0, 0));
}
