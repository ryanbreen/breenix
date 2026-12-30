//! Disk-level file reads, size limits and resize publication.
use super::{content_privilege, file, mount_device::MountDevice, reclaim, Ext2Fs, Ext2Inode, Ext2Superblock};
use crate::block::{BlockDevice, BlockError};
use alloc::vec::Vec;

impl MountDevice {
    /// `POSIX_FADV_DONTNEED` for ext2: give back the system cache's clean
    /// copies of `inode`'s data over `[offset, offset + len)` (`len` 0: to
    /// the end of the file), so the next read of the range reaches the
    /// device. ext2's file data lives in the block cache, not in a page cache
    /// the VFS drops. The pointer blocks the walk reads stay cached. Returns
    /// the device blocks given back, 0 for an uncached mount.
    pub(super) fn release_clean_data(
        &self,
        inode: &Ext2Inode,
        superblock: &Ext2Superblock,
        offset: u64,
        len: u64,
    ) -> Result<usize, BlockError> {
        if self.release_clean(0, 0).is_none() {
            return Ok(0);
        }
        let per_block = (superblock.block_size() / self.block_size()) as u64;
        let mut released = 0;
        file::for_each_data_run(self, inode, superblock, offset, len, |first, count| {
            let start = u64::from(first) * per_block;
            released += self.release_clean(start, start + u64::from(count) * per_block).unwrap_or(0);
        })?;
        Ok(released)
    }
}

impl Ext2Fs {
    /// Read a range of file content from an inode
    pub(crate) fn read_file_range(
        &self,
        inode: &Ext2Inode,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, &'static str> {
        self.read_ahead(inode, offset, length);
        file::read_file_range(
            self.device.as_ref(),
            inode,
            &self.superblock,
            offset,
            length,
        )
        .map_err(super::block_group::device_error("Failed to read file range"))
    }

    /// A program that reads a file in small pieces has the disk asked once for
    /// each `AHEAD` bytes: where a piece begins the next of them, and the block
    /// before it is in memory, so that it was read or stands at the start of
    /// the file. A piece that is somewhere else asks for itself alone.
    fn read_ahead(&self, inode: &Ext2Inode, offset: u64, length: usize) {
        const AHEAD: u64 = 128 * 1024;
        let end = offset.saturating_add(length as u64);
        let Some(start) = offset.checked_next_multiple_of(AHEAD) else { return };
        if length as u64 >= AHEAD || start >= end || end >= inode.size() {
            return;
        }
        let size = self.superblock.block_size();
        let has = |at: u64| {
            let block = file::get_block_num(self.device.as_ref(), inode, &self.superblock, (at / size as u64) as u32);
            block.ok().flatten().is_none_or(|block| {
                self.device.has(u64::from(block) * (size / self.device.block_size()) as u64)
            })
        };
        if (start == 0 || start > offset || has(start - 1)) && !has(start) {
            // The read itself tells of an error.
            let _ = file::read_file_range(self.device.as_ref(), inode, &self.superblock, start, AHEAD as usize);
        }
    }

    /// The largest size a new file can have here; a longer one is EFBIG.
    pub fn max_file_size(&self) -> u64 {
        self.largest(self.superblock.makes_extents())
    }

    /// The largest size of a file, whose blocks are in a tree of extents or not. An
    /// extent counts the blocks of the file in 32 bits, and with the feature
    /// huge_file nothing else ends it. Otherwise the
    /// format sets two limits (Dave Poirier, The Second Extended File System,
    /// "Inode Table"), and the lower one holds:
    /// - the blocks the pointers reach: 12 from the inode itself, and one, two,
    ///   and three levels of blocks full of pointers;
    /// - the space `i_blocks` can count, 2 TiB in units of 512 bytes, which
    ///   pays for the pointer blocks too. A file of `n` blocks needs at most
    ///   `n / p` of them that point to data, `n / p²` that point to those, and
    ///   one more above, with `p` pointers in a block.
    pub(super) fn largest(&self, has_extents: bool) -> u64 {
        let size = self.superblock.block_size() as u64;
        if has_extents && self.superblock.counts_many_sectors() {
            return u64::from(u32::MAX) * size;
        }
        let p = size / 4;
        let reached = 12 + p + p * p + p * p * p;
        let counted = u64::from(u32::MAX) / (size / 512);
        let pointers = counted.div_ceil(p) + counted.div_ceil(p * p) + 1;
        reached.min(counted - pointers) * size
    }

    pub(super) fn resize_file_disk(
        &mut self,
        inode_num: u32,
        length: u64,
        unprivileged: bool,
    ) -> Result<Option<reclaim::Reclaim>, &'static str> {
        self.check_shrink(inode_num)?;
        let mut inode = self.read_inode(inode_num)?;
        if !inode.is_file() || length > self.largest(inode.has_extents(&self.superblock)) {
            return Err("Invalid file size or type");
        }
        inode.check_count()?;
        if unprivileged {
            inode.i_mode &= !content_privilege(inode.i_mode);
        }
        // A shrink publishes its EOF before it can fail, and the cache follows at the end.
        let object = self.live_inodes.get(inode_num);
        let _sizing = object.as_ref().map(|object| object.sizing());
        let mut named = 0;
        if length < inode.size() {
            named = self.sound_map(inode_num, &inode)?;
            self.join_list(inode_num, &mut inode)?;
            // Publish EOF before modifying any content that used to be visible.
            let mut smaller = inode;
            smaller.i_size = length as u32;
            smaller.i_dir_acl = (length >> 32) as u32;
            smaller.update_timestamps(false, true, true);
            self.write_inode(inode_num, &smaller)?;
            self.note_listed(inode_num)?;
            self.live_inodes.publish_size(inode_num, length);
        }
        let shrinking = length < inode.size();
        file::resize_file(self.device.as_ref(), &mut inode, &self.superblock, length)
            .map_err(super::block_group::device_error("Failed to resize file"))?;
        self.write_inode(inode_num, &inode)?;
        self.live_inodes.publish_size(inode_num, length);
        if shrinking {
            let progress = reclaim::Reclaim::shrink(
                inode,
                length.div_ceil(self.superblock.block_size() as u64),
                named,
            );
            return Ok(Some(progress));
        }
        Ok(None)
    }
}
