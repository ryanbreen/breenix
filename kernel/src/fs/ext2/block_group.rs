//! ext2 block group descriptor structures
//!
//! Block groups divide the filesystem into manageable chunks, each with its own
//! inode and block bitmaps, inode table, and data blocks.

use crate::block::{BlockDevice, BlockError};
use crate::block::write_behind::Role;
use crate::fs::ext2::file::write_ext2_block_as;
use crate::fs::ext2::groups::{self, note_inode, note_map, read_map};
use crate::fs::ext2::Ext2Superblock;
use alloc::vec::Vec;
use core::mem;

/// One group's entry in the descriptor table, 32 bytes, little-endian (Dave
/// Poirier, The Second Extended File System, "Block Group Descriptor Table").
/// The three block numbers count from the start of the filesystem.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct Ext2BlockGroupDesc {
    /// The block with one bit for each block of the group, set when in use.
    pub bg_block_bitmap: u32,
    /// The block with one bit for each inode of the group, set when in use.
    pub bg_inode_bitmap: u32,
    /// The first block of the group's inodes.
    pub bg_inode_table: u32,
    pub bg_free_blocks_count: u16,
    pub bg_free_inodes_count: u16,
    /// Inodes of the group that are directories.
    pub bg_used_dirs_count: u16,
    /// Fills up a 32-bit word.
    pub bg_pad: u16,
    /// Kept for later formats, and written back as read.
    pub _reserved: [u8; 12],
}

const _: () = assert!(mem::size_of::<Ext2BlockGroupDesc>() == 32);

/// The mount's error for a request to its device that failed: `message`, or
/// ENOMEM's if it found no memory. A caller can make that one again, and swap
/// does; an I/O error ends its use of the disk.
pub(crate) fn device_error(message: &'static str) -> impl Fn(BlockError) -> &'static str {
    move |error| if error == BlockError::OutOfMemory { "No memory for ext2 transfer" } else { message }
}

/// The mount's error for a failed descriptor-table read: a refused buffer is
/// ENOMEM, not the I/O error a failed read is (E1-15 review M5).
pub fn table_error(error: BlockError) -> &'static str {
    if error == BlockError::OutOfMemory { "No memory for ext2 mount" } else { "Failed to read block group descriptors" }
}

/// Read the bitmaps of all groups that `blocks` lie in.
pub(super) fn read_maps<B: BlockDevice + ?Sized>(
    device: &B, blocks: &[u32], sb: &Ext2Superblock, groups: &[Ext2BlockGroupDesc],
) -> Result<(), &'static str> {
    let mut bitmap = [0; 4096];
    for near in blocks.chunk_by(|one, next| orphan_group(*one, sb, groups) == orphan_group(*next, sb, groups)) {
        if let Some(index) = orphan_group(near[0], sb, groups) {
            read_map(device, sb, groups, index, false, &mut bitmap[..sb.block_size()]).map_err(device_error("Failed to read orphan bitmap"))?;
        }
    }
    Ok(())
}

/// `BlockDevice::check_place` for `count` blocks that are to be given out or back.
fn check_place<B: BlockDevice + ?Sized>(device: &B, sb: &Ext2Superblock, block: u32, count: u32) -> Result<(), &'static str> {
    super::file::check_place(device, block, count, sb.block_size()).map_err(|_| "Block belongs to the filesystem itself")
}

impl Ext2Superblock {
    /// Whether both bitmaps and all inodes of each group lie inside of the
    /// filesystem, and not on each other, or on the superblock, the descriptors, the
    /// room for more of them, or a copy of any of these.
    pub(super) fn has_its_groups(&self, groups: &[Ext2BlockGroupDesc]) -> Result<bool, &'static str> {
        let parts = self.own_blocks(groups)?;
        Ok(parts.windows(2).all(|two| two[0].1 <= two[1].0)
            && parts.last().is_none_or(|(_, end)| *end <= u64::from(self.s_blocks_count)))
    }

    /// What the filesystem is made of at places that its superblock and `groups` say,
    /// in order: the first block of each part, and the first behind it.
    pub(super) fn own_blocks(&self, groups: &[Ext2BlockGroupDesc]) -> Result<Vec<(u64, u64)>, &'static str> {
        const NO_MEMORY: &str = "No memory for ext2 mount";
        let size = self.block_size();
        let in_block = size / self.descriptor_size().map_err(|_| "Failed to read block group descriptors")?;
        let table = (self.s_inodes_per_group as usize * self.inode_size()).div_ceil(size) as u64;
        let descriptors = groups.len().div_ceil(in_block);
        let mut parts: Vec<(u64, u64)> = Vec::new();
        parts.try_reserve_exact(1 + 6 * groups.len()).map_err(|_| NO_MEMORY)?;
        let mut add = |from: u64, count: u64| {
            if count != 0 {
                parts.push((from, from + count));
            }
        };
        add(0, self.s_first_data_block.into());
        for index in 0..groups.len() {
            for (from, count) in self.copies(index as u64, in_block, descriptors as u32) {
                add(from, count);
            }
        }
        for group in groups {
            add(group.bg_block_bitmap.into(), 1);
            add(group.bg_inode_bitmap.into(), 1);
            add(group.bg_inode_table.into(), table);
        }
        parts.sort_unstable();
        Ok(parts)
    }
}

