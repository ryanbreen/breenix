//! A fork's claim on its parent's address space, and the copy it covers
//! (docs/plans/fork-claim-20261208.md).
//!
//! Fork claims the parent's address space under PROCESS_MANAGER
//! (`CopyClaim::take`), releases the lock, and copies the parent's tables
//! holding the parent's mapping lock exclusive and its page-table lock
//! (`ForkCopy::copy`). It gives the claim up when the copy and its flush are
//! done, before it takes PROCESS_MANAGER again to publish the child.
//!
//! Two states, each per CPU:
//!
//! - **claimed**, from the claim to the end of the copy. Claims are taken
//!   under PROCESS_MANAGER, so a holder of that lock does not see one appear
//!   partway through its section. A section that would read or change the
//!   claimed address space releases the lock and waits for the claim
//!   (`process::manager_once_copied`), rather than spin on the page-table
//!   lock with PROCESS_MANAGER held while the copy runs.
//! - **copying**, while the copy holds the parent's mapping lock exclusive
//!   and its page-table lock (`CopyClaim::begin_copy` to
//!   `CopyClaim::finish_copy`). Other readers and writers of a published
//!   table hold its page-table lock, so another CPU does not see this state. A
//!   `ProcessPageTable` method that finds it set is a path that reached the
//!   table without its lock, or the copying CPU changing its own parent:
//!   the mutators refuse (`assert_no_copy`), and the readers wait or refuse
//!   (`wait_for_copy`).
//!
//! A holder of the mapping lock meets claims: a fork may claim while a fault
//! holds the lock shared, then wait for the lock. The fork cannot copy until
//! the holder releases, so the holder neither waits for the claim nor is
//! refused for it (#3616).
//!
//! The copy runs with preemption disabled, as a syscall body does, and
//! the copying CPU ends its claim without taking a lock, so a wait for a
//! claim with no lock held ends with the copy.
//!
//! The child's table stays unpublished until the fork takes the lock again.
//! A file revocation that finds no row for a binding of that table waits,
//! with its locks released, until the fork publishes or abandons the child
//! (`forming`), so it never passes over a child that is about to appear.
//!
//! A CLONE_VM thread can fork the table it shares with another row. Fork
//! checks its PROCESS_MANAGER guard with `after_fork_copy` to serialize
//! claims on the same root.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::task::scheduler::MAX_CPUS;

/// The root of the address space each CPU has claimed for a fork, or 0.
static CLAIMS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The root of the address space each CPU is copying, under its mapping
/// lock exclusive and its page-table lock, or 0. Set only on a CPU whose
/// `CLAIMS` entry holds the same root.
static COPYING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The address space (`ProcessPageTable::address_space`) of the child each
/// CPU's fork is building, from the claim to the child's publication or
/// abandonment, or 0.
static FORMING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// How many entries of `CLAIMS` are set, so a check with no fork anywhere
/// reads one word.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

fn any_holds(table: &[AtomicU64; MAX_CPUS], root: u64) -> bool {
    ACTIVE.load(Ordering::Acquire) != 0
        && root != 0
        && table.iter().any(|entry| entry.load(Ordering::Acquire) == root)
}

/// Whether a fork has claimed the address space whose root is `root`.
///
/// Under PROCESS_MANAGER a claim cannot appear, and one that is there stays
/// until the copy is done; without the lock it is a hint that may already be
/// stale.
pub(crate) fn claimed(root: u64) -> bool {
    any_holds(&CLAIMS, root)
}

/// Wait, holding no lock, until no fork has claimed the address space rooted
/// at `root`. The CPU making that copy cannot switch away and gives the claim
/// up without taking any lock, so the wait ends when the copy does; that CPU
/// may not wait for its own claim.
pub(crate) fn wait_for_claim(root: u64) {
    if !claimed(root) {
        return;
    }
    let cpu = crate::task::scheduler::current_cpu();
    assert!(
        cpu >= MAX_CPUS || CLAIMS[cpu].load(Ordering::Relaxed) != root,
        "a fork waited for its own claim"
    );
    while claimed(root) {
        core::hint::spin_loop();
    }
}

/// Whether a fork is copying the address space rooted at `root`, holding its
/// mapping lock exclusive and its page-table lock. A holder of either lock on
/// another CPU does not see this.
pub(crate) fn copying(root: u64) -> bool {
    any_holds(&COPYING, root)
}

/// Refuse to change a table a fork is copying. The caller holds the table's
/// page-table lock or owns the table, so the copy can only be this CPU's own
/// or one reached without the lock: a defect, not a race to lose quietly.
pub(crate) fn assert_no_copy(root: u64) {
    assert!(!copying(root), "page table changed while a fork copies it");
}

