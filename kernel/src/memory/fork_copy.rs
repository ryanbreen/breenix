//! A fork's claim on its parent's address space, and the copy it covers
//! (docs/plans/fork-claim-20261208.md).
//!
//! Fork claims the parent's address space under PROCESS_MANAGER
//! (`CopyClaim::take`), releases the lock, and copies the parent's tables
//! holding the parent's mapping lock exclusive and its page-table lock
//! (`ForkCopy::copy`). It gives the claim up when the copy and its flush are
//! done, before it takes PROCESS_MANAGER again to publish the child.
//!
//! Two states. A claim has a place of its own, since its fork may park while it
//! waits for the mapping lock, and another process may fork on that CPU
//! meanwhile. A copy has its CPU's place: it does not park.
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
//! claim with no lock held ends with the copy. The waiter may be on the CPU
//! that the parked fork needs, and of a class that goes before it, so it
//! sleeps (`ENDS`).
//!
//! The child's table stays unpublished until the fork takes the lock again,
//! and stops forming only there, under the lock that publishes it. So one hold
//! of the lock finds a child either forming or as a row, or it was abandoned;
//! two holds can miss it between them. A file revocation that finds a
//! binding's child forming (`file_map::live_space`), and a shared-memory one
//! that finds one next in its order (`forming_between`), waits with its locks
//! released (`wait_for_child`) and looks again.
//!
//! These waits are the only ones for a fork, and both sleep until one gives a
//! claim or a child up. A loop that yields or pauses is no wait: a parked fork
//! of a class below the waiter's would not get this CPU between two rounds.
//!
//! A CLONE_VM thread can fork the table it shares with another row. Fork
//! checks its PROCESS_MANAGER guard with `after_fork_copy` to serialize
//! claims on the same root.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::Progress;
use crate::task::scheduler::MAX_CPUS;

/// How many forks may be between their claim and their child's publication. Another waits (`must_wait`).
const PLACES: usize = 64;

/// The root of the address space each fork has claimed, or 0.
static CLAIMS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// The root of the address space each CPU is copying, under its mapping
/// lock exclusive and its page-table lock, or 0. Set only while an entry of
/// `CLAIMS` holds the same root.
static COPYING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The address space (`ProcessPageTable::address_space`) of the child each
/// fork is building, from the claim to the child's publication or
/// abandonment, or 0 for a free place.
static FORMING: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// How many entries of `CLAIMS` are set, so a check with no fork anywhere
/// reads one word.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Moves each time a fork gives up a claim, or a child's place: whoever waits
/// for one sleeps here. Both are given up by `CopyClaim`, however its fork ends.
static ENDS: Progress = Progress::new();

fn any_holds(table: &[AtomicU64], root: u64) -> bool {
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

fn free_place() -> Option<usize> {
    FORMING.iter().position(|place| place.load(Ordering::Acquire) == 0)
}

/// Whether a fork of the address space rooted at `root` waits for another
/// (`wait_for_claim`): for one of the same space, or for a place. If not, a
/// caller that keeps PROCESS_MANAGER may claim it.
pub(crate) fn must_wait(root: u64) -> bool {
    claimed(root) || free_place().is_none()
}

/// Wait, holding no lock, until a fork may claim the address space rooted at
/// `root`. The caller has no claim of its own.
pub(crate) fn wait_for_claim(root: u64) {
    wait_while(|| must_wait(root));
}

/// Wait, holding no lock, until the fork that builds the child table `space`
/// has published or abandoned it.
pub(crate) fn wait_for_child(space: u64) {
    wait_while(|| forming(space));
}

/// Sleep while `holds`. The number is read first, so an end that comes after
/// the look ends the sleep at once.
fn wait_while(holds: impl Fn() -> bool) {
    loop {
        let seen = ENDS.seq();
        if !holds() {
            return;
        }
        ENDS.wait_moved(seen);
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

/// The child table with the lowest number above `after` and below `before`
/// that a fork is building, under PROCESS_MANAGER. A revocation that takes the
/// address spaces in the order of their numbers finds it so when the next row's
/// space is `before`, and waits for it (`wait_for_child`): its pages may have
/// been copied before its parent lost them.
pub(crate) fn forming_between(after: u64, before: u64) -> Option<u64> {
    FORMING
        .iter()
        .map(|space| space.load(Ordering::Acquire))
        .filter(|&space| after < space && space < before)
        .min()
}

/// A fork's claim on its parent's address space, from its taking under
/// PROCESS_MANAGER to the end of the copy, and on its child's table until the
/// child is published or abandoned under the lock again.
pub(crate) struct CopyClaim {
    place: usize,
    /// The copying CPU, once `begin_copy` has been called.
    cpu: usize,
    root: u64,
    claimed: bool,
    copying: bool,
}

impl CopyClaim {
    /// Claim the address space rooted at `root` for a copy into the child
    /// table whose address space is `child`. PROCESS_MANAGER held, under which
    /// `must_wait` said that the caller need not.
    pub(crate) fn take(root: u64, child: u64) -> Self {
        let place = free_place().expect("a fork claims without a free place");
        FORMING[place].store(child, Ordering::Release);
        CLAIMS[place].store(root, Ordering::Release);
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self { place, cpu: 0, root, claimed: true, copying: false }
    }

    /// The copy now holds the parent's mapping lock exclusive and its
    /// page-table lock: mark it copying until `finish_copy`, which comes
    /// before either lock is released. Preemption is disabled meanwhile.
    pub(crate) fn begin_copy(&mut self) {
        assert!(self.claimed, "a fork copied after it gave its claim up");
        self.cpu = crate::task::scheduler::current_cpu();
        assert!(self.cpu < MAX_CPUS, "fork copy on CPU {} past the table", self.cpu);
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
            CLAIMS[self.place].store(0, Ordering::Release);
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
            ENDS.advance_deferred();
        }
    }
}

impl Drop for CopyClaim {
    /// End the copy if it has not ended, and give the child's table up. The
    /// fork drops this under PROCESS_MANAGER, in the section that publishes
    /// or abandons the child.
    fn drop(&mut self) {
        self.end_copy();
        FORMING[self.place].store(0, Ordering::Release);
        ENDS.advance_deferred();
    }
}
