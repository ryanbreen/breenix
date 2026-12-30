//! What ext4 keeps of a group besides what ext2 does (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms", "Block Group
//! Descriptors" and "Checksums"): flags for a bitmap that is not written yet, how
//! many inodes at the end of the group were never used, and checksums.
//!
//! mke2fs leaves the bitmaps of most groups as they are and says so in the flags.
//! Such a bitmap is told from what the group itself is made of. The first change
//! writes it, and the flag goes.
//!
//! Before anything names a block or an inode, its bitmap and the descriptor of its
//! group are written, in this order. These are two writes. After a loss of power between
//! them the group is as good as a damaged one: nothing is handed out from it and
//! nothing is given back to it until e2fsck was there.

use super::ext4::{sum, word};
use super::{file::read_ext2_block, Ext2BlockGroupDesc, Ext2Superblock};
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use core::sync::atomic::{AtomicU64, Ordering};

/// `bg_flags`: the bitmap of the inodes, and that of the blocks, is not written.
const INODES_UNWRITTEN: u16 = 1;
const BLOCKS_UNWRITTEN: u16 = 2;

/// Where the descriptor on the disk has its own checksum, and how many inodes at
/// the end of the group were never used.
const SUM: usize = 0x1e;
const UNUSED: usize = 0x1c;
/// The low halves of the bitmaps' checksums. In a descriptor of 64 bytes the high
/// halves are at `HIGH_SUMS`. Our copy has them where the disk has the low half
/// of the number of a bitmap that no released system knows, and so zeros.
const SUMS: usize = 0x18;
const HIGH_SUMS: usize = 0x38;
const KEPT_HIGH_SUMS: usize = 0x14;

/// CRC-16 with the lowest bit first.
fn crc16(mut crc: u16, bytes: &[u8]) -> u16 {
    for byte in bytes {
        crc ^= u16::from(*byte);
        for _ in 0..8 {
            crc = crc >> 1 ^ if crc & 1 != 0 { 0xa001 } else { 0 };
        }
    }
    crc
}

fn is_set(map: &[u8], bit: usize) -> bool {
    map[bit / 8] & 1 << (bit % 8) != 0
}

fn set(map: &mut [u8], bits: core::ops::Range<usize>) {
    for bit in bits {
        map[bit / 8] |= 1 << (bit % 8);
    }
}

impl Ext2BlockGroupDesc {
    fn bytes(&self) -> &[u8; 32] {
        // SAFETY: a descriptor is 32 bytes of plain numbers, without gaps.
        unsafe { &*(self as *const Self).cast() }
    }

    fn bytes_mut(&mut self) -> &mut [u8; 32] {
        // SAFETY: as in `bytes`, and every 32 bytes are a descriptor.
        unsafe { &mut *(self as *mut Self).cast() }
    }

    /// The first bytes of one on the disk.
    pub(super) fn from_disk(superblock: &Ext2Superblock, bytes: &[u8]) -> Self {
        // SAFETY: `bytes` has at least the 32 bytes of the packed struct.
        let mut group = unsafe { core::ptr::read_unaligned(bytes.as_ptr().cast::<Self>()) };
        if superblock.seed().is_some() && bytes.len() >= 64 {
            group.bytes_mut()[KEPT_HIGH_SUMS..][..4].copy_from_slice(&bytes[HIGH_SUMS..][..4]);
        }
        group
    }

    /// Put it into `bytes`, what the disk has of it. Says whether they are others.
    fn to_disk(self, superblock: &Ext2Superblock, number: u32, bytes: &mut [u8]) -> bool {
        let mut now = *self.bytes();
        let mut changed = false;
        let mut put = |bytes: &mut [u8], from: &[u8]| {
            changed |= *bytes != *from;
            bytes.copy_from_slice(from);
        };
        if superblock.seed().is_some() && bytes.len() >= 64 {
            put(&mut bytes[HIGH_SUMS..][..4], &now[KEPT_HIGH_SUMS..][..4]);
            now[KEPT_HIGH_SUMS..][..4].fill(0);
        }
        put(&mut bytes[..SUM], &now[..SUM]);
        if changed {
            if let Some(sum) = superblock.descriptor_sum(number, bytes) {
                bytes[SUM..SUM + 2].copy_from_slice(&sum.to_le_bytes());
            }
        }
        changed
    }
}

impl Ext2Superblock {
    /// Whether groups have flags, and their descriptors checksums.
    pub(super) fn has_group_flags(&self) -> bool {
        self.seed().is_some() || self.has_old_sums()
    }

