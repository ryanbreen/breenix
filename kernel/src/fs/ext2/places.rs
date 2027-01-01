//! Where a file's blocks and extended attributes lie on the disk, for FS_IOC_FIEMAP and FIBMAP.
use super::{block_group::device_error, extents::{self, Place}, file, Ext2Fs, Ext2Inode};
use crate::fs::vfs::fiemap::{FileExtent, FIEMAP_EXTENT_DATA_INLINE, FIEMAP_EXTENT_NOT_ALIGNED, FIEMAP_EXTENT_UNWRITTEN};
use alloc::vec::Vec;

/// `i_block` in an inode, where a small file of ext4 has its bytes.
const IN_INODE: u64 = 40;
const WITHIN_INODE: u32 = FIEMAP_EXTENT_DATA_INLINE | FIEMAP_EXTENT_NOT_ALIGNED;

impl Ext2Fs {
    /// The runs of inode `ino` with a byte at or after `start`, in the file's order, at most
    /// `limit` of them. The first begins at `start`'s block if that is inside a run.
    pub(crate) fn places(&self, ino: u32, start: u64, limit: usize) -> Result<Vec<FileExtent>, &'static str> {
        let inode = self.read_inode(ino)?;
        let mut runs = Vec::new();
        let size = inode.size();
        if limit == 0 || start >= size && !inode.has_extents(&self.superblock) {
            return Ok(runs);
        }
        if inode.is_inline(&self.superblock) {
            if start < size {
                let physical = self.inode_at(ino)? + IN_INODE;
                push(&mut runs, FileExtent { logical: 0, physical: Some(physical), length: size, flags: WITHIN_INODE })?;
            }
            return Ok(runs);
        }
        let error = device_error("Failed to read mapped block pointer");
        let unit = self.superblock.block_size() as u64;
        let extent = |logical: u32, first: u32, count: u32, flags| FileExtent {
            logical: u64::from(logical) * unit,
            physical: Some(u64::from(first) * unit),
            length: u64::from(count) * unit,
            flags,
        };
        if !inode.has_extents(&self.superblock) {
            let mut full = Ok(());
            file::for_each_run(self.device.as_ref(), &inode, &self.superblock, start, 0, |logical, first, count| {
                full = push(&mut runs, extent(logical, first, count, 0));
                full.is_ok() && runs.len() < limit
            }).map_err(error)?;
            return full.map(|()| runs);
        }
        // Blocks that were reserved behind the end of the file count as well.
        let mut logical = start / unit;
        // A damaged tree could name the same blocks for ever.
        let mut left = self.superblock.s_blocks_count;
        while logical < u32::MAX.into() && runs.len() < limit {
            let (place, count) = extents::find(self.device.as_ref(), &inode, &self.superblock, logical as u32).map_err(&error)?;
            let (first, flags) = match place {
                Place::Hole => {
                    logical += u64::from(count);
                    continue;
                }
                Place::Reserved(first) => (first, FIEMAP_EXTENT_UNWRITTEN),
                Place::Written(first) => (first, 0),
            };
            left = left.checked_sub(count).ok_or("Failed to read mapped block pointer")?;
            push(&mut runs, extent(logical as u32, first, count, flags))?;
            logical += u64::from(count);
        }
        Ok(runs)
    }

    /// Where the extended attributes of inode `ino` are: behind the inode, or in a block.
    pub(crate) fn attribute_place(&self, ino: u32) -> Result<Option<FileExtent>, &'static str> {
        let mut block = [0; 4096];
        let raw = Ext2Inode::raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, &mut block)
            .map_err(device_error("Failed to read extended attributes"))?;
        if let Some(entries) = super::xattr::behind(raw)? {
            // They start with their magic number, in front of the entries.
            let start = entries as u64 - 4;
            let (physical, length) = (self.inode_at(ino)? + start, raw.len() as u64 - start);
            return Ok(Some(FileExtent { logical: 0, physical: Some(physical), length, flags: WITHIN_INODE }));
        }
        let (at, unit) = (self.read_inode(ino)?.i_file_acl, self.superblock.block_size() as u64);
        Ok((at != 0).then(|| FileExtent { logical: 0, physical: Some(u64::from(at) * unit), length: unit, flags: 0 }))
    }

    /// The first byte of inode `ino` on the disk.
    fn inode_at(&self, ino: u32) -> Result<u64, &'static str> {
        // As if the device's blocks were the filesystem's.
        let unit = self.superblock.block_size();
        let (block, offset) = Ext2Inode::position(unit, ino, &self.superblock, &self.block_groups)
            .map_err(device_error("Failed to read inode"))?;
        Ok(block * unit as u64 + offset as u64)
    }
}

fn push(runs: &mut Vec<FileExtent>, run: FileExtent) -> Result<(), &'static str> {
    runs.try_reserve(1).map_err(|_| super::xattr::NO_MEMORY)?;
    runs.push(run);
    Ok(())
}
