//! Namespace changes as planned writes, and growing a directory that has no
//! room for a new entry.
//!
//! A namespace change (a name added, removed or moved, an inode created or
//! unlinked) is planned in full before the disk changes: every block and inode
//! it writes, with the bytes each replaces, and every allocation the plan
//! needs. The plan then runs in order. When a write fails, it and the writes
//! before it are rewritten with their old bytes, last first, so a write that
//! landed in part is undone with the rest and the tree is left as it was.
//! When one of those rewrites fails too, the tree cannot be restored: the
//! mount records the error in its superblock and refuses every later write.
//!
//! Only the directory blocks whose records change are written, so the writes
//! of a change do not grow with the directory.
use super::{block_group, dir, file, inode::Behind, Ext2BlockGroupDesc, Ext2Fs, Ext2Inode, Ext2Superblock, EXT2_INDEX_FL};
use crate::block::{write_behind::Role, BlockError};
use alloc::vec::Vec;
use super::directory_extension::Extension;

/// One planned write and what undoing it restores.
pub(super) enum Write<'a> {
    /// A block, what it is, and the bytes it held.
    Block {
        role: Role,
        block: u32,
        old: &'a [u8],
        new: &'a [u8],
    },
    /// A block the plan allocated, which nothing reaches until a later write
    /// of the plan links it. Undoing the plan clears its bitmap bit, so the
    /// block has nothing to restore.
    Fresh { block: u32, new: &'a [u8] },
    /// An inode, and the inode it replaced.
    Inode {
        ino: u32,
        old: Ext2Inode,
        new: Ext2Inode,
    },
    /// An inode that a new file takes, and what it held.
    New {
        ino: u32,
        old: Ext2Inode,
        new: Ext2Inode,
    },
    /// The free counts after the plan, in the superblock and the group
    /// descriptors. The mount's own copies change only once the whole plan
    /// has been written, so undoing this writes those.
    Counts {
        superblock: &'a Ext2Superblock,
        groups: &'a [Ext2BlockGroupDesc],
    },
}

/// A copy for a plan to edit or point at, made before the disk changes.
pub(super) fn copy<T: Copy>(items: &[T]) -> Result<Vec<T>, &'static str> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(items.len())
        .map_err(|_| "No memory for namespace image")?;
    copy.extend_from_slice(items);
    Ok(copy)
}

