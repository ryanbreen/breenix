//! ext2 file content reading
//!
//! Handles reading file data by following the block pointer structure
//! in the inode (direct, single/double/triple indirect blocks).

use crate::block::{write_behind::Role, BlockDevice, BlockError};
use super::extents::{self, Place};
use super::ext4;
use crate::fs::ext2::{Ext2Inode, Ext2Superblock};
use alloc::vec::Vec;

/// Read an ext2 block using device block numbers
///
/// ext2 uses block numbers that refer to ext2_block_size chunks (e.g., 1024 bytes),
/// but the device uses 512-byte sectors. This function reads multiple device
/// sectors to fill one ext2 block.
///
/// # Arguments
/// * `device` - The block device to read from
/// * `ext2_block_num` - The ext2 block number to read
/// * `ext2_block_size` - Size of an ext2 block in bytes (e.g., 1024)
/// * `buf` - Buffer to read into (must be at least ext2_block_size bytes)
pub fn read_ext2_block<B: BlockDevice + ?Sized>(
    device: &B,
    ext2_block_num: u32,
    ext2_block_size: usize,
    buf: &mut [u8],
) -> Result<(), BlockError> {
    read_ext2_blocks(device, ext2_block_num, 1, ext2_block_size, buf)
}

/// Read consecutive ext2 blocks using the block device's multi-block path.
pub fn read_ext2_blocks<B: BlockDevice + ?Sized>(
    device: &B,
    ext2_block_num: u32,
    ext2_block_count: usize,
    ext2_block_size: usize,
    buf: &mut [u8],
) -> Result<(), BlockError> {
    let device_block_size = device.block_size();
    let device_blocks_per_ext2_block = ext2_block_size / device_block_size;
    let start_device_block = (ext2_block_num as usize) * device_blocks_per_ext2_block;
    let total_device_blocks = ext2_block_count * device_blocks_per_ext2_block;
    let byte_count = ext2_block_count * ext2_block_size;

    if buf.len() < byte_count {
        return Err(BlockError::IoError);
    }

    device.read_blocks(
        start_device_block as u64,
        total_device_blocks,
        &mut buf[..byte_count],
    )
}

/// Write an ext2 block using device block numbers
///
/// ext2 uses block numbers that refer to ext2_block_size chunks (e.g., 1024 bytes),
/// but the device uses 512-byte sectors. This function writes multiple device
/// sectors from one ext2 block buffer.
///
/// # Arguments
/// * `device` - The block device to write to
/// * `ext2_block_num` - The ext2 block number to write
/// * `ext2_block_size` - Size of an ext2 block in bytes (e.g., 1024)
/// * `buf` - Buffer to write from (must be at least ext2_block_size bytes)
pub fn write_ext2_block<B: BlockDevice + ?Sized>(
    device: &B,
    ext2_block_num: u32,
    ext2_block_size: usize,
    buf: &[u8],
) -> Result<(), BlockError> {
    write_ext2_block_as(device, Role::Alone, ext2_block_num, ext2_block_size, buf)
}

/// `write_ext2_block` of a block that is `role`, which says what the disk has
/// before it when the device holds writes back.
pub(super) fn write_ext2_block_as<B: BlockDevice + ?Sized>(
    device: &B,
    role: Role,
    ext2_block_num: u32,
    ext2_block_size: usize,
    buf: &[u8],
) -> Result<(), BlockError> {
    let device_block_size = device.block_size();
    let device_blocks_per_ext2_block = ext2_block_size / device_block_size;
    let start_device_block = (ext2_block_num as usize) * device_blocks_per_ext2_block;

    if buf.len() < ext2_block_size { return Err(BlockError::IoError); }
    device.write_as(role, start_device_block as u64, device_blocks_per_ext2_block, &buf[..ext2_block_size])
}

/// `BlockDevice::check_place` for `count` blocks of the filesystem from `block` on.
pub(super) fn check_place<B: BlockDevice + ?Sized>(device: &B, block: u32, count: u32, size: usize) -> Result<(), BlockError> {
    let sectors = size / device.block_size();
    device.check_place(u64::from(block) * sectors as u64, count as usize * sectors)
}

/// Number of direct block pointers in the inode
const DIRECT_BLOCKS: u32 = 12;

/// Index of single indirect block pointer
const SINGLE_INDIRECT: usize = 12;

/// Index of double indirect block pointer
const DOUBLE_INDIRECT: usize = 13;

/// Index of triple indirect block pointer
const TRIPLE_INDIRECT: usize = 14;

/// Read a specific data block number for a file
///
/// Given a logical block index (0 = first block of file, 1 = second, etc.),
/// returns the physical block number on disk.
///
/// # Arguments
/// * `device` - The block device to read from
/// * `inode` - The inode containing block pointers
/// * `superblock` - The superblock (for block size calculation)
/// * `logical_block` - Logical block index within the file (0-based)
///
/// # Returns
/// * `Ok(Some(block_num))` - Physical block number on disk
/// * `Ok(None)` - Sparse hole (block pointer is 0)
/// * `Err(BlockError)` - I/O error or out of bounds
pub fn get_block_num<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    logical_block: u32,
) -> Result<Option<u32>, BlockError> {
    if inode.has_extents(superblock) {
        return Ok(extents::run(device, inode, superblock, logical_block)?.0);
    }
    let block_size = superblock.block_size();
    let ptrs_per_block = (block_size / 4) as u32; // 4 bytes per u32 block pointer

    // Read block pointers safely from packed struct
    let i_block = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block)) };

    // Direct blocks (0-11)
    if logical_block < DIRECT_BLOCKS {
        let block_num = i_block[logical_block as usize];
        return Ok(if block_num == 0 {
            None
        } else {
            Some(block_num)
        });
    }

    let direct_count = DIRECT_BLOCKS;
    let single_indirect_count = ptrs_per_block;
    let double_indirect_count = ptrs_per_block * ptrs_per_block;

    // Single indirect block (12)
    if logical_block < direct_count + single_indirect_count {
        let single_indirect_ptr = i_block[SINGLE_INDIRECT];
        if single_indirect_ptr == 0 {
            return Ok(None); // Sparse hole
        }

        let index_in_indirect = logical_block - direct_count;
        let block_num = read_pointer(device, single_indirect_ptr, block_size, index_in_indirect)?;
        return Ok(if block_num == 0 {
            None
        } else {
            Some(block_num)
        });
    }

    // Double indirect block (13)
    if logical_block < direct_count + single_indirect_count + double_indirect_count {
        let double_indirect_ptr = i_block[DOUBLE_INDIRECT];
        if double_indirect_ptr == 0 {
            return Ok(None); // Sparse hole
        }

        let index_in_double = logical_block - direct_count - single_indirect_count;
        let first_level_index = index_in_double / ptrs_per_block;
        let second_level_index = index_in_double % ptrs_per_block;

        // Read first-level indirect block (contains pointers to second-level blocks)
        let second_level_ptr = read_pointer(device, double_indirect_ptr, block_size, first_level_index)?;
        if second_level_ptr == 0 {
            return Ok(None); // Sparse hole
        }

        // Read second-level indirect block (contains pointers to data blocks)
        let block_num = read_pointer(device, second_level_ptr, block_size, second_level_index)?;
        return Ok(if block_num == 0 {
            None
        } else {
            Some(block_num)
        });
    }

    // Triple indirect block (14). Block numbers go on past the last one it
    // reaches, and a damaged inode's size can too: no hole lies there.
    let index_in_triple =
        logical_block - direct_count - single_indirect_count - double_indirect_count;
    let first_level_index = index_in_triple / (ptrs_per_block * ptrs_per_block);
    if first_level_index >= ptrs_per_block {
        return Err(BlockError::OutOfBounds);
    }
    let triple_indirect_ptr = i_block[TRIPLE_INDIRECT];
    if triple_indirect_ptr == 0 {
        return Ok(None); // Sparse hole
    }

    let second_level_index = (index_in_triple / ptrs_per_block) % ptrs_per_block;
    let third_level_index = index_in_triple % ptrs_per_block;

    // Read first-level indirect block
    let second_level_ptr = read_pointer(device, triple_indirect_ptr, block_size, first_level_index)?;
    if second_level_ptr == 0 {
        return Ok(None); // Sparse hole
    }

    // Read second-level indirect block
    let third_level_ptr = read_pointer(device, second_level_ptr, block_size, second_level_index)?;
    if third_level_ptr == 0 {
        return Ok(None); // Sparse hole
    }

    // Read third-level indirect block (contains pointers to data blocks)
    let block_num = read_pointer(device, third_level_ptr, block_size, third_level_index)?;
    Ok(if block_num == 0 {
        None
    } else {
        Some(block_num)
    })
}

/// One pointer block's entries, kept while a walk stays inside it.
struct PointerTable {
    block: u32,
    entries: Vec<u32>,
}

/// Entry `index` of pointer block `block` (0: a hole), read once per run of
/// lookups inside the same block.
fn pointer_at<B: BlockDevice + ?Sized>(
    device: &B,
    table: &mut Option<PointerTable>,
    block: u32,
    block_size: usize,
    index: u32,
) -> Result<Option<u32>, BlockError> {
    if block == 0 {
        return Ok(None);
    }
    if table.as_ref().is_none_or(|table| table.block != block) {
        let entries = read_indirect_block(device, block, block_size)?;
        *table = Some(PointerTable { block, entries });
    }
    let entry = table
        .as_ref()
        .and_then(|table| table.entries.get(index as usize).copied())
        .ok_or(BlockError::IoError)?;
    Ok((entry != 0).then_some(entry))
}

/// The data blocks of `inode` over `[offset, offset + len)` (`len` 0: to the
/// end of the file), clamped to its size: `each(first, count)` for each run of
/// physically consecutive blocks, in file order. Holes end a run and are not
/// reported. Each pointer block is read once while the walk stays inside it,
/// as `get_block_num` would map each block on its own. An absent pointer
/// block skips its whole subtree, and the walk ends at the triple-indirect
/// range's end, so its cost follows the blocks and pointer tables the file
/// has, not its size: a sparse terabyte is a few steps (Sol review of #3539).
pub fn for_each_data_run<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    offset: u64,
    len: u64,
    mut each: impl FnMut(u32, u32),
) -> Result<(), BlockError> {
    for_each_run(device, inode, superblock, offset, len, |_, first, count| {
        each(first, count);
        true
    })
}

