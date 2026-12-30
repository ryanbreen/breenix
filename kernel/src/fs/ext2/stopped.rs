//! A mount that has stopped (`Stopped`), as its disk refused a block twice or an
//! operation left the tree inconsistent.
//!
//! It takes no change: every call that would make one is EROFS, no file is
//! mapped for writing, and a store through an older mapping is SIGBUS, but for one
//! between the second refusal and the service's next step, which stays in memory
//! alone. What is in memory is read as it was written, and the rest from the disk.
//! fsync(2) and an ordinary unmount are EIO. What only waits for the disk is
//! dropped here. When the rest is given up is the same for every filesystem that
//! has stopped for good, and `vfs::unmount` decides it (`FileSystem::failure`).
use super::{slot_for, Ext2Fs, Finalize};

impl Ext2Fs {
    /// The service's turn for such a mount: files without a name go at once, and
    /// so do the shrinks that nobody waits for.
    pub(super) fn settle_stopped(&mut self) -> Finalize {
        self.shrink_reclaims.retain(|_, pending| pending.has_owner());
        self.orphan_reclaims.clear();
        let revoke = !core::mem::replace(&mut self.revoked, true);
        if let Ok(slot) = slot_for(self.mount_pin) {
            slot.no_stores.store(true, core::sync::atomic::Ordering::Release);
        }
        let mut budget = crate::memory::file_map::EVICT_BUDGET;
        let (mut more, mut after) = (self.live_inodes.drop_orphans(&mut budget), 0);
        while let Some(object) = self.live_inodes.next(after) {
            after = object.key.inode;
            if revoke { object.map.revoke_shared_stores(); }
            if object.map.eviction_pending() { more |= object.map.evict(&mut budget); }
        }
        if more { Finalize::More } else { Finalize::Idle }
    }
}
