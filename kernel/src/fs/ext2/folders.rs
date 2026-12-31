//! What ext4 has in folders besides what ext2 does (Linux kernel documentation,
//! "ext4 Data Structures and Algorithms", "Directory Entries"): counts of links
//! that end somewhere, a checksum at the end of each block, and an index, which
//! goes away when the folder is changed.
//!
//! The checksum of a block of names is in its last 12 bytes, which look like a
//! record without a name. A block of the index has another checksum in another
//! place, and is one empty record up to its end, or, the first block, the records
//! of `.` and `..`. So without the index these are blocks of names without the
//! checksum of one, and get it, at the latest before a name goes into them: a loss
//! of power can come after the index is gone and before that.

use super::block_group::device_error;
use super::ext4::{long, sum, word};
use super::file::{get_block_num, read_ext2_block, write_ext2_block_as};
use super::{Ext2Fs, Ext2Inode, Ext2Superblock, EXT2_FT_DIR, EXT2_INDEX_FL};
use crate::block::{write_behind::Role, BlockError};
use alloc::vec::Vec;

/// The most links that a folder counts. With more its count is 1. The
/// documentation has 64,999 here; e2fsck wants this, and with an index alone it
/// lets a folder keep the 1 that has fewer again.
const COUNTED: u16 = 65_000;

/// The bytes at the end of a block before its checksum.
const TAIL: &[u8; 8] = b"\0\0\0\0\x0c\0\0\xde";
/// The bytes that both take.
const TAIL_SIZE: usize = 12;

const NO_MEMORY: &str = "No memory for directory data";
const NOT_READ: &str = "Failed to read directory data";
const NOT_WRITTEN: &str = "Failed to write directory block";

/// Whether `record` is no room for a name, but the end of a block.
pub fn is_tail(record: &[u8]) -> bool {
    record.starts_with(TAIL)
}

/// Whether `block`, the `first` of its folder or another one, is a block of names
/// with the place for a checksum. Linux makes the first block the root of the index
/// with the end that it had as a block of names, so this one is known by the record
/// of `..`, which goes over that end, and by what is behind it: the length of the
/// index's own fields, 8.
pub(super) fn has_end(block: &[u8], first: bool) -> bool {
    let size = block.len();
    let is_node = long(block, 0) == 0 && word(block, 4) as usize == size;
    let is_root = first && word(block, 4) == 12 && word(block, 16) as usize == size - 12 && long(block, 24) == 0 && block[29] == 8;
    !is_node && !is_root && is_tail(&block[size - TAIL_SIZE..])
}

/// `has_end` for all blocks of `records`, a folder's from byte `base` on.
pub(super) fn have_ends(records: &[u8], base: usize, size: usize) -> bool {
    records.chunks_exact(size).enumerate().all(|(index, block)| has_end(block, base + index == 0))
}

/// Put the checksum into a block of names, if it has the place for one.
pub(super) fn finish(seed: u32, block: &mut [u8]) {
    let (records, tail) = block.split_at_mut(block.len() - TAIL_SIZE);
    if is_tail(tail) {
        tail[8..].copy_from_slice(&sum(seed, &[records]).to_le_bytes());
    }
}

/// Give the record at byte `at` of a block of names the rest of the block, but for
/// the end with a checksum if `seed` has the start of one.
pub(super) fn close(seed: Option<u32>, block: &mut [u8], at: usize) {
    let end = block.len() - if seed.is_some() { TAIL_SIZE } else { 0 };
    block[at + 4..at + 6].copy_from_slice(&((end - at) as u16).to_le_bytes());
    if let Some(seed) = seed {
        block[end..end + 8].copy_from_slice(TAIL);
        finish(seed, block);
    }
}

/// Lay down the names of `block` in `new`, behind one another and with the place
/// for a checksum behind them. False if they leave no room for that: then no room
/// for one more name is there either, whose record takes as much at least.
fn give_end(seed: u32, block: &[u8], new: &mut [u8]) -> Result<bool, &'static str> {
    new.fill(0);
    let (mut at, mut last) = (0, 0);
    for entry in super::dir::raw_entries(block) {
        let entry = entry?;
        let length = super::dir::required_entry_size(entry.name.len());
        if at + length > block.len() - TAIL_SIZE {
            return Ok(false);
        }
        super::dir::write_dir_entry(new, at, entry.inode, length as u16, entry.name, entry.file_type);
        (last, at) = (at, at + length);
    }
    close(Some(seed), new, last);
    Ok(true)
}

/// Blocks of a folder without the place for a checksum, with it.
struct Nodes {
    /// Where each is in the folder, and on the disk.
    places: Vec<(usize, u32)>,
    blocks: Vec<u8>,
}

impl Ext2Superblock {
    /// The start of the checksums of the blocks of a folder, if they have some.
    pub(super) fn folder_seed(&self, ino: u32, generation: u32) -> Option<u32> {
        Some(sum(self.seed()?, &[&ino.to_le_bytes(), &generation.to_le_bytes()]))
    }

    /// The count of links of a folder that had `links` and that gets one more
    /// folder, or None if it can have no more.
    pub(super) fn one_more(&self, links: u16) -> Option<u16> {
        match links {
            1 | COUNTED.. if self.counts_many_links() => Some(1),
            ..super::MAX_LINKS => Some(links + 1),
            _ => self.counts_many_links().then_some(links + 1),
        }
    }
}

