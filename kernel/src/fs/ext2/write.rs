//! File data writes and publication of their allocation metadata.

use super::{content_privilege, file, reclaim::Reclaim, Ext2BlockGroupDesc, Ext2Fs, Ext2Inode};
use crate::block::BlockError;
use alloc::sync::{Arc, Weak};

const PREALLOCATE_BLOCKS_PER_BATCH: u64 = 16;

/// The most bytes of a file that are written in one step under the guard.
pub const STEP_BYTES: usize = 128 * 1024;

/// The most blocks that one step under the guard writes, for which there is room
/// before it begins: a piece of a file, and the zeros after one that failed
/// (`link`), the blocks that map it, the bitmaps of these, the descriptors of all
/// groups, and the few others: the superblock, inodes, directories, and
/// attributes. A step for more, such as the end of many files, looks between two
/// of its parts whether there is room for another.
pub(super) fn step_blocks(superblock: &super::Ext2Superblock, groups: usize) -> usize {
    const MAP: usize = 16;
    const OTHERS: usize = 16;
    let size = superblock.block_size();
    let data = STEP_BYTES / size + 1;
    2 * data + MAP + groups.min(data + MAP) + groups.div_ceil(size / superblock.descriptor_size().unwrap_or(32)) + OTHERS
}

pub(super) struct Preallocation {
    start: u64,
    end: u64,
    next: u64,
    size_epoch: Option<u64>,
    /// None once it has succeeded.
    owner: Option<Arc<()>>,
}

/// A preallocation of file `number` that has not succeeded: under way as long
/// as its owner is there, and given up after that. Its blocks are past the end
/// of the file until its last batch.
pub(super) struct Reserving {
    number: u32,
    owner: Weak<()>,
}

impl Preallocation {
    pub(super) fn new(fs: &mut Ext2Fs, number: u32, offset: u64, len: u64) -> Result<Self, &'static str> {
        const NO_MEMORY: &str = "No memory for file write";
        let end = offset.checked_add(len).filter(|&end| end <= fs.max_file_size())
            .ok_or("File too large")?;
        let owner = Arc::try_new(()).map_err(|_| NO_MEMORY)?;
        fs.reserving.try_reserve(1).map_err(|_| NO_MEMORY)?;
        fs.reserving.push(Reserving { number, owner: Arc::downgrade(&owner) });
        Ok(Self { start: offset, end, next: offset, size_epoch: None, owner: Some(owner) })
    }

    /// It has every block that it was to get, and the file ends behind them.
    pub(super) fn succeeded(mut self, fs: &mut Ext2Fs) {
        let Some(owner) = self.owner.take().map(|owner| Arc::downgrade(&owner)) else { return };
        fs.reserving.retain(|other| !other.owner.ptr_eq(&owner));
        // The service passed over a given-up one of the same file as long as this was under way.
        if fs.reserving.iter().any(|other| other.owner.strong_count() == 0) { super::writeback::request(); }
    }

    /// Commit one block-aligned batch under the mount guard. When a resize
    /// intervened, earlier blocks may have been reclaimed, even if EOF is back
    /// at its previous value. Recheck them before completing the allocation.
    pub(super) fn advance(
        &mut self, fs: &mut Ext2Fs, ino: u32, size_epoch: u64, unprivileged: bool,
    ) -> Result<bool, &'static str> {
        if self.size_epoch != Some(size_epoch) {
            self.next = self.start;
            self.size_epoch = Some(size_epoch);
        }
        let block = fs.superblock.block_size() as u64;
        // Extents are reserved without a write of zeros, and it says how far it came.
        let mut batch = if fs.superblock.makes_extents() { 1 << 15 } else { PREALLOCATE_BLOCKS_PER_BATCH };
        // What was freed just now is not to be had before a commit.
        let freed = fs.device.freed();
        if freed != 0 {
            batch = batch.min(u64::from(fs.free_now(freed) / 2).max(1));
        }
        let end = self.end.min((self.next / block + batch) * block);
        let range = file::RangeData::Preallocate { len: end - self.next, extend: end == self.end };
        self.next += fs.update_file_range_disk(ino, self.next, range, unprivileged, false)? as u64;
        Ok(self.next == self.end)
    }
}

impl Drop for Preallocation {
    /// It is given up, and its caller can be one that was killed and does no more
    /// for it, so the service looks for its blocks. First its owner goes: the
    /// service passes over one that is under way, and nobody asks it again.
    fn drop(&mut self) {
        if self.owner.take().is_some() { super::writeback::request(); }
    }
}

/// A write that failed. `inode` links the blocks that it allocated, and the
/// bytes from `start` to `end` that are past the end of the file can be its.
#[derive(Clone, Copy)]
pub(super) struct Unfinished {
    number: u32,
    inode: Ext2Inode,
    start: u64,
    end: u64,
}

