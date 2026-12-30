//! Orphan finalization: cache retirement before disk reclamation, moved from mod.rs.
use super::*;

impl Ext2Fs {
    /// Stage and release a bounded allocation batch, retaining quarantine
    /// and the detachment barrier across guard releases.
    pub(super) fn finalize_pending_orphans(&mut self) -> Finalize {
        if self.is_read_only() || self.stopped.is_set() { return Finalize::Idle; }
        let mut budget = RECLAIM_BUDGET;
        let Some(objects) = self.live_inodes.pending(self.finalization_cursor) else {
            return Finalize::Retry;
        };
        // An unused orphan cannot acquire another observer. Its cached file
        // bytes have no consumer, even if disk detachment must retry. Release
        // those frames in bounded batches before starting disk work.
        let mut cache_budget = crate::memory::file_map::EVICT_BUDGET;
        let mut cached = false;
        for object in &objects {
            if object.unused() {
                cached |= object.map.discard_unobserved(&mut cache_budget);
            }
        }
        if cached { return Finalize::More; }
        let mut outcome = self.finalize_orphans(&objects, &mut budget);
        if matches!(outcome, Finalize::Idle)
            && self.live_inodes.has_pending()
        {
            outcome = Finalize::More;
        }
        outcome
    }
}
