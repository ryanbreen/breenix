//! A kernel thread that sleeps until something it looks after changes.
//!
//! Whoever changes such a thing stores it first and raises the thread's
//! `Nudge` after. The thread lowers it and then looks at everything, so a
//! change is either seen by that look or has raised the nudge again. Raising
//! takes no lock and waits for none: interrupt handlers do it, and code under
//! any lock but one that this thread waits for with its own nudge lowered.
//!
//! A wait queue (`task::park`) is for many sleepers and a condition of their
//! own; its lists have a lock.

use super::scheduler;
use super::thread::ThreadState;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct Nudge {
    raised: AtomicBool,
    /// The thread, 0 until it runs.
    thread: AtomicU64,
}

impl Nudge {
    pub const fn new() -> Self {
        Self { raised: AtomicBool::new(false), thread: AtomicU64::new(0) }
    }

    /// Have the thread look. One not yet running looks when it starts.
    pub fn raise(&self) {
        if self.raised.swap(true, Ordering::SeqCst) {
            return;
        }
        let thread = self.thread.load(Ordering::SeqCst);
        if thread != 0 {
            scheduler::isr_unblock_for_io(thread);
        }
    }

    /// The calling thread is the one to wake, from here on.
    pub fn sleeper(&'static self) -> Option<Sleeper> {
        let thread = scheduler::current_thread_id()?;
        self.thread.store(thread, Ordering::SeqCst);
        Some(Sleeper { nudge: self, thread })
    }
}

/// The thread that a `Nudge` wakes.
pub struct Sleeper {
    nudge: &'static Nudge,
    thread: u64,
}

impl Sleeper {
    /// Before a look: what changes from here on ends the next `rest`.
    pub fn lower(&self) {
        self.nudge.raised.swap(false, Ordering::SeqCst);
    }

    /// Sleep until the nudge is raised, but at least until `soonest`, and at
    /// most until `latest` when the clock alone may give the thread work. Both
    /// are monotonic nanoseconds.
    pub fn rest(&self, soonest: u64, latest: Option<u64>) {
        while now_ns() < soonest {
            scheduler::with_current(|sched| sched.block_current_for_timer(soonest));
            give_up_cpu(self.thread, ThreadState::BlockedOnTimer);
        }
        while !self.nudge.raised.load(Ordering::SeqCst) && latest.is_none_or(|latest| now_ns() < latest) {
            // Blocked first and then looked at again: whoever raises it from
            // here on finds a thread to wake.
            scheduler::with_scheduler(|sched| {
                sched.block_current_for_io_with_timeout(latest);
                if self.nudge.raised.load(Ordering::SeqCst) {
                    sched.unblock(self.thread);
                }
            });
            give_up_cpu(self.thread, ThreadState::BlockedOnIO);
        }
    }
}

pub fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Let other threads have the CPU while thread `tid`, the caller, is `blocked`.
pub fn give_up_cpu(tid: u64, blocked: ThreadState) {
    #[cfg(target_arch = "x86_64")]
    {
        scheduler::yield_current();
        while scheduler::thread_state(tid) == Some(blocked) {
            crate::arch_halt_while_blocked();
        }
    }
    // At once, rather than waiting in WFI as the CPU's current thread, as the
    // ARM64 render thread does (`graphics::render_task`, #1177).
    #[cfg(target_arch = "aarch64")]
    loop {
        let _ = scheduler::take_resched_wanted();
        scheduler::schedule();
        if scheduler::thread_state(tid) != Some(blocked) {
            break;
        }
    }
}
