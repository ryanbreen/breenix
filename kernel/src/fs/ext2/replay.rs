//! What a mount does for a filesystem of ext3 or ext4 that was not unmounted
//! before anything is read from it: the blocks that only the journal has are
//! written to their places, and then the journal is empty (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms", "Journal").
//!
//! The order is what makes a loss of power harmless. The journal stays as it is
//! until every block has reached its place, and the superblock says that there is
//! something to replay until the journal says that it is empty. So the next mount
//! begins again, and writes the same.

use super::{journal::{sum_header, Replay, AHEAD}, mount_device::Overlay, Ext2BlockGroupDesc, Ext2Superblock, EXT2_ERROR_FS};
use crate::block::{BlockDevice, BlockError};
use alloc::vec::Vec;

impl Replay {
    pub(super) fn write_back(&self, device: &dyn BlockDevice) -> Result<(), BlockError> {
        let each = self.each as usize;
        let size = each * device.block_size();
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(AHEAD * size).map_err(|_| BlockError::OutOfMemory)?;
        bytes.resize(AHEAD * size, 0);
        let mut left = &self.copies[..];
        while let Some(first) = left.first() {
            // Those that lie behind one another go in one request.
            let run = left.iter().zip(first.block..).take(AHEAD).take_while(|(copy, block)| copy.block == *block).count();
            let (start, bytes) = (u64::from(first.block) * self.each, &mut bytes[..run * size]);
            self.read(start, run * each, bytes, &mut |start, count, bytes| device.read_blocks(start, count, bytes))?;
            // The superblock is at byte 1024. A copy of it can be one that does
            // not say that there is something to replay.
            let place = 1024usize.checked_sub(first.block as usize * size).and_then(|at| bytes.get_mut(at..at + 1024));
            if let Some(place) = place {
                let mut superblock = Ext2Superblock::from_bytes(place).ok_or(BlockError::IoError)?;
                superblock.replays(true);
                superblock.store(place);
            }
            device.write_blocks(start, run * each, bytes)?;
            left = &left[run..];
        }
        device.flush()?;

        // Nothing is to be replayed, and what comes next has no number of a
        // transaction whose beginning the journal still has.
        let (start, header) = (u64::from(self.header) * self.each, &mut bytes[..size]);
        device.read_blocks(start, each, header)?;
        let had_error = header[0x20..0x24] != [0; 4];
        // It is empty already where power was lost behind this step.
        if header[0x1c..0x20] != [0; 4] {
            header[0x18..0x1c].copy_from_slice(&self.sequence.wrapping_add(1).to_be_bytes());
            header[0x1c..0x20].fill(0);
            // The second form of the superblock has the first block that is not in use.
            if header[7] == 4 {
                header[0x58..0x5c].copy_from_slice(&self.head.to_be_bytes());
            }
            if self.summed {
                let sum = sum_header(header);
                header[0xfc..0x100].copy_from_slice(&sum.to_be_bytes());
            }
            device.write_blocks(start, each, header)?;
            device.flush()?;
        }

        let mut superblock = Ext2Superblock::read_from(device)?;
        superblock.replays(false);
        // Linux counts what is free in the groups, and here only at an unmount.
        let groups = Ext2BlockGroupDesc::read_table(device, &superblock)?;
        superblock.s_free_blocks_count = groups.iter().map(|group| u32::from(group.bg_free_blocks_count)).sum();
        superblock.s_free_inodes_count = groups.iter().map(|group| u32::from(group.bg_free_inodes_count)).sum();
        if had_error {
            superblock.s_state |= EXT2_ERROR_FS;
        }
        superblock.write_to(device)?;
        device.flush()
    }
}
