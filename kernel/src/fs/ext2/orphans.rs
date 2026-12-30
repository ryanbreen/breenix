//! The list of orphans that ext3 and ext4 keep on the disk (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms", "Orphan file" and
//! "Inode Timestamps"): files without a name that a program still had open, and
//! files that were being made shorter. A mount ends both before anything else.
//!
//! `s_last_orphan` has the number of the first, and `i_dtime` of each that of the
//! next. This driver never puts an inode on the list. The last one is ended
//! first, and so leaves the list: a mount after a loss of power finds the others.
//! What is given back is marked free before the inode lets go of it, and nothing
//! is handed out before all of this is over. So nothing is lost by a cut, and to
//! end an inode twice does no harm. What is free is counted again after a cut, so
//! the mark for that (`ENDING`) is on the disk before the first change.
//!
//! A list that cannot be read, or an inode that cannot be ended, keeps the list,
//! and nothing is written from then on: blocks that are marked free could still
//! have a pointer, so nothing may be handed out.
//!
//! On a filesystem that is mounted read-only the list stays for one who can write
//! it.

use super::block_group::{device_error, OrphanBlockRelease};
use super::groups::read_map;
use super::file::{count_tree_blocks, take_tail_blocks, write_pointer_blocks, zero_range};
use super::inode::{note_directory_freed, release_orphan_inode};
use super::reclaim::{Shared, BATCH_BLOCKS};
use super::{errno::errno, Ext2BlockGroupDesc, Ext2Fs};
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;

/// More than this are no list but damage.
const MOST: usize = 1 << 20;

/// `s_state`: "Orphans being recovered".
const ENDING: u16 = 4;

const NO_MEMORY: &str = "No memory for ext2 mount";
const FAILED: &str = "Failed to reclaim an orphan inode";
const UNWRITTEN: &str = "Failed to write ext2 superblock";

fn is_set(bitmap: &[u8], bit: u32) -> bool {
    bitmap[bit as usize / 8] & 1 << (bit % 8) != 0
}