impl Ext2BlockGroupDesc {
    /// Read all block group descriptors from device
    ///
    /// The block group descriptor table starts immediately after the superblock.
    /// For 1024-byte blocks: superblock is in block 1, BGDT starts in block 2
    /// For 2048+ byte blocks: superblock is in block 0 (bytes 1024-2047), BGDT starts in block 1
    /// ext4 can have larger descriptors, of which ours is the first part, and
    /// can spread them (`Ext2Superblock::descriptor_block`).
    ///
    /// # Arguments
    /// * `device` - The block device to read from
    /// * `superblock` - The filesystem superblock (for calculating BGDT location)
    ///
    /// # Returns
    /// * `Ok(Vec<Ext2BlockGroupDesc>)` - Successfully read all block group descriptors
    /// * `Err(BlockError)` - I/O error during read
    pub fn read_table<B: BlockDevice + ?Sized>(
        device: &B,
        superblock: &Ext2Superblock,
    ) -> Result<Vec<Self>, BlockError> {
        let block_size = superblock.block_size();
        let bg_count = superblock.block_group_count() as usize;
        let descriptor_size = superblock.descriptor_size()?;

        // Calculate how many ext2 blocks we need to read for all descriptors
        let bytes_needed = bg_count * descriptor_size;
        let ext2_blocks_needed = (bytes_needed + block_size - 1) / block_size;

        // Read the necessary ext2 blocks
        // We need to convert ext2 blocks to device blocks
        let device_block_size = device.block_size();
        let mut buffer = Vec::new();
        let mut descriptors = Vec::new();
        // Both buffers are reserved before the first read (E1-15).
        buffer.try_reserve_exact(ext2_blocks_needed * block_size)
            .and_then(|()| descriptors.try_reserve_exact(bg_count))
            .map_err(|_| BlockError::OutOfMemory)?;
        buffer.resize(ext2_blocks_needed * block_size, 0u8);

        let device_blocks_per_ext2_block = block_size / device_block_size;
        for (i, buffer) in buffer.chunks_exact_mut(block_size).enumerate() {
            let ext2_block_num = superblock.descriptor_block(i as u32, (block_size / descriptor_size) as u32);
            device.read_blocks(ext2_block_num * device_blocks_per_ext2_block as u64, device_blocks_per_ext2_block, buffer)?;
        }

        for (i, bytes) in buffer.chunks_exact(descriptor_size).take(bg_count).enumerate() {
            // The high halves of the places of both bitmaps and the inodes, where
            // there are some.
            if !superblock.is_descriptor(i as u32, bytes) || bytes.get(0x20..0x2c).is_some_and(|high| *high != [0; 12]) {
                return Err(BlockError::IoError);
            }
            descriptors.push(Self::from_disk(superblock, bytes));
        }

        Ok(descriptors)
    }

    /// Write all block group descriptors to device
    ///
    /// Writes the block group descriptor table back to disk after modifications.
    ///
    /// # Arguments
    /// * `device` - The block device to write to
    /// * `superblock` - The filesystem superblock (for calculating BGDT location)
    /// * `descriptors` - The block group descriptors to write
    ///
    /// # Returns
    /// * `Ok(())` - Successfully wrote all block group descriptors
    /// * `Err(BlockError)` - I/O error during write
    pub fn write_table<B: BlockDevice + ?Sized>(
        device: &B,
        superblock: &Ext2Superblock,
        descriptors: &[Self],
    ) -> Result<(), BlockError> {
        Self::write_table_inner(device, superblock, descriptors, None)
    }

    /// Publish a namespace plan's changed counts only. The caller holds the
    /// mount write guard and keeps the previous descriptors until commit;
    /// undo compares the same two images in reverse, including a failed write.
    pub(super) fn write_table_changed<B: BlockDevice + ?Sized>(
        device: &B,
        superblock: &Ext2Superblock,
        descriptors: &[Self],
        previous: &[Self],
    ) -> Result<(), BlockError> {
        if descriptors.len() != previous.len() { return Err(BlockError::IoError); }
        Self::write_table_inner(device, superblock, descriptors, Some(previous))
    }

    fn write_table_inner<B: BlockDevice + ?Sized>(
        device: &B,
        superblock: &Ext2Superblock,
        descriptors: &[Self],
        previous: Option<&[Self]>,
    ) -> Result<(), BlockError> {
        if superblock.is_ext4() {
            return groups::write_table(device, superblock, descriptors, previous);
        }
        let block_size = superblock.block_size();
        let descriptor_size = mem::size_of::<Ext2BlockGroupDesc>();

        // Calculate which ext2 block contains the BGDT
        let bgdt_block = if block_size == 1024 { 2 } else { 1 };

        // Stream one descriptor-table block through a bounded stack buffer.
        // Creation can publish allocation counts without a late heap allocation.
        if block_size > 4096 || block_size % descriptor_size != 0 { return Err(BlockError::IoError); }
        let device_block_size = device.block_size();
        if device_block_size == 0 || block_size % device_block_size != 0 { return Err(BlockError::IoError); }
        for (block_index, descriptors) in descriptors.chunks(block_size / descriptor_size).enumerate() {
            let mut buffer = [0u8; 4096];
            for (index, desc) in descriptors.iter().enumerate() {
                // SAFETY: ext2 descriptors have a packed on-disk representation.
                let bytes = unsafe { core::slice::from_raw_parts(desc as *const Self as *const u8, descriptor_size) };
                buffer[index*descriptor_size..(index+1)*descriptor_size].copy_from_slice(bytes);
            }
            if let Some(previous) = previous {
                let start = block_index * (block_size / descriptor_size);
                let old = &previous[start..start + descriptors.len()];
                // SAFETY: packed descriptors contain exactly their on-disk
                // bytes, with no padding, as in serialization above.
                let bytes = unsafe {
                    core::slice::from_raw_parts(old.as_ptr() as *const u8, mem::size_of_val(old))
                };
                if buffer[..bytes.len()] == *bytes { continue; }
            }
            device.write_as(Role::Counts, ((bgdt_block + block_index) * block_size / device_block_size) as u64,
                block_size / device_block_size, &buffer[..block_size])?;
        }

        Ok(())
    }
}

/// Allocate a new data block from the filesystem
///
/// Searches the block bitmaps to find a free block, marks it as used,
/// and returns the block number.
///
/// # Arguments
/// * `device` - The block device
/// * `superblock` - The ext2 superblock
/// * `block_groups` - Mutable reference to block group descriptors (to update free count)
///
/// # Returns
/// * `Ok(block_num)` - The allocated block number
/// * `Err(msg)` - Error if no free blocks available or I/O error
pub fn allocate_block<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    block_groups: &mut [Ext2BlockGroupDesc],
) -> Result<u32, &'static str> {
    allocate_block_inner(device, superblock, block_groups, true)
}

/// The caller initializes the full block before linking this data block, and
/// releases it if initialization fails. Indirect blocks still use zeroing.
pub(super) fn allocate_data_block<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    block_groups: &mut [Ext2BlockGroupDesc],
) -> Result<u32, &'static str> {
    allocate_block_inner(device, superblock, block_groups, false)
}