/// Wait out a copy of the table rooted at `root` before reading its
/// descriptors in software, since the copy lowers them in place. A caller
/// holding the page-table lock does not find one; the copying CPU may not
/// wait for its own.
pub(crate) fn wait_for_copy(root: u64) {
    if !copying(root) {
        return;
    }
    let cpu = crate::task::scheduler::current_cpu();
    assert!(
        cpu >= MAX_CPUS || COPYING[cpu].load(Ordering::Relaxed) != root,
        "a fork waited for its own copy"
    );
    while copying(root) {
        core::hint::spin_loop();
    }
}

/// The fork-copy checks of a page table (`ProcessPageTable`). Both read
/// **copying**, not the claim. A table supplies only its root and uses these
/// bodies as they are, so the host checks
/// (`tools/pagetable-host-tests/src/fork_claim_checks.rs`) run the kernel's
/// own checks.
pub(crate) trait CopyChecked {
    /// The root of this table's address space, as a fork claims it.
    fn copy_root(&self) -> u64;

    /// Before a change: refuse a table a fork is copying (`assert_no_copy`).
    fn assert_not_copying(&self) {
        assert_no_copy(self.copy_root());
    }

    /// Before reading the descriptors in software: wait out a fork's copy,
    /// which lowers them in place (`wait_for_copy`).
    fn await_copy(&self) {
        wait_for_copy(self.copy_root());
    }
}

/// Whether a fork is building the unpublished child table whose address
/// space is `space`: from its claim until it publishes or abandons the child,
/// under PROCESS_MANAGER. A caller holding the lock must release it before
/// waiting for this to clear.
pub(crate) fn forming(space: u64) -> bool {
    space != 0
        && FORMING
            .iter()
            .any(|forming| forming.load(Ordering::Acquire) == space)
}

/// Under PM, no unpublished fork table can escape a global shm revocation.
/// The caller releases PM and retries while this is true, allowing a child
/// whose pages were copied outside PM to publish before the revocation scans.
pub(crate) fn any_forming() -> bool {
    FORMING
        .iter()
        .any(|space| space.load(Ordering::Acquire) != 0)
}

/// A fork's claim on its parent's address space, from its taking under
/// PROCESS_MANAGER to the end of the copy, and on its child's table until the
/// child is published or abandoned under the lock again.
pub(crate) struct CopyClaim {
    cpu: usize,
    root: u64,
    claimed: bool,
    copying: bool,
}

impl CopyClaim {
    /// Claim the address space rooted at `root` for a copy made on this CPU
    /// into the child table whose address space is `child`. PROCESS_MANAGER
    /// held; the caller copies with preemption disabled and ends the copy
    /// before it can switch away.
    pub(crate) fn take(root: u64, child: u64) -> Self {
        let cpu = crate::task::scheduler::current_cpu();
        assert!(
            cpu < MAX_CPUS,
            "fork copy on CPU {} past the claim table",
            cpu
        );
        let previous = CLAIMS[cpu].swap(root, Ordering::AcqRel);
        assert_eq!(previous, 0, "a CPU makes one fork copy at a time");
        FORMING[cpu].store(child, Ordering::Release);
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self { cpu, root, claimed: true, copying: false }
    }

    /// The copy now holds the parent's mapping lock exclusive and its
    /// page-table lock: mark it copying until `finish_copy`, which comes
    /// before either lock is released.
    pub(crate) fn begin_copy(&mut self) {
        assert!(self.claimed, "a fork copied after it gave its claim up");
        self.copying = true;
        COPYING[self.cpu].store(self.root, Ordering::Release);
    }

    /// The copy is done with the parent's tables; its locks are still held.
    pub(crate) fn finish_copy(&mut self) {
        if core::mem::replace(&mut self.copying, false) {
            COPYING[self.cpu].store(0, Ordering::Release);
        }
    }

    /// The copy is done and its flush has reached the other CPUs: give the
    /// parent's address space up. The copying CPU calls this before it takes
    /// PROCESS_MANAGER again, so a wait for the claim does not wait for that
    /// CPU to get the lock.
    pub(crate) fn end_copy(&mut self) {
        self.finish_copy();
        if core::mem::replace(&mut self.claimed, false) {
            CLAIMS[self.cpu].store(0, Ordering::Release);
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for CopyClaim {
    /// End the copy if it has not ended, and give the child's table up. The
    /// fork drops this under PROCESS_MANAGER, in the section that publishes
    /// or abandons the child.
    fn drop(&mut self) {
        self.end_copy();
        FORMING[self.cpu].store(0, Ordering::Release);
    }
}