/// `for_each_data_run` with the block of the file that each run begins with, for as long as
/// `each` says to go on.
pub(super) fn for_each_run<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    offset: u64,
    len: u64,
    mut each: impl FnMut(u32, u32, u32) -> bool,
) -> Result<(), BlockError> {
    let block_size = superblock.block_size();
    let size = inode.size();
    let end = if len == 0 { size } else { offset.saturating_add(len).min(size) };
    if block_size < 4 || offset >= end || inode.is_inline(superblock) {
        return Ok(());
    }
    if inode.has_extents(superblock) {
        let mut logical = offset / block_size as u64;
        let last = end.div_ceil(block_size as u64).min(u32::MAX.into());
        // No file has more blocks than its filesystem: a damaged one could
        // name the same ones for ever.
        let mut left = superblock.s_blocks_count;
        while logical < last {
            let (first, count) = extents::run(device, inode, superblock, logical as u32)?;
            let count = u64::from(count).min(last - logical) as u32;
            if let Some(first) = first {
                left = left.checked_sub(count).ok_or(BlockError::IoError)?;
                if !each(logical as u32, first, count) {
                    return Ok(());
                }
            }
            logical += u64::from(count);
        }
        return Ok(());
    }
    let p = (block_size / 4) as u64;
    let direct = u64::from(DIRECT_BLOCKS);
    let single_end = direct + p;
    let double_end = single_end + p * p;
    let triple_end = double_end + p * p * p;
    let mut logical = offset / block_size as u64;
    let last = end.div_ceil(block_size as u64).min(triple_end);
    let i_block = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block)) };
    let mut tables: [Option<PointerTable>; 6] = Default::default();
    let [single, double_outer, double_inner, triple_outer, triple_middle, triple_inner] = &mut tables;
    let mut run: Option<(u32, u32, u32)> = None;
    while logical < last {
        // The block at `logical`, and the next logical block that can have one.
        let (physical, next) = if logical < direct {
            (Some(i_block[logical as usize]).filter(|&block| block != 0), logical + 1)
        } else if logical < single_end {
            match i_block[SINGLE_INDIRECT] {
                0 => (None, single_end),
                table => (pointer_at(device, single, table, block_size, (logical - direct) as u32)?, logical + 1),
            }
        } else if logical < double_end {
            let index = logical - single_end;
            match i_block[DOUBLE_INDIRECT] {
                0 => (None, double_end),
                table => match pointer_at(device, double_outer, table, block_size, (index / p) as u32)? {
                    Some(inner) => {
                        (pointer_at(device, double_inner, inner, block_size, (index % p) as u32)?, logical + 1)
                    }
                    None => (None, single_end + (index / p + 1) * p),
                },
            }
        } else {
            let index = logical - double_end;
            match i_block[TRIPLE_INDIRECT] {
                0 => (None, triple_end),
                table => match pointer_at(device, triple_outer, table, block_size, (index / (p * p)) as u32)? {
                    Some(middle) => match pointer_at(device, triple_middle, middle, block_size, (index / p % p) as u32)? {
                        Some(inner) => {
                            (pointer_at(device, triple_inner, inner, block_size, (index % p) as u32)?, logical + 1)
                        }
                        None => (None, double_end + (index / p + 1) * p),
                    },
                    None => (None, double_end + (index / (p * p) + 1) * p * p),
                },
            }
        };
        let at = logical as u32;
        logical = next;
        match (run, physical) {
            (Some((from, start, count)), Some(block)) if start.checked_add(count) == Some(block) => {
                run = Some((from, start, count + 1));
            }
            (previous, physical) => {
                if previous.is_some_and(|(from, start, count)| !each(from, start, count)) {
                    return Ok(());
                }
                run = physical.map(|block| (at, block, 1));
            }
        }
    }
    if let Some((from, start, count)) = run {
        each(from, start, count);
    }
    Ok(())
}

/// Read the entire contents of a file
///
/// # Arguments
/// * `device` - The block device to read from
/// * `inode` - The inode containing block pointers and file size
/// * `superblock` - The superblock (for block size calculation)
///
/// # Returns
/// * `Ok(Vec<u8>)` - File contents
/// * `Err(BlockError)` - I/O error
pub fn read_file<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
) -> Result<Vec<u8>, BlockError> {
    if let Some(bytes) = ext4::inline(device, inode, superblock)? {
        return Ok(bytes);
    }
    let file_size = inode.size() as usize;
    if file_size == 0 {
        return Ok(Vec::new());
    }

    let bytes = read_file_range(device, inode, superblock, 0, file_size)?;
    if inode.is_dir() {
        ext4::check_directory(inode, superblock, &bytes)?;
    }
    Ok(bytes)
}

/// Read a portion of a file (for seek + read operations)
///
/// # Arguments
/// * `device` - The block device to read from
/// * `inode` - The inode containing block pointers
/// * `superblock` - The superblock (for block size calculation)
/// * `offset` - Starting byte offset within the file
/// * `length` - Number of bytes to read
///
/// # Returns
/// * `Ok(Vec<u8>)` - File contents (may be shorter than length if EOF reached)
/// * `Err(BlockError)` - I/O error
pub fn read_file_range<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, BlockError> {
    if let Some(mut bytes) = ext4::inline(device, inode, superblock)? {
        bytes.drain(..offset.min(bytes.len() as u64) as usize);
        bytes.truncate(length);
        return Ok(bytes);
    }
    let file_size = inode.size();
    let block_size = superblock.block_size();

    // The capacity of the filesystem itself: no read this function can satisfy
    // may be larger, because it materialises the whole requested range in one
    // Vec. Without this bound a corrupt or hostile inode turns a read into an
    // arbitrary allocation request -- an i_size of 0xFFFFFFF0 on a 256 MiB
    // filesystem was an immediate allocation-error panic, reached before a
    // single block pointer was ever examined, so no downstream block validation
    // could have caught it. Found by the ext2 fault-injection leg's
    // corrupt-inode shape (kernel/src/fs/vfs/fault.rs).
    let fs_capacity = unsafe {
        core::ptr::read_unaligned(core::ptr::addr_of!(superblock.s_blocks_count)) as u64
    }
    .saturating_mul(block_size as u64);

    if offset >= file_size {
        return Ok(Vec::new()); // Read past EOF
    }

    // Clamp length to not read past EOF
    let actual_length = core::cmp::min(length, (file_size - offset) as usize);
    if actual_length == 0 {
        return Ok(Vec::new());
    }
    // Checked after the clamp to EOF, so it refuses only what would be
    // allocated: a large `length` on a small file is an ordinary read.
    if actual_length as u64 > fs_capacity {
        return Err(BlockError::IoError);
    }

    let end_offset = offset + actual_length as u64;
    // A damaged inode's size can lie past the last block a number names.
    let end_block =
        u32::try_from(end_offset.div_ceil(block_size as u64)).map_err(|_| BlockError::OutOfBounds)?;
    let start_block = (offset / block_size as u64) as u32;
    let i_block = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(inode.i_block)) };
    // The first table of pointers is kept while the read has several blocks
    // of it. One block's pointer is looked up without memory: that is how a
    // page comes back from swap.
    let table = start_block.max(DIRECT_BLOCKS)..end_block.min(DIRECT_BLOCKS + (block_size / 4) as u32);
    let extents = inode.has_extents(superblock);
    let single_indirect = match i_block[SINGLE_INDIRECT] {
        block if block != 0 && table.len() > 1 && !extents => Some(read_indirect_block(device, block, block_size)?),
        _ => None,
    };
    let physical_for = |logical: u32| match &single_indirect {
        Some(entries) if table.contains(&logical) => {
            Ok(Some(entries[(logical - DIRECT_BLOCKS) as usize]).filter(|&block| block != 0))
        }
        _ => get_block_num(device, inode, superblock, logical),
    };

    // The whole blocks are read in place, and the ends that nobody asked for
    // are cut off: a read of one block asks for that block's memory alone.
    let blocks = (end_block - start_block) as usize;
    let mut result = Vec::new();
    result.try_reserve_exact(blocks * block_size).map_err(|_| BlockError::OutOfMemory)?;
    result.resize(blocks * block_size, 0);
    let max_run_blocks = core::cmp::max(1, crate::block::cache::READ_RUN_BYTES / block_size);
    let mut done = 0;
    while done < blocks {
        let logical = start_block + done as u32;
        // How many blocks from `logical` on lie together.
        let (first, mut run) = match extents {
            true => extents::run(device, inode, superblock, logical).map(|(first, run)| (first, run as usize))?,
            false => (physical_for(logical)?, 1),
        };
        run = run.min(blocks - done);
        let Some(first) = first else {
            // A hole: its zeros are there.
            done += run;
            continue;
        };
        run = run.min(max_run_blocks);
        while !extents
            && run < max_run_blocks.min(blocks - done)
            && physical_for(logical + run as u32)? == first.checked_add(run as u32)
        {
            run += 1;
        }
        read_ext2_blocks(device, first, run, block_size, &mut result[done * block_size..][..run * block_size])?;
        done += run;
    }
    let skipped = (offset % block_size as u64) as usize;
    result.truncate(skipped + actual_length);
    if skipped != 0 {
        result.copy_within(skipped.., 0);
        result.truncate(actual_length);
    }
    Ok(result)
}

/// Helper to read block pointers from an indirect block
///
/// Reads a block containing an array of u32 block pointers (little-endian).
///
/// # Arguments
/// * `device` - The block device to read from
/// * `block_num` - Physical block number of the indirect block
/// * `block_size` - Filesystem block size
///
/// # Returns
/// * `Ok(Vec<u32>)` - Array of block pointers
/// * `Err(BlockError)` - I/O error
fn read_indirect_block<B: BlockDevice + ?Sized>(
    device: &B,
    block_num: u32,
    block_size: usize,
) -> Result<Vec<u32>, BlockError> {
    // Use stack-based buffer to avoid heap allocation (bump allocator doesn't reclaim)
    let mut block_buf = [0u8; 4096]; // Max block size
    read_ext2_block(device, block_num, block_size, &mut block_buf[..block_size])?;

    // Parse as array of little-endian u32 pointers
    let num_pointers = block_size / 4;
    let mut pointers = Vec::new();
    pointers.try_reserve_exact(num_pointers).map_err(|_| BlockError::OutOfMemory)?;

    for i in 0..num_pointers {
        let offset = i * 4;
        let ptr = u32::from_le_bytes([
            block_buf[offset],
            block_buf[offset + 1],
            block_buf[offset + 2],
            block_buf[offset + 3],
        ]);
        pointers.push(ptr);
    }

    Ok(pointers)
}

