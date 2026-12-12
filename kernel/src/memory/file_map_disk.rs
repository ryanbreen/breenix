//! A mapping's disk-write sequence and durable epoch, moved from file_map.rs
//! so ext2-host-tests builds them with the mapped transfer that uses them.
use super::*;

impl MapState {
    /// Called under the mount write guard before I/O; failures retain custody.
    pub(crate) fn note_disk_write(&self, epoch: u64) -> u64 {
        self.state.disk_write_seq.fetch_add(1, Ordering::AcqRel);
        self.state.disk_epoch.swap(epoch, Ordering::AcqRel)
    }

    pub(crate) fn disk_epoch(&self) -> u64 { self.state.disk_epoch.load(Ordering::Acquire) }

    pub(crate) fn disk_write_seq(&self) -> u64 { self.state.disk_write_seq.load(Ordering::Acquire) }

    /// Caller holds the mount guard. Metadata changes during the detached
    /// barrier keep their own pending durability requirement.
    pub(crate) fn record_data_durable(&self, before: u64) {
        if self.disk_write_seq() == before {
            self.state.disk_epoch.store(u64::MAX, Ordering::Release);
        }
    }
}
