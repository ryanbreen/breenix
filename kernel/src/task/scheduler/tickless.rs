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
        || crate::per_cpu_aarch64::softirq_pending() != 0
        || context_switch::deferred_requeue_waiting(cpu);
    let deadline = rq::next_deadline(cpu).min(SIGNAL_TIMERS_NEXT.load(Ordering::Acquire));
    let now = crate::signal::monotonic_nanos();
    let Some(ns) = wait_ns(work, now, deadline, SHORTEST_WAIT_NS) else {
        return false;
    };
    let due = timer_interrupt::arm_idle_wait(from, ns, |wait, tick| TICKS.arm(cpu, wait, tick));
    let a_tick = timer_interrupt::TICKS_PER_INTERRUPT.load(Ordering::Relaxed);
    TICKS.stop(cpu, if due == u64::MAX { due } else { tick + due / a_tick + 1 });
    true
}

/// The wait on `cpu` ended, with interrupts still masked: its tick is on again
/// before the interrupt that ended it is taken.
pub(crate) fn restart(cpu: usize) {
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

/// A CPU whose only thread sleeps takes no timer interrupt for 100 ms, and then
/// takes the one it armed for the end of the sleep. A wait may end a little
/// early and be followed by shorter ones (`IdleTicks::arm`), so a sleep of 410 ms
/// may take four interrupts, and with no more than four there were 100 ms
/// without any. The kernel's own threads sleep too, for up to 100 ms, each on
/// the CPU it last ran on, so the thread first computes for longer than that
/// and they wake elsewhere. One may still come back, so there are a few tries;
/// with a tick none can pass. CPU 0 waits in the boot thread for this stage's
/// tests and runs no other.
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
    static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
    static LATE: AtomicU64 = AtomicU64::new(0);

    let taken = |cpu: usize| timer_interrupt::TIMER_TICK_COUNT[cpu].load(Ordering::Relaxed);
    let mut fewest = (u64::MAX, 0, 0);
    let others = super::online_cpus() - 1;
    if others < 2 {
        return TestResult::Fail("needs two CPUs beside CPU 0");
    }
    for cpu in (0..12).map(|at| 1 + at % others) {
        let sleep = move || {
            let from = monotonic_nanos();
            while monotonic_nanos() - from < COMPUTE {
                core::hint::spin_loop();
            }
            let (before, until) = (taken(cpu), monotonic_nanos() + SLEEP);
            reclaim_daemon_sleep(SLEEP);
            LATE.store(monotonic_nanos().saturating_sub(until), Ordering::Relaxed);
            INTERRUPTS.store(taken(cpu) - before, Ordering::Relaxed);
        };
        let Ok(sleeper) = kthread_run_on_cpu(sleep, "idle_tick_test", cpu) else {
            return TestResult::Fail("could not start a thread on the idle CPU");
        };
        reclaim_daemon_sleep(COMPUTE + SLEEP);
        let _ = kthread_join(&sleeper);
        let late = LATE.load(Ordering::Relaxed);
        fewest = fewest.min((INTERRUPTS.load(Ordering::Relaxed), late, cpu));
        if matches!(fewest.0, 1..=4) && late <= 10 * MS {
            break;
        }
    }
    let (interrupts, late, cpu) = fewest;
    crate::serial_println!(
        "[IDLE_TICK_TEST:cpu={}:sleep_ms={}:timer_interrupts={}:late_us={}]",
        cpu,
        SLEEP / MS,
        interrupts,
        late / 1_000
    );
    match interrupts {
        0 => TestResult::Fail("a sleep ended without its CPU's timer interrupt"),
        1..=4 if late <= 10 * MS => TestResult::Pass,
        1..=4 => TestResult::Fail("an idle CPU took its timer interrupt late"),
        _ => TestResult::Fail("no idle CPU went 100 ms without a timer interrupt"),
    }
}