impl Ext2Fs {
    pub(super) fn write_file_range_disk(
        &mut self,
        inode_num: u32,
        offset: u64,
        data: &[u8],
        unprivileged: bool,
        mapped: bool,
    ) -> Result<usize, &'static str> {
        self.update_file_range_disk(inode_num, offset, file::RangeData::Write(data), unprivileged, mapped)
    }

    fn update_file_range_disk(
        &mut self,
        inode_num: u32,
        offset: u64,
        range: file::RangeData<'_>,
        unprivileged: bool,
        mapped: bool,
    ) -> Result<usize, &'static str> {
        self.check_shrink(inode_num)?;
        self.update_range(inode_num, offset, range, unprivileged, mapped)
    }

    /// The pages of a file with extents go to the disk, or its holes under them get
    /// their blocks (`DataFile`). Its size stays, so a shrink that still gives blocks
    /// behind the end back is none of its business.
    pub(super) fn store_mapped(&mut self, inode_num: u32, offset: u64, range: file::RangeData<'_>) -> Result<(), &'static str> {
        let (mut range, mut at, end) = (range, offset, offset + range.len());
        while at < end {
            at += self.update_range(inode_num, at, range, true, true)? as u64;
            range = file::RangeData::Preallocate { len: end - at, extend: false };
        }
        Ok(())
    }

    fn update_range(
        &mut self,
        inode_num: u32,
        offset: u64,
        range: file::RangeData<'_>,
        unprivileged: bool,
        mapped: bool,
    ) -> Result<usize, &'static str> {
        if range.len() == 0 {
            return Ok(0);
        }

        let end = offset.checked_add(range.len()).ok_or("File too large")?;
        // Read the inode
        let mut inode = self.read_inode(inode_num)?;
        if end > self.largest(inode.has_extents(&self.superblock)) {
            return Err("File too large");
        }

        // Verify it's a regular file
        if !inode.is_file() {
            return Err("Not a regular file");
        }
        inode.check_count()?;

        let mode_before = inode.i_mode;
        let blocks_before = inode.sectors();
        let size_before = inode.size();
        let times_before = (inode.i_mtime, inode.i_ctime);
        if unprivileged && (matches!(range, file::RangeData::Write(_))
            || (range.extends_file() && end > inode.size()))
        {
            inode.i_mode &= !content_privilege(inode.i_mode);
        }

        // Allocation updates the group counters. Publish their aggregate and
        // the descriptors once per write, including partial allocation failure.
        let free_before: u32 = self
            .block_groups
            .iter()
            .map(|group| group.bg_free_blocks_count as u32)
            .sum();
        let object = self.live_inodes.get(inode_num);
        let previous_epoch = object
            .as_ref()
            .map(|object| object.map.note_disk_write(self.write_epoch()));
        let written = match range {
            file::RangeData::Write(data) if mapped => file::write_mapped_file_range(
                self.device.as_ref(), &mut inode, &self.superblock,
                &mut self.block_groups, offset, data,
            ).map(|changed| file::Stored { changed, bytes: range.len() }),
            file::RangeData::Write(data) => file::write_file_range_tracked(
                self.device.as_ref(), &mut inode, &self.superblock,
                &mut self.block_groups, offset, data,
            ),
            file::RangeData::Preallocate { .. } => file::write_file_range_batched(
                self.device.as_ref(), &mut inode, &self.superblock,
                &mut self.block_groups, offset, range, false,
            ),
        };
        if written == Err(crate::block::BlockError::MetadataPublishFailed) {
            // The bitmap may have landed only in part. Do not publish inode
            // pointers or build another allocation on an uncertain bitmap.
            self.fail_writes();
            return Err("Failed to publish allocation metadata");
        }
        let free_after: u32 = self
            .block_groups
            .iter()
            .map(|group| group.bg_free_blocks_count as u32)
            .sum();
        let mut persisted = Ok(());
        // A block that was taken and given back leaves the count as it was, but not
        // what a descriptor says of its bitmap.
        let is_whole = matches!(written, Ok(stored) if stored.bytes == range.len());
        let counts_changed = free_before != free_after || self.superblock.s_free_blocks_count != free_after
            || (!is_whole && self.superblock.has_group_flags());
        if counts_changed {
            let on_disk = self.superblock.s_free_blocks_count;
            self.superblock.s_free_blocks_count = free_after;
            persisted = self
                .superblock
                .write_to(self.device.as_ref())
                .map_err(super::block_group::device_error("Failed to persist allocation count"))
                .and_then(|_| {
                    Ext2BlockGroupDesc::write_table(
                        self.device.as_ref(),
                        &self.superblock,
                        &self.block_groups,
                    )
                    .map_err(super::block_group::device_error("Failed to persist allocation groups"))
                });
            if persisted.is_err() {
                // The next write sees that the disk has the old counts.
                self.superblock.s_free_blocks_count = on_disk;
            }
        }

        // With a journal, blocks past the end of a file are to go if the power does.
        let is_past = matches!(range, file::RangeData::Preallocate { .. }) && self.device.is_journaled()
            && !inode.has_extents(&self.superblock);
        if is_past && end > inode.size() {
            self.join_list(inode_num, &mut inode)?;
        } else if is_past && range.extends_file() && inode.i_links_count != 0 {
            self.leave_list(inode_num, &mut inode)?;
        }

        // The bitmaps record the blocks allocated by this write, and the
        // inode links them even when the write failed part way (its size and
        // times change only on success). Persist those links on either
        // outcome, so a retry reuses the blocks instead of leaking them. If
        // the device does not take the inode either, `link` writes it later.
        let linked = inode
            .write_to(
                self.device.as_ref(),
                inode_num,
                &self.superblock,
                &self.block_groups,
            )
            .map_err(super::block_group::device_error("Failed to write inode"));
        if is_past && end > inode.size() {
            self.note_listed(inode_num)?;
        }
        // Without room for a block, none got bytes that the file does not have.
        let failed = persisted.is_err() || linked.is_err()
            || !matches!(written, Ok(_) | Err(BlockError::NoSpace));
        if (linked.is_err() && inode.sectors() != blocks_before) || (failed && end > size_before) {
            *self.unlinked.lock() = Some(Unfinished { number: inode_num, inode, start: offset, end });
        }
        let stored = written.map_err(|error| match error {
            crate::block::BlockError::NoSpace => "No free blocks available",
            crate::block::BlockError::OutOfMemory => "No memory for file write",
            _ => "Failed to write file data",
        })?;
        persisted?;
        linked?;

        if !stored.changed
            && mode_before == inode.i_mode
            && times_before == (inode.i_mtime, inode.i_ctime)
            && !counts_changed
        {
            if let (Some(object), Some(epoch)) = (object, previous_epoch) {
                object.map.restore_disk_epoch(epoch);
            }
        }
        self.live_inodes.publish_size(inode_num, inode.size());
        Ok(stored.bytes as usize)
    }

    /// The next file with preallocations that were given up and none under
    /// way, or `number` if it is one, and the work that takes the blocks past
    /// its end back. While another preallocation of the file is under way, what
    /// it has reserved is there too: the last one to end leaves the work.
    pub(super) fn given_up(&mut self, number: Option<u32>) -> Result<Option<(u32, Reclaim)>, &'static str> {
        loop {
            let under_way = |ino: u32| self.reserving.iter().any(|one| one.number == ino && one.owner.strong_count() != 0);
            let Some(ino) = self.reserving.iter().map(|one| one.number)
                .find(|&ino| number.is_none_or(|number| number == ino) && !under_way(ino))
            else {
                return Ok(None);
            };
            self.check_shrink(ino)?;
            self.check_data_io(ino)?;
            self.link()?;
            let inode = self.read_inode(ino)?;
            let named = self.sound_map(ino, &inode);
            if named.is_ok() || named == Err(super::reclaim::NAMED_TWICE) {
                self.reserving.retain(|one| one.number != ino);
            }
            let named = named?;
            // The blocks of a file without a name go with the file, and there can be
            // another that has something to give back.
            if inode.is_file() && inode.i_links_count != 0 {
                let keep = inode.size().div_ceil(self.superblock.block_size() as u64);
                return Ok(Some((ino, Reclaim::shrink(inode, keep, named))));
            }
        }
    }

    /// Finish a write that failed. Its blocks get their inode, if the device
    /// did not take that, so no block stays in use without an owner. What it
    /// wrote past the end of the file becomes zeros, as a file that grows later
    /// has zeros there. Every change of the mount and its clean mark ask for
    /// this first. The size and the times of the inode stay as they are.
    pub(super) fn link(&self) -> Result<(), &'static str> {
        let Some(Unfinished { number: ino, inode: linked, start, end }) = *self.unlinked.lock() else { return Ok(()) };
        let device = self.device.as_ref();
        let mut inode = Ext2Inode::read_from(device, ino, &self.superblock, &self.block_groups)
            .map_err(super::block_group::device_error("Failed to read inode"))?;
        inode.i_mode = linked.i_mode;
        inode.i_block = linked.i_block;
        inode.i_blocks = linked.i_blocks;
        inode.i_osd2 = linked.i_osd2;
        match file::zero_range(device, device, &inode, &self.superblock, start.max(inode.size()), end) {
            Ok(()) => {}
            Err(error @ (BlockError::OutOfMemory | BlockError::KillClaimed)) => {
                return Err(super::block_group::device_error("Failed to write file data")(error));
            }
            // One bad block must not keep the whole mount from changing.
            Err(error) => log::warn!("ext2: inode {}: a failed write stays past the end of the file: {}", ino, error),
        }
        inode.write_to(device, ino, &self.superblock, &self.block_groups)
            .map_err(super::block_group::device_error("Failed to write inode"))?;
        *self.unlinked.lock() = None;
        Ok(())
    }
}
