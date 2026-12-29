//! What a mount says of its disk: the barrier of a sync, and the clean mark.

use super::{block_group::device_error, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Which writes outlast a loss of power. Each write belongs to an epoch, and a
/// barrier ends one: it says of all writes made before it began, and of none
/// made since, that the disk keeps them.
pub(crate) struct Epochs {
    open: AtomicU64,
    durable: AtomicU64,
}

impl Epochs {
    pub(crate) const fn new() -> Self {
        Self { open: AtomicU64::new(0), durable: AtomicU64::new(0) }
    }

    /// The epoch of a write made now, under the mount's guard.
    pub(crate) fn open(&self) -> u64 { self.open.load(Ordering::Acquire) }

    /// Begin a barrier, under the mount's guard. Later writes have the next epoch.
    pub(crate) fn begin(&self) -> u64 { self.open.fetch_add(1, Ordering::AcqRel) }

    /// The barrier that began with `epoch` succeeded.
    pub(crate) fn end(&self, epoch: u64) { self.durable.fetch_max(epoch + 1, Ordering::AcqRel); }

    /// Whether the disk keeps the writes of `epoch`. The last number stands for
    /// data whose own barrier has said so (`DiskState::record_data_durable`).
    pub(crate) fn has(&self, epoch: u64) -> bool {
        epoch == u64::MAX || epoch < self.durable.load(Ordering::Acquire)
    }
}

/// Run `barrier` over a lease of each file that gives one. A file that cannot
/// be leased, or a lack of memory for the leases, is this sync's error, and
/// the barrier runs all the same: the data of the others waits for it.
pub(crate) fn sync_leased<H, F>(
    handles: &[H],
    lease: impl Fn(&H) -> Result<F, &'static str>,
    barrier: impl FnOnce(&mut [F]) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut files = Vec::new();
    let mut leased = Ok(());
    if files.try_reserve_exact(handles.len()).is_err() {
        leased = Err("No memory for sync leases");
    } else {
        for handle in handles {
            match lease(handle) {
                Ok(file) => files.push(file),
                Err(error) => leased = leased.and(Err(error)),
            }
        }
    }
    barrier(&mut files).and(leased)
}

impl Ext2Fs {
    /// Put the clean mark on the disk, once everything else is there. If it is
    /// not certain to be there, take it back: the mount can still write, and a
    /// disk with the mark is not checked at the next start (#2401). A write
    /// that failed can have left links or counts behind, so they go first.
    pub(crate) fn mark_clean(&mut self) -> Result<(), &'static str> {
        self.settle(1)
    }

    /// `mark_clean`, with another `state` for a filesystem that was not clean
    /// before this mount: only a checker makes it so.
    pub(crate) fn settle(&mut self, state: u16) -> Result<(), &'static str> {
        self.link()?;
        self.superblock.s_free_blocks_count =
            self.block_groups.iter().map(|group| u32::from(group.bg_free_blocks_count)).sum();
        Ext2BlockGroupDesc::write_table(self.device.as_ref(), &self.superblock, &self.block_groups)
            .map_err(device_error("Failed to persist allocation groups"))?;
        self.sync()?;
        let marked = self.write_state(state).and_then(|()| {
            let on_disk = Ext2Superblock::read_from(self.device.uncached())
                .map_err(device_error("Failed to read clean state"))?;
            if on_disk.s_state == state { Ok(()) } else { Err("Clean state did not reach disk") }
        });
        if marked.is_err() && self.write_state(0).is_err() {
            self.fail_writes();
        }
        marked
    }

    fn write_state(&mut self, state: u16) -> Result<(), &'static str> {
        self.superblock.s_state = state;
        self.superblock.write_to(self.device.as_ref())
            .map_err(device_error("Failed to mark filesystem clean"))?;
        self.sync()
    }
}

/// A barrier over the writes that a mount made so far.
#[cfg(not(test))]
pub(crate) struct Barrier {
    device: alloc::sync::Arc<super::mount_device::MountDevice>,
    epochs: alloc::sync::Arc<Epochs>,
    epoch: u64,
}

#[cfg(not(test))]
impl Barrier {
    /// Wait for it. This needs no guard of the mount, whose readers and writers
    /// go on.
    pub(crate) fn wait(self) -> Result<(), &'static str> {
        use crate::block::BlockDevice;
        self.device.flush().map_err(device_error("Failed to flush filesystem"))?;
        self.epochs.end(self.epoch);
        Ok(())
    }

    /// `wait`, and an error once for `seen` when the disk refused data.
    pub(crate) fn wait_for(self, seen: &AtomicU64) -> Result<(), &'static str> {
        let device = self.device.clone();
        self.wait().and_then(|()| super::check_lost(&device, seen))
    }
}

#[cfg(not(test))]
impl Ext2Fs {
    /// Begin a barrier, under the mount's guard.
    pub(crate) fn barrier(&self) -> Barrier {
        Barrier { device: self.device.clone(), epochs: self.epochs.clone(), epoch: self.epochs.begin() }
    }
}
