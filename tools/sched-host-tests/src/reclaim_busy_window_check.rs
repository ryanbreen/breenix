//! #3755: the busy-CPU reclaim oracle read progress from 3 of its 4 x86
//! spinners on a run the daemon retired in 20 ms.
//!
//! x86 holds no CPU for the oracle's caller, so the coordinator shares a CPU
//! with one spinner. While the coordinator waits for the retirement, that
//! spinner can run only when the scheduler switches the coordinator out. This
//! model is that one CPU: the coordinator current and the spinner queued
//! behind it, a periodic tick, and the round-robin quantum both run-queue
//! paths apply (`schedule` requeues a still-runnable outgoing thread at the
//! tail; a switch happens at a tick once the quantum ends or `resched_wanted`
//! is set). It drives the kernel's own `wait_window` through the
//! `arch_halt_with_interrupts`, `yield_current` and clock entry points.

use std::cell::Cell;

use crate::reclaim_busy_window::wait_window;

/// `QUANTUM_TICKS` in both timer interrupt handlers.
const QUANTUM_TICKS: u64 = 10;
/// x86's 5 ms tick and aarch64's 1 ms tick.
const TICKS_NS: [u64; 2] = [5_000_000, 1_000_000];
/// The daemon retires the receipt on a retry pass at the earliest: its
/// `RECLAIM_DAEMON_RETRY_NS`. At the latest, one idle sleep and one retry
/// (100 ms + 10 ms).
const FIRST_RETIRE_MS: u64 = 10;
const LAST_RETIRE_MS: u64 = 110;
/// `RETIRE_BACKSTOP_MS`.
const BUDGET_MS: u64 = 5_000;

thread_local! {
    static NOW_NS: Cell<u64> = const { Cell::new(0) };
    static TICK_NS: Cell<u64> = const { Cell::new(1) };
    /// Ticks left in the coordinator's quantum.
    static QUANTUM_LEFT: Cell<u64> = const { Cell::new(0) };
    static NEED_RESCHED: Cell<bool> = const { Cell::new(false) };
    /// Dispatches of the spinner that shares the coordinator's CPU.
    static SPINNER_RUNS: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn now_ns() -> u64 {
    NOW_NS.get()
}

pub(crate) fn yield_current() {
    NEED_RESCHED.set(true);
}

/// The coordinator halts until the next tick. At that tick the scheduler
/// either returns to it or, once its quantum is spent or a resched was asked
/// for, queues it behind the spinner, which then runs a full quantum.
pub(crate) fn halt_until_tick() {
    let tick = TICK_NS.get();
    NOW_NS.set((NOW_NS.get() / tick + 1) * tick);
    let left = QUANTUM_LEFT.get().saturating_sub(1);
    QUANTUM_LEFT.set(left);
    if left == 0 || NEED_RESCHED.get() {
        NEED_RESCHED.set(false);
        SPINNER_RUNS.set(SPINNER_RUNS.get() + 1);
        NOW_NS.set(NOW_NS.get() + QUANTUM_TICKS * tick);
        QUANTUM_LEFT.set(QUANTUM_TICKS);
    }
}

/// Open the window: the coordinator current with `left` ticks of quantum,
/// `phase_ns` into a tick. Returns the window's start.
fn open(tick: u64, left: u64, phase_ns: u64) -> u64 {
    TICK_NS.set(tick);
    QUANTUM_LEFT.set(left);
    NEED_RESCHED.set(false);
    SPINNER_RUNS.set(0);
    let start = 1_000 * tick + phase_ns;
    NOW_NS.set(start);
    start
}

#[test]
fn the_spinner_sharing_the_coordinators_cpu_runs_in_every_window() {
    for tick in TICKS_NS {
        for left in 1..=QUANTUM_TICKS {
            for phase_ns in [0, tick / 2, tick - 1] {
                for retire_ms in FIRST_RETIRE_MS..=LAST_RETIRE_MS {
                    let start = open(tick, left, phase_ns);
                    let retired = start + retire_ms * 1_000_000;
                    assert!(wait_window(|| now_ns() >= retired, BUDGET_MS));
                    assert!(
                        SPINNER_RUNS.get() > 0,
                        "tick {tick} ns, {left} quantum ticks left, {phase_ns} ns into a tick, \
                         retired after {retire_ms} ms: the coordinator kept its CPU for the whole \
                         window and the spinner there made no progress"
                    );
                    // Observing the retirement may wait for the spinner's
                    // quantum and the tick after it; nothing longer.
                    let seen = now_ns() - start;
                    assert!(
                        seen <= (retire_ms * 1_000_000) + (QUANTUM_TICKS + 1) * tick,
                        "tick {tick} ns: retired at {retire_ms} ms, seen at {seen} ns"
                    );
                }
            }
        }
    }
}

#[test]
fn the_backstop_still_ends_a_wait_nothing_retires() {
    for tick in TICKS_NS {
        let start = open(tick, QUANTUM_TICKS, 0);
        assert!(!wait_window(|| false, BUDGET_MS));
        let ended = now_ns() - start;
        assert!(ended >= BUDGET_MS * 1_000_000);
        assert!(ended <= BUDGET_MS * 1_000_000 + (QUANTUM_TICKS + 1) * tick);
    }
}