    /// The checksum of descriptor `bytes` of `group`, where there is one.
    pub(super) fn descriptor_sum(&self, group: u32, bytes: &[u8]) -> Option<u16> {
        let group = group.to_le_bytes();
        let (head, tail) = (&bytes[..SUM], &bytes[SUM + 2..]);
        if let Some(seed) = self.seed() {
            return Some(sum(seed, &[&group, head, &[0; 2], tail]) as u16);
        }
        let parts: [&[u8]; 4] = [&{ self.identity }[..16], &group, head, tail];
        self.has_old_sums().then(|| parts.into_iter().fold(!0, crc16))
    }

    /// How many bits of a bitmap of `group` stand for something.
    fn bits(&self, group: usize, inodes: bool) -> usize {
        let group = group as u32;
        let (each, all) = if inodes {
            (self.s_inodes_per_group, self.s_inodes_count)
        } else {
            (self.s_blocks_per_group, self.s_blocks_count - self.s_first_data_block)
        };
        each.min(all.saturating_sub(group.saturating_mul(each))) as usize
    }

    /// Where `group` has the superblock or a copy of it, the descriptors behind that
    /// with the room for more, and those that lie in the groups that they describe:
    /// the first block of each and how many, or 0. The descriptors of the filesystem
    /// are `blocks`, with `in_block` in each. A disk that Linux made larger can have
    /// both: a group whose own descriptor lies in the second way has none of the first
    /// behind its copy, and a file can have that block.
    pub(super) fn copies(&self, group: u64, in_block: usize, blocks: u32) -> [(u64, u64); 3] {
        let first = u64::from(self.s_first_data_block) + group * u64::from(self.s_blocks_per_group);
        let together = self.descriptors_together().min(blocks);
        let has_superblock = u64::from(self.has_superblock(group));
        let (part, place) = (group / in_block as u64, group % in_block as u64);
        let is_spread = part >= u64::from(together);
        let behind = if is_spread { 0 } else { u64::from(together) + u64::from(word(&{ self.identity }, 0xce - 104)) };
        // The first two groups of those that a block describes have it, and the last.
        let spread = is_spread && [0, 1, in_block as u64 - 1].contains(&place);
        [(first, has_superblock), (first + 1, has_superblock * behind), (first + has_superblock, u64::from(spread))]
    }

    /// Mark in the bitmap `map` of the blocks of group `index` what the filesystem
    /// itself is made of there.
    fn mark_own(&self, groups: &[Ext2BlockGroupDesc], index: usize, map: &mut [u8]) {
        let each = u64::from(self.s_blocks_per_group);
        let first = u64::from(self.s_first_data_block) + index as u64 * each;
        let bits = self.bits(index, false) as u64;
        let mut mark = |block: u64, count: u64| {
            let start = block.clamp(first, first + bits) - first;
            let end = (block + count).clamp(first, first + bits) - first;
            set(map, start as usize..end as usize);
        };
        let size = self.block_size();
        let in_block = size / self.descriptor_size().unwrap_or(32);
        let blocks = groups.len().div_ceil(in_block) as u32;
        for (block, count) in self.copies(index as u64, in_block, blocks) {
            mark(block, count);
        }
        let table = (self.s_inodes_per_group as usize * self.inode_size()).div_ceil(size) as u64;
        for group in groups {
            mark(group.bg_block_bitmap.into(), 1);
            mark(group.bg_inode_bitmap.into(), 1);
            mark(group.bg_inode_table.into(), table);
        }
    }

    /// The checksum of a bitmap.
    fn map_sum(&self, inodes: bool, map: &[u8]) -> Option<u32> {
        let bits = if inodes { self.s_inodes_per_group } else { self.s_blocks_per_group };
        Some(sum(self.seed()?, &[&map[..(bits as usize).div_ceil(8)]]))
    }

    /// Whether checksums of 32 bits have both halves.
    fn has_high_sums(&self) -> bool {
        self.descriptor_size().is_ok_and(|size| size >= 64)
    }
}

/// Read the bitmap of the inodes, or of the blocks, of group `index` into `map`, a
/// block. Says whether it is to be trusted.
pub(super) fn read_map<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &[Ext2BlockGroupDesc],
    index: usize,
    inodes: bool,
    map: &mut [u8],
) -> Result<bool, BlockError> {
    let group = &groups[index];
    let (block, free, unwritten) = if inodes {
        (group.bg_inode_bitmap, group.bg_free_inodes_count, INODES_UNWRITTEN)
    } else {
        (group.bg_block_bitmap, group.bg_free_blocks_count, BLOCKS_UNWRITTEN)
    };
    let size = superblock.block_size();
    if !superblock.has_group_flags() {
        return read_ext2_block(device, block, size, map).map(|()| true);
    }
    let is_good = if group.bg_pad & unwritten != 0 {
        let bits = superblock.bits(index, inodes);
        map.fill(0);
        set(map, bits..8 * size);
        if !inodes {
            superblock.mark_own(groups, index, map);
        }
        (0..bits).filter(|bit| !is_set(map, *bit)).count() == usize::from(free)
    } else {
        read_ext2_block(device, block, size, map)?;
        superblock.map_sum(inodes, map).is_none_or(|sum| {
            let at = usize::from(inodes) * 2;
            let half = |from: usize| word(group.bytes(), from + at);
            sum & 0xffff == half(SUMS) && (!superblock.has_high_sums() || sum >> 16 == half(KEPT_HIGH_SUMS))
        })
    };
    if !is_good {
        say(index, inodes);
    }
    Ok(is_good)
}

