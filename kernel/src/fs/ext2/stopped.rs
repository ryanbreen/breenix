//! A mount that has stopped (`Stopped`), as its disk refused a block twice or an
//! operation left the tree inconsistent.
//!
//! It takes no change: every call that would make one is EROFS, no file is
//! mapped for writing, and a store through an older mapping is SIGBUS, but for one
//! between the second refusal and the service's next step, which stays in memory
//! alone. What is in memory is read as it was written, and the rest from the disk.
//! fsync(2) and an ordinary unmount are EIO. What only waits for the disk is
//! dropped here, and a forced unmount, the last user of a mount that was taken
//! away, and the end of the machine give up the rest (`give_up`), so nothing
//! waits for this disk again.
use super::{fs_write_raw, live_inode::MountPin, slot_for, Ext2Fs, Finalize};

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

    /// Nothing more is written, whatever the disk does not have.
    fn give_up(&mut self) {
        log::warn!("ext2: mount {}: given up {} blocks that the disk does not have; check it with e2fsck",
            self.mount_id, self.device.held());
        if !self.stopped.is_set() { self.fail_writes(); }
        self.device.set_read_only(true);
    }
}

/// What the disk of mount `pin` does not have is given up. Not so, when `forced`
/// is false, for a mount that has not stopped.
pub(super) fn give_up(pin: MountPin, forced: bool) -> bool {
    let Ok(mut guard) = slot_for(pin).and_then(fs_write_raw) else { return false };
    let Some(fs) = guard.as_mut().filter(|fs| forced || fs.stopped.is_set()) else { return false };
    fs.give_up();
    true
}
