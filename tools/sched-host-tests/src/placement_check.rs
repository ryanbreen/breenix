//! Fork-child placement (`kernel/src/task/scheduler/placement.rs`, DEV-328(3)),
//! and where sched_setaffinity's caller stands when the call returns.

use crate::placement::{fork_child, interrupted_for, leave_for_mask, Spot};
use std::cell::Cell;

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

/// A child pinned to the CPU that queued it runs there alone, so no idle CPU is
/// interrupted to take it (a pinned fork paid 3 to 4 us for one that could
/// not). A thread that any CPU may run still gets an idle one.
#[test]
fn no_other_cpu_is_interrupted_for_a_pinned_thread() {
    let idle = |cpu| cpu != 1;
    assert_eq!(interrupted_for(1, 1, 4, true, idle), None);
    assert_eq!(interrupted_for(2, 1, 4, true, idle), Some(2));
    assert_eq!(interrupted_for(1, 1, 4, false, idle), Some(0));
    assert_eq!(interrupted_for(1, 1, 4, false, |cpu| cpu == 1), None);
}

/// sched_setaffinity pins its caller, running on CPU 1, to CPU 0. The first
/// switch is refused, as an exception return's is when its run-queue lock is
/// busy (`check_need_resched_and_switch_arm64` returns to user mode on the old
/// CPU); the second moves it. The call returns only once the caller runs on a
/// CPU of its mask, as getcpu right after it observes (time clocks/counter-cpus).
#[test]
fn affinity_caller_returns_only_on_a_cpu_of_its_mask() {
    let cpu = Cell::new(1usize);
    let refused = Cell::new(1u32);
    let switches = leave_for_mask(|| 0b1, || cpu.get(), || {
        if refused.get() == 0 {
            cpu.set(0);
        } else {
            refused.set(refused.get() - 1);
        }
    });
    assert_eq!(cpu.get(), 0, "sched_setaffinity returned with its caller on CPU 1, outside mask 0b1");
    assert_eq!(switches, 2);
}

/// Another thread widens the caller's mask to include the CPU it runs on
/// while it waits to move: the wait ends there, with no further switch.
#[test]
fn affinity_caller_stops_moving_once_its_mask_allows_its_cpu() {
    let mask = Cell::new(0b1u64);
    let switches = leave_for_mask(|| mask.get(), || 1, || mask.set(0b11));
    assert_eq!(switches, 1);
}
