//! aarch64: an idle CPU waits without a timer tick (`task::idle_tick` holds
//! the rule and its state).
//!
//! A CPU with no deadline has its timer off and sleeps until it is interrupted.
//! What relied on an idle CPU's tick, and what each has now:
//!
//! - Sleeps and timed waits: the CPU arms the earliest deadline of its own heap
//!   (`rq::next_deadline`). A thread's deadline goes into the heap of the CPU
//!   it blocks on, and that CPU reads it on its way to the wait. Fine deadlines
//!   (`time::wakeup`) are folded in by every arm of the timer.
//! - Interval and POSIX timers: every idle CPU arms their next check
//!   (`SIGNAL_TIMERS_NEXT`), which a CPU that is awake publishes.
//! - Balancing, and a queued thread whose stack another CPU is still leaving
//!   (`switch_save`): while any run queue holds a thread no CPU stops its tick,
//!   and each tick wakes those that had (`wake_for_work`).
//! - The wake inbox and threads queued here: the masked gate check, and the
//!   reschedule interrupt sent to a CPU that is asleep.
//! - Work left to idle passes, and the scheduler entries on every CPU that a
//!   retired address space or stack waits for: `work_waiting`, and `hold`, which
//!   what still waits renews (`Scheduler::reclaim_terminated_threads`, the
//!   reclaim daemon).
//! - Softirqs raised outside an interrupt, and a thread this CPU switched out
//!   that its next exception puts back on a queue: it keeps its tick.
//! - Stall checks: a waiting CPU is live until the tick it said it would wake
//!   by, if it has one, or was sent an interrupt at (`live_tick`).
//! - Time: the wake brings the global tick up to the counter before it takes the
//!   interrupt (`timer_interrupt::restore_tick`), and a thread's quantum is
//!   charged from then.
//! - The lockup check, the CPU 0 alarm, and the heartbeat: a CPU that has its
//!   tick makes them, once a tick (`timer_interrupt::look`). A CPU asleep here is
//!   healthy by its own record, and nothing wakes it to ask.
//! - The per-CPU tick counts: read from the clock (`cpu_elapsed_ticks`).

use super::{rq, MAX_CPUS, QUEUED_CPUS, SIGNAL_TIMERS_NEXT};
use crate::arch_impl::aarch64::{context_switch, timer, timer_interrupt};
use crate::task::idle_tick::{wait_ns, IdleTicks};
use core::sync::atomic::Ordering;

static TICKS: IdleTicks<MAX_CPUS> = IdleTicks::new();

/// The shortest wait: what a deadline that has just passed waits for, and what one
/// that cannot be answered yet is tried again after.
const SHORTEST_WAIT_NS: u64 = 50_000;

/// How long idle CPUs keep ticking after `hold`. Retirement waits for two
/// scheduler entries on every CPU, which a tick each gives in 2 or 3 ms. One that
/// waits longer, for a CPU its host stopped, calls `hold` again.
const HOLD_MS: u64 = 20;

/// Something now waits for idle passes, or for every CPU to enter the scheduler.
pub(crate) fn hold() {
    TICKS.hold(crate::time::get_ticks(), HOLD_MS);
}

/// Work that an idle CPU's tick finds and that names no CPU. Lock-free.
fn work_waiting() -> bool {
    QUEUED_CPUS.load(Ordering::Acquire) != 0
        || TICKS.held(crate::time::get_ticks())
        || crate::net::loopback_queue_has_work()
        || crate::log_notice::pending()
        || crate::serial_line::records_waiting()
        || crate::serial_writer::terminal_waiting()
}

/// The idle loop on `cpu` has passed its gate check, with interrupts masked,
/// and waits next. Stop its tick if nothing needs it: arm the timer for the
/// earliest deadline alone, or turn it off when there is none. Returns whether
/// `restart` must follow the wait.
pub(crate) fn stop(cpu: usize) -> bool {
    // The wait is armed from here. Read before the clock and the deadlines, so
    // that a host that takes the CPU away on the way ends the wait no later.
    let from = timer::rdtsc_serialized();
    let Some(tick) = timer::milliseconds_since_base() else {
        return false;
    };
    if cpu >= MAX_CPUS || crate::platform_config::is_vmware() {
        return false;
    }
    let work = work_waiting()
        || crate::per_cpu_aarch64::deferred_pending() != 0
        || context_switch::deferred_requeue_waiting(cpu);
    let deadline = rq::next_deadline(cpu).min(SIGNAL_TIMERS_NEXT.load(Ordering::Acquire));
    let now = crate::signal::monotonic_nanos();
    let Some(ns) = wait_ns(work, now, deadline, SHORTEST_WAIT_NS) else {
        return false;
    };
    #[cfg(feature = "boot_tests")]
    wait_record::began(cpu);
    let due = timer_interrupt::arm_idle_wait(from, ns, |wait, tick| TICKS.arm(cpu, wait, tick));
    let a_tick = timer_interrupt::TICKS_PER_INTERRUPT.load(Ordering::Relaxed);
    TICKS.stop(cpu, if due == u64::MAX { due } else { tick + due / a_tick + 1 });
    true
}

/// The wait on `cpu` ended, with interrupts still masked: its tick is on again
/// before the interrupt that ended it is taken.
pub(crate) fn restart(cpu: usize) {
    #[cfg(feature = "boot_tests")]
    wait_record::ended(cpu);
    let (tick, late) = timer_interrupt::restore_tick();
    TICKS.resume(cpu, tick);
    TICKS.ended(cpu, late);
}

