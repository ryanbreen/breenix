//! The busy-CPU reclaim oracle's window wait (#3755), in a file of its own so
//! `tools/sched-host-tests` can drive it against a model of one CPU.
//!
//! The coordinator waits here for the daemon to retire the watched receipt
//! while each spinner is meant to hold its CPU. On x86 the oracle's caller
//! holds no CPU, so the coordinator shares a CPU with one spinner (on aarch64
//! it shares one of the CPUs the boot thread does not hold). A halt keeps the
//! waiter current: that spinner then runs only once the coordinator's quantum
//! ends, 10 ticks or 50 ms on x86, and a receipt retired sooner left it with no
//! progress in the window (3 of 4 progressed, retired in 20 ms).
//!
//! So the wait gives its CPU up before each halt. `yield_current` asks for a
//! switch at the next interrupt; `schedule` requeues the still-runnable
//! coordinator at its queue's tail, so the spinner queued there runs first.
//! The coordinator then observes the retirement after at most that spinner's
//! quantum and one tick.

/// Wait until `ready()` or `budget_ms` passes, yielding this CPU to the
/// threads queued on it before each halt. The caller stays runnable, so it
/// neither blocks nor drains. False if the budget ended the wait.
pub(crate) fn wait_window<F: Fn() -> bool>(ready: F, budget_ms: u64) -> bool {
    let deadline = now_ns().saturating_add(budget_ms.saturating_mul(1_000_000));
    loop {
        if ready() {
            return true;
        }
        if now_ns() >= deadline {
            return false;
        }
        crate::task::scheduler::yield_current();
        crate::arch_halt_with_interrupts();
    }
}

fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}