impl Ext2Fs {
    pub(super) fn end_orphans(&mut self) -> Result<(), &'static str> {
        let first = self.superblock.last_orphan();
        if first == 0 || self.is_read_only() {
            return Ok(());
        }
        let Some(list) = self.orphans(first)? else {
            log::warn!("ext4: the list of files without a name is damaged; read-only; check the disk with e2fsck");
            self.device.seal();
            return Ok(());
        };
        match self.end_list(&list) {
            Err(error) if errno(error).0 != ENOMEM => {
                log::warn!("ext4: the files without a name are not put in order: {}; read-only; check the disk with e2fsck", error);
                // What is done is whole, as far as the disk takes it.
                let _ = self.sync();
                self.device.seal();
                Ok(())
            }
            ended => ended,
        }
    }

    fn end_list(&mut self, list: &[u32]) -> Result<(), &'static str> {
        if self.superblock.s_state & ENDING != 0 {
            self.recount(list)?;
        }
        self.superblock.s_state |= ENDING;
        self.superblock.write_to(self.device.as_ref()).map_err(device_error(UNWRITTEN))?;
        self.sync()?;
        for &ino in list.iter().rev() {
            self.end_orphan(ino)?;
        }
        Ext2BlockGroupDesc::write_table(self.device.as_ref(), &self.superblock, &self.block_groups)
            .map_err(device_error("Failed to persist allocation groups"))?;
        self.sync()?;
        self.superblock.set_last_orphan(0);
        self.superblock.s_state &= !ENDING;
        self.superblock.write_to(self.device.as_ref()).map_err(device_error(UNWRITTEN))?;
        self.sync()?;
        if !list.is_empty() {
            log::info!("ext4: {} files without a name, or not yet as short as they were to be, are put in order", list.len());
        }
        Ok(())
    }

    /// The inodes of the list, or None if it is not one.
    fn orphans(&self, first: u32) -> Result<Option<Vec<u32>>, &'static str> {
        let mut list = Vec::new();
        // An inode that comes again is found by the last one at a power of two.
        let (mut ino, mut mark) = (first, 0);
        while ino != 0 {
            let inode = match self.read_inode(ino) {
                Ok(inode) => inode,
                Err(error) if errno(error).0 == ENOMEM => return Err(error),
                Err(_) => return Ok(None),
            };
            if ino == mark || ino < self.superblock.s_first_ino || inode.i_mode == 0 || list.len() == MOST {
                return Ok(None);
            }
            if inode.i_dtime > self.superblock.s_inodes_count && self.superblock.s_state & ENDING != 0 {
                // It is ended, and so are those behind it.
                break;
            }
            list.try_reserve(1).map_err(|_| NO_MEMORY)?;
            list.push(ino);
            if list.len().is_power_of_two() {
                mark = ino;
            }
            ino = inode.i_dtime;
        }
        Ok(Some(list))
    }

    /// Count again what is in use. An earlier mount that did not come to the end
    /// of `list` can have given something back without its count.
    fn recount(&mut self, list: &[u32]) -> Result<(), &'static str> {
        let (size, superblock) = (self.superblock.block_size(), self.superblock);
        let mut bitmap = [0; 4096];
        for index in 0..self.block_groups.len() {
            let mut group = self.block_groups[index];
            let before = index as u32 * superblock.s_blocks_per_group + superblock.s_first_data_block;
            let blocks = superblock.s_blocks_per_group.min(superblock.s_blocks_count.saturating_sub(before));
            let read = |inodes, bitmap: &mut [u8]| read_map(self.device.as_ref(), &superblock, &self.block_groups, index, inodes, bitmap);
            if !read(false, &mut bitmap[..size]).map_err(device_error("Failed to read block bitmap"))? {
                continue;
            }
            group.bg_free_blocks_count = (0..blocks).filter(|bit| !is_set(&bitmap, *bit)).count() as u16;
            if !read(true, &mut bitmap[..size]).map_err(device_error("Failed to read inode bitmap"))? {
                continue;
            }
            let inodes = 0..superblock.s_inodes_per_group;
            group.bg_free_inodes_count = inodes.clone().filter(|bit| !is_set(&bitmap, *bit)).count() as u16;
            let first = (index as u32).saturating_mul(inodes.end).saturating_add(1);
            // Most groups gave no folder back.
            let own = |ino: &u32| ino.checked_sub(first).is_some_and(|bit| bit < inodes.end);
            let mut has_folder = false;
            for ino in list.iter().filter(|ino| own(ino)) {
                has_folder |= self.read_inode(*ino)?.is_dir();
            }
            if has_folder {
                group.bg_used_dirs_count = 0;
                for bit in inodes.filter(|bit| is_set(&bitmap, *bit)) {
                    group.bg_used_dirs_count += u16::from(self.read_inode(first + bit)?.is_dir());
                }
            }
            self.block_groups[index] = group;
        }
        self.superblock.count_free(&self.block_groups);
        Ok(())
    }

    fn end_orphan(&mut self, ino: u32) -> Result<(), &'static str> {
        let mut inode = self.read_inode(ino)?;
        let (is_gone, size) = (inode.i_links_count == 0, self.superblock.block_size());
        let (mut keep, mut attributes) = (0, None);
        if is_gone {
            // The words of others are no block numbers.
            if !(inode.is_file() || inode.is_dir() || (inode.is_symlink() && !inode.is_fast_link(&self.superblock))) {
                inode.i_block = [0; 15];
            }
            attributes = Shared::read(self, inode.i_file_acl)?;
            if attributes.as_ref().is_some_and(|shared| shared.sharers() <= 1) {
                self.release(&[inode.i_file_acl])?;
                attributes = None;
            }
            (inode.i_file_acl, inode.i_size, inode.i_dir_acl) = (0, 0, 0);
            if release_orphan_inode(self.device.as_ref(), ino, &self.superblock, &mut self.block_groups, &mut false)? {
                self.superblock.increment_free_inodes();
                if inode.is_dir() {
                    note_directory_freed(ino, &self.superblock, &mut self.block_groups);
                }
            }
            if inode.is_dir() {
                // Later nothing tells `recount` that this was a folder.
                Ext2BlockGroupDesc::write_table(self.device.as_ref(), &self.superblock, &self.block_groups)
                    .map_err(device_error(FAILED))?;
            }
        } else if !inode.is_file() {
            // Nothing else is made shorter: it only leaves the list.
            inode.i_dtime = 0;
            return self.write_inode_disk(ino, &inode);
        } else {
            keep = inode.size().div_ceil(size as u64);
            // What a later write past the end would show.
            zero_range(self.device.as_ref(), self.device.as_ref(), &inode, &self.superblock, inode.size(), keep * size as u64)
                .map_err(device_error(FAILED))?;
        }
        let mut most = self.superblock.s_blocks_count as usize;
        loop {
            let tail = take_tail_blocks(self.device.as_ref(), &self.superblock, inode.i_block, BATCH_BLOCKS, keep)
                .map_err(device_error(FAILED))?;
            most = most.saturating_sub(tail.blocks.len());
            if most == 0 {
                // One block is there again and again.
                return Err("an inode has more blocks than the filesystem");
            }
            self.release(&tail.blocks)?;
            self.sync()?;
            write_pointer_blocks(self.device.as_ref(), size, &tail.edits).map_err(device_error(FAILED))?;
            inode.i_block = tail.pointers;
            if tail.complete {
                break;
            }
            inode.i_blocks = inode.i_blocks.saturating_sub((tail.blocks.len() * size / 512) as u32);
            self.write_inode_disk(ino, &inode)?;
        }
        let left = count_tree_blocks(self.device.as_ref(), &self.superblock, inode.i_block).map_err(device_error(FAILED))?;
        inode.i_blocks = (left + u32::from(inode.i_file_acl != 0)) * (size / 512) as u32;
        inode.i_dtime = if is_gone { crate::time::current_unix_time() as u32 } else { 0 };
        self.write_inode_disk(ino, &inode)?;
        if let Some(mut shared) = attributes {
            // Rather one too many than one too few: that would free it for all.
            self.sync()?;
            shared.leave(self)?;
        }
        Ok(())
    }

    /// Mark `blocks` free.
    fn release(&mut self, mut blocks: &[u32]) -> Result<(), &'static str> {
        while !blocks.is_empty() {
            if !self.device.has_room() {
                self.device.make_room().map_err(device_error(FAILED))?;
            }
            let mut release = OrphanBlockRelease::prepare(self.device.as_ref(), blocks, &self.superblock, &self.block_groups)?;
            let (count, freed) =
                release.publish(self.device.as_ref(), blocks, &self.superblock, &mut self.block_groups, &mut blocks.len())?;
            self.superblock.increment_free_blocks(freed);
            blocks = &blocks[count..];
        }
        Ok(())
    }
}
