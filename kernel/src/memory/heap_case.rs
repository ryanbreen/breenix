//! Failure-only heap accounting for a suite case, at the span arenas' locks:
//! the locks that replaced the fixed heap's for requests above a page
//! (E1-9). Each arena's owner of its lock writes that arena's counts, and a
//! failed case's report adds up the arenas whose lock is free then, so the
//! runner can read it even if another CPU is in an arena when the case fails.

use core::sync::atomic::{AtomicU64, Ordering};

pub(crate) const PR_HEAP_CASE: u64 = 0x4252_000a;

static NEXT: AtomicU64 = AtomicU64::new(1);
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static NOTICE: crate::log_notice::Record = crate::log_notice::Record::new();

/// One wait for an arena lock, timed only while a case is active.
pub(crate) struct LockWait {
    epoch: u64,
    since_ns: Option<u64>,
}

impl LockWait {
    pub(crate) fn new() -> Self {
        Self {
            epoch: ACTIVE.load(Ordering::Acquire),
            since_ns: None,
        }
    }

    fn active(&self) -> bool {
        self.epoch != 0
    }

    pub(crate) fn contended(&mut self) {
        if self.active() && self.since_ns.is_none() {
            self.since_ns = crate::time::tsc::nanoseconds_since_base();
        }
    }

    pub(crate) fn acquired(&mut self) {
        if let Some(start) = self.since_ns {
            self.since_ns =
                crate::time::tsc::nanoseconds_since_base().map(|end| end.saturating_sub(start));
        }
    }
}

/// One arena's counts for the active case, written under its lock.
pub(crate) struct CaseCounts {
    epoch: u64,
    walk_total: u64,
    walk_max: u32,
    wait_total_ns: u64,
    wait_max_ns: u64,
}

/// The counts of the arenas a report could read.
#[derive(Default)]
pub(crate) struct CaseTotals {
    pub spans: u64,
    pub largest_free: u32,
    pub walk_total: u64,
    pub walk_max: u32,
    pub wait_total_ns: u64,
    pub wait_max_ns: u64,
    /// Arenas whose lock was held when the report ran, not counted.
    pub busy: u64,
}

impl CaseCounts {
    pub(crate) const fn new() -> Self {
        Self {
            epoch: 0,
            walk_total: 0,
            walk_max: 0,
            wait_total_ns: 0,
            wait_max_ns: 0,
        }
    }

    /// Count one arena operation: its lock wait and the `heap_index` class
    /// heads its allocation visited.
    pub(crate) fn record(&mut self, wait: LockWait, walk: u32) {
        if !wait.active() || wait.epoch != ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        if self.epoch != wait.epoch {
            *self = Self {
                epoch: wait.epoch,
                ..Self::new()
            };
        }
        let wait_ns = wait.since_ns.unwrap_or(0);
        self.walk_total = self.walk_total.saturating_add(u64::from(walk));
        self.walk_max = self.walk_max.max(walk);
        self.wait_total_ns = self.wait_total_ns.saturating_add(wait_ns);
        self.wait_max_ns = self.wait_max_ns.max(wait_ns);
    }

    /// Add these counts, if they are case `epoch`'s, and the arena's shape.
    pub(crate) fn add_to(&self, epoch: u64, spans: usize, largest_free: u32, totals: &mut CaseTotals) {
        totals.spans += spans as u64;
        totals.largest_free = totals.largest_free.max(largest_free);
        if self.epoch != epoch {
            return;
        }
        totals.walk_total = totals.walk_total.saturating_add(self.walk_total);
        totals.walk_max = totals.walk_max.max(self.walk_max);
        totals.wait_total_ns = totals.wait_total_ns.saturating_add(self.wait_total_ns);
        totals.wait_max_ns = totals.wait_max_ns.max(self.wait_max_ns);
    }
}

pub(crate) fn sys_heap_case(action: u64) -> crate::syscall::SyscallResult {
    use crate::syscall::{
        errno::{EBUSY, EINVAL, ENOSYS, EPERM},
        SyscallResult,
    };

    if !crate::test_control::enabled() {
        return SyscallResult::Err(ENOSYS as u64);
    }
    let root = crate::task::thread::current_thread_signals()
        .and_then(|signals| signals.mirror.identity())
        .is_some_and(|identity| identity.has(crate::process::capability::SYS_ADMIN));
    if !root {
        return SyscallResult::Err(EPERM as u64);
    }
    if action == 0 {
        let epoch = NEXT.fetch_add(1, Ordering::Relaxed);
        return match ACTIVE.compare_exchange(0, epoch, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => SyscallResult::Ok(epoch),
            Err(_) => SyscallResult::Err(EBUSY as u64),
        };
    }

    let epoch = action >> 1;
    if epoch == 0
        || ACTIVE
            .compare_exchange(epoch, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        return SyscallResult::Err(EINVAL as u64);
    }
    if action & 1 != 0 {
        report(epoch);
    }
    SyscallResult::Ok(0)
}

fn report(epoch: u64) {
    let totals = super::super::large::case_totals(epoch);
    NOTICE.post_again(format_args!(
        "KERNEL_HEAP_CASE epoch={epoch} layer=span spans={} largest_free_bytes={} alloc_walk_max={} alloc_walk_total={} lock_wait_ns={} lock_wait_max_ns={} arenas_busy={} scope=kernel",
        totals.spans, totals.largest_free, totals.walk_max, totals.walk_total, totals.wait_total_ns, totals.wait_max_ns, totals.busy
    ));
}
