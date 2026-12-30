//! The list of orphans that ext3 and ext4 keep on the disk (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms", "Orphan file" and
//! "Inode Timestamps"): files without a name that a program still had open, and
//! files that were being made shorter. A mount ends both before anything else.
//!
//! `s_last_orphan` has the number of the first, and `i_dtime` of each that of the
//! next. ext4 can have a file with others.
//!
//! On a filesystem that is written by its journal, a file goes on the list with the
//! change that takes its last name, or that makes it shorter, and leaves it with the
//! last blocks that are given back (`Reclaim`). So nothing is lost where the power
//! goes between the two. What a mount finds there goes the same way.
//!
//! On an ext3 this driver puts no inode on the list. The last one is ended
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
use super::file::{count_tree_blocks, get_block_num, read_ext2_block, take_tail_blocks, write_ext2_block, write_pointer_blocks, zero_range};
use super::inode::{note_directory_freed, release_orphan_inode, Ext2Inode};
use super::reclaim::{Reclaim, ReclaimError, Shared, BATCH_BLOCKS};
use super::{errno::errno, ext4::{long, sum}, Ext2BlockGroupDesc, Ext2Fs};
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;

/// More than this are no list but damage.
const MOST: usize = 1 << 20;

/// `s_state`: "Orphans being recovered".
const ENDING: u16 = 4;

const NO_MEMORY: &str = "No memory for ext2 mount";
const FAILED: &str = "Failed to reclaim an orphan inode";
const UNWRITTEN: &str = "Failed to write ext2 superblock";
const DAMAGED: &str = "the file of orphans is damaged";
/// The last bytes of a block of the file with orphans: this, and a checksum.
const MAGIC: u32 = 0x0b10_ca04;

fn is_set(bitmap: &[u8], bit: u32) -> bool {
    bitmap[bit as usize / 8] & 1 << (bit % 8) != 0
}

impl Ext2Fs {
    pub(super) fn end_orphans(&mut self) -> Result<(), &'static str> {
        let first = self.superblock.last_orphan();
        if (first == 0 && self.superblock.orphan_file().is_none()) || self.is_read_only() {
            return Ok(());
        }
        let Some(list) = self.orphans(first)? else {
            log::warn!("ext4: the list of files without a name is damaged; read-only; check the disk with e2fsck");
            self.device.seal();
            return Ok(());
        };
        let ended = if self.device.has_log() { self.end_by_log(list) } else { self.end_list(&list) };
        match ended {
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

    /// `end_list` where changes go through the journal: each of them is whole.
    fn end_by_log(&mut self, list: Vec<u32>) -> Result<(), &'static str> {
        self.begin_log()?;
        // From here on in the order in which they came.
        self.listed = list;
        self.listed.reverse();
        self.take_listed_file()?;
        let count = self.listed.len();
        while let Some(&ino) = self.listed.last() {
            self.end_listed(ino)?;
        }
        self.end_log()?;
        log::info!("ext4: {} files without a name, or not yet as short as they were to be, are put in order", count);
        Ok(())
    }

