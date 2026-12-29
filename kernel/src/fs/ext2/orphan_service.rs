//! The service's turn for orphans, whose barrier waits without the mount's guard.
use super::*;

/// How many cohorts of orphans one barrier serves.
const COHORTS: usize = 8;

/// One turn of the service for the files of a mount that have no name any more.
/// The barrier between their pointers and their bitmap bits holds no guard.
pub(super) fn service_orphans(slot: &'static MountSlot) -> Finalize {
    let Ok(barrier) = fs_write_raw(slot).map(|mut guard| guard.as_mut().and_then(Ext2Fs::stage_pending_orphans)) else {
        return Finalize::Retry;
    };
    if barrier.is_some_and(|barrier| barrier.wait().is_err()) {
        return Finalize::Retry;
    }
    fs_write_raw(slot).map_or(Finalize::Retry, |mut guard| {
        let outcome = guard.as_mut().map_or(Finalize::Idle, Ext2Fs::finalize_pending_orphans);
        after_barrier(guard, outcome)
    })
}

impl Ext2Fs {
    /// Detach the blocks of the next orphans, and of more than one turn takes
    /// if these need a barrier. An error is left to `finalize_pending_orphans`,
    /// which does each step that is not done.
    fn stage_pending_orphans(&mut self) -> Option<durability::Barrier> {
        if self.ensure_writable().is_err() { return None; }
        let mut after = self.finalization_cursor;
        let mut staged = false;
        for _ in 0..COHORTS {
            let objects = self.live_inodes.pending(after)?;
            let mut budget = RECLAIM_BUDGET;
            let mut needed = false;
            for object in &objects {
                if budget == 0 || !self.device.has_room() { break; }
                after = object.key.inode;
                needed |= matches!(self.stage_orphan(object, &mut budget), Ok(true));
            }
            staged |= needed;
            if !needed { break; }
        }
        staged.then(|| self.barrier())
    }
}