impl Ext2Fs {
    /// Perform planned writes in order. When one fails, it and the writes
    /// before it are rewritten with their old bytes, last first, and the
    /// result is `error`. When one of those rewrites fails too, the tree is
    /// between two states and stays so: the mount writes nothing more.
    ///
    /// An inode is put back with every byte that it had, its attributes and the
    /// fractions of its times among them, as its write found them.
    pub(super) fn commit_writes(&mut self, writes: &[Write], error: &'static str) -> Result<(), &'static str> {
        let size = self.superblock.inode_size();
        let inodes = writes.iter().filter(|write| write.is_inode()).count();
        let mut held = Vec::new();
        held.try_reserve_exact(inodes * size).map_err(|_| "No memory for directory write plan")?;
        for (done, write) in writes.iter().enumerate() {
            let before = held.len();
            if self.apply(write, &mut held).is_err() {
                // The failed write may have landed in part, so it is undone
                // with the rest. Undoing stops at the first rewrite that
                // fails, so what stays on disk is a prefix of the plan: the
                // state a crash there leaves, with counts high, never low.
                // An inode that could not be read was not written.
                let landed = !write.is_inode() || held.len() != before;
                self.take_back_writes(&writes[..done + usize::from(landed)], &held);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Undo `writes`, last first. `held` has the bytes of their inodes.
    fn take_back_writes(&mut self, writes: &[Write], held: &[u8]) {
        let mut held = held.rchunks_exact(self.superblock.inode_size());
        if !writes.iter().rev().all(|write| self.undo(write, &mut held).is_ok()) {
            self.fail_writes();
        }
    }

    /// Plan the writes of the blocks of directory `dir` that differ between
    /// `old` and `new`, its bytes from `base` on, the block holding byte `first`
    /// of them first. `role` says whether names go or come. Mapping a block
    /// can read and allocate, so plans are made before the disk changes. The
    /// mount forgets where the directory's names are.
    pub(super) fn plan_blocks<'a>(
        &self,
        dir: &Ext2Inode,
        base: usize,
        old: &'a [u8],
        new: &'a [u8],
        first: usize,
        role: Role,
        writes: &mut Vec<Write<'a>>,
    ) -> Result<(), &'static str> {
        let block_size = self.superblock.block_size();
        if block_size == 0 || old.len() != new.len() || old.len() % block_size != 0 {
            return Err("Invalid directory write plan");
        }
        drop(self.dir_names.take(dir));
        let base = base / block_size;
        let blocks = old.len() / block_size;
        let first = first / block_size;
        let order = core::iter::once(first).chain((0..blocks).filter(|index| *index != first));
        for index in order.filter(|index| *index < blocks) {
            let range = index * block_size..(index + 1) * block_size;
            if old[range.clone()] == new[range.clone()] {
                continue;
            }
            let block = file::get_block_num(self.device.as_ref(), dir, &self.superblock, (base + index) as u32)
                .map_err(|e| {
                    if e == BlockError::OutOfMemory {
                        "No memory for directory addressing"
                    } else {
                        "Failed to read directory addressing"
                    }
                })?
                .ok_or("No space for directory data")?;
            writes
                .try_reserve(1)
                .map_err(|_| "No memory for directory write plan")?;
            writes.push(Write::Block {
                role,
                block,
                old: &old[range.clone()],
                new: &new[range],
            });
        }
        Ok(())
    }

    /// Perform one planned write. `held` gets the bytes that an inode had.
    fn apply(&mut self, write: &Write, held: &mut Vec<u8>) -> Result<(), ()> {
        let size = self.superblock.block_size();
        match write {
            Write::Block { role, block, new, .. } => {
                file::write_ext2_block_as(self.device.as_ref(), *role, *block, size, new).map_err(|_| ())
            }
            Write::Fresh { block, new } => {
                file::write_ext2_block_as(self.device.as_ref(), Role::Data, *block, size, new).map_err(|_| ())
            }
            Write::Inode { ino, new, .. } => self.write_inode_as(*ino, new, Behind::Stays, Some(held)).map_err(|_| ()),
            Write::New { ino, new, .. } => self.write_inode_as(*ino, new, Behind::Goes, Some(held)).map_err(|_| ()),
            Write::Counts { superblock, groups } => self.write_counts(superblock, groups, &self.block_groups),
        }
    }

    /// Restore what one planned write replaced. The last of `held` is the bytes
    /// of its inode, if it is one's.
    fn undo<'a>(&mut self, write: &Write, held: &mut impl Iterator<Item = &'a [u8]>) -> Result<(), ()> {
        match write {
            Write::Block { block, old, .. } => {
                file::write_ext2_block(self.device.as_ref(), *block, self.superblock.block_size(), old).map_err(|_| ())
            }
            Write::Fresh { .. } => Ok(()),
            Write::Inode { ino, old, .. } | Write::New { ino, old, .. } => {
                let raw = held.next().ok_or(())?;
                Ext2Inode::restore(self.device.as_ref(), *ino, &self.superblock, &self.block_groups, raw, old).map_err(|_| ())
            }
            Write::Counts { groups, .. } => self.write_counts(&self.superblock, &self.block_groups, groups),
        }
    }

    /// The free counts in `superblock` and in the `groups` that differ from `previous`.
    fn write_counts(
        &self,
        superblock: &Ext2Superblock,
        groups: &[Ext2BlockGroupDesc],
        previous: &[Ext2BlockGroupDesc],
    ) -> Result<(), ()> {
        Ext2BlockGroupDesc::write_table_changed(self.device.as_ref(), superblock, groups, previous).map_err(|_| ())?;
        superblock.write_to(self.device.as_ref()).map_err(|_| ())
    }
}

impl Write<'_> {
    fn is_inode(&self) -> bool {
        matches!(self, Write::Inode { .. } | Write::New { .. })
    }
}