/// Once a minute, that a group is passed over.
fn say(group: usize, inodes: bool) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let now = crate::time::current_unix_time() as u64;
    if now.saturating_sub(SAID.load(Ordering::Relaxed)) >= 60 {
        SAID.store(now, Ordering::Relaxed);
        let what = if inodes { "inodes" } else { "blocks" };
        log::warn!("ext4: the map of the {} of group {} is damaged, so it is passed over; check the disk with e2fsck", what, group);
    }
}

/// `map` is what the bitmap of the group on the disk is to be from now on.
pub(super) fn note_map(superblock: &Ext2Superblock, group: &mut Ext2BlockGroupDesc, inodes: bool, map: &[u8]) {
    if !superblock.has_group_flags() {
        return;
    }
    group.bg_pad &= !if inodes { INODES_UNWRITTEN } else { BLOCKS_UNWRITTEN };
    if let Some(sum) = superblock.map_sum(inodes, map) {
        let (at, has_high_sums) = (usize::from(inodes) * 2, superblock.has_high_sums());
        let bytes = group.bytes_mut();
        bytes[SUMS + at..][..2].copy_from_slice(&(sum as u16).to_le_bytes());
        if has_high_sums {
            bytes[KEPT_HIGH_SUMS + at..][..2].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
        }
    }
}

/// The inode of bit `bit` in the group is taken. It is the first free one, so all
/// before it have been used.
pub(super) fn note_inode(superblock: &Ext2Superblock, group: &mut Ext2BlockGroupDesc, bit: u32) {
    if superblock.has_group_flags() {
        let left = superblock.s_inodes_per_group - bit - 1;
        let unused = word(group.bytes(), UNUSED).min(left) as u16;
        group.bytes_mut()[UNUSED..][..2].copy_from_slice(&unused.to_le_bytes());
    }
}

/// Write the descriptor of group `index`, whose bitmap was just written: the
/// checksum of that is in it, and the flag that there was none.
pub(super) fn write_group<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &[Ext2BlockGroupDesc],
    index: usize,
) -> Result<(), BlockError> {
    if !superblock.has_group_flags() {
        return Ok(());
    }
    let (size, each) = (superblock.block_size(), superblock.descriptor_size()?);
    let mut block = [0; 4096];
    let block = &mut block[..size];
    let at = superblock.descriptor_block((index / (size / each)) as u32, (size / each) as u32) as u32;
    read_ext2_block(device, at, size, block)?;
    groups[index].to_disk(superblock, index as u32, &mut block[index % (size / each) * each..][..each]);
    super::file::write_ext2_block_as(device, Role::Counts, at, size, block)
}

/// Write the descriptors that are not on the disk like this. With `previous`, all
/// that are others there: the disk can have part of a write that failed.
pub(super) fn write_table<B: BlockDevice + ?Sized>(
    device: &B,
    superblock: &Ext2Superblock,
    groups: &[Ext2BlockGroupDesc],
    previous: Option<&[Ext2BlockGroupDesc]>,
) -> Result<(), BlockError> {
    let (size, each) = (superblock.block_size(), superblock.descriptor_size()?);
    let mut block = [0; 4096];
    let block = &mut block[..size];
    for (part, groups) in groups.chunks(size / each).enumerate() {
        let first = part * (size / each);
        let is_same = |(index, group): (usize, &Ext2BlockGroupDesc)| previous.is_some_and(|all| all[first + index].bytes() == group.bytes());
        if groups.iter().enumerate().all(is_same) {
            continue;
        }
        let at = superblock.descriptor_block(part as u32, (size / each) as u32) as u32;
        read_ext2_block(device, at, size, block)?;
        let mut changed = previous.is_some();
        for (index, group) in groups.iter().enumerate() {
            changed |= group.to_disk(superblock, (first + index) as u32, &mut block[index * each..][..each]);
        }
        if changed {
            super::file::write_ext2_block_as(device, Role::Counts, at, size, block)?;
        }
    }
    Ok(())
}