/// Set a specific data block number for a file
///
/// Given a logical block index, sets the physical block number on disk.
/// This function allocates indirect blocks as needed.
///
/// # Arguments
/// * `device` - The block device to read/write
/// * `inode` - The inode to modify (mutable)
/// * `superblock` - The superblock (for block size calculation)
/// * `block_groups` - Mutable reference to block group descriptors (for block allocation)
/// * `logical_block` - Logical block index within the file (0-based)
/// * `physical_block` - Physical block number on disk to set
///
/// # Returns
/// * `Ok(())` - Block pointer set successfully
/// * `Err(BlockError)` - I/O error or allocation failure. When the disk is full,
///   the pointer blocks that this call allocated are given back.
pub fn set_block_num<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    logical_block: u32,
    physical_block: u32,
) -> Result<(), BlockError> {
    if inode.has_extents(superblock) {
        let extent = extents::Extent { logical: logical_block, start: physical_block, count: 1, written: true };
        return extents::insert(device, inode, superblock, block_groups, extent);
    }
    let block_size = superblock.block_size();
    let ptrs_per_block = (block_size / 4) as u32;

    // Direct blocks (0-11)
    if logical_block < DIRECT_BLOCKS {
        // Safety: Writing to packed struct requires unaligned access
        unsafe {
            let block_ptr = core::ptr::addr_of_mut!(inode.i_block[logical_block as usize]);
            core::ptr::write_unaligned(block_ptr, physical_block);
        }
        return Ok(());
    }

    // Which of the inode's three trees has the block, how many levels of
    // pointer blocks that tree has, and the block's place in it.
    let single_end = DIRECT_BLOCKS + ptrs_per_block;
    let double_end = single_end + ptrs_per_block * ptrs_per_block;
    let (root, levels, mut index) = if logical_block < single_end {
        (SINGLE_INDIRECT, 1, logical_block - DIRECT_BLOCKS)
    } else if logical_block < double_end {
        (DOUBLE_INDIRECT, 2, logical_block - single_end)
    } else {
        (TRIPLE_INDIRECT, 3, logical_block - double_end)
    };

    let mut table = inode.i_block[root];
    let mut made = Made { parent: None, blocks: [0; 3], count: 0 };
    if table == 0 {
        table = super::block_group::allocate_block(device, superblock, block_groups).map_err(allocation_error)?;
        inode.add_blocks(superblock, 1);
        inode.i_block[root] = table;
        made.add(None, root as u32, table);
    }
    // How many blocks one entry of `table` leads to.
    let mut reach = ptrs_per_block.pow(levels - 1);
    while reach > 1 {
        let entry = index / reach;
        index %= reach;
        reach /= ptrs_per_block;
        let mut next = read_pointer(device, table, block_size, entry)?;
        if next == 0 {
            next = match super::block_group::allocate_block(device, superblock, block_groups).map_err(allocation_error) {
                Ok(block) => block,
                Err(BlockError::NoSpace) => {
                    return Err(made.take_back(device, inode, superblock, block_groups));
                }
                Err(error) => return Err(error),
            };
            inode.add_blocks(superblock, 1);
            if let Err(error) = write_pointer(device, table, block_size, entry, next) {
                // Another failed write may have landed all the same.
                if error != BlockError::OutOfMemory {
                    return Err(error);
                }
                inode.add_blocks(superblock, -1);
                return Err(take_back(device, next, superblock, block_groups, error));
            }
            made.add(Some(table), entry, next);
        }
        table = next;
    }
    write_pointer(device, table, block_size, index, physical_block)
}

/// The pointer blocks that one `set_block_num` allocated, from the top down.
struct Made {
    /// What leads to the first: a pointer block, or None for the inode, and the
    /// entry there.
    parent: Option<(Option<u32>, u32)>,
    blocks: [u32; 3],
    count: usize,
}

impl Made {
    fn add(&mut self, parent: Option<u32>, entry: u32, block: u32) {
        self.parent.get_or_insert((parent, entry));
        self.blocks[self.count] = block;
        self.count += 1;
    }

    /// Take them back, as the disk had no room for the block below.
    fn take_back<B: BlockDevice + ?Sized>(
        &self,
        device: &B,
        inode: &mut Ext2Inode,
        superblock: &Ext2Superblock,
        block_groups: &mut [super::Ext2BlockGroupDesc],
    ) -> BlockError {
        let block_size = superblock.block_size();
        // What leads to them goes first, so nothing names a free block.
        match self.parent {
            None => return BlockError::NoSpace,
            Some((None, entry)) => inode.i_block[entry as usize] = 0,
            Some((Some(parent), entry)) => if write_pointer(device, parent, block_size, entry, 0).is_err() {
                return BlockError::MetadataPublishFailed;
            },
        }
        self.blocks[..self.count].iter().fold(BlockError::NoSpace, |error, block| {
            inode.add_blocks(superblock, -1);
            take_back(device, *block, superblock, block_groups, error)
        })
    }
}

/// Entry `index` of pointer block `block`. A write asks for these when memory
/// can be short, so neither this nor `write_pointer` uses the heap.
fn read_pointer<B: BlockDevice + ?Sized>(
    device: &B,
    block: u32,
    block_size: usize,
    index: u32,
) -> Result<u32, BlockError> {
    let mut bytes = [0u8; 4096];
    read_ext2_block(device, block, block_size, &mut bytes[..block_size])?;
    let entry = bytes[..block_size].as_chunks().0.get(index as usize).ok_or(BlockError::OutOfBounds)?;
    Ok(u32::from_le_bytes(*entry))
}

/// Set entry `index` of pointer block `block`.
fn write_pointer<B: BlockDevice + ?Sized>(
    device: &B,
    block: u32,
    block_size: usize,
    index: u32,
    pointer: u32,
) -> Result<(), BlockError> {
    let mut bytes = [0u8; 4096];
    read_ext2_block(device, block, block_size, &mut bytes[..block_size])?;
    let entry = bytes[..block_size].as_chunks_mut().0.get_mut(index as usize).ok_or(BlockError::OutOfBounds)?;
    *entry = pointer.to_le_bytes();
    write_ext2_block_as(device, Role::Pointers, block, block_size, &bytes[..block_size])
}

/// Why a block could not be allocated, as a device's error.
pub(super) fn allocation_error(error: &'static str) -> BlockError {
    use crate::syscall::errno::{ENOMEM, ENOSPC};
    match super::errno::errno(error).0 {
        ENOSPC => BlockError::NoSpace,
        ENOMEM => BlockError::OutOfMemory,
        _ => BlockError::IoError,
    }
}

/// Write the entire contents to a file
///
/// # Arguments
/// * `device` - The block device to write to
/// * `inode` - The inode to write to (will be modified)
/// * `superblock` - The superblock (for block size calculation)
/// * `block_groups` - Mutable reference to block group descriptors (for block allocation)
/// * `data` - Data to write
///
/// # Returns
/// * `Ok(())` - Write successful
/// * `Err(BlockError)` - I/O error
pub fn write_file<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    data: &[u8],
) -> Result<(), BlockError> {
    write_file_range(device, inode, superblock, block_groups, 0, data)
}

/// Private to one write under the filesystem's exclusive mount guard.
/// Publish writes the staged sectors before returning successfully, without
/// issuing a FLUSH. The enclosing sync supplies device-cache durability.
///
/// A batch saves requests, and a write does not need it. Without the memory for
/// one, each write goes to the device as it is made, which is allocation bits
/// before references too. swapd's writes depend on that: they are what frees
/// memory when there is none (#4552). A device that holds writes back joins
/// them itself, and gets each the same way.
pub(super) struct MetadataBatch<'a, B: BlockDevice + ?Sized> {
    device: &'a B,
    /// Each with whether it is one of the descriptors or the superblock.
    sectors: spin::Mutex<Vec<(u64, bool, [u8; 512])>>,
    /// Each group's bitmap: its first sector, the one after its last, and the
    /// group's free blocks when the batch began.
    bitmaps: Vec<(u64, u64, u16)>,
    /// The groups as they were, where their descriptors have more than counts.
    groups: Vec<super::Ext2BlockGroupDesc>,
    /// The sectors it can hold: `LIMIT`, or 0 without memory.
    limit: usize,
    /// The device has some of the metadata.
    landed: core::sync::atomic::AtomicBool,
    /// Why the batch takes no more writes, see `end`.
    ended: spin::Mutex<Option<BlockError>>,
}

impl<'a, B: BlockDevice + ?Sized> MetadataBatch<'a, B> {
    const LIMIT: usize = 128;

    pub(super) fn new(device: &'a B, superblock: &Ext2Superblock, groups: &[super::Ext2BlockGroupDesc]) -> Self {
        let (mut bitmaps, mut sectors, mut kept) = (Vec::new(), Vec::new(), Vec::new());
        let keep = if superblock.has_group_flags() { groups } else { &[] };
        let room = !device.holds_back()
            && bitmaps.try_reserve_exact(groups.len()).and_then(|()| sectors.try_reserve_exact(Self::LIMIT))
                .and_then(|()| kept.try_reserve_exact(keep.len())).is_ok();
        if room {
            kept.extend_from_slice(keep);
            let sectors_per_block = superblock.block_size() as u64 / 512;
            for group in groups {
                let start = group.bg_block_bitmap as u64 * sectors_per_block;
                bitmaps.push((start, start + sectors_per_block, group.bg_free_blocks_count));
            }
        }
        Self {
            device,
            sectors: spin::Mutex::new(sectors),
            bitmaps,
            groups: kept,
            limit: if room { Self::LIMIT } else { 0 },
            landed: core::sync::atomic::AtomicBool::new(false),
            ended: spin::Mutex::new(None),
        }
    }

    /// End the batch, as a write of its metadata failed. `OutOfMemory`: the
    /// device had no memory for the first of it, so it has none of it, and the
    /// caller takes the allocations back. Otherwise what it has is uncertain:
    /// a pointer block that it has can name one that it does not have.
    fn end(&self, error: BlockError) -> BlockError {
        let landed = self.landed.load(core::sync::atomic::Ordering::Acquire);
        let error = if error == BlockError::OutOfMemory && !landed { error } else { BlockError::MetadataPublishFailed };
        *self.ended.lock() = Some(error);
        error
    }

    fn check(&self) -> Result<(), BlockError> {
        self.ended.lock().map_or(Ok(()), Err)
    }