impl Ext2Fs {
    /// Take the index of the directory `ino` away before its records change:
    /// this driver does not keep one, and an index that misses a name, or
    /// whose root an entry took the place of, is damage to whoever reads it.
    /// A complete change of its own, on the disk before any that needs it: the
    /// records say everything that the index did. A disk with a write cache may
    /// keep a later write and lose this one, so it is flushed. If that fails, the
    /// flag goes back, for the next change to try again. `inode` is the caller's copy.
    pub(super) fn drop_index(&mut self, ino: u32, inode: &mut Ext2Inode) -> Result<(), &'static str> {
        if inode.i_flags & EXT2_INDEX_FL == 0 {
            return Ok(());
        }
        let mut plain = *inode;
        plain.i_flags &= !EXT2_INDEX_FL;
        if let Err(error) = self.write_inode(ino, &plain).and_then(|()| self.sync()) {
            if self.write_inode(ino, inode).is_err() {
                self.fail_writes();
            }
            return Err(error);
        }
        *inode = plain;
        Ok(())
    }

    /// Make room in the directory `dir_ino` for an entry with a `name_len`-byte name,
    /// which takes the directory's index away (`drop_index`).
    /// `data` holds the directory's records from byte `base` on, to its end unless one of
    /// them has room, and `inode` is the caller's copy of its inode.
    /// When no record has room, the directory gets one more block holding a single empty
    /// record: the block is written first, then linked at the directory's end with the
    /// size grown, so the directory on disk is whole at every step and stays valid whether
    /// or not the caller's insertion then succeeds. `data` and `inode` are updated to match.
    pub(super) fn make_directory_room(
        &mut self,
        dir_ino: u32,
        inode: &mut Ext2Inode,
        base: usize,
        data: &mut Vec<u8>,
        name_len: usize,
    ) -> Result<(), &'static str> {
        self.drop_index(dir_ino, inode)?;
        if dir::has_room(data, name_len)? {
            return Ok(());
        }
        let size = self.superblock.block_size();
        let end = base + data.len();
        if size > 4096 || end as u64 != inode.size() || end % size != 0 {
            return Err("Corrupt directory size");
        }
        let logical = u32::try_from(end / size).map_err(|_| "No space in directory")?;
        let new_size = u32::try_from(end + size).map_err(|_| "No space in directory")?;
        data.try_reserve_exact(size)
            .map_err(|_| "No memory for directory data")?;
        // One empty record spanning the block: inode 0, rec_len the block size.
        let mut record = [0u8; 4096];
        record[4..6].copy_from_slice(&(size as u16).to_le_bytes());

        let mut groups = Vec::new();
        groups.try_reserve_exact(self.block_groups.len()).map_err(|_| "No memory for directory transaction")?;
        groups.extend_from_slice(&self.block_groups);
        let transaction = Extension::new(self.device.as_ref(), &self.superblock, &groups)?;
        let block = block_group::allocate_data_block(&transaction, &self.superblock, &mut groups)
            .map_err(|e| if e == "No free blocks available" { "No space for another directory block" } else { e })?;
        let mut grown = *inode;
        file::write_ext2_block(&transaction, block, size, &record[..size])
            .map_err(block_group::device_error("Failed to write directory block"))?;
        file::set_block_num(&transaction, &mut grown, &self.superblock, &mut groups, logical, block)
            .map_err(|e| if e == BlockError::NoSpace { "No space for directory addressing" } else { block_group::device_error("Failed to link directory block")(e) })?;
        grown.i_blocks = { grown.i_blocks }.wrapping_add((size / 512) as u32);
        grown.i_size = new_size;
        grown.write_to(&transaction, dir_ino, &self.superblock, &groups)
            .map_err(block_group::device_error("Failed to write inode"))?;
        let mut sb = self.superblock;
        sb.s_free_blocks_count = groups.iter().map(|group| group.bg_free_blocks_count as u32).sum();
        sb.write_to(&transaction).map_err(block_group::device_error("Failed to write superblock"))?;
        Ext2BlockGroupDesc::write_table(&transaction, &sb, &groups)
            .map_err(block_group::device_error("Failed to write block group descriptors"))?;
        let order = transaction.block_order(grown.i_block, logical, block)
            .map_err(block_group::device_error("Failed to verify directory addressing"))?;
        if let Err(restored) = transaction.publish(&order) {
            if !restored {
                // Their bits can be clear all the same.
                for block in order.into_iter().filter(|block| *block != 0) {
                    super::reclaim::hold(self.device.as_ref(), false, block);
                }
                self.block_groups = groups;
                self.superblock = sb;
                return Err("Failed to restore directory extension; allocations retained");
            }
            return Err("Failed to publish directory extension");
        }
        self.block_groups = groups;
        self.superblock = sb;
        if let Some(object) = self.live_inodes.get(dir_ino) {
            object.map.note_disk_write(self.write_epoch());
        }
        *inode = grown;
        self.dir_names.grew(inode, logical as usize, &record[..size]);
        data.extend_from_slice(&record[..size]);
        Ok(())
    }
}
