//! The busy-CPU reclaim oracle's window wait (#3755), in a file of its own so
//! `tools/sched-host-tests` can drive it against a model of one CPU.
//!
//! The coordinator waits here for the daemon to retire the watched receipt
//! while each spinner is meant to hold its CPU.

/// Wait until `ready()` or `budget_ms` passes. The caller stays runnable, so
/// it neither blocks nor drains. False if the budget ended the wait.
pub(crate) fn wait_window<F: Fn() -> bool>(ready: F, budget_ms: u64) -> bool {
    let deadline = now_ns().saturating_add(budget_ms.saturating_mul(1_000_000));
    loop {
        if ready() {
            return true;
        }
        if now_ns() >= deadline {
            return false;
        }
        crate::arch_halt_with_interrupts();
    }
}

fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}