    fn write_through(&self, role: Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.device.write_as(role, start, count, bytes)?;
        self.landed.store(true, core::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn bitmap(&self, sector: u64) -> bool {
        self.bitmaps.iter().any(|(first, last, _)| sector >= *first && sector < *last)
    }

    /// The groups' free blocks as they were, after `publish` found no memory.
    pub(super) fn restore_counts(&self, groups: &mut [super::Ext2BlockGroupDesc]) {
        for (group, (_, _, free)) in groups.iter_mut().zip(&self.bitmaps) {
            group.bg_free_blocks_count = *free;
        }
        groups[..self.groups.len()].copy_from_slice(&self.groups);
    }

    pub(super) fn publish(&self) -> Result<(), BlockError> {
        self.check()?;
        // Do not hold even this private lock over device completion waits.
        let mut sectors = core::mem::take(&mut *self.sectors.lock());
        // Submit staged allocation bits, and then what is free, before staged
        // references in this batch.
        // Device-cache durability and ordering still require the enclosing barrier.
        let rank = |(sector, is_count, _): &(u64, bool, [u8; 512])| if self.bitmap(*sector) { 0 } else if *is_count { 1 } else { 2 };
        sectors.sort_unstable_by_key(|sector| (rank(sector), sector.0));
        let mut bytes = [0u8; 4096];
        let mut at = 0;
        while at < sectors.len() {
            let start = at;
            at += 1;
            while at < sectors.len() && at - start < 8 && sectors[at].0 == sectors[at - 1].0 + 1
                && rank(&sectors[at]) == rank(&sectors[start]) {
                at += 1;
            }
            for (slot, (_, _, data)) in sectors[start..at].iter().enumerate() {
                bytes[slot * 512..(slot + 1) * 512].copy_from_slice(data);
            }
            self.write_through(Role::Alone, sectors[start].0, at - start, &bytes[..(at - start) * 512])
                .map_err(|error| self.end(error))?;
        }
        sectors.clear();
        *self.sectors.lock() = sectors;
        Ok(())
    }

    fn validate(&self, start: u64, count: usize, len: usize) -> Result<usize, BlockError> {
        let bytes = count.checked_mul(self.block_size()).ok_or(BlockError::IoError)?;
        if len < bytes { return Err(BlockError::IoError); }
        if start.checked_add(count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        Ok(bytes)
    }
}

impl<B: BlockDevice + ?Sized> BlockDevice for MetadataBatch<'_, B> {
    fn is_read_only(&self) -> bool { self.device.is_read_only() }

    fn identity(&self) -> usize { self.device.identity() }

    fn read_block(&self, start: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(start, 1, bytes)
    }

    fn read_blocks(&self, start: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        let len = self.validate(start, count, bytes.len())?;
        if self.block_size() != 512 { return self.device.read_blocks(start, count, bytes); }
        let cached = {
            let sectors = self.sectors.lock();
            (0..count).all(|i| sectors.iter().any(|(sector, ..)| *sector == start + i as u64))
        };
        if !cached { self.device.read_blocks(start, count, &mut bytes[..len])?; }
        let sectors = self.sectors.lock();
        for i in 0..count {
            if let Some((_, _, data)) = sectors.iter().find(|(sector, ..)| *sector == start + i as u64) {
                bytes[i * 512..(i + 1) * 512].copy_from_slice(data);
            }
        }
        Ok(())
    }

    fn write_block(&self, start: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(start, 1, bytes)
    }

    fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_as(Role::Alone, start, count, bytes)
    }

    fn holds_back(&self) -> bool { self.device.holds_back() }

    fn keep_freed(&self, start: u64, map: &mut [u8]) { self.device.keep_freed(start, map) }

    fn check_place(&self, start: u64, count: usize) -> Result<(), BlockError> { self.device.check_place(start, count) }

    fn write_as(&self, role: Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let len = self.validate(start, count, bytes.len())?;
        if self.block_size() != 512 { return self.device.write_as(role, start, count, &bytes[..len]); }
        // The device gets it without its role.
        if matches!(role, Role::Data | Role::Pointers) { self.device.check_place(start, count)?; }
        if count > self.limit {
            self.publish()?;
            // A device without memory for the request has not begun it, and
            // whoever makes these writes takes back the ones before it.
            return self.write_through(role, start, count, &bytes[..len])
                .map_err(|error| if error == BlockError::OutOfMemory { error } else { self.end(error) });
        }
        self.check()?;
        let needed = {
            let sectors = self.sectors.lock();
            sectors.len() + (0..count).filter(|i| !sectors.iter().any(|(number, ..)| *number == start + *i as u64)).count()
        };
        if needed > self.limit { self.publish()?; }
        let mut sectors = self.sectors.lock();
        for i in 0..count {
            let sector = start + i as u64;
            let input = &bytes[i * 512..(i + 1) * 512];
            if let Some((_, _, data)) = sectors.iter_mut().find(|(number, ..)| *number == sector) {
                data.copy_from_slice(input);
            } else {
                let mut data = [0u8; 512];
                data.copy_from_slice(input);
                sectors.push((sector, role == Role::Counts, data));
            }
        }
        Ok(())
    }

    fn block_size(&self) -> usize { self.device.block_size() }
    fn num_blocks(&self) -> u64 { self.device.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.publish()?; self.device.flush() }
}

/// Write a portion of a file (for seek + write operations)
///
/// # Arguments
/// * `device` - The block device to write to
/// * `inode` - The inode to write to (will be modified)
/// * `superblock` - The superblock (for block size calculation)
/// * `block_groups` - Mutable reference to block group descriptors (for block allocation)
/// * `offset` - Starting byte offset within the file
/// * `data` - Data to write
///
/// # Returns
/// * `Ok(())` - Write successful
/// * `Err(BlockError)` - I/O error
pub fn write_file_range<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    data: &[u8],
) -> Result<(), BlockError> {
    let stored = write_file_range_tracked(device, inode, superblock, block_groups, offset, data)?;
    if stored.bytes < data.len() as u64 { Err(BlockError::NoSpace) } else { Ok(()) }
}

/// What a write did: whether bytes or addressing changed, and how many of its
/// bytes the file has. They are fewer than asked for when the disk is full; the
/// size of the file then ends with them, and the write allocated nothing past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stored {
    pub changed: bool,
    pub bytes: u64,
}

/// Report whether bytes or addressing changed while still applying ordinary
/// write timestamp semantics, even when the supplied bytes were identical.
pub(super) fn write_file_range_tracked<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    data: &[u8],
) -> Result<Stored, BlockError> {
    write_file_range_batched(device, inode, superblock, block_groups, offset, RangeData::Write(data), false)
}

/// Mapped writeback may visit a still-writable page more than once. Compare
/// against disk rather than rewriting bytes that have not changed since sync.
/// Returns whether data changed, so an identical snapshot preserves its
/// existing durability certificate.
pub fn write_mapped_file_range<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    data: &[u8],
) -> Result<bool, BlockError> {
    write_file_range_batched(device, inode, superblock, block_groups, offset, RangeData::Write(data), true)
        .map(|stored| stored.changed)
}

#[derive(Clone, Copy)]
pub(super) enum RangeData<'a> {
    Write(&'a [u8]),
    Preallocate { len: u64, extend: bool },
}

impl RangeData<'_> {
    pub(super) fn len(self) -> u64 {
        match self {
            Self::Write(data) => data.len() as u64,
            Self::Preallocate { len, .. } => len,
        }
    }

    pub(super) fn extends_file(self) -> bool {
        !matches!(self, Self::Preallocate { extend: false, .. })
    }
}

/// Allocation and indirect-pointer changes share a bounded, operation-local
/// metadata batch. Data goes directly to the backend. Publish the metadata on
/// both success and partial failure before the caller publishes the inode.
pub(super) fn write_file_range_batched<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    range: RangeData<'_>,
    mapped_writeback: bool,
) -> Result<Stored, BlockError> {
    if range.len() == 0 { return Ok(Stored { changed: false, bytes: 0 }); }
    let before = *inode;
    let metadata = MetadataBatch::new(device, superblock, block_groups);
    let result = write_file_range_impl(&metadata, device, inode, superblock, block_groups, offset, range, mapped_writeback);
    if let Err(error) = metadata.publish() {
        if error == BlockError::OutOfMemory {
            // The disk has none of the allocations, so there are none.
            *inode = before;
            metadata.restore_counts(block_groups);
        }
        return Err(error);
    }
    result
}

/// Give back a block that nothing links. The bitmap keeps it if that fails,
/// which the mount can neither undo nor leave to a clean shutdown.
fn take_back<B: BlockDevice + ?Sized>(
    device: &B,
    block: u32,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    error: BlockError,
) -> BlockError {
    match super::block_group::free_block(device, block, superblock, block_groups) {
        Ok(()) => error,
        Err(_) => BlockError::MetadataPublishFailed,
    }
}

/// Whole blocks of one write whose places on the disk follow one another, so
/// that one request takes them all. New ones (`fresh`) are allocated, and get
/// their pointers once the disk has their bytes.
struct Run {
    logical: u32,
    physical: u32,
    count: u32,
    /// Where their bytes begin in the write's data.
    at: usize,
    fresh: bool,
}

impl Run {
    /// The most bytes that one request carries.
    const LIMIT: usize = 256 * 1024;

    fn takes(&self, next: &Run, block_size: usize) -> bool {
        self.fresh == next.fresh
            && self.logical + self.count == next.logical
            && self.physical + self.count == next.physical
            && (self.count as usize + 1) * block_size <= Self::LIMIT
    }
}

/// Where a write stopped: the first block that does not have its bytes, or can
/// have some of them, and why.
type Stopped = (u32, BlockError);

/// Write the blocks of `run`, and link them if they are new. New ones that
/// cannot be written or linked are given back.
fn put_run<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    run: Option<Run>,
    data: &[u8],
) -> Result<(), Stopped> {
    let Some(run) = run else { return Ok(()) };
    let block_size = superblock.block_size();
    let bytes = &data[run.at..run.at + run.count as usize * block_size];
    let sectors = (block_size / data_device.block_size()) as u64;
    let written = data_device.write_as(Role::Data, u64::from(run.physical) * sectors, run.count as usize * sectors as usize, bytes);
    if !run.fresh {
        return written.map_err(|error| (run.logical, error));
    }
    // The blocks that `link_block` has seen: it gives the one that it refuses back.
    let (mut seen, mut stopped) = (0, run.logical);
    let result = written.and_then(|()| (0..run.count).try_for_each(|index| {
        (seen, stopped) = (index + 1, run.logical + index);
        link_block(device, inode, superblock, block_groups, stopped, run.physical + index)
    }));
    result.map_err(|error| (stopped, (seen..run.count).fold(error, |error, index| {
        take_back(device, run.physical + index, superblock, block_groups, error)
    })))
}

/// Make `physical`, a new block that has its bytes, block `logical` of the
/// file. It is given back if that fails.
pub(super) fn link_block<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    logical: u32,
    physical: u32,
) -> Result<(), BlockError> {
    if let Err(error) = set_block_num(device, inode, superblock, block_groups, logical, physical) {
        // Release the data block when a successful tree lookup finds no
        // reference to it; a pointer write that failed may still have landed.
        return Err(match get_block_num(device, inode, superblock, logical) {
            Ok(None) => take_back(device, physical, superblock, block_groups, error),
            _ => error,
        });
    }
    inode.add_blocks(superblock, 1);
    Ok(())
}