impl Ext2Fs {
    /// The links of folder `dir`, counted where its count does not tell them.
    fn links(&self, dir: &Ext2Inode) -> Result<u32, &'static str> {
        if dir.i_links_count != 1 || !self.superblock.counts_many_links() {
            return Ok(dir.i_links_count.into());
        }
        let records = self.read_directory(dir)?;
        // The name that leads here and `.`, and `..` of each folder in it.
        let mut links = 2;
        for entry in super::dir::raw_entries(&records) {
            let entry = entry?;
            links += u32::from(entry.name != b"." && entry.name != b".." && entry.file_type == EXT2_FT_DIR);
        }
        Ok(links)
    }

    /// The count of links of the folder `dir`, which loses a folder.
    pub(super) fn one_less(&self, dir: &Ext2Inode) -> Result<u16, &'static str> {
        Ok(counted(self.links(dir)?.checked_sub(1).ok_or("Corrupt parent link count")?))
    }

    /// Take the index of the directory `ino` away before its records change:
    /// this driver does not keep one, and an index that misses a name, or
    /// whose root an entry took the place of, is damage to whoever reads it.
    /// A complete change of its own, on the disk before any that needs it: the
    /// records say everything that the index did. A disk with a write cache may
    /// keep a later write and lose this one, so it is flushed. If that fails, the
    /// flag goes back, for the next change to try again. `inode` is the caller's
    /// copy, and `data` its records from a byte of the directory on.
    ///
    /// Then the blocks that the index had get the place for a checksum, and so do
    /// those in `data` that have none.
    pub(super) fn drop_index(&mut self, ino: u32, inode: &mut Ext2Inode, data: (usize, &mut [u8])) -> Result<(), &'static str> {
        let nodes = self.nodes(ino, inode, (data.0, &*data.1))?;
        // With a journal the two are one step, and this is a whole state before it.
        let (is_journaled, count) = (self.device.is_journaled(), nodes.places.len());
        if is_journaled && !self.device.has_room_beside(count) {
            self.device.close();
            self.device.make_room_beside(count).map_err(device_error(NOT_WRITTEN))?;
            if !self.device.has_room_beside(count) {
                return Err(NOT_WRITTEN);
            }
        }
        if inode.i_flags & EXT2_INDEX_FL != 0 {
            let mut plain = *inode;
            plain.i_flags &= !EXT2_INDEX_FL;
            plain.i_links_count = counted(self.links(inode)?);
            if let Err(error) = self.write_inode(ino, &plain).and_then(|()| if is_journaled { Ok(()) } else { self.sync() }) {
                if self.write_inode(ino, inode).is_err() {
                    self.fail_writes();
                }
                return Err(error);
            }
            *inode = plain;
        }
        if nodes.places.is_empty() {
            return Ok(());
        }
        // How much room a block has is another now.
        drop(self.dir_names.take(inode));
        let size = self.superblock.block_size();
        for ((index, block), bytes) in nodes.places.iter().zip(nodes.blocks.chunks_exact(size)) {
            let written = if is_journaled || self.device.has_room() { Ok(()) } else { self.device.make_room() }
                .and_then(|()| write_ext2_block_as(self.device.as_ref(), Role::Alone, *block, size, bytes));
            if let Err(error) = written {
                // Its names are all there, but some blocks have no checksum.
                self.fail_writes();
                return Err(device_error(NOT_WRITTEN)(error));
            }
            if let Some(copy) = (index * size).checked_sub(data.0).and_then(|at| data.1.get_mut(at..at + size)) {
                copy.copy_from_slice(bytes);
            }
        }
        Ok(())
    }

    /// The blocks of directory `ino` that are to get the place for a checksum: of
    /// all of them if it has an index, and else of those in `data`, its records from
    /// a byte of it on. None where blocks have no checksums.
    fn nodes(&self, ino: u32, inode: &Ext2Inode, data: (usize, &[u8])) -> Result<Nodes, &'static str> {
        let mut nodes = Nodes { places: Vec::new(), blocks: Vec::new() };
        let (Some(seed), size) = (self.superblock.folder_seed(ino, inode.i_generation), self.superblock.block_size()) else { return Ok(nodes) };
        let indexed = inode.i_flags & EXT2_INDEX_FL != 0;
        let blocks = if indexed { 0..inode.size().div_ceil(size as u64) as usize } else { data.0 / size..(data.0 + data.1.len()) / size };
        let failed = |error| if error == BlockError::OutOfMemory { NO_MEMORY } else { NOT_READ };
        let (mut block, mut new) = ([0; 4096], [0; 4096]);
        let (block, new) = (&mut block[..size], &mut new[..size]);
        for index in blocks {
            let place = || get_block_num(self.device.as_ref(), inode, &self.superblock, index as u32).map_err(failed)?.ok_or(NOT_READ);
            let is_root = indexed && index == 0;
            if indexed {
                read_ext2_block(self.device.as_ref(), place()?, size, block).map_err(failed)?;
            } else {
                block.copy_from_slice(&data.1[index * size - data.0..][..size]);
            }
            if !is_root && has_end(block, index == 0) {
                continue;
            }
            // `..` is behind the 12 bytes of `.`.
            if is_root && (word(block, 4) as usize != TAIL_SIZE || !block[TAIL_SIZE + 6..].starts_with(&[2, EXT2_FT_DIR, b'.', b'.'])) {
                return Err("Corrupt directory entry");
            }
            if !give_end(seed, block, new)? {
                continue;
            }
            nodes.places.try_reserve(1).and_then(|()| nodes.blocks.try_reserve(size)).map_err(|_| NO_MEMORY)?;
            nodes.places.push((index, place()?));
            nodes.blocks.extend_from_slice(new);
        }
        Ok(nodes)
    }
}

/// The count of a folder with `links` links.
fn counted(links: u32) -> u16 {
    if links > COUNTED.into() { 1 } else { links as u16 }
}
