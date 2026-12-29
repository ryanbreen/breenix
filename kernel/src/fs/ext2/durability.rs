//! What a mount says of its disk: the barrier of a sync, and the clean mark.

use super::{block_group::device_error, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock};
use alloc::vec::Vec;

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