fn write_file_range_impl<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    range: RangeData<'_>,
    mapped_writeback: bool,
) -> Result<Stored, BlockError> {
    let mut end_offset = offset + range.len();
    let asked = end_offset;
    let mut run = None;
    let stored = if inode.has_extents(superblock) {
        store_in_extents(device, data_device, inode, superblock, block_groups, offset, range, mapped_writeback).map(|(changed, end)| {
            end_offset = end;
            changed
        })
    } else {
        store_blocks(device, data_device, inode, superblock, block_groups, offset, range, mapped_writeback, &mut run)
    };
    // The blocks that wait for their request come before the one that failed.
    let data = if let RangeData::Write(data) = range { data } else { &[] };
    let last = put_run(device, data_device, inode, superblock, block_groups, run, data);
    let mut changed = match (stored, last) {
        (Err((_, BlockError::MetadataPublishFailed)), _) => return Err(BlockError::MetadataPublishFailed),
        (_, Err((at, error))) | (Err((at, error)), Ok(())) => {
            // A full disk cuts a write short (write(2)): the blocks before the
            // one that has no room are in the file, and no other is.
            let room = u64::from(at) * superblock.block_size() as u64;
            if error != BlockError::NoSpace || mapped_writeback || !matches!(range, RangeData::Write(_)) || room <= offset {
                return Err(error);
            }
            end_offset = room;
            true
        }
        (Ok(changed), Ok(())) => changed,
    };

    // Update inode size if we extended the file
    let current_size = inode.size();
    let extended = range.extends_file() && end_offset > current_size && (end_offset == asked || matches!(range, RangeData::Write(_)));
    if extended {
        if matches!(range, RangeData::Preallocate { .. }) {
            zero_file_tail(device, data_device, inode, superblock, current_size)?;
        }
        changed = true;
        // Update i_size (lower 32 bits)
        unsafe {
            let size_ptr = core::ptr::addr_of_mut!(inode.i_size);
            core::ptr::write_unaligned(size_ptr, end_offset as u32);
        }
        inode.i_dir_acl = (end_offset >> 32) as u32;
    }

    // Update modification and change timestamps
    match range {
        RangeData::Write(_) if !mapped_writeback || changed => {
            inode.update_timestamps(false, true, true);
        }
        RangeData::Preallocate { .. } if changed => {
            inode.update_timestamps(false, extended, true);
        }
        _ => {}
    }

    Ok(Stored { changed, bytes: end_offset - offset })
}

/// The blocks of a write: whether one changed. The last of them may still be
/// in `waiting`, also when this fails: they come before the one where it stopped.
fn store_blocks<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    range: RangeData<'_>,
    mapped_writeback: bool,
    waiting: &mut Option<Run>,
) -> Result<bool, Stopped> {
    let block_size = superblock.block_size();
    let start_block = (offset / block_size as u64) as u32;
    let offset_in_first_block = (offset % block_size as u64) as usize;
    let end_offset = offset + range.len();
    let end_block = ((end_offset + block_size as u64 - 1) / block_size as u64) as u32;

    let mut data_pos = 0usize;
    let mut changed = false;
    // Use stack-based buffer to avoid heap allocation (bump allocator doesn't reclaim)
    let mut block_buf = [0u8; 4096]; // Max block size

    for logical_block in start_block..end_block {
        // Get physical block number, allocating if necessary
        let mut allocated = false;
        let physical_block = match get_block_num(device, inode, superblock, logical_block) {
            Ok(Some(block_num)) => block_num,
            Ok(None) => {
                // Sparse hole or no block allocated - allocate a new block
                allocated = true;
                super::block_group::allocate_data_block(device, superblock, block_groups)
                    .map_err(|error| (logical_block, allocation_error(error)))?
            }
            Err(e) => {
                return Err((logical_block, e));
            }
        };
        if !allocated && matches!(range, RangeData::Preallocate { .. }) {
            continue;
        }

        // Calculate which bytes in this block to write
        let block_offset = logical_block as u64 * block_size as u64;
        let start_in_block = if block_offset < offset {
            offset_in_first_block
        } else {
            0
        };
        let end_in_block = if block_offset + block_size as u64 > end_offset {
            (end_offset - block_offset) as usize
        } else {
            block_size
        };
        let bytes_to_write = end_in_block - start_in_block;

        // What a full block had matters only to tell whether it changed. A
        // device that holds writes back takes one more of it for less than a read.
        let compare = !allocated && (bytes_to_write != block_size || mapped_writeback || !data_device.holds_back());
        if compare {
            if let Err(e) = read_ext2_block(
                data_device,
                physical_block,
                block_size,
                &mut block_buf[..block_size],
            ) {
                return Err((logical_block, e));
            }
        }

        if let RangeData::Write(data) = range {
            let at = data_pos;
            let input = &data[at..at + bytes_to_write];
            data_pos += bytes_to_write;
            if compare && block_buf[start_in_block..end_in_block] == *input {
                continue;
            }
            if bytes_to_write == block_size {
                changed = true;
                let next = Run { logical: logical_block, physical: physical_block, count: 1, at, fresh: allocated };
                match waiting {
                    Some(run) if run.takes(&next, block_size) => run.count += 1,
                    _ => {
                        let run = waiting.replace(next);
                        put_run(device, data_device, inode, superblock, block_groups, run, data).map_err(|(at, error)| {
                            // A write ends at the first block that fails, so
                            // the one behind it is not written any more.
                            *waiting = None;
                            (at, if allocated { take_back(device, physical_block, superblock, block_groups, error) } else { error })
                        })?;
                    }
                }
                continue;
            }
            // For the same reason those that wait go before this one.
            put_run(device, data_device, inode, superblock, block_groups, waiting.take(), data).map_err(|(at, error)| {
                (at, if allocated { take_back(device, physical_block, superblock, block_groups, error) } else { error })
            })?;
            if allocated {
                // Every byte of a new block must be initialized before its pointer
                // becomes visible, including bytes outside a partial write.
                block_buf[..block_size].fill(0);
            }
            block_buf[start_in_block..end_in_block].copy_from_slice(input);
        } else {
            block_buf[..block_size].fill(0);
        }
        changed = true;

        // Write the block back
        if let Err(e) =
            write_ext2_block_as(data_device, Role::Data, physical_block, block_size, &block_buf[..block_size])
        {
            return Err((logical_block, if allocated { take_back(device, physical_block, superblock, block_groups, e) } else { e }));
        }
        if allocated {
            link_block(device, inode, superblock, block_groups, logical_block, physical_block)
                .map_err(|error| (logical_block, error))?;
        }
    }
    Ok(changed)
}

/// `store_blocks` for a file with extents, run by run: whether something changed,
/// and where it ended. A reservation ends early when the disk has only small places.
fn store_in_extents<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    offset: u64,
    range: RangeData<'_>,
    mapped_writeback: bool,
) -> Result<(bool, u64), Stopped> {
    /// The most runs that one step reserves.
    const RUNS: usize = 16;
    let size = superblock.block_size();
    let end = offset + range.len();
    let last = end.div_ceil(size as u64);
    let (mut at, mut changed, mut runs) = (offset, false, 0);
    let mut buffer = [0u8; 4096];
    let buffer = &mut buffer[..size];
    while at < end {
        let logical = (at / size as u64) as u32;
        let stop = |error| (logical, error);
        let (place, run) = extents::find(device, inode, superblock, logical).map_err(stop)?;
        let run = u64::from(run).min(last - u64::from(logical)) as u32;
        let RangeData::Write(data) = range else {
            let mut count = run;
            if place == Place::Hole {
                if runs == RUNS {
                    break;
                }
                runs += 1;
                count = put_extent(device, data_device, inode, superblock, block_groups, place, logical, run, None).map_err(stop)?;
                changed = true;
            }
            at = ((u64::from(logical) + u64::from(count)) * size as u64).min(end);
            continue;
        };
        let rest = &data[(at - offset) as usize..];
        let from = (at % size as u64) as usize;
        // What stays as it is: bytes that the disk has, and zeros where it reads as
        // these. A write gives a hole its blocks all the same, but a page does not. A
        // device that holds writes back takes a block again for less than a read.
        let compare = mapped_writeback || !data_device.holds_back();
        if from != 0 || rest.len() < size {
            let input = &rest[..rest.len().min(size - from)];
            if let Place::Written(block) = place {
                read_ext2_block(data_device, block, size, buffer).map_err(stop)?;
            } else {
                buffer.fill(0);
            }
            if buffer[from..from + input.len()] != *input || (place == Place::Hole && !mapped_writeback) {
                buffer[from..from + input.len()].copy_from_slice(input);
                put_extent(device, data_device, inode, superblock, block_groups, place, logical, 1, Some(buffer)).map_err(stop)?;
                changed = true;
            }
            at += input.len() as u64;
            continue;
        }
        let count = (run as usize).min(rest.len() / size).min(Run::LIMIT / size);
        let mut stays = |index: usize| {
            let input = &rest[index * size..][..size];
            match place {
                Place::Written(block) if compare => {
                    read_ext2_block(data_device, block + index as u32, size, buffer).map(|()| *buffer == *input)
                }
                Place::Hole if mapped_writeback => Ok(input.iter().all(|byte| *byte == 0)),
                Place::Reserved(_) => Ok(input.iter().all(|byte| *byte == 0)),
                _ => Ok(false),
            }
        };
        let mut done = 0;
        while done < count && stays(done).map_err(stop)? {
            done += 1;
        }
        if done == 0 {
            done = 1;
            while done < count && !stays(done).map_err(stop)? {
                done += 1;
            }
            let bytes = &rest[..done * size];
            done = put_extent(device, data_device, inode, superblock, block_groups, place, logical, done as u32, Some(bytes)).map_err(stop)? as usize;
            changed = true;
        }
        at += (done * size) as u64;
    }
    Ok((changed, at))
}

