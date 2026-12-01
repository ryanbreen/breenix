//! What each deferred-reclaim receipt waits on, as `/proc/breenix/frames`
//! names it (DEV-141(2)(4)).
//!
//! A suite's memory reading fails while a receipt is still queued, and the
//! runner copies each row of that file into its SUITE_MEMORY_DETAIL lines. A
//! row names the receipt's process row, the queue it is on, the proofs it has
//! failed, and the first retirement leg that holds it, in the order the drain
//! (`process_task::reclaim_deferred_process_resources_for_pass`) tests them.
//! The decision and the text are here, apart from the queues and their locks,
//! so a host test compiles them as they are.

use core::fmt;

/// The queue a receipt is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queue {
    /// `PENDING_PROCESS_RECLAIMS`: a drain pass looks at it.
    Pending,
    /// `PARKED_PROCESS_RECLAIMS`: parked after repeated failed proofs, until
    /// an epoch, a row removal or its age ends the park.
    Parked,
}

/// The drain's lock-free legs, taken in its scan under the queue's lock
/// (`PendingProcessReclaim::lock_free_root_proof`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockFree {
    /// The two-epoch fence has not elapsed: the first CPU short of it, or
    /// `None` for a fence with an empty online mask.
    /// claim-lint:ok: `None` is the Option variant carried (kernel/src/task/scheduler.rs first_cpu_short_of).
    Epoch(Option<usize>),
    /// The CPU taking the reading has one of the roots in TTBR0 or CR3.
    Hardware,
    /// A CPU's root shadow still names one of the roots.
    Shadow,
    /// The 3 legs above pass.
    Clear,
}

/// What a receipt waits on: the first leg that holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait<S> {
    Epoch(Option<usize>),
    Hardware,
    Shadow,
    /// A thread that has not terminated caches one of the roots.
    Cached { tid: u64, state: S },
    /// A row that has not exited names one of the roots.
    LiveRow { pid: u64 },
    /// No leg holds it: the next drain pass takes it.
    Nothing,
}

/// The first leg that holds a receipt. `cached` and `live_row` take locks the
/// queue's hold may not, so each is asked only when the legs before it pass.
pub fn classify<S>(
    lock_free: LockFree,
    cached: impl FnOnce() -> Option<(u64, S)>,
    live_row: impl FnOnce() -> Option<u64>,
) -> Wait<S> {
    match lock_free {
        LockFree::Epoch(cpu) => Wait::Epoch(cpu),
        LockFree::Hardware => Wait::Hardware,
        LockFree::Shadow => Wait::Shadow,
        LockFree::Clear => {
            if let Some((tid, state)) = cached() {
                Wait::Cached { tid, state }
            } else if let Some(pid) = live_row() {
                Wait::LiveRow { pid }
            } else {
                Wait::Nothing
            }
        }
    }
}

/// One receipt's row of `/proc/breenix/frames`.
pub struct Row<S> {
    pub pid: u64,
    pub queue: Queue,
    pub failures: u8,
    pub wait: Wait<S>,
}

impl<S: fmt::Debug> fmt::Display for Row<S> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let queue = match self.queue {
            Queue::Pending => "pending",
            Queue::Parked => "parked",
        };
        write!(out, "receipt pid={} queue={} failures={} waits=", self.pid, queue, self.failures)?;
        match &self.wait {
            Wait::Epoch(Some(cpu)) => write!(out, "epoch cpu={cpu}"),
            Wait::Epoch(None) => out.write_str("epoch cpu=none"),
            Wait::Hardware => out.write_str("hardware"),
            Wait::Shadow => out.write_str("shadow"),
            Wait::Cached { tid, state } => write!(out, "cached thread={tid} state={state:?}"),
            Wait::LiveRow { pid } => write!(out, "live-row row={pid}"),
            Wait::Nothing => out.write_str("nothing"),
        }
    }
}
