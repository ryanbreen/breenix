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

/// The CPU to interrupt for a thread just queued on `target` by `current`:
/// `target` when it is idle, and otherwise one other idle CPU of the `online`,
/// whose empty queue makes its pass take the thread from a busy `target`. No
/// CPU takes a `pinned` thread from its own, so none but `target` is
/// interrupted for it: under a hypervisor that emulates the interrupt
/// controller, one interrupt costs its sender 3 to 4 us.
#[cfg(any(target_arch = "aarch64", test))]
pub(crate) fn interrupted_for(
    target: usize,
    current: usize,
    online: usize,
    pinned: bool,
    idle: impl Fn(usize) -> bool,
) -> Option<usize> {
    let cpu = if target < online && idle(target) {
        Some(target)
    } else if pinned {
        None
    } else {
        (0..online).find(|&cpu| cpu != target && cpu != current && idle(cpu))
    };
    cpu.filter(|&cpu| cpu != current)
}

/// The caller of sched_setaffinity after its pin is set: `mask` reads the
/// CPUs it may run on now, `here` the CPU it runs on, and `switch_out` asks
/// the scheduler to switch it out. Returns the switches asked for.
///
/// The call returns only once its caller runs on a CPU of its mask, so a
/// getcpu right after it names one. Leaving the move to the syscall's exit
/// was not enough on ARM64: the exit only tries its CPU's run-queue lock and
/// returns to user mode on the old CPU when the lock is busy, which another
/// CPU's whole-scheduler section (a concurrent sched_setaffinity's among them)
/// or a peer's steal makes it (time clocks/counter-cpus, sweep 1 at
/// 3b3cd6554). A switch from here waits for the lock, and the pin places the
/// switched-out caller on its home CPU only. Ends too when another thread
/// widens the mask to the CPU the caller is on.
#[cfg(any(target_arch = "aarch64", test))]
pub(crate) fn leave_for_mask(
    mut mask: impl FnMut() -> u64,
    mut here: impl FnMut() -> usize,
    mut switch_out: impl FnMut(),
) -> u32 {
    let mut switches = 0;
    while mask() & (1u64 << here()) == 0 {
        switch_out();
        switches += 1;
    }
    switches
}
