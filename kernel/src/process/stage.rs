//! Stage stopwatches over fork, exec, exit and process reclamation for the
//! ARM64 profiling instrument (`profile::Lap`, the `fork.*`, `exec.*`,
//! `exit.*` and `reclaim.*` work counters). Without the `profile` feature the
//! stopwatch is `cow_stats`' empty type, which drops the slot it is given.

pub(crate) use crate::memory::cow_stats::{work_count, Lap};

#[cfg(all(target_arch = "aarch64", feature = "profile"))]
pub(crate) use crate::profile::{
    WORK_EXEC_ARGS as EXEC_ARGS, WORK_EXEC_COMMIT as EXEC_COMMIT, WORK_EXEC_IMAGE as EXEC_IMAGE,
    WORK_EXEC_PREPARE as EXEC_PREPARE, WORK_EXEC_TAIL as EXEC_TAIL, WORK_EXIT_LAST as EXIT_LAST,
    WORK_EXIT_ROOT as EXIT_ROOT, WORK_EXIT_ROW as EXIT_ROW, WORK_EXIT_THREAD as EXIT_THREAD,
    WORK_FORK_ADMIT as FORK_ADMIT, WORK_FORK_BEGIN as FORK_BEGIN, WORK_FORK_COPY as FORK_COPY,
    WORK_FORK_DRAIN as FORK_DRAIN, WORK_FORK_FINISH as FORK_FINISH, WORK_FORK_LOOKUP as FORK_LOOKUP,
    WORK_FORK_SPAWN as FORK_SPAWN, WORK_FORK_TABLE as FORK_TABLE,
    WORK_RECLAIM_CACHED as RECLAIM_CACHED, WORK_RECLAIM_DONE as RECLAIM_DONE,
    WORK_RECLAIM_EPOCH as RECLAIM_EPOCH, WORK_RECLAIM_HARDWARE as RECLAIM_HARDWARE,
    WORK_RECLAIM_LIVE_ROW as RECLAIM_LIVE_ROW, WORK_RECLAIM_REQUEUE as RECLAIM_REQUEUE,
    WORK_RECLAIM_SHADOW as RECLAIM_SHADOW, WORK_RECLAIM_STEP as RECLAIM_STEP,
    WORK_FORK_PAGES as FORK_PAGES, WORK_RETIRE_ENTRIES as RETIRE_ENTRIES,
    WORK_RETIRE_LEAF as RETIRE_LEAF, WORK_RETIRE_LEAVES as RETIRE_LEAVES,
    WORK_RETIRE_TABLES as RETIRE_TABLES, WORK_RETIRE_SCAN as RETIRE_SCAN,
    WORK_RETIRE_CLEAR as RETIRE_CLEAR, WORK_COPY_VMAS as COPY_VMAS, WORK_COPY_PAGES as COPY_PAGES,
    WORK_FIN_FDS as FIN_FDS, WORK_FIN_KSTACK as FIN_KSTACK, WORK_FIN_THREAD as FIN_THREAD,
    WORK_FIN_PUBLISH as FIN_PUBLISH,
};

/// Count `count` events in `slot`, with no time.
#[cfg(all(target_arch = "aarch64", feature = "profile"))]
pub(crate) use crate::profile::work_add;

/// Without the instrument this drops the count.
#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
#[inline(always)]
pub(crate) fn work_add(_slot: usize, _count: u64) {}

/// Without the instrument each slot is 0, which the empty stopwatch drops.
#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
mod unprofiled {
    pub(crate) const FORK_LOOKUP: usize = 0;
    pub(crate) const FORK_DRAIN: usize = 0;
    pub(crate) const FORK_TABLE: usize = 0;
    pub(crate) const FORK_ADMIT: usize = 0;
    pub(crate) const FORK_BEGIN: usize = 0;
    pub(crate) const FORK_COPY: usize = 0;
    pub(crate) const FORK_FINISH: usize = 0;
    pub(crate) const FORK_SPAWN: usize = 0;
    pub(crate) const EXEC_ARGS: usize = 0;
    pub(crate) const EXEC_IMAGE: usize = 0;
    pub(crate) const EXEC_PREPARE: usize = 0;
    pub(crate) const EXEC_COMMIT: usize = 0;
    pub(crate) const EXEC_TAIL: usize = 0;
    pub(crate) const EXIT_ROW: usize = 0;
    pub(crate) const EXIT_ROOT: usize = 0;
    pub(crate) const EXIT_THREAD: usize = 0;
    pub(crate) const EXIT_LAST: usize = 0;
    pub(crate) const RECLAIM_STEP: usize = 0;
    pub(crate) const RECLAIM_DONE: usize = 0;
    pub(crate) const RECLAIM_REQUEUE: usize = 0;
    pub(crate) const RECLAIM_EPOCH: usize = 0;
    pub(crate) const RECLAIM_HARDWARE: usize = 0;
    pub(crate) const RECLAIM_SHADOW: usize = 0;
    pub(crate) const RECLAIM_CACHED: usize = 0;
    pub(crate) const RECLAIM_LIVE_ROW: usize = 0;
    pub(crate) const RETIRE_LEAVES: usize = 0;
    pub(crate) const RETIRE_ENTRIES: usize = 0;
    pub(crate) const RETIRE_LEAF: usize = 0;
    pub(crate) const RETIRE_TABLES: usize = 0;
    pub(crate) const FORK_PAGES: usize = 0;
    pub(crate) const RETIRE_SCAN: usize = 0;
    pub(crate) const RETIRE_CLEAR: usize = 0;
    pub(crate) const COPY_VMAS: usize = 0;
    pub(crate) const COPY_PAGES: usize = 0;
    pub(crate) const FIN_FDS: usize = 0;
    pub(crate) const FIN_KSTACK: usize = 0;
    pub(crate) const FIN_THREAD: usize = 0;
    pub(crate) const FIN_PUBLISH: usize = 0;
}
#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
pub(crate) use unprofiled::*;
