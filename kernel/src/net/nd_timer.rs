//! `kndiscd`, the thread that runs neighbor discovery's timers
//! (`net/inet6.rs`) and tells who listens what changed (`net/notices.rs`): it
//! sleeps until the next timer is due, or something changed.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{inet6, notices};
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueue;

static WORK: WaitQueue = WaitQueue::new();
/// When the thread wakes by itself, in monotonic milliseconds: `u64::MAX` when
/// no timer is set, and while it is awake.
static SLEEPS_UNTIL_MS: AtomicU64 = AtomicU64::new(u64::MAX);
/// Something fell due before that.
static KICK: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Start the thread at boot, once kernel threads can be made. It brings IPv6
/// up on the ports that are ready by then. The thread is the queue's one
/// waiter, so with room for it here its waits do not allocate.
pub fn init() {
    if !WORK.try_reserve_waiters(1) || crate::task::kthread::kthread_run(run, "kndiscd").is_err() {
        log::error!("failed to start kndiscd; IPv6 stays off the network cards");
    }
}

/// Whether the thread runs. IPv6 stays off the ports without it.
pub fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

/// Neighbor discovery has something to do at `due`: wake the thread if it
/// sleeps past that. Thread or softirq context, with no lock of `net` held.
pub fn note(due: Option<u64>) {
    if due.is_some_and(|due| due < SLEEPS_UNTIL_MS.load(Ordering::Acquire)) {
        KICK.store(true, Ordering::Release);
        WORK.notify_all();
    }
}

fn run() {
    RUNNING.store(true, Ordering::Release);
    inet6::refresh();
    loop {
        KICK.store(false, Ordering::Release);
        // While this is the maximum each `note` kicks, so one that lands
        // between the pass below and the store after it is not lost.
        SLEEPS_UNTIL_MS.store(u64::MAX, Ordering::Release);
        let due = inet6::run_due();
        notices::tell();
        let due = due.into_iter().chain(notices::next()).min();
        SLEEPS_UNTIL_MS.store(due.unwrap_or(u64::MAX), Ordering::Release);
        let _ = park::wait(
            &WORK,
            || KICK.load(Ordering::Acquire),
            due.map(|due| due.saturating_mul(1_000_000)),
            WaitMode::Uninterruptible,
        );
    }
}
