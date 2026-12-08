//! `memory::fork_copy` with `memory::address_space_core`, both compiled
//! unchanged: a fork's claim that lands while another thread of the process
//! holds the mapping lock (issue #3616, docs/plans/fork-claim-20261208.md).
//!
//! The fork claims under PROCESS_MANAGER, then waits for the mapping lock
//! exclusive. A fault that already holds the lock shared, and then the
//! page-table lock, goes on to change the table (`ProcessPageTable`'s
//! mutators run `fork_copy::assert_no_copy`) or read it in software (its
//! readers run `fork_copy::wait_for_copy`). The copy cannot run until the
//! fault releases, so neither may stop the fault: a refusal panics the
//! kernel, and a wait does not end.
use crate::address_space_checks::HostCpu;
use crate::memory::address_space_core::AddressSpaceCore;
use crate::memory::fork_copy::{self, CopyClaim};
use crate::task::scheduler;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

type Space = AddressSpaceCore<(), (), HostCpu>;

/// The parent's root, and its child's address space. Only this check uses
/// the fork claim tables, so the values are its own.
const ROOT: u64 = 0x7_0000;
const CHILD: u64 = 0x8_0000;

/// Long enough for a wait that ends at once; a wait for the fork does not end.
const WATCHDOG: Duration = Duration::from_secs(5);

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
    let refused = std::panic::catch_unwind(|| fork_copy::assert_no_copy(ROOT));
    // The fault reads the table in software: the readers' wait, on CPU 2 so
    // that a wait that does not end can be abandoned by the watchdog.
    let (read_tx, read) = mpsc::channel();
    thread::spawn(move || {
        scheduler::set_cpu(2);
        fork_copy::wait_for_copy(ROOT);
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