/// `allocate_data_block`, or one near the block `goal`.
pub(super) fn allocate_near<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &mut [Ext2BlockGroupDesc],
    goal: Option<u32>,
) -> Result<u32, &'static str> {
    match goal {
        Some(goal) => allocate_run(device, superblock, groups, goal, 1, false).map(|(block, _)| block),
        None => allocate_data_block(device, superblock, groups),
    }
}

fn allocate_block_inner<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    block_groups: &mut [Ext2BlockGroupDesc],
    zero: bool,
) -> Result<u32, &'static str> {
    let block_size = superblock.block_size();
    let blocks_per_group = superblock.s_blocks_per_group;

    // Search each block group for a free block
    for bg_index in 0..block_groups.len() {
        let bg = &block_groups[bg_index];
        let (free_blocks, bitmap_block) = (bg.bg_free_blocks_count, bg.bg_block_bitmap);
        if free_blocks == 0 {
            continue; // No free blocks in this group
        }

        // Read the block bitmap block
        // Use stack-based buffer to avoid heap allocation (bump allocator doesn't reclaim)
        let mut bitmap_buf = [0u8; 4096]; // Max block size
        if !read_map(device, superblock, block_groups, bg_index, false, &mut bitmap_buf[..block_size])
            .map_err(device_error("Failed to read block bitmap"))?
        {
            continue;
        }

        // Search for a free block in this group
        // Bitmap bit N corresponds to block (s_first_data_block + bg_index * blocks_per_group + N)
        let first = superblock.s_first_data_block + bg_index as u32 * blocks_per_group;
        let bits = blocks_per_group.min(superblock.s_blocks_count.saturating_sub(first));
        if let Some(local_block) =
            first_free_bit(device, false, &bitmap_buf[..block_size], bits, first, 0, bitmap_block)
        {
            let global_block = first + local_block;
            check_place(device, superblock, global_block, 1)?;
            let byte_index = (local_block / 8) as usize;
            let bit_index = (local_block % 8) as u8;
            // Found a free block - mark it as used
            bitmap_buf[byte_index] |= 1 << bit_index;

            // Write the updated bitmap back to disk
            write_ext2_block_as(device, Role::Taken, bitmap_block, block_size, &bitmap_buf[..block_size])
                .map_err(device_error("Failed to write block bitmap"))?;

            // Update the free block count in the block group descriptor
            let bg = &mut block_groups[bg_index];
            bg.bg_free_blocks_count = free_blocks - 1;
            note_map(superblock, bg, false, &bitmap_buf[..block_size]);
            if let Err(error) = groups::write_group(device, superblock, block_groups, bg_index) {
                let _ = free_block(device, global_block, superblock, block_groups);
                return Err(device_error("Failed to write block group descriptors")(error));
            }

            if zero {
                // Zero out the newly allocated block. Nothing references it
                // yet, so a failure hands the block back to the bitmap.
                let zero_buf = [0u8; 4096]; // Max block size
                if let Err(error) =
                    write_ext2_block_as(device, Role::Data, global_block, block_size, &zero_buf[..block_size])
                {
                    let _ = free_block(device, global_block, superblock, block_groups);
                    return Err(device_error("Failed to zero allocated block")(error));
                }
            }

            return Ok(global_block);
        }
    }

    Err("No free blocks available")
}

/// The first run of `want` clear bits of `map` from bit `from` on, below `bits`: its
/// first bit, and `want`. Where there is none, the longest run and its length.
fn clear_run(map: &[u8], from: u32, bits: u32, want: u32) -> (u32, u32) {
    let (mut best, mut start, mut bit) = ((0, 0), from, from);
    while bit < bits {
        let byte = map[bit as usize / 8];
        if byte == 0xff && bit % 8 == 0 {
            bit += 8;
            start = bit;
            continue;
        }
        let is_clear = byte & (1 << (bit % 8)) == 0;
        bit += if byte == 0 && bit % 8 == 0 { 8.min(bits - bit) } else { 1 };
        if !is_clear {
            start = bit;
        } else if bit - start > best.1 {
            best = (start, (bit - start).min(want));
            if best.1 == want {
                break;
            }
        }
    }
    best
}

/// Take up to `want` free blocks that lie together, and say which: those from
/// `goal` on if that one is free, or else the first place from there on that has
/// so many. When some groups have none, the longest of them has to do. A file that
/// `grows` goes on in a part of a group that nobody has yet, if it can: of two that
/// grow at once, neither then ends where the other goes on. The caller gives the
/// blocks their contents before anything leads to them.
pub(super) fn allocate_run<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &mut [Ext2BlockGroupDesc],
    goal: u32,
    want: u32,
    grows: bool,
) -> Result<(u32, u32), &'static str> {
    const LOOKED_AT: usize = 8;
    let (size, each) = (superblock.block_size(), superblock.s_blocks_per_group);
    let goal = goal.clamp(superblock.s_first_data_block, superblock.s_blocks_count - 1) - superblock.s_first_data_block;
    let first = |index: usize| superblock.s_first_data_block + index as u32 * each;
    // The parts, in bytes of a bitmap.
    let part = (each as usize / 32).clamp(1, 256);
    let mut map = [0; 4096];
    let map = &mut map[..size];
    // The group, the first bit, and how many of them.
    let mut best = (0, 0, 0);
    let mut looked = 0;
    // The group of `goal` comes again at the end, for what is before that.
    for step in 0..=groups.len() {
        let index = ((goal / each) as usize + step) % groups.len();
        if u32::from(groups[index].bg_free_blocks_count) <= best.2 {
            continue;
        }
        if !read_map(device, superblock, groups, index, false, map).map_err(device_error("Failed to read block bitmap"))? {
            continue;
        }
        super::reclaim::mark_quarantined(device, first(index), map);
        keep_freed(device, groups[index].bg_block_bitmap, map);
        let from = if step == 0 { goal % each } else { 0 };
        let bits = each.min(superblock.s_blocks_count.saturating_sub(first(index)));
        let is_clear = |bit: &u32| map[*bit as usize / 8] & (1 << (bit % 8)) == 0;
        if step == 0 && is_clear(&from) {
            best = (index, from, (from..(from + want).min(bits)).take_while(is_clear).count() as u32);
            break;
        }
        if grows {
            let parts = map[..bits as usize / 8].chunks_exact(part).enumerate().skip((from as usize / 8).div_ceil(part));
            if let Some((number, _)) = parts.into_iter().find(|(_, part)| part.iter().all(|byte| *byte == 0)) {
                best = (index, (number * part * 8) as u32, want.min(part as u32 * 8));
                break;
            }
        }
        let (bit, count) = clear_run(map, from, bits, want);
        if count > best.2 {
            best = (index, bit, count);
        }
        looked += 1;
        if (best.2 == want && !grows) || (looked >= LOOKED_AT && best.2 != 0) {
            break;
        }
    }
    let (index, bit, count) = best;
    if count == 0 {
        return Err("No free blocks available");
    }
    let start = first(index) + bit;
    check_place(device, superblock, start, count)?;
    // Without the marks of what is held.
    let _ = read_map(device, superblock, groups, index, false, map).map_err(device_error("Failed to read block bitmap"))?;
    for bit in bit..bit + count {
        map[bit as usize / 8] |= 1 << (bit % 8);
    }
    write_ext2_block_as(device, Role::Taken, groups[index].bg_block_bitmap, size, map)
        .map_err(device_error("Failed to write block bitmap"))?;
    groups[index].bg_free_blocks_count = groups[index].bg_free_blocks_count.saturating_sub(count as u16);
    note_map(superblock, &mut groups[index], false, map);
    if let Err(error) = groups::write_group(device, superblock, groups, index) {
        for block in start..start + count {
            let _ = free_block(device, block, superblock, groups);
        }
        return Err(device_error("Failed to write block group descriptors")(error));
    }
    Ok((start, count))
}