/// Give up to `count` blocks from `logical` on, which are at `place`, the bytes of
/// `data`, or without these reserve them. Says how many: a hole gets as many as there
/// are together. A new block has its bytes before anything leads to it, and one that
/// cannot be written or linked is given back.
fn put_extent<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    block_groups: &mut [super::Ext2BlockGroupDesc],
    place: Place,
    logical: u32,
    count: u32,
    data: Option<&[u8]>,
) -> Result<u32, BlockError> {
    /// The longest that a reserved one can be.
    const MOST: u32 = 32_767;
    let (start, count) = match place {
        Place::Hole => {
            let goal = extents::goal(device, inode, superblock, logical)?;
            super::block_group::allocate_run(device, superblock, block_groups, goal, count.min(MOST), logical != 0).map_err(allocation_error)?
        }
        Place::Reserved(start) | Place::Written(start) => (start, count),
    };
    let stored = data.map_or(Ok(()), |data| {
        let sectors = superblock.block_size() / data_device.block_size();
        let bytes = &data[..count as usize * superblock.block_size()];
        data_device.write_as(Role::Data, u64::from(start) * sectors as u64, count as usize * sectors, bytes)
    });
    let linked = stored.and_then(|()| match place {
        Place::Hole => {
            let extent = extents::Extent { logical, start, count, written: data.is_some() };
            extents::insert(device, inode, superblock, block_groups, extent)?;
            inode.add_blocks(superblock, count.into());
            Ok(())
        }
        Place::Reserved(_) => extents::mark_written(device, inode, superblock, block_groups, logical, count),
        Place::Written(_) => Ok(()),
    });
    linked.map(|()| count).map_err(|error| {
        // A write of the tree that failed may have landed all the same.
        if place != Place::Hole || !matches!(extents::find(device, inode, superblock, logical), Ok((Place::Hole, _))) {
            return error;
        }
        (start..start + count).fold(error, |error, block| take_back(device, block, superblock, block_groups, error))
    })
}

/// Helper to write block pointers to an indirect block
///
/// Writes an array of u32 block pointers (little-endian) to a block.
///
/// # Arguments
/// * `device` - The block device to write to
/// * `block_num` - Physical block number of the indirect block
/// * `block_size` - Filesystem block size
/// * `pointers` - Array of block pointers to write
///
/// # Returns
/// * `Ok(())` - Write successful
/// * `Err(BlockError)` - I/O error
fn write_indirect_block<B: BlockDevice + ?Sized>(
    device: &B,
    block_num: u32,
    block_size: usize,
    pointers: &[u32],
) -> Result<(), BlockError> {
    // Use stack-based buffer to avoid heap allocation (bump allocator doesn't reclaim)
    let mut block_buf = [0u8; 4096]; // Max block size
    let num_pointers = core::cmp::min(pointers.len(), block_size / 4);

    // Serialize pointers to little-endian bytes
    for i in 0..num_pointers {
        let offset = i * 4;
        let bytes = pointers[i].to_le_bytes();
        block_buf[offset..offset + 4].copy_from_slice(&bytes);
    }

    write_ext2_block_as(device, Role::Pointers, block_num, block_size, &block_buf[..block_size])
}

/// Count allocated data and pointer blocks in a retained inode tree, at most
/// as many as the disk has: a damaged map can name one block many times over.
pub(super) fn count_tree_blocks<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    inode: &Ext2Inode,
) -> Result<u32, BlockError> {
    if inode.has_extents(superblock) {
        return extents::count(device, inode, superblock);
    }
    let mut total = 0;
    walk_pointers(device, superblock, inode, &mut |_| {
        total += 1;
        total < superblock.s_blocks_count
    })?;
    Ok(total)
}

/// Visit each block that the pointers of a file without extents lead to, those with
/// pointers among them, until `visit` says that it is enough.
fn walk_pointers<B: BlockDevice + ?Sized>(
    device: &B, superblock: &Ext2Superblock, inode: &Ext2Inode, visit: &mut dyn FnMut(u32) -> bool,
) -> Result<(), BlockError> {
    fn go<B: BlockDevice + ?Sized>(
        device: &B, sb: &Ext2Superblock, pointer: u32, depth: u32, visit: &mut dyn FnMut(u32) -> bool,
    ) -> Result<bool, BlockError> {
        if !has_block(sb, pointer) {
            return Ok(true);
        }
        if !visit(pointer) {
            return Ok(false);
        }
        if depth != 0 {
            for child in read_indirect_block(device, pointer, sb.block_size())? {
                if !go(device, sb, child, depth - 1, visit)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    for (index, pointer) in { inode.i_block }.into_iter().enumerate() {
        if !go(device, superblock, pointer, (index as u32).saturating_sub(11), visit)? {
            break;
        }
    }
    Ok(())
}

/// Visit all blocks of a file, those that lead to others among them: the first of some,
/// and how many, until `visit` says that it is enough.
pub(super) fn walk_blocks<B: BlockDevice + ?Sized>(
    device: &B, superblock: &Ext2Superblock, inode: &Ext2Inode, visit: &mut dyn FnMut(u32, u32) -> bool,
) -> Result<(), BlockError> {
    if inode.has_extents(superblock) {
        return extents::walk(device, inode, superblock, &mut |first, count| Ok(visit(first, count)));
    }
    walk_pointers(device, superblock, inode, &mut |block| visit(block, 1))
}

/// The blocks that a walk of a map has come to: a page of bits for each 32768
/// blocks of the disk of which it has seen one.
pub(super) struct Seen(Vec<Vec<u64>>);

impl Seen {
    const WORDS: usize = 512;

    pub(super) fn new(superblock: &Ext2Superblock) -> Result<Self, BlockError> {
        let count = (superblock.s_blocks_count as usize).div_ceil(Self::WORDS * 64);
        let mut pages = Vec::new();
        pages.try_reserve_exact(count).map_err(|_| BlockError::OutOfMemory)?;
        pages.resize_with(count, Vec::new);
        Ok(Self(pages))
    }

    /// Whether the walk comes to `block`, which the disk has, for the first time.
    pub(super) fn first(&mut self, block: u32) -> Result<bool, BlockError> {
        let (word, bit) = (block as usize / 64, 1u64 << (block % 64));
        let page = &mut self.0[word / Self::WORDS];
        if page.is_empty() {
            page.try_reserve_exact(Self::WORDS).map_err(|_| BlockError::OutOfMemory)?;
            page.resize(Self::WORDS, 0);
        }
        let word = &mut page[word % Self::WORDS];
        let first = *word & bit == 0;
        *word |= bit;
        Ok(first)
    }
}

/// How many blocks the map of the inode names, or, inside, one that it names
/// twice, or that is the inode's block of attributes too. The walk ends there,
/// so it is never longer than the disk, whatever a damaged map says. Pointers to
/// no block of this filesystem are passed over.
pub(super) fn tree_names<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    inode: &Ext2Inode,
) -> Result<Result<usize, u32>, BlockError> {
    if inode.has_extents(superblock) {
        return extents::names(device, inode, superblock);
    }
    let (pointers, attributes) = (inode.i_block, inode.i_file_acl);
    fn visit<B: BlockDevice + ?Sized>(
        device: &B, sb: &Ext2Superblock, pointer: u32, depth: u32, seen: &mut Seen, names: &mut usize,
    ) -> Result<Result<(), u32>, BlockError> {
        if !has_block(sb, pointer) {
            return Ok(Ok(()));
        }
        if !seen.first(pointer)? {
            return Ok(Err(pointer));
        }
        *names += 1;
        if depth != 0 {
            for child in read_indirect_block(device, pointer, sb.block_size())? {
                if let Err(twice) = visit(device, sb, child, depth - 1, seen, names)? {
                    return Ok(Err(twice));
                }
            }
        }
        Ok(Ok(()))
    }
    if pointers[DIRECT_BLOCKS as usize..] == [0; 3] {
        // Most files, with no memory and no read.
        let mut names = 0;
        for (index, &pointer) in pointers.iter().enumerate().filter(|(_, pointer)| has_block(superblock, **pointer)) {
            if pointer == attributes || pointers[..index].contains(&pointer) {
                return Ok(Err(pointer));
            }
            names += 1;
        }
        return Ok(Ok(names));
    }
    let (mut seen, mut names) = (Seen::new(superblock)?, 0);
    if has_block(superblock, attributes) {
        seen.first(attributes)?;
    }
    for (index, pointer) in pointers.into_iter().enumerate() {
        if let Err(twice) = visit(device, superblock, pointer, (index as u32).saturating_sub(11), &mut seen, &mut names)? {
            return Ok(Err(twice));
        }
    }
    Ok(Ok(names))
}

/// Whether `pointer` names a block of this filesystem.
fn has_block(superblock: &Ext2Superblock, pointer: u32) -> bool {
    pointer != 0 && (superblock.s_first_data_block..superblock.s_blocks_count).contains(&pointer)
}

/// One bounded step of suffix reclamation: the last allocations of an inode's
/// block tree in tail order, the pointer blocks that still hold earlier
/// children with those children cleared, and the inode's new pointers.
pub(super) struct TailBatch {
    pub blocks: Vec<u32>,
    pub edits: Vec<(u32, Vec<u32>)>,
    pub pointers: [u32; 15],
    pub complete: bool,
    /// Pointers to no block of this filesystem, which are dropped unfreed.
    wild: usize,
}

#[cfg(test)]
std::thread_local! {
    /// Refuse this thread's next tail batch, as a refused reservation would.
    pub(super) static REFUSE_TAIL_BATCH: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Detach at most `limit` allocations from the tail of a block tree. Nothing
/// is written; only the boundary path's pointer blocks (at most three) change.
pub(super) fn take_tail_blocks<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    inode: &Ext2Inode,
    limit: usize,
    keep: u64,
) -> Result<TailBatch, BlockError> {
    let pointers = inode.i_block;
    let mut batch = TailBatch {
        blocks: Vec::new(),
        edits: Vec::new(),
        pointers,
        complete: false,
        wild: 0,
    };
    // The batch's room comes first: at most `limit` blocks, and the
    // boundary path's pointer blocks, one per indirection level.
    #[cfg(test)]
    if REFUSE_TAIL_BATCH.with(|refuse| refuse.replace(false)) {
        return Err(BlockError::OutOfMemory);
    }
    if inode.has_extents(superblock) {
        extents::take_tail(device, inode, superblock, limit, keep, &mut batch)?;
        return Ok(batch);
    }
    batch.blocks.try_reserve_exact(limit).map_err(|_| BlockError::OutOfMemory)?;
    batch.edits.try_reserve_exact(3).map_err(|_| BlockError::OutOfMemory)?;
    let mut budget = limit;
    let fanout = superblock.block_size() as u64 / 4;
    let firsts = [12, 12 + fanout, 12 + fanout + fanout.pow(2)];
    for index in (0..15usize).rev() {
        if budget == 0 {
            break;
        }
        let depth = (index as u32).saturating_sub(11);
        batch.pointers[index] =
            trim_tail(device, superblock, pointers[index], depth,
                if index < 12 { index as u64 } else { firsts[index - 12] },
                keep, &mut budget, &mut batch)?;
    }
    batch.complete = budget != 0;
    if batch.wild != 0 {
        log::warn!("ext2: dropped {} out-of-range block pointers", batch.wild);
    }
    Ok(batch)
}

fn trim_tail<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    pointer: u32,
    depth: u32,
    first: u64,
    keep: u64,
    budget: &mut usize,
    batch: &mut TailBatch,
) -> Result<u32, BlockError> {
    if pointer == 0 {
        return Ok(0);
    }
    let stride = (superblock.block_size() as u64 / 4).pow(depth);
    if first + stride <= keep {
        return Ok(pointer);
    }
    if !has_block(superblock, pointer) {
        batch.wild += 1;
        return Ok(0);
    }
    if depth > 0 {
        let mut children = read_indirect_block(device, pointer, superblock.block_size())?;
        let mut changed = false;
        for (index, child) in children.iter_mut().enumerate().rev() {
            if *budget == 0 {
                break;
            }
            let trimmed = trim_tail(device, superblock, *child, depth - 1,
                first + index as u64 * (stride / (superblock.block_size() as u64 / 4)),
                keep, budget, batch)?;
            changed |= trimmed != *child;
            *child = trimmed;
        }
        if *budget == 0 || children.iter().any(|child| *child != 0) {
            if changed {
                batch.edits.push((pointer, children));
            }
            return Ok(pointer);
        }
    }
    batch.blocks.push(pointer);
    *budget -= 1;
    Ok(0)
}

/// Write the pointer blocks a tail batch rewrote.
pub(super) fn write_pointer_blocks<B: BlockDevice + ?Sized>(
    device: &B,
    block_size: usize,
    edits: &[(u32, Vec<u32>)],
) -> Result<(), BlockError> {
    for (block, pointers) in edits {
        write_indirect_block(device, *block, block_size, pointers)?;
    }
    Ok(())
}

/// Resize a regular inode without allocating blocks for sparse extension.
/// Zero the retained EOF block on shrink and the old EOF tail on growth so
/// neither re-extension nor reads of newly exposed bytes reveal stale data.
pub fn resize_file<B: BlockDevice + ?Sized>(
    device: &B,
    inode: &mut Ext2Inode,
    superblock: &Ext2Superblock,
    length: u64,
) -> Result<(), BlockError> {
    let old_size = inode.size();
    if old_size != length {
        zero_file_tail(device, device, inode, superblock, old_size.min(length))?;
    }
    inode.i_size = length as u32;
    inode.i_dir_acl = (length >> 32) as u32;
    inode.update_timestamps(false, true, true);
    Ok(())
}

fn zero_file_tail<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    boundary: u64,
) -> Result<(), BlockError> {
    let end = boundary.next_multiple_of(superblock.block_size() as u64);
    zero_range(device, data_device, inode, superblock, boundary, end)
}

