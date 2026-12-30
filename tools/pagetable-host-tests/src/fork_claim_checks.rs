//! `memory::fork_copy` with `memory::address_space_core`, both compiled
//! unchanged: a fork's claim that lands while another thread of the process
//! holds the mapping lock (issue #3616, docs/plans/fork-claim-20261208.md),
//! and a copy in progress.
//!
//! `ProcessPageTable`'s mutators start with `assert_not_copying` and its
//! software readers with `await_copy`, the default bodies of
//! `fork_copy::CopyChecked`; the kernel's table supplies only its root. These
//! checks call those methods on a host table, so a body that went back to the
//! claim fails them.
//!
//! - The fork claims under PROCESS_MANAGER, then waits for the mapping lock
//!   exclusive. A fault that already holds the lock shared, and then the
//!   page-table lock, goes on to change the table or read it in software. The
//!   copy cannot run until the fault releases, so neither may stop the fault:
//!   a refusal panics the kernel, and a wait does not end.
//! - While the copy runs, a mutator that reaches the table is refused and a
//!   reader waits until the copy is done.
//! - The fork may park as it waits for the mapping lock. Its CPU then runs
//!   other threads, which may fork too: one of another process claims beside
//!   it, and one of the same process waits until the first has copied.
use crate::address_space_checks::HostCpu;
use crate::memory::address_space_core::AddressSpaceCore;
use crate::memory::fork_copy::{self, CopyChecked, CopyClaim};
use crate::task::scheduler;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

type Space = AddressSpaceCore<(), (), HostCpu>;

/// A page table that is only its root, with the kernel's checks.
struct HostTable(u64);

impl CopyChecked for HostTable {
    fn copy_root(&self) -> u64 {
        self.0
    }
}

/// Each check's parent root and child address space. Only these checks use
/// the fork claim tables, and each uses its own values and fork CPU, so they
/// may run at the same time.
const ROOT: u64 = 0x7_0000;
const CHILD: u64 = 0x8_0000;
const COPY_ROOT: u64 = 0x9_0000;
const COPY_CHILD: u64 = 0xa_0000;
const PARKED_ROOT: u64 = 0xb_0000;
const PARKED_CHILD: u64 = 0xc_0000;
const OTHER_ROOT: u64 = 0xd_0000;
const OTHER_CHILD: u64 = 0xe_0000;

/// Long enough for a wait that ends at once; a wait for the fork does not end.
const WATCHDOG: Duration = Duration::from_secs(5);

/// How long a reader that should be waiting is given to return anyway. One
/// that does not wait returns in microseconds; one that waits returns only
/// after the copy ends, so this cannot fail a correct wait.
const STILL_WAITING: Duration = Duration::from_millis(200);

#[test]
fn a_claim_that_lands_under_a_held_mapping_lock_neither_refuses_nor_stalls_the_holder() {
    scheduler::set_cpu(0);
    let space = Arc::new(Space::new(1, (), ()));
    space.set_root(ROOT);

    // The fault: the mapping lock shared, as `fault::resolve` holds it.
    let fault = space.read();

    // The fork, on CPU 1: claim under PROCESS_MANAGER, then the copy's locks.
    let (claimed_tx, claimed) = mpsc::channel();
    let (copied_tx, copied) = mpsc::channel();
    let parks = space.mapping_parks();
    let fork = {
        let space = space.clone();
        thread::spawn(move || {
            scheduler::set_cpu(1);
            let mut claim = CopyClaim::take(space.root(), CHILD);
            claimed_tx.send(()).unwrap();
            let mapping = space.write();
            let tables = space.tables();
            claim.begin_copy();
            let seen = (fork_copy::claimed(ROOT), fork_copy::copying(ROOT));
            claim.finish_copy();
            drop(tables);
            drop(mapping);
            claim.end_copy();
            copied_tx.send(seen).unwrap();
            drop(claim);
        })
    };
    claimed.recv_timeout(WATCHDOG).unwrap();
    // The fork is parked on the mapping lock, its claim set.
    while space.mapping_parks() == parks {
        thread::yield_now();
    }
    assert!(fork_copy::claimed(ROOT), "the fork's claim is not set while it waits");

    // The fault takes the page-table lock and changes the table: the
    // mutators' check.
    let tables = space.tables();
    let refused = std::panic::catch_unwind(|| HostTable(ROOT).assert_not_copying());
    // The fault reads the table in software: the readers' wait, on CPU 2 so
    // that a wait that does not end can be abandoned by the watchdog.
    let (read_tx, read) = mpsc::channel();
    thread::spawn(move || {
        scheduler::set_cpu(2);
        HostTable(ROOT).await_copy();
        let _ = read_tx.send(());
    });
    let waited = read.recv_timeout(WATCHDOG);
    assert!(refused.is_ok(), "a change under the held mapping lock was refused for a claim that only waits");
    assert!(waited.is_ok(), "a read under the held mapping lock waited for a fork that waits for that lock");
    drop(tables);
    drop(fault);

    // The fault released: the copy runs, marked copying, and ends.
    let (claimed_during_copy, copying_during_copy) = copied.recv_timeout(WATCHDOG).unwrap();
    fork.join().unwrap();
    assert!(claimed_during_copy && copying_during_copy, "the copy ran unmarked");
    assert!(!fork_copy::claimed(ROOT) && !fork_copy::copying(ROOT));
}