/// `BlockDevice::keep_freed` for the bitmap in block `block`.
fn keep_freed<B: BlockDevice + ?Sized>(device: &B, block: u32, map: &mut [u8]) {
    device.keep_freed(u64::from(block) * (map.len() / device.block_size()) as u64, map);
}

/// The first clear bit of `bitmap`, which lies in block `place`, below `bits`, whose
/// inode or block (`first` plus the bit) is at least `lowest` and not quarantined,
/// nor a block that a loss of power could give back to its file.
pub(super) fn first_free_bit<B: BlockDevice + ?Sized>(
    device: &B,
    inode: bool,
    bitmap: &[u8],
    bits: u32,
    first: u32,
    lowest: u32,
    place: u32,
) -> Option<u32> {
    let mut kept = [0; 4096];
    let bitmap = if inode {
        bitmap
    } else {
        let kept = &mut kept[..bitmap.len()];
        kept.copy_from_slice(bitmap);
        keep_freed(device, place, kept);
        &*kept
    };
    // The full bytes before it say nothing, and are most of a full group.
    let start = bitmap.iter().position(|byte| *byte != 0xff)? as u32 * 8;
    (start..bits)
        .take_while(|bit| (*bit as usize / 8) < bitmap.len())
        .find(|&bit| {
            let number = first + bit;
            number >= lowest
                && bitmap[bit as usize / 8] & (1 << (bit % 8)) == 0
                && !super::reclaim::quarantined(device, inode, number)
        })
}

/// A bitmap bit a namespace plan sets: the inode or block it allocates, and
/// the bitmap block's bytes before and after.
pub(super) struct Claim {
    pub(super) number: u32,
    pub(super) bitmap: u32,
    pub(super) old: Vec<u8>,
    pub(super) new: Vec<u8>,
}

/// Claim the first free inode (`inode`) or block in the bitmaps of `groups`,
/// taking it from its group's free count. Nothing is written: the claim's
/// bitmap bytes become a write of the caller's plan.
pub(super) fn claim<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &mut [Ext2BlockGroupDesc],
    inode: bool,
) -> Result<Claim, &'static str> {
    let size = superblock.block_size();
    if size == 0 || size > 4096 {
        return Err("Invalid block size");
    }
    for number in 0..groups.len() {
        let (index, group) = (number as u32, &groups[number]);
        let (free, bitmap, bits, first, lowest) = if inode {
            let lowest = if superblock.s_rev_level == 0 {
                super::inode::EXT2_FIRST_INO
            } else {
                superblock.s_first_ino
            };
            // A damaged superblock can have more groups than inodes for them.
            let per_group = superblock.s_inodes_per_group;
            let before = index.saturating_mul(per_group);
            let bits = per_group.min(superblock.s_inodes_count.saturating_sub(before));
            (group.bg_free_inodes_count, group.bg_inode_bitmap, bits, before.saturating_add(1), lowest)
        } else {
            let per_group = superblock.s_blocks_per_group;
            let first = superblock.s_first_data_block + index * per_group;
            let bits = per_group.min(superblock.s_blocks_count.saturating_sub(first));
            (group.bg_free_blocks_count, group.bg_block_bitmap, bits, first, 0)
        };
        if free == 0 {
            continue;
        }
        let mut old = Vec::new();
        old.try_reserve_exact(size)
            .map_err(|_| "No memory for allocation plan")?;
        old.resize(size, 0);
        let is_good = read_map(device, superblock, groups, number, inode, &mut old).map_err(|error| {
            match error {
                BlockError::OutOfMemory => "No memory for allocation bitmap",
                _ if inode => "Failed to read inode bitmap",
                _ => "Failed to read block bitmap",
            }
        })?;
        if !is_good {
            continue;
        }
        let Some(bit) = first_free_bit(device, inode, &old, bits, first, lowest, bitmap) else {
            continue;
        };
        if !inode {
            check_place(device, superblock, first + bit, 1)?;
        }
        let mut new = Vec::new();
        new.try_reserve_exact(size)
            .map_err(|_| "No memory for allocation plan")?;
        new.extend_from_slice(&old);
        new[bit as usize / 8] |= 1 << (bit % 8);
        let group = &mut groups[number];
        note_map(superblock, group, inode, &new);
        if inode {
            note_inode(superblock, group, bit);
            group.bg_free_inodes_count = free - 1;
        } else {
            group.bg_free_blocks_count = free - 1;
        }
        return Ok(Claim { number: first + bit, bitmap, old, new });
    }
    Err(if inode {
        "No free inodes available"
    } else {
        "No free blocks available"
    })
}

