//! Fork-child placement (`kernel/src/task/scheduler/placement.rs`, DEV-328(3)).

use crate::placement::{fork_child, Spot};

/// The parent is the only thread its CPU has to run, as when it forks and then waits:
/// the child is queued behind it there, and no CPU is interrupted for it, so
/// it runs on the parent's CPU when the parent blocks.
#[test]
fn fork_child_stays_on_a_cpu_running_only_its_parent() {
    assert_eq!(
        fork_child(1, 1, true, false, || 0),
        Spot { cpu: 1, announce: false },
        "a fork child went to an idle CPU, and the wake that starts it there crossed CPUs"
    );
}

/// The parent's CPU has other threads queued: the child goes where the
/// least-loaded choice puts it, announced.
#[test]
fn fork_child_spreads_from_a_cpu_with_threads_queued() {
    assert_eq!(fork_child(1, 2, true, false, || 3), Spot { cpu: 3, announce: true });
}

/// A parent's CPU that takes no wakeups does not keep the child.
#[test]
fn fork_child_spreads_from_a_cpu_taking_no_wakeups() {
    assert_eq!(fork_child(1, 1, false, false, || 2), Spot { cpu: 2, announce: true });
}

/// A SCHED_FIFO or SCHED_RR parent may keep its CPU at its quantum's end, so
/// a child left behind it could wait for as long as it runs (review of
/// DEV-328(3)): the child spreads, announced.
#[test]
fn fork_child_spreads_from_a_ranked_parent() {
    assert_eq!(
        fork_child(1, 1, true, true, || 0),
        Spot { cpu: 0, announce: true },
        "a ranked parent kept its fork child behind it"
    );
}
