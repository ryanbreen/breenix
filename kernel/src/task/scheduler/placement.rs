//! Where a fork child is queued: the decision alone, over the parent CPU's
//! load, which the scheduler host tests include by path
//! (`tools/sched-host-tests`).

/// Where a published thread goes: the CPU whose queue takes it, and whether a
/// CPU is to be interrupted for it now (`announce_queued`, and a reschedule
/// here when the queue is this CPU's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spot {
    pub(crate) cpu: usize,
    pub(crate) announce: bool,
}

/// A fork child, published by its parent on `current`, whose load
/// (`Scheduler::cpu_load`, the parent included) is `current_load`;
/// `parent_ranked` when the parent's scheduling policy ranks it above the
/// default (SCHED_FIFO or SCHED_RR).
///
/// When the parent is the only thread `current` has to run, the child is
/// queued behind it there and no CPU is interrupted for it: a parent that
/// forks and then waits blocks within microseconds, and the child runs on the
/// same CPU, with no wake crossing CPUs at its start or at its exit. On ARM64
/// QEMU a child spread to an idle CPU took about 109 us from fork to the
/// parent's wait return, against about 76 us for one that ran on its parent's
/// CPU (DEV-328(3), profile of the fork-exec probe). A parent that keeps
/// running gives the child up at its quantum's end, or to an idle CPU, whose
/// timer tick schedules and steals from a busy peer (`timer_interrupt`'s idle
/// fast path). A ranked parent may keep its CPU at its quantum's end
/// (`policy_keeps_cpu`), so its child spreads instead (review of
/// DEV-328(3)). Otherwise the child goes to the CPU `least_loaded` chooses,
/// announced, as other threads do.
pub(crate) fn fork_child(
    current: usize,
    current_load: usize,
    current_accepts: bool,
    parent_ranked: bool,
    least_loaded: impl FnOnce() -> usize,
) -> Spot {
    if current_accepts && current_load <= 1 && !parent_ranked {
        Spot { cpu: current, announce: false }
    } else {
        Spot { cpu: least_loaded(), announce: true }
    }
}