#[test]
fn a_copy_in_progress_refuses_mutators_and_holds_readers_until_it_ends() {
    // The fork, on CPU 3: claimed and copying until told to finish.
    let (copying_tx, copying) = mpsc::channel();
    let (finish_tx, finish) = mpsc::channel::<()>();
    let fork = thread::spawn(move || {
        scheduler::set_cpu(3);
        let mut claim = CopyClaim::take(COPY_ROOT, COPY_CHILD);
        claim.begin_copy();
        copying_tx.send(()).unwrap();
        finish.recv().unwrap();
        claim.finish_copy();
        claim.end_copy();
        drop(claim);
    });
    copying.recv_timeout(WATCHDOG).unwrap();

    // A path that reached the table without its lock, on CPU 2.
    scheduler::set_cpu(2);
    let refused = std::panic::catch_unwind(|| HostTable(COPY_ROOT).assert_not_copying());
    let (read_tx, read) = mpsc::channel();
    let reader = thread::spawn(move || {
        scheduler::set_cpu(2);
        HostTable(COPY_ROOT).await_copy();
        read_tx.send(()).unwrap();
    });
    let early = read.recv_timeout(STILL_WAITING);
    finish_tx.send(()).unwrap();
    let after = read.recv_timeout(WATCHDOG);
    reader.join().unwrap();
    fork.join().unwrap();

    assert!(refused.is_err(), "a change was allowed while a fork copies the table");
    assert!(early.is_err(), "a software read went ahead while a fork copies the table");
    assert!(after.is_ok(), "the read did not go ahead once the copy ended");
    HostTable(COPY_ROOT).assert_not_copying();
}

#[test]
fn threads_on_the_cpu_of_a_parked_fork_fork_too() {
    scheduler::set_cpu(0);
    let mut parked = CopyClaim::take(PARKED_ROOT, PARKED_CHILD);

    // Another process, on the same CPU: its claim and copy do not meet the parked one.
    assert!(!fork_copy::must_wait(OTHER_ROOT));
    let mut other = CopyClaim::take(OTHER_ROOT, OTHER_CHILD);
    other.begin_copy();
    other.end_copy();
    drop(other);
    assert!(fork_copy::claimed(PARKED_ROOT) && fork_copy::forming(PARKED_CHILD));
    assert!(!fork_copy::claimed(OTHER_ROOT) && !fork_copy::forming(OTHER_CHILD));

    // Another thread of the same process, on the same CPU: it waits, and goes on once the first has copied.
    assert!(fork_copy::must_wait(PARKED_ROOT));
    let (waited_tx, waited) = mpsc::channel();
    let waiter = thread::spawn(move || {
        scheduler::set_cpu(0);
        fork_copy::wait_for_claim(PARKED_ROOT);
        waited_tx.send(()).unwrap();
    });
    assert!(waited.recv_timeout(STILL_WAITING).is_err(), "a fork went ahead beside one of the same address space");
    parked.begin_copy();
    parked.end_copy();
    assert!(waited.recv_timeout(WATCHDOG).is_ok(), "the fork did not go ahead once the first had copied");
    waiter.join().unwrap();
}