/// `cpu` is being sent a reschedule interrupt.
pub(super) fn note_kick(cpu: usize) {
    TICKS.kicked(cpu, crate::time::get_ticks());
}

/// The latest tick at which `cpu` is known to have been live, asleep or awake.
pub(crate) fn live_tick(cpu: usize) -> u64 {
    TICKS.live_tick(cpu, crate::time::get_ticks())
}

/// From `cpu`'s timer interrupt: wake the CPUs that stopped their tick while
/// there is work for an idle CPU. Each keeps its tick until the work is done.
pub(crate) fn wake_for_work(cpu: usize) {
    if !work_waiting() {
        return;
    }
    for other in (0..super::online_cpus()).filter(|&other| other != cpu) {
        if TICKS.stopped(other) {
            super::request_resched_arm64(other);
        }
    }
}

/// Boot tests: each CPU's longest wait with its tick stopped since `clear`. It
/// takes no interrupt between the two calls, so none from its timer.
#[cfg(feature = "boot_tests")]
mod wait_record {
    use super::MAX_CPUS;
    use crate::signal::monotonic_nanos;
    use core::sync::atomic::{AtomicU64, Ordering};

    static BEGAN: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static LONGEST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

    pub(super) fn began(cpu: usize) {
        BEGAN[cpu].store(monotonic_nanos(), Ordering::Relaxed);
    }

    pub(super) fn ended(cpu: usize) {
        let waited = monotonic_nanos().saturating_sub(BEGAN[cpu].load(Ordering::Relaxed));
        LONGEST[cpu].fetch_max(waited, Ordering::Relaxed);
    }

    pub(super) fn clear(cpu: usize) {
        LONGEST[cpu].store(0, Ordering::Relaxed);
    }

    pub(super) fn longest(cpu: usize) -> u64 {
        LONGEST[cpu].load(Ordering::Relaxed)
    }
}

/// While its thread sleeps, a CPU waits at least 100 ms with no timer interrupt,
/// and its timer ends the sleep on time. The kernel's own threads sleep too, for
/// up to 100 ms, each on the CPU it last ran on, so the thread first computes for
/// longer than that and they wake elsewhere. One may still come back, and on an
/// emulated CPU each runs for long enough to wake the others for a tick, so there
/// are a few tries; with a tick none can pass. CPU 0 waits in the boot thread for
/// this stage's tests and runs no other.
#[cfg(feature = "boot_tests")]
pub(crate) fn idle_cpu_waits_without_a_tick_test() -> crate::test_framework::registry::TestResult {
    use crate::signal::monotonic_nanos;
    use crate::task::kthread::{kthread_join, kthread_run_on_cpu};
    use crate::task::process_task::reclaim_daemon_sleep;
    use crate::test_framework::registry::TestResult;
    use core::sync::atomic::AtomicU64;

    const MS: u64 = 1_000_000;
    const COMPUTE: u64 = 120 * MS;
    const SLEEP: u64 = 410 * MS;
    const QUIET: u64 = 100 * MS;
    const LATEST: u64 = 10 * MS;
    static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
    static LATE: AtomicU64 = AtomicU64::new(0);
    static LONGEST: AtomicU64 = AtomicU64::new(0);

    let taken = |cpu: usize| timer_interrupt::TIMER_TICK_COUNT[cpu].load(Ordering::Relaxed);
    let others = super::online_cpus() - 1;
    if others < 2 {
        return TestResult::Fail("needs two CPUs beside CPU 0");
    }
    let mut result = TestResult::Fail("no try ran");
    for cpu in (0..12).map(|at| 1 + at % others) {
        let sleep = move || {
            let from = monotonic_nanos();
            while monotonic_nanos() - from < COMPUTE {
                core::hint::spin_loop();
            }
            wait_record::clear(cpu);
            let (before, until) = (taken(cpu), monotonic_nanos() + SLEEP);
            reclaim_daemon_sleep(SLEEP);
            LATE.store(monotonic_nanos().saturating_sub(until), Ordering::Relaxed);
            INTERRUPTS.store(taken(cpu) - before, Ordering::Relaxed);
            LONGEST.store(wait_record::longest(cpu), Ordering::Relaxed);
        };
        let Ok(sleeper) = kthread_run_on_cpu(sleep, "idle_tick_test", cpu) else {
            return TestResult::Fail("could not start a thread on the idle CPU");
        };
        reclaim_daemon_sleep(COMPUTE + SLEEP);
        let _ = kthread_join(&sleeper);
        let interrupts = INTERRUPTS.load(Ordering::Relaxed);
        let late = LATE.load(Ordering::Relaxed);
        let longest = LONGEST.load(Ordering::Relaxed);
        crate::serial_println!(
            "[IDLE_TICK_TEST:cpu={}:sleep_ms={}:longest_wait_ms={}:timer_interrupts={}:late_us={}]",
            cpu,
            SLEEP / MS,
            longest / MS,
            interrupts,
            late / 1_000
        );
        result = if interrupts == 0 {
            TestResult::Fail("a sleep ended without its CPU's timer interrupt")
        } else if longest < QUIET {
            TestResult::Fail("no idle CPU went 100 ms without a timer interrupt")
        } else if late > LATEST {
            TestResult::Fail("an idle CPU took its timer interrupt late")
        } else {
            return TestResult::Pass;
        };
    }
    result
}