/// Write zeros over what the file has from `start` to `end`. A hole stays one.
#[inline(never)]
pub(super) fn zero_range<B: BlockDevice + ?Sized, D: BlockDevice + ?Sized>(
    device: &B,
    data_device: &D,
    inode: &Ext2Inode,
    superblock: &Ext2Superblock,
    start: u64,
    end: u64,
) -> Result<(), BlockError> {
    let block_size = superblock.block_size();
    let mut at = start;
    while at < end {
        let next = end.min((at / block_size as u64 + 1) * block_size as u64);
        if let Some(block) = get_block_num(device, inode, superblock, (at / block_size as u64) as u32)? {
            let from = (at % block_size as u64) as usize;
            let mut buf = [0u8; 4096];
            read_ext2_block(data_device, block, block_size, &mut buf[..block_size])?;
            buf[from..from + (next - at) as usize].fill(0);
            check_place(data_device, block, 1, block_size)?;
            write_ext2_block(data_device, block, block_size, &buf[..block_size])?;
        }
        at = next;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Disk {
        bytes: spin::Mutex<Vec<u8>>,
        io: spin::Mutex<(usize, usize)>,
    }

    impl BlockDevice for Disk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.io.lock().0 += 1;
            let at = block as usize * 512;
            buf.copy_from_slice(&self.bytes.lock()[at..at + buf.len()]);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.io.lock().1 += 1;
            let at = block as usize * 512;
            self.bytes.lock()[at..at + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn write_blocks(&self, block: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            let len = count.checked_mul(512).ok_or(BlockError::IoError)?;
            if buf.len() < len { return Err(BlockError::IoError); }
            self.write_block(block, &buf[..len])
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { (self.bytes.lock().len() / 512) as u64 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn disk(block_size: usize) -> (Disk, Ext2Superblock) {
        let mut bytes = [0u8; 1024];
        bytes[0..4].copy_from_slice(&128u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&512u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&u32::from(block_size == 1024).to_le_bytes());
        bytes[24..28].copy_from_slice(&(block_size.trailing_zeros() - 10).to_le_bytes());
        bytes[32..36].copy_from_slice(&512u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&128u32.to_le_bytes());
        bytes[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
        let sb = Ext2Superblock::from_bytes(&bytes).unwrap();
        (Disk { bytes: spin::Mutex::new(alloc::vec![0xa5; block_size * 512]),
                io: spin::Mutex::new((0, 0)) }, sb)
    }

    struct OrderedDisk {
        disk: Disk,
        writes: spin::Mutex<Vec<u64>>,
        fail: Option<u64>,
    }
    impl BlockDevice for OrderedDisk {
        fn read_block(&self, sector: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.disk.read_block(sector, bytes) }
        fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> { self.write_blocks(sector, 1, bytes) }
        fn write_blocks(&self, sector: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
            self.writes.lock().push(sector);
            if self.fail == Some(sector) { return Err(BlockError::IoError); }
            self.disk.write_blocks(sector, count, bytes)
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { self.disk.num_blocks() }
        fn flush(&self) -> Result<(), BlockError> { self.disk.flush() }
    }

    #[test]
    fn metadata_batch_reuses_reads_and_publishes_bitmap_before_pointers() {
        let (disk, sb) = disk(4096);
        let dev = OrderedDisk { disk, writes: spin::Mutex::new(Vec::new()), fail: None };
        let mut group: super::super::Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_block_bitmap = 20;
        let batch = MetadataBatch::new(&dev, &sb, &[group]);
        assert_eq!(batch.identity(), dev.identity());
        for byte in 0..64 {
            write_ext2_block(&batch, 10, 4096, &[byte; 4096]).unwrap();
            write_ext2_block(&batch, 20, 4096, &[byte + 1; 4096]).unwrap();
        }
        let mut bytes = [0; 4096];
        read_ext2_block(&batch, 10, 4096, &mut bytes).unwrap();
        assert_eq!(bytes, [63; 4096]);
        assert_eq!(*dev.disk.io.lock(), (0, 0));
        batch.publish().unwrap();
        assert_eq!(*dev.writes.lock(), [160, 80]);
        assert_eq!(dev.disk.io.lock().1, 2);
        read_ext2_block(&dev, 20, 4096, &mut bytes).unwrap();
        assert_eq!(bytes, [64; 4096]);
    }

    #[test]
    fn metadata_batch_is_bounded_and_keeps_every_sector() {
        let (dev, sb) = disk(4096);
        let batch = MetadataBatch::new(&dev, &sb, &[]);
        for sector in 0..256 {
            batch.write_block(sector, &[sector as u8; 512]).unwrap();
            assert!(batch.sectors.lock().len() <= MetadataBatch::<Disk>::LIMIT);
        }
        batch.publish().unwrap();
        for sector in 0..256 {
            let mut bytes = [0; 512];
            dev.read_block(sector, &mut bytes).unwrap();
            assert_eq!(bytes, [sector as u8; 512]);
        }
        assert_eq!(dev.io.lock().1, 32);
    }

    #[test]
    fn metadata_batch_stops_before_pointers_when_bitmap_publication_fails() {
        let (disk, sb) = disk(4096);
        let dev = OrderedDisk { disk, writes: spin::Mutex::new(Vec::new()), fail: Some(160) };
        let mut group: super::super::Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_block_bitmap = 20;
        let batch = MetadataBatch::new(&dev, &sb, &[group]);
        write_ext2_block(&batch, 10, 4096, &[1; 4096]).unwrap();
        write_ext2_block(&batch, 20, 4096, &[2; 4096]).unwrap();
        assert_eq!(batch.publish(), Err(BlockError::MetadataPublishFailed));
        assert_eq!(*dev.writes.lock(), [160]);
        assert_eq!(dev.disk.io.lock().1, 0);
    }

    #[test]
    fn metadata_batch_retains_reserved_storage_across_publications() {
        let (dev, sb) = disk(4096);
        let batch = MetadataBatch::new(&dev, &sb, &[]);
        let storage = batch.sectors.lock().as_ptr();
        for sector in 0..256 {
            batch.write_block(sector, &[sector as u8; 512]).unwrap();
        }
        batch.publish().unwrap();
        let sectors = batch.sectors.lock();
        assert!(sectors.is_empty());
        assert_eq!(sectors.as_ptr(), storage);
        assert!(sectors.capacity() >= MetadataBatch::<Disk>::LIMIT);
    }

    fn allocation_disk() -> (Disk, Ext2Superblock, super::super::Ext2BlockGroupDesc) {
        let (dev, sb) = disk(4096);
        let mut group: super::super::Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_block_bitmap = 20;
        group.bg_free_blocks_count = 472;
        let mut bytes = dev.bytes.lock();
        bytes.fill(0);
        bytes[20 * 4096..20 * 4096 + 5].fill(0xff);
        drop(bytes);
        (dev, sb, group)
    }

    #[test]
    fn allocating_a_writeback_batch_publishes_each_metadata_block_once() {
        let (dev, sb, group) = allocation_disk();
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        let bytes = alloc::vec![0x5c; 65 * 4096];
        write_file_range(&dev, &mut inode, &sb, &mut [group], 0, &bytes).unwrap();
        // Two runs of data blocks, one bitmap, and one indirect block.
        assert_eq!(dev.io.lock().1, 4);
        assert_eq!(inode.size(), bytes.len() as u64);
        let actual = read_file_range(&dev, &inode, &sb, 0, bytes.len()).unwrap();
        assert_eq!(actual, bytes);
    }

    #[test]
    fn file_write_reports_uncertain_allocation_metadata() {
        let (disk, sb, group) = allocation_disk();
        let dev = OrderedDisk { disk, writes: spin::Mutex::new(Vec::new()), fail: Some(160) };
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        let result = write_file_range(&dev, &mut inode, &sb, &mut [group], 0, &[0x5c; 4096]);
        assert_eq!(result, Err(BlockError::MetadataPublishFailed));
        assert_eq!(*dev.writes.lock(), [40 * 8, 160]);
    }

    #[test]
    fn failed_data_initialization_keeps_the_hole_and_releases_allocation() {
        let (disk, sb, group) = allocation_disk();
        let dev = OrderedDisk { disk, writes: spin::Mutex::new(Vec::new()), fail: Some(320) };
        for data in [&[0x5c; 4096][..], &[0x5c; 3 * 4096]] {
            let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
            inode.i_size = 4096;
            let mut groups = [group];
            assert_eq!(write_file_range(&dev, &mut inode, &sb, &mut groups, 0, data), Err(BlockError::IoError));
            let block = inode.i_block[0];
            let blocks = inode.i_blocks;
            let free = groups[0].bg_free_blocks_count;
            assert_eq!((block, blocks, free), (0, 0, 472));
            assert_eq!(read_file_range(&dev, &inode, &sb, 0, 4096).unwrap(), [0; 4096]);
            assert_eq!(dev.disk.bytes.lock()[20 * 4096 + 5], 0);
        }
    }

    /// The disk is full when the 13th block of a run needs a pointer block:
    /// the ones before it stay, and the rest is free again.
    #[test]
    fn a_run_without_room_for_its_pointers_gives_the_rest_back() {
        let (dev, sb, mut group) = allocation_disk();
        group.bg_free_blocks_count = 14;
        dev.bytes.lock()[20 * 4096 + 5..21 * 4096].fill(0xff);
        dev.bytes.lock()[20 * 4096 + 5..20 * 4096 + 7].copy_from_slice(&[0, 0xc0]);
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        let mut groups = [group];
        assert_eq!(write_file_range(&dev, &mut inode, &sb, &mut groups, 0, &[0x5c; 14 * 4096]), Err(BlockError::NoSpace));
        let (free, blocks, pointers) = (groups[0].bg_free_blocks_count, inode.i_blocks, inode.i_block);
        assert_eq!((free, blocks), (2, 12 * 8));
        assert_eq!(pointers[..12], core::array::from_fn::<u32, 12, _>(|i| 40 + i as u32));
        assert_eq!(pointers[12], 0);
        assert_eq!(dev.bytes.lock()[20 * 4096 + 5..20 * 4096 + 7], [0xff, 0xcf]);
    }

    #[test]
    fn ext2_block_write_uses_one_native_request_and_preserves_neighbors() {
        let (dev, sb) = disk(4096);
        let bytes = [0x5c; 4096];
        write_ext2_block(&dev, 20, sb.block_size(), &bytes).unwrap();
        assert_eq!(dev.io.lock().1, 1);
        let stored = dev.bytes.lock();
        assert_eq!(&stored[20 * 4096..21 * 4096], &bytes);
        assert_eq!(stored[20 * 4096 - 1], 0xa5);
        assert_eq!(stored[21 * 4096], 0xa5);
        drop(stored);
        assert_eq!(write_ext2_block(&dev, 20, 4096, &bytes[..512]), Err(BlockError::IoError));
        assert_eq!(dev.io.lock().1, 1);
    }

    #[test]
    fn mapped_writeback_skips_identical_full_and_partial_blocks() {
        let (dev, sb) = disk(4096);
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_block[0] = 20;
        inode.i_size = 4096;
        inode.i_blocks = 8;
        inode.i_mtime = 7;
        inode.i_ctime = 7;
        let bytes = [0xa5; 4096];
        assert!(!write_mapped_file_range(&dev, &mut inode, &sb, &mut [], 0, &bytes).unwrap());
        assert!(!write_mapped_file_range(&dev, &mut inode, &sb, &mut [], 13, &bytes[..37]).unwrap());
        assert_eq!(dev.io.lock().1, 0);
        let times = (inode.i_mtime, inode.i_ctime);
        assert_eq!(times, (7, 7));
        assert!(write_mapped_file_range(&dev, &mut inode, &sb, &mut [], 13, b"changed").unwrap());
        assert_eq!(dev.io.lock().1, 1);
        let times = (inode.i_mtime, inode.i_ctime);
        assert_eq!(times, (1, 1));
        assert!(!write_mapped_file_range(&dev, &mut inode, &sb, &mut [], 13, b"changed").unwrap());
        assert_eq!(dev.io.lock().1, 1);
        let stored = dev.bytes.lock();
        assert_eq!(&stored[20 * 4096 + 13..20 * 4096 + 20], b"changed");
        assert_eq!(stored[20 * 4096 + 12], 0xa5);
        assert_eq!(stored[20 * 4096 + 20], 0xa5);
    }

    #[test]
    fn identical_normal_writes_preserve_write_timestamp_semantics() {
        let (dev, sb) = disk(4096);
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_block[0] = 20;
        inode.i_size = 4096;
        inode.i_blocks = 8;
        inode.i_mtime = 7;
        inode.i_ctime = 7;
        assert!(!write_file_range_tracked(&dev, &mut inode, &sb, &mut [], 0, &[0xa5; 4096]).unwrap().changed);
        assert_eq!(dev.io.lock().1, 0);
        let times = (inode.i_mtime, inode.i_ctime);
        assert_eq!(times, (1, 1));
        write_file_range(&dev, &mut inode, &sb, &mut [], 13, &[0xa5; 37]).unwrap();
        assert_eq!(dev.io.lock().1, 0);
        assert!(write_file_range_tracked(&dev, &mut inode, &sb, &mut [], 13, b"changed").unwrap().changed);
        assert_eq!(dev.io.lock().1, 1);
        let stored = dev.bytes.lock();
        assert_eq!(&stored[20 * 4096 + 13..20 * 4096 + 20], b"changed");
        assert_eq!(stored[20 * 4096 + 12], 0xa5);
        assert_eq!(stored[20 * 4096 + 20], 0xa5);
    }

    #[test]
    fn identical_inode_write_does_not_submit_another_write() {
        let (dev, mut sb) = disk(4096);
        sb.s_rev_level = 1;
        sb.s_inode_size = 256;
        let mut group: super::super::Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        let inode = Ext2Inode::new_regular_file(0o640, 42, 7);
        inode.write_to(&dev, 8, &sb, &[group]).unwrap();
        inode.write_to(&dev, 8, &sb, &[group]).unwrap();
        assert_eq!(*dev.io.lock(), (2, 1));
    }

    #[test]
    fn inode_io_preserves_neighbors_and_touches_one_sector() {
        for block_size in [1024, 4096] {
            let (dev, mut sb) = disk(block_size);
            sb.s_rev_level = 1;
            sb.s_inode_size = 256;
            let mut group: super::super::Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
            group.bg_inode_table = 8;
            let before = dev.bytes.lock().clone();
            let inode = Ext2Inode::new_regular_file(0o640, 42, 7);
            inode.write_to(&dev, 8, &sb, &[group]).unwrap();
            let loaded = Ext2Inode::read_from(&dev, 8, &sb, &[group]).unwrap();
            assert_eq!(loaded.permissions(), 0o640);
            let uid = loaded.i_uid;
            assert_eq!(uid, 42);
            assert_eq!(*dev.io.lock(), (2, 1));
            let at = block_size * 8 + 7 * 256;
            let after = dev.bytes.lock();
            assert_eq!(&before[..at], &after[..at]);
            assert_eq!(&before[at + 128..], &after[at + 128..]);
        }
    }

    #[test]
    fn bounded_suffix_batches_preserve_prefix_at_every_indirection_depth() {
        for block_size in [1024, 4096] {
            for depth in 1u32..=3 {
                let (dev, sb) = disk(block_size);
                let fanout = block_size as u64 / 4;
                let mut pointers = [0; 15];
                pointers[0] = 100;
                pointers[11 + depth as usize] = 8;
                for level in 0..depth {
                    let mut children = alloc::vec![0; block_size / 4];
                    if level + 1 < depth { children[0] = 9 + level; }
                    else { for (i, child) in children[..130].iter_mut().enumerate() {
                        *child = 101 + i as u32;
                    } }
                    write_indirect_block(&dev, 8 + level, block_size, &children).unwrap();
                }
                let first = 12 + if depth >= 2 { fanout } else { 0 }
                    + if depth == 3 { fanout.pow(2) } else { 0 };
                let keep = first + 2;
                let original = pointers;
                let mut freed = Vec::new();
                loop {
                    let before = dev.bytes.lock().clone();
                    let writes = dev.io.lock().1;
                    let batch = take_tail_blocks(&dev, &sb, &Ext2Inode { i_block: pointers, ..Ext2Inode::new_regular_file(0, 0, 0) }, 64, keep).unwrap();
                    assert_eq!(*dev.bytes.lock(), before);
                    assert_eq!(dev.io.lock().1, writes);
                    assert!(batch.blocks.len() <= 64);
                    assert!(batch.edits.len() <= 3);
                    // Planning alone performs no writes to the live tree.
                    let inode = Ext2Inode { i_block: pointers,
                        ..Ext2Inode::new_regular_file(0o600, 0, 0) };
                    assert_eq!(get_block_num(&dev, &inode, &sb, first as u32).unwrap(), Some(101));
                    write_pointer_blocks(&dev, block_size, &batch.edits).unwrap();
                    pointers = batch.pointers;
                    if batch.blocks.is_empty() { break; }
                    freed.extend(batch.blocks);
                }
                freed.sort_unstable();
                assert_eq!(freed, (103..231).collect::<Vec<_>>());
                assert_eq!(pointers, original);
                let inode = Ext2Inode { i_block: pointers,
                    ..Ext2Inode::new_regular_file(0o600, 0, 0) };
                assert_eq!(get_block_num(&dev, &inode, &sb, (first + 1) as u32).unwrap(), Some(102));
                assert_eq!(get_block_num(&dev, &inode, &sb, (first + 2) as u32).unwrap(), None);
                // Unlink still removes the retained data and its pointer blocks.
                let rest = take_tail_blocks(&dev, &sb, &Ext2Inode { i_block: pointers, ..Ext2Inode::new_regular_file(0, 0, 0) }, 64, 0).unwrap();
                assert_eq!(rest.blocks.len(), 3 + depth as usize);
                assert_eq!(rest.pointers, [0; 15]);
            }
        }
    }

    #[test]
    fn test_direct_block_ranges() {
        // With 4KB block size, direct blocks cover 0-11 (48KB)
        assert_eq!(DIRECT_BLOCKS, 12);
        assert_eq!(SINGLE_INDIRECT, 12);
        assert_eq!(DOUBLE_INDIRECT, 13);
        assert_eq!(TRIPLE_INDIRECT, 14);
    }

    #[test]
    fn test_block_pointer_capacity() {
        // For 4KB block size:
        // - 1024 pointers per indirect block
        // - Direct: 12 * 4KB = 48KB
        // - Single indirect: 1024 * 4KB = 4MB
        // - Double indirect: 1024^2 * 4KB = 4GB
        // - Triple indirect: 1024^3 * 4KB = 4TB
        let block_size = 4096;
        let ptrs_per_block = block_size / 4;

        assert_eq!(ptrs_per_block, 1024);

        let direct_bytes = DIRECT_BLOCKS * block_size;
        assert_eq!(direct_bytes, 49152); // 48KB

        let single_indirect_bytes = ptrs_per_block * block_size;
        assert_eq!(single_indirect_bytes, 4194304); // 4MB
    }
}
