//! Read the process-manager owner published by the lock.
use super::{
    current_process_manager_cpu, PM_LOCK_OWNER_NONE, PROCESS_MANAGER_OWNER_CPU,
    PROCESS_MANAGER_OWNER_TID,
};
use core::sync::atomic::Ordering;

/// Snapshot the best-effort PROCESS_MANAGER lock owner.
pub fn process_manager_owner_snapshot() -> Option<(u64, u64)> {
    let cpu = PROCESS_MANAGER_OWNER_CPU.load(Ordering::Acquire);
    if cpu == PM_LOCK_OWNER_NONE {
        return None;
    }
    let tid = PROCESS_MANAGER_OWNER_TID.load(Ordering::Relaxed);
    Some((cpu, tid))
}

/// Whether this CPU currently owns the process-manager lock.
#[inline(always)]
pub fn process_manager_held_on_current_cpu() -> bool {
    process_manager_owner_snapshot().is_some_and(|(cpu, _)| cpu == current_process_manager_cpu())
}
