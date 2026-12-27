//! Disk-level file reads, size limits and resize publication.
use super::{content_privilege, file, reclaim, Ext2Fs, Ext2Inode};
use alloc::vec::Vec;

impl Ext2Fs {
    /// Read a range of file content from an inode
    pub(crate) fn read_file_range(
        &self,
        inode: &Ext2Inode,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, &'static str> {
        file::read_file_range(
            self.device.as_ref(),
            inode,
            &self.superblock,
            offset,
            length,
        )
        .map_err(super::block_group::device_error("Failed to read file range"))
    }

    /// The largest size a file can have here; a longer one is EFBIG. The
    /// format sets two limits (Dave Poirier, The Second Extended File System,
    /// "Inode Table"), and the lower one holds:
    /// - the blocks the pointers reach: 12 from the inode itself, and one, two,
    ///   and three levels of blocks full of pointers;
    /// - the space `i_blocks` can count, 2 TiB in units of 512 bytes, which
    ///   pays for the pointer blocks too. A file of `n` blocks needs at most
    ///   `n / p` of them that point to data, `n / p²` that point to those, and
    ///   one more above, with `p` pointers in a block.
    pub fn max_file_size(&self) -> u64 {
        let size = self.superblock.block_size() as u64;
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
        if !inode.is_file() || length > self.max_file_size() {
            return Err("Invalid file size or type");
        }
        if unprivileged {
            inode.i_mode &= !content_privilege(inode.i_mode);
        }
        if length < inode.size() {
            // Publish EOF before modifying any content that used to be visible.
            let mut smaller = inode;
            smaller.i_size = length as u32;
            smaller.i_dir_acl = (length >> 32) as u32;
            smaller.update_timestamps(false, true, true);
            self.write_inode(inode_num, &smaller)?;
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
            );
            return Ok(Some(progress));
        }
        Ok(None)
    }
}