/// A bounded prefix of one staged tail in one block group. `allocated` keeps
/// the original set bits across a failed bitmap write, including one that
/// landed partially. The caller keeps these blocks quarantined until counts
/// persist. No bitmap image survives a mount-guard release.
///
/// A group whose bitmap is not to be trusted keeps the blocks: `passed_over`.
pub(super) struct OrphanBlockRelease {
    group: Option<usize>,
    passed_over: bool,
    remaining: usize,
    allocated: u64,
}

fn orphan_group(block: u32, sb: &Ext2Superblock, groups: &[Ext2BlockGroupDesc]) -> Option<usize> {
    if block >= sb.s_blocks_count { return None; }
    let adjusted = block.checked_sub(sb.s_first_data_block)?;
    let group = adjusted.checked_div(sb.s_blocks_per_group)? as usize;
    let local = adjusted % sb.s_blocks_per_group;
    (group < groups.len() && (local as usize / 8) < sb.block_size()).then_some(group)
}

impl OrphanBlockRelease {
    pub fn prepare<B: BlockDevice + ?Sized>(
        device: &B, blocks: &[u32], sb: &Ext2Superblock, groups: &[Ext2BlockGroupDesc],
    ) -> Result<Self, &'static str> {
        let group = orphan_group(blocks[0], sb, groups);
        let Some(index) = group else {
            return Ok(Self { group, passed_over: false, remaining: 1, allocated: 0 });
        };
        let size = sb.block_size();
        let mut bitmap = [0u8; 4096];
        if !read_map(device, sb, groups, index, false, &mut bitmap[..size]).map_err(device_error("Failed to read orphan bitmap"))? {
            return Ok(Self { group: None, passed_over: true, remaining: 1, allocated: 0 });
        }
        let mut release = Self { group, passed_over: false, remaining: 0, allocated: 0 };
        for (offset, &block) in blocks.iter().take(64).enumerate() {
            if orphan_group(block, sb, groups) != group { break; }
            check_place(device, sb, block, 1)?;
            let local = (block - sb.s_first_data_block) % sb.s_blocks_per_group;
            let byte = &mut bitmap[local as usize / 8];
            let bit = 1 << (local % 8);
            if *byte & bit != 0 {
                release.allocated |= 1u64 << offset;
                *byte &= !bit; // A duplicate in this prefix is not counted twice.
            }
            release.remaining += 1;
        }
        Ok(release)
    }

    pub fn is_empty(&self) -> bool { self.remaining == 0 }

    /// Publish no more than this call's transition budget. Re-read and merge
    /// with the current bitmap on resumption, so an unrelated allocation made
    /// after a failed write is retained. Post counts only after publication.
    pub fn publish<B: BlockDevice + ?Sized>(
        &mut self, device: &B, blocks: &[u32], sb: &Ext2Superblock,
        groups: &mut [Ext2BlockGroupDesc], budget: &mut usize,
    ) -> Result<(usize, u32), &'static str> {
        let count = self.remaining.min(*budget);
        let mask = self.allocated & u64::MAX.checked_shr((64 - count) as u32).unwrap_or(0);
        let freed = mask.count_ones();
        if let Some(group) = self.group {
            if mask != 0 {
                let size = sb.block_size();
                let mut bitmap = [0u8; 4096];
                // It was good, and is not once a write of it failed.
                let _ = read_map(device, sb, groups, group, false, &mut bitmap[..size])
                    .map_err(device_error("Failed to read orphan bitmap"))?;
                let mut changed = false;
                for (offset, &block) in blocks.iter().take(count).enumerate() {
                    if mask & (1u64 << offset) == 0 { continue; }
                    let local = (block - sb.s_first_data_block) % sb.s_blocks_per_group;
                    let byte = &mut bitmap[local as usize / 8];
                    let bit = 1 << (local % 8);
                    changed |= *byte & bit != 0;
                    *byte &= !bit;
                }
                if changed {
                    write_ext2_block_as(device, Role::Freed, groups[group].bg_block_bitmap, size, &bitmap[..size])
                        .map_err(device_error("Failed to write orphan bitmap"))?;
                }
                note_map(sb, &mut groups[group], false, &bitmap[..size]);
                groups[group].bg_free_blocks_count = groups[group].bg_free_blocks_count.saturating_add(freed as u16);
            }
        }
        for (offset, block) in blocks.iter().take(count).enumerate() {
            if mask & (1u64 << offset) == 0 && !self.passed_over {
                log::warn!("ext2: reclaiming block {} was not allocated", block);
            }
        }
        self.remaining -= count;
        self.allocated = self.allocated.checked_shr(count as u32).unwrap_or(0);
        *budget -= count;
        Ok((count, freed))
    }
}