    /// Put the inodes that the file with orphans has on the list instead.
    fn take_listed_file(&mut self) -> Result<(), &'static str> {
        let Some(file) = self.superblock.orphan_file() else { return Ok(()) };
        let inode = self.read_inode(file)?;
        let size = self.superblock.block_size();
        let seed = self.superblock.folder_seed(file, inode.i_generation);
        let mut block = [0; 4096];
        let block = &mut block[..size];
        for index in 0..(inode.size() / size as u64) as u32 {
            let place = get_block_num(self.device.as_ref(), &inode, &self.superblock, index).map_err(device_error(FAILED))?.ok_or(DAMAGED)?;
            read_ext2_block(self.device.as_ref(), place, size, block).map_err(device_error(FAILED))?;
            // The checksum has the block's number too.
            let check = |block: &[u8]| seed.map_or(0, |seed| sum(seed, &[&u64::from(place).to_le_bytes(), &block[..size - 8]]));
            if long(block, size - 8) != MAGIC || seed.is_some() && long(block, size - 4) != check(block) {
                return Err(DAMAGED);
            }
            for at in (0..size - 8).step_by(4) {
                let ino = long(block, at);
                if ino == 0 {
                    continue;
                }
                self.whole_step()?;
                if !self.listed.contains(&ino) {
                    let known = ino >= self.superblock.s_first_ino && ino <= self.superblock.s_inodes_count;
                    let mut inode = if known { self.read_inode(ino)? } else { return Err(DAMAGED) };
                    if inode.i_mode == 0 {
                        return Err(DAMAGED);
                    }
                    self.sound_map(ino, &inode)?;
                    self.join_list(ino, &mut inode)?;
                    self.write_inode_disk(ino, &inode)?;
                    self.note_listed(ino)?;
                }
                block[at..at + 4].fill(0);
                let sum = check(block);
                block[size - 4..].copy_from_slice(&sum.to_le_bytes());
                write_ext2_block(self.device.as_ref(), place, size, block).map_err(device_error(FAILED))?;
            }
        }
        self.superblock.empty_orphan_file();
        self.superblock.write_to(self.device.as_ref()).map_err(device_error(UNWRITTEN))
    }

    /// The filesystem is whole now, and there is room for the next step.
    fn whole_step(&self) -> Result<(), &'static str> {
        if self.device.has_room() {
            return Ok(());
        }
        self.device.close();
        self.device.make_room().map_err(device_error(FAILED))
    }

    fn end_listed(&mut self, ino: u32) -> Result<(), &'static str> {
        self.whole_step()?;
        let mut inode = self.read_inode(ino)?;
        let mut work = if inode.i_links_count == 0 {
            Reclaim::prepare(self, ino).map_err(|error| match error {
                ReclaimError::NoMemory => NO_MEMORY,
                ReclaimError::Abandon(error) => error,
                _ => FAILED,
            })?
        } else if inode.is_file() {
            let size = self.superblock.block_size() as u64;
            let keep = inode.size().div_ceil(size);
            // What a later write past the end would show.
            zero_range(self.device.as_ref(), self.device.as_ref(), &inode, &self.superblock, inode.size(), keep * size)
                .map_err(device_error(FAILED))?;
            Reclaim::shrink(inode, keep, self.sound_map(ino, &inode)?)
        } else {
            // Nothing else is made shorter: it only leaves the list.
            self.leave_list(ino, &mut inode)?;
            return self.write_inode_disk(ino, &inode);
        };
        loop {
            match work.finish(self, ino, &mut { BATCH_BLOCKS }) {
                Ok(true) => return Ok(()),
                Ok(false) => self.whole_step()?,
                Err(ReclaimError::NoMemory) => return Err(NO_MEMORY),
                Err(_) => return Err(FAILED),
            }
        }
    }

    /// `inode`, which is `ino` and is about to be written, gets its place on the list
    /// of orphans of a filesystem with a journal. `note_listed` follows that write.
    pub(super) fn join_list(&mut self, ino: u32, inode: &mut Ext2Inode) -> Result<(), &'static str> {
        if self.device.is_journaled() && !self.listed.contains(&ino) {
            self.listed.try_reserve(1).map_err(|_| NO_MEMORY)?;
            inode.i_dtime = self.superblock.last_orphan();
        }
        Ok(())
    }

    /// The disk leads to `ino`, which `join_list` has made the first on the list.
    pub(super) fn note_listed(&mut self, ino: u32) -> Result<(), &'static str> {
        if !self.device.is_journaled() || self.listed.contains(&ino) {
            return Ok(());
        }
        self.superblock.set_last_orphan(ino);
        self.listed.push(ino);
        self.superblock.write_to(self.device.as_ref()).map_err(|error| {
            // Nothing says that this one has no name.
            self.fail_writes();
            device_error(UNWRITTEN)(error)
        })
    }

    /// The one behind `ino` on the list, or 0.
    pub(super) fn next_listed(&self, ino: u32) -> u32 {
        let place = self.listed.iter().rposition(|listed| *listed == ino);
        place.and_then(|at| at.checked_sub(1)).map_or(0, |at| self.listed[at])
    }

    /// Take `ino` off the list, if it is there: the one before it leads to the one
    /// behind it. The caller writes `inode`.
    pub(super) fn leave_list(&mut self, ino: u32, inode: &mut Ext2Inode) -> Result<(), &'static str> {
        let Some(at) = self.listed.iter().rposition(|listed| *listed == ino) else { return Ok(()) };
        let next = self.next_listed(ino);
        match self.listed.get(at + 1).copied() {
            Some(before) => {
                let mut inode = self.read_inode(before)?;
                inode.i_dtime = next;
                self.write_inode_disk(before, &inode)?;
            }
            None => {
                self.superblock.set_last_orphan(next);
                self.superblock.write_to(self.device.as_ref()).map_err(device_error(UNWRITTEN))?;
            }
        }
        self.listed.remove(at);
        inode.i_dtime = 0;
        Ok(())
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

    /// The inodes of the list, or None if it is not one, or one of them has a map
    /// that gives no block back (`sound_map`).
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
            match self.sound_map(ino, &inode) {
                Ok(_) => {}
                Err(error) if errno(error).0 == ENOMEM => return Err(error),
                Err(_) => return Ok(None),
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
            inode = super::reclaim::mapped(inode, &self.superblock);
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
        loop {
            let tail = take_tail_blocks(self.device.as_ref(), &self.superblock, &inode, BATCH_BLOCKS, keep)
                .map_err(device_error(FAILED))?;
            self.release(&tail.blocks)?;
            self.sync()?;
            write_pointer_blocks(self.device.as_ref(), size, &tail.edits).map_err(device_error(FAILED))?;
            inode.i_block = tail.pointers;
            if tail.complete {
                break;
            }
            inode.add_blocks(&self.superblock, -(tail.blocks.len() as i64));
            self.write_inode_disk(ino, &inode)?;
        }
        let left = count_tree_blocks(self.device.as_ref(), &self.superblock, &inode).map_err(device_error(FAILED))?;
        inode.count_blocks(&self.superblock, left + u32::from(inode.i_file_acl != 0));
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
