//! How long an idle CPU keeps draining the reclaim queue (DEV-359(3)(b)).
//!
//! A production reclaim pass is one bounded step: one receipt, at most
//! `PRODUCTION_RECLAIM_FRAME_BUDGET` leaves, with preemption held off. An
//! exit retires at most `EXIT_RETIRE_FRAME_BUDGET` frames of its own space
//! and queues the rest, so a process that mapped a large image leaves a
//! receipt of thousands of steps. One step per idle wake ties the drain to
//! the tick: three exited `llc` processes, about 23,600 queued leaves each,
//! took longer than a suite's 5 s settle limit on x86-64's 5 ms tick.
//!
//! So an idle CPU takes step after step until a step makes no progress or
//! a thread waits to run on it. The step stays the non-preemptible unit;
//! the check for waiting work runs between steps, as the idle loop's own
//! checks run between its rounds. Pure, so the host test drives it.

/// What one bounded pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassOutcome {
    /// A receipt was retired whole, or released its step's frames and went
    /// back to the queue: another pass may find more to do.
    Progressed,
    /// The pass retired and released no frames: the queue is empty, each
    /// receipt waits on its fence (the reclaim daemon retries those), or
    /// another CPU holds the drain.
    Idle,
}

/// Run `pass` once, then again until a pass returns `Idle` or
/// `work_waiting` reports work for this CPU. Returns the passes run.
pub fn drain_while_idle(mut pass: impl FnMut() -> PassOutcome, work_waiting: impl Fn() -> bool) -> u64 {
    let mut passes = 0u64;
    loop {
        passes += 1;
        if pass() == PassOutcome::Idle || work_waiting() {
            return passes;
        }
    }
}