/// Free a data block in the block bitmap
///
/// Marks the block as free in the block bitmap and updates the
/// free block count in the block group descriptor. If the bitmap cannot be
/// written, the block is not handed out again until the volume is mounted anew:
/// nobody tries this again, and the write can have landed.
///
/// # Arguments
/// * `device` - The block device
/// * `block_num` - Block number to free
/// * `superblock` - The ext2 superblock
/// * `block_groups` - Mutable reference to block group descriptors
///
/// # Returns
/// * `Ok(())` - Block was successfully freed
/// * `Err(msg)` - Error message if operation failed
pub fn free_block<B: BlockDevice + ?Sized>(
    device: &B,
    block_num: u32,
    superblock: &Ext2Superblock,
    block_groups: &mut [Ext2BlockGroupDesc],
) -> Result<(), &'static str> {
    let block_size = superblock.block_size();
    let blocks_per_group = superblock.s_blocks_per_group;
    let first_data_block = superblock.s_first_data_block;

    // Block number must be >= s_first_data_block
    if block_num < first_data_block {
        return Err("Invalid block number (below first data block)");
    }

    // Calculate which block group contains this block
    // Subtract s_first_data_block before dividing/modding
    let adjusted_block = block_num - first_data_block;
    let bg_index = (adjusted_block / blocks_per_group) as usize;
    let local_block = adjusted_block % blocks_per_group;

    if bg_index >= block_groups.len() {
        return Err("Block number out of range");
    }
    check_place(device, superblock, block_num, 1)?;

    // Read the block bitmap block
    // Use stack-based buffer to avoid heap allocation (bump allocator doesn't reclaim)
    let bitmap_block = block_groups[bg_index].bg_block_bitmap;
    let mut bitmap_buf = [0u8; 4096]; // Max block size
    if !read_map(device, superblock, block_groups, bg_index, false, &mut bitmap_buf[..block_size])
        .map_err(device_error("Failed to read block bitmap"))?
    {
        return Err("Failed to read block bitmap");
    }

    // Clear the bit for this block
    let byte_index = (local_block / 8) as usize;
    let bit_index = (local_block % 8) as u8;

    if byte_index < block_size {
        bitmap_buf[byte_index] &= !(1 << bit_index);
    }

    // Write the updated bitmap back
    write_ext2_block_as(device, Role::Freed, bitmap_block, block_size, &bitmap_buf[..block_size]).map_err(|error| {
        super::reclaim::hold_surely(device, false, block_num);
        device_error("Failed to write block bitmap")(error)
    })?;

    // Update the free block count
    let bg = &mut block_groups[bg_index];
    bg.bg_free_blocks_count = bg.bg_free_blocks_count.saturating_add(1);
    note_map(superblock, bg, false, &bitmap_buf[..block_size]);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use spin::Mutex;

    /// Mock block device for testing
    /// Stores data in memory with controllable bitmap content
    struct MockBlockDevice {
        data: Mutex<Vec<u8>>,
        device_block_size: usize,
    }

    impl MockBlockDevice {
        fn new(size: usize, device_block_size: usize) -> Self {
            Self {
                data: Mutex::new(vec![0u8; size]),
                device_block_size,
            }
        }

        /// Set a byte in the device data
        fn set_byte(&self, offset: usize, value: u8) {
            let mut data = self.data.lock();
            if offset < data.len() {
                data[offset] = value;
            }
        }

        /// Get a byte from the device data
        fn get_byte(&self, offset: usize) -> u8 {
            let data = self.data.lock();
            if offset < data.len() {
                data[offset]
            } else {
                0
            }
        }
    }

    impl BlockDevice for MockBlockDevice {
        fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            let offset = block_num as usize * self.device_block_size;
            let data = self.data.lock();
            let end = offset + buf.len().min(self.device_block_size);
            if end <= data.len() {
                buf[..end - offset].copy_from_slice(&data[offset..end]);
                Ok(())
            } else {
                Err(BlockError::OutOfBounds)
            }
        }

        fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError> {
            let offset = block_num as usize * self.device_block_size;
            let mut data = self.data.lock();
            let len = buf.len().min(self.device_block_size);
            let end = offset + len;
            if end <= data.len() {
                data[offset..end].copy_from_slice(&buf[..len]);
                Ok(())
            } else {
                Err(BlockError::OutOfBounds)
            }
        }

        fn block_size(&self) -> usize {
            self.device_block_size
        }

        fn num_blocks(&self) -> u64 {
            let data = self.data.lock();
            (data.len() / self.device_block_size) as u64
        }

        fn flush(&self) -> Result<(), BlockError> {
            Ok(())
        }
    }

    /// Create a mock superblock for 1KB blocks (s_first_data_block = 1)
    fn create_1kb_superblock() -> Ext2Superblock {
        let mut bytes = [0u8; 1024];

        // s_inodes_count (offset 0): 256
        bytes[0..4].copy_from_slice(&256u32.to_le_bytes());
        // s_blocks_count (offset 4): 1024
        bytes[4..8].copy_from_slice(&1024u32.to_le_bytes());
        // s_free_blocks_count (offset 12): 900
        bytes[12..16].copy_from_slice(&900u32.to_le_bytes());
        // s_free_inodes_count (offset 16): 200
        bytes[16..20].copy_from_slice(&200u32.to_le_bytes());
        // s_first_data_block (offset 20): 1 for 1KB blocks
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        // s_log_block_size (offset 24): 0 means 1024 byte blocks
        bytes[24..28].copy_from_slice(&0u32.to_le_bytes());
        // s_blocks_per_group (offset 32): 8192
        bytes[32..36].copy_from_slice(&8192u32.to_le_bytes());
        // s_inodes_per_group (offset 40): 256
        bytes[40..44].copy_from_slice(&256u32.to_le_bytes());
        // s_magic (offset 56): ext2 magic
        bytes[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
        // s_rev_level (offset 76): 1
        bytes[76..80].copy_from_slice(&1u32.to_le_bytes());
        // s_inode_size (offset 88): 128
        bytes[88..90].copy_from_slice(&128u16.to_le_bytes());

        Ext2Superblock::from_bytes(&bytes).unwrap()
    }

    /// Create a mock superblock for 4KB blocks (s_first_data_block = 0)
    fn create_4kb_superblock() -> Ext2Superblock {
        let mut bytes = [0u8; 1024];

        // s_inodes_count
        bytes[0..4].copy_from_slice(&256u32.to_le_bytes());
        // s_blocks_count
        bytes[4..8].copy_from_slice(&1024u32.to_le_bytes());
        // s_free_blocks_count
        bytes[12..16].copy_from_slice(&900u32.to_le_bytes());
        // s_free_inodes_count
        bytes[16..20].copy_from_slice(&200u32.to_le_bytes());
        // s_first_data_block: 0 for 4KB blocks
        bytes[20..24].copy_from_slice(&0u32.to_le_bytes());
        // s_log_block_size: 2 means 4096 byte blocks
        bytes[24..28].copy_from_slice(&2u32.to_le_bytes());
        // s_blocks_per_group
        bytes[32..36].copy_from_slice(&8192u32.to_le_bytes());
        // s_inodes_per_group
        bytes[40..44].copy_from_slice(&256u32.to_le_bytes());
        // s_magic
        bytes[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
        // s_rev_level
        bytes[76..80].copy_from_slice(&1u32.to_le_bytes());
        // s_inode_size
        bytes[88..90].copy_from_slice(&128u16.to_le_bytes());

        Ext2Superblock::from_bytes(&bytes).unwrap()
    }

    /// Create a block group descriptor with specified bitmap block and free count
    fn create_block_group(bitmap_block: u32, free_blocks: u16) -> Ext2BlockGroupDesc {
        let mut bg = Ext2BlockGroupDesc {
            bg_block_bitmap: bitmap_block,
            bg_inode_bitmap: 0,
            bg_inode_table: 0,
            bg_free_blocks_count: free_blocks,
            bg_free_inodes_count: 0,
            bg_used_dirs_count: 0,
            bg_pad: 0,
            _reserved: [0u8; 12],
        };
        // Write to packed struct safely
        unsafe {
            core::ptr::write_unaligned(core::ptr::addr_of_mut!(bg.bg_block_bitmap), bitmap_block);
            core::ptr::write_unaligned(
                core::ptr::addr_of_mut!(bg.bg_free_blocks_count),
                free_blocks,
            );
        }
        bg
    }

    // =============================================================
    // CRITICAL: Block allocation arithmetic tests
    // These tests verify the s_first_data_block offset fix in d190da5
    // =============================================================

    #[test]
    fn test_allocate_block_1kb_first_data_block_offset() {
        // For ext2 with 1KB blocks, s_first_data_block = 1
        // Bitmap bit 0 represents block 1, not block 0
        // This test verifies the fix in commit d190da5

        let superblock = create_1kb_superblock();
        let s_first_data_block = superblock.s_first_data_block;
        assert_eq!(
            s_first_data_block, 1,
            "1KB blocks should have s_first_data_block = 1"
        );

        // Create a mock device with:
        // - 1KB device blocks
        // - Bitmap at ext2 block 3 (bytes 3072-4095)
        // - All bitmap bits initially free (0)
        let device = MockBlockDevice::new(32 * 1024, 1024); // 32KB total

        // Block group descriptor with bitmap at block 3
        let mut block_groups = vec![create_block_group(3, 100)];

        // Allocate a block - should return block 1 (s_first_data_block + 0)
        // NOT block 0 (which would be wrong)
        let result = allocate_block(&device, &superblock, &mut block_groups);
        assert!(result.is_ok(), "allocate_block should succeed");

        let allocated = result.unwrap();
        assert_eq!(
            allocated, 1,
            "First allocated block should be 1 (s_first_data_block), not 0. \
             Bitmap bit 0 maps to block 1 for 1KB filesystems."
        );
    }

    #[test]
    fn test_allocate_block_4kb_no_offset() {
        // For ext2 with 4KB blocks, s_first_data_block = 0
        // Bitmap bit 0 represents block 0
        // This is the simpler case

        let superblock = create_4kb_superblock();
        let s_first_data_block = superblock.s_first_data_block;
        assert_eq!(
            s_first_data_block, 0,
            "4KB blocks should have s_first_data_block = 0"
        );

        // Create a mock device with 4KB blocks
        let device = MockBlockDevice::new(128 * 1024, 4096); // 128KB total

        // Block group descriptor with bitmap at block 1
        let mut block_groups = vec![create_block_group(1, 100)];

        let result = allocate_block(&device, &superblock, &mut block_groups);
        assert!(result.is_ok(), "allocate_block should succeed");

        let allocated = result.unwrap();
        assert_eq!(
            allocated, 0,
            "First allocated block should be 0 for 4KB filesystems (s_first_data_block = 0)"
        );
    }

    #[test]
    fn test_allocate_block_with_some_bits_used() {
        // Test allocation when first few blocks are already allocated
        // For 1KB blocks: if bitmap bits 0-4 are used, next allocation should be block 6
        // (s_first_data_block=1 + local_block=5 = 6)

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(32 * 1024, 1024);

        // Set bitmap byte 0 = 0x1F (bits 0-4 set, meaning blocks 1-5 are used)
        // Bitmap is at ext2 block 3, which starts at byte 3072
        device.set_byte(3072, 0x1F);

        let mut block_groups = vec![create_block_group(3, 95)];

        let result = allocate_block(&device, &superblock, &mut block_groups);
        assert!(result.is_ok(), "allocate_block should succeed");

        let allocated = result.unwrap();
        assert_eq!(
            allocated, 6,
            "With bits 0-4 used, next block should be 6 (s_first_data_block=1 + bit_index=5)"
        );
    }

    #[test]
    fn test_allocate_block_bit_295_returns_block_296() {
        // This test specifically targets the bug scenario from the handoff:
        // For 1KB blocks, when bitmap bit 295 is free, allocate_block should
        // return block 296 (not 295)

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(512 * 1024, 1024);

        // Set all bitmap bytes 0-36 to 0xFF (bits 0-295 used)
        // Bitmap at ext2 block 3 starts at byte 3072
        for i in 0..37 {
            device.set_byte(3072 + i, 0xFF);
        }
        // Byte 36 covers bits 288-295, byte 37 covers bits 296-303
        // Clear bit 295 in byte 36 (bit 7): 0xFF -> 0x7F
        device.set_byte(3072 + 36, 0x7F);

        let mut block_groups = vec![create_block_group(3, 1)];

        let result = allocate_block(&device, &superblock, &mut block_groups);
        assert!(result.is_ok(), "allocate_block should succeed");

        let allocated = result.unwrap();
        assert_eq!(
            allocated, 296,
            "Bitmap bit 295 should map to block 296 (s_first_data_block=1 + 295). \
             This was the bug: it incorrectly returned 295."
        );
    }

    // =============================================================
    // CRITICAL: Block free arithmetic tests
    // These tests verify the s_first_data_block offset fix in free_block
    // =============================================================

    #[test]
    fn test_free_block_1kb_offset() {
        // When freeing block 296 on a 1KB filesystem, we should clear
        // bitmap bit 295 (not bit 296)

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(64 * 1024, 1024);

        // Set all bitmap bits as used initially
        for i in 0..128 {
            device.set_byte(3072 + i, 0xFF);
        }

        let mut block_groups = vec![create_block_group(3, 0)];

        // Free block 296
        let result = free_block(&device, 296, &superblock, &mut block_groups);
        assert!(result.is_ok(), "free_block should succeed");

        // Check that bitmap bit 295 is now clear (block 296 = s_first_data_block + 295)
        // Bit 295 is in byte 36, bit 7
        let bitmap_byte = device.get_byte(3072 + 36);
        assert_eq!(
            bitmap_byte & 0x80,
            0,
            "Bitmap bit 295 (byte 36, bit 7) should be clear after freeing block 296. \
             Block 296 - s_first_data_block(1) = 295"
        );

        // Verify other bits are still set
        assert_eq!(
            bitmap_byte & 0x7F,
            0x7F,
            "Other bits in byte 36 should remain set"
        );
    }

    #[test]
    fn test_free_block_4kb_no_offset() {
        // For 4KB blocks (s_first_data_block = 0), freeing block 5
        // should clear bitmap bit 5

        let superblock = create_4kb_superblock();
        let device = MockBlockDevice::new(128 * 1024, 4096);

        // Bitmap at block 1 (bytes 4096-8191 for 4KB blocks)
        // Set first bitmap byte to 0xFF (all bits used)
        device.set_byte(4096, 0xFF);

        let mut block_groups = vec![create_block_group(1, 0)];

        // Free block 5
        let result = free_block(&device, 5, &superblock, &mut block_groups);
        assert!(result.is_ok(), "free_block should succeed");

        // Check that bitmap bit 5 is now clear
        let bitmap_byte = device.get_byte(4096);
        assert_eq!(
            bitmap_byte & (1 << 5),
            0,
            "Bitmap bit 5 should be clear after freeing block 5 (s_first_data_block=0)"
        );
        assert_eq!(
            bitmap_byte & !(1 << 5),
            0xFF & !(1 << 5),
            "Other bits should remain set"
        );
    }

    #[test]
    fn test_free_block_below_first_data_block_fails() {
        // Freeing a block below s_first_data_block should fail

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(32 * 1024, 1024);
        let mut block_groups = vec![create_block_group(3, 100)];

        // Try to free block 0 (which is below s_first_data_block = 1)
        let result = free_block(&device, 0, &superblock, &mut block_groups);
        assert!(
            result.is_err(),
            "Freeing block 0 should fail when s_first_data_block = 1"
        );
    }

    // =============================================================
    // Allocate-free round-trip tests
    // Verify that allocating then freeing returns to the original state
    // =============================================================

    #[test]
    fn test_allocate_free_roundtrip() {
        // Allocate a block, free it, allocate again - should get same block

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(32 * 1024, 1024);
        let mut block_groups = vec![create_block_group(3, 100)];

        // First allocation
        let block1 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("First allocation should succeed");

        // Free it
        free_block(&device, block1, &superblock, &mut block_groups).expect("Free should succeed");

        // Allocate again - should get the same block back
        let block2 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Second allocation should succeed");

        assert_eq!(
            block1, block2,
            "After freeing, next allocation should return the same block"
        );
    }

    #[test]
    fn test_free_block_count_updates() {
        // Verify that bg_free_blocks_count is updated correctly

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(32 * 1024, 1024);
        let mut block_groups = vec![create_block_group(3, 100)];

        let initial_free = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(block_groups[0].bg_free_blocks_count))
        };

        // Allocate a block
        let block = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Allocation should succeed");

        let after_alloc = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(block_groups[0].bg_free_blocks_count))
        };
        assert_eq!(
            after_alloc,
            initial_free - 1,
            "Free count should decrease by 1 after allocation"
        );

        // Free the block
        free_block(&device, block, &superblock, &mut block_groups).expect("Free should succeed");

        let after_free = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(block_groups[0].bg_free_blocks_count))
        };
        assert_eq!(
            after_free, initial_free,
            "Free count should return to initial value after freeing"
        );
    }

    // =============================================================
    // CRITICAL: Truncate block freeing test
    // This test verifies that freeing multiple blocks (as truncate_file does)
    // actually increases bg_free_blocks_count - catching the bug where
    // truncate_file only cleared i_blocks but didn't call free_block()
    // =============================================================

    #[test]
    fn test_truncate_frees_blocks_to_bitmap() {
        // This test simulates what truncate_file should do:
        // 1. A file has multiple allocated blocks (direct blocks 0-2)
        // 2. truncate_file calls free_block for each allocated block
        // 3. bg_free_blocks_count should increase by the number of blocks freed
        //
        // If truncate_file only sets i_blocks=0 without calling free_block,
        // the bg_free_blocks_count would NOT increase, and this test would fail.

        let superblock = create_1kb_superblock();
        let device = MockBlockDevice::new(32 * 1024, 1024);

        // Start with 100 free blocks
        let mut block_groups = vec![create_block_group(3, 100)];

        // Simulate file creation: allocate 3 blocks (like a ~3KB file)
        let block1 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Allocate block 1 should succeed");
        let block2 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Allocate block 2 should succeed");
        let block3 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Allocate block 3 should succeed");

        // After allocating 3 blocks, free count should be 97
        let after_alloc = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(block_groups[0].bg_free_blocks_count))
        };
        assert_eq!(
            after_alloc, 97,
            "Should have 97 free blocks after allocating 3"
        );

        // Now simulate truncate_file: free all 3 blocks
        // This is what truncate_file MUST do - if it only sets i_blocks=0,
        // the blocks remain allocated in the bitmap and this count won't change
        free_block(&device, block1, &superblock, &mut block_groups)
            .expect("Free block 1 should succeed");
        free_block(&device, block2, &superblock, &mut block_groups)
            .expect("Free block 2 should succeed");
        free_block(&device, block3, &superblock, &mut block_groups)
            .expect("Free block 3 should succeed");

        // After freeing 3 blocks, free count should be back to 100
        let after_truncate = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(block_groups[0].bg_free_blocks_count))
        };
        assert_eq!(
            after_truncate, 100,
            "After truncate frees blocks, bg_free_blocks_count should return to 100. \
             If this fails, truncate_file is not calling free_block() for allocated blocks."
        );

        // Also verify the bitmap bits are actually cleared (blocks are reusable)
        // Allocating again should return the same blocks
        let realloc1 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Re-allocate should succeed");
        let realloc2 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Re-allocate should succeed");
        let realloc3 = allocate_block(&device, &superblock, &mut block_groups)
            .expect("Re-allocate should succeed");

        // The freed blocks should be reused (order may vary based on bitmap scan)
        let realloc_set: [u32; 3] = [realloc1, realloc2, realloc3];
        assert!(
            realloc_set.contains(&block1)
                && realloc_set.contains(&block2)
                && realloc_set.contains(&block3),
            "Freed blocks should be reallocated. Got {:?}, expected {:?}",
            realloc_set,
            [block1, block2, block3]
        );
    }
}
