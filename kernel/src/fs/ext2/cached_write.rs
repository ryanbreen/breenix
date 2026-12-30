//! Writes of files whose pages can be in memory.

use super::Ext2Fs;

impl Ext2Fs {
    /// User content changes clear execution privilege bits for unprivileged writers.
    pub fn write_file_range_as(
        &mut self,
        inode_num: u32,
        offset: u64,
        data: &[u8],
        unprivileged: bool,
    ) -> Result<usize, &'static str> {
        self.ensure_writable()?;
        self.check_data_io(inode_num)?;
        // Private mappings: give bound holes cache frames and reserve poison
        // room before the disk changes; afterwards only apply what ext2
        // published, which allocates nothing.
        let mapped = self.live_inodes.get(inode_num);
        if let Some(object) = &mapped {
            object.map.prepare_write(offset, data.len())?;
        }
        let result = self.write_file_range_disk(inode_num, offset, data, unprivileged, false);
        match (&result, mapped) {
            (Ok(written), Some(object)) => {
                object.map.commit_write(offset, data[..*written].into());
                object.map.repair(self, inode_num.into());
            }
            (Err(_), Some(_)) => self.read_again(inode_num, offset, data.len() as u64),
            _ => {}
        }
        result
    }

    /// A change of a file failed that was to end in `len` bytes from `offset` on, for
    /// which its cache has the room. The disk can have some of it, and an inode with
    /// another size. The size goes first: the cache fills what a file has grown by
    /// with zeros, and reads no page again that lies behind the end that it knows.
    pub(super) fn read_again(&self, inode_num: u32, offset: u64, len: u64) {
        let Some(object) = self.live_inodes.get(inode_num) else { return };
        if let Ok(inode) = self.read_inode(inode_num) {
            self.live_inodes.publish_size(inode_num, inode.size());
        }
        object.map.invalidate(offset, len);
        object.map.repair(self, inode_num.into());
    }
}
