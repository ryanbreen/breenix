//! The journal of an ext3 or ext4 filesystem that was not unmounted (Linux
//! kernel documentation, "ext4 Data Structures and Algorithms", "Journal").
//!
//! It is not written back: the filesystem is mounted read-only, and a block that
//! the journal has a later copy of is read from there. Without the journal the
//! rest makes no whole.
//!
//! Fast commits are not read. The filesystem is then whole, and as old as the
//! last full commit, some seconds.

use super::{block_group::{device_error, table_error}, ext4::sum, file::{get_block_num, read_ext2_block}, mount_device::Overlay, Access, Ext2BlockGroupDesc, Ext2Inode, Ext2Superblock};
use crate::block::{BlockDevice, BlockError};
use alloc::{boxed::Box, vec::Vec};

const MAGIC: u32 = 0xc03b_3998;
/// Features of the journal: numbers of 64 bits, checksums in two forms, and an
/// area of fast commits. Those with other bits than the first six are unknown.
const BIT_64: u32 = 0x2;
const CSUM_2: u32 = 0x8;
const CSUM_3: u32 = 0x10;
const FAST: u32 = 0x20;
const KNOWN: u32 = 0x3f;
/// Flags of a tag: the copy began like a block of the journal, no identifier
/// follows, and no tag does.
const ESCAPED: u32 = 1;
const SAME: u32 = 2;
const LAST: u32 = 8;
/// More copies or revocations than the largest journal of mke2fs has.
const MOST: usize = 1 << 20;

const DAMAGED: &str = "ext4 journal is damaged";
const NO_MEMORY: &str = "No memory for ext2 mount";

fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[derive(Clone, Copy)]
struct Later {
    block: u32,
    /// Its place among all copies: a later one counts.
    number: u32,
    /// Its transaction, counted from the first in the journal.
    transaction: u32,
    /// Where the copy is.
    at: u32,
    escaped: bool,
}

/// The blocks of which the journal has a later copy, in their order.
pub struct Replay {
    copies: Vec<Later>,
    /// Device blocks in one of the filesystem's.
    each: u64,
}

struct Journal<'a> {
    device: &'a dyn BlockDevice,
    superblock: &'a Ext2Superblock,
    inode: Ext2Inode,
    /// The start of its checksums, if it has some.
    seed: Option<u32>,
}

impl Journal<'_> {
    fn read(&self, block: u32, bytes: &mut [u8]) -> Result<u32, &'static str> {
        let error = device_error("Failed to read the ext4 journal");
        let at = get_block_num(self.device, &self.inode, self.superblock, block).map_err(&error)?.ok_or(DAMAGED)?;
        read_ext2_block(self.device, at, bytes.len(), bytes).map_err(&error)?;
        Ok(at)
    }

    /// Whether a block whose checksum is at `at` is as it was written.
    fn is_whole(&self, bytes: &[u8], at: usize) -> bool {
        self.seed.is_none_or(|seed| sum(seed, &[&bytes[..at], &[0; 4], &bytes[at + 4..]]) == long(bytes, at))
    }
}

fn push<T>(items: &mut Vec<T>, item: T) -> Result<(), &'static str> {
    if items.len() == MOST {
        return Err("ext4 journal is too large");
    }
    items.try_reserve(1).map_err(|_| NO_MEMORY)?;
    items.push(item);
    Ok(())
}

/// A device as it is with what its journal has.
struct Replayed<'a>(&'a dyn BlockDevice, &'a Replay);

impl BlockDevice for Replayed<'_> {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let bytes = count * self.block_size();
        let buf = buf.get_mut(..bytes).ok_or(BlockError::OutOfBounds)?;
        self.1.read(start, count, buf, &mut |start, count, buf| self.0.read_blocks(start, count, buf))
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::Unsupported)
    }
    fn block_size(&self) -> usize {
        self.0.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.0.num_blocks()
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

/// The superblock and the groups of the filesystem on `device`, if this driver
/// can read it, and what is to be read from its journal. With `noload` it is
/// taken as it is without the journal.
pub fn open(
    device: &dyn BlockDevice,
    noload: bool,
) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>, Option<Box<dyn Overlay>>), &'static str> {
    let (superblock, groups) = read(device)?;
    if !superblock.needs_replay() {
        return Ok((superblock, groups, None));
    }
    if noload {
        log::warn!("ext4: this filesystem was not unmounted; what only its journal has is not shown");
        return Ok((superblock, groups, None));
    }
    let found = match superblock.journal() {
        Some(ino) => Replay::load(device, &superblock, &groups, ino),
        None => Err("ext4 journal is on another disk"),
    };
    let replay = found.inspect_err(|error| {
        log::warn!("ext4: not mounted: {}; the option noload mounts it without its last changes", error);
    })?;
    log::info!("ext4: this filesystem was not unmounted; {} blocks are read from its journal", replay.copies.len());
    let (superblock, groups) = read(&Replayed(device, &replay))?;
    if superblock.block_size() as u64 != replay.each * device.block_size() as u64 {
        return Err(DAMAGED);
    }
    let overlay: Box<dyn Overlay> = Box::try_new(replay).map_err(|_| "No memory for ext2 mount")?;
    Ok((superblock, groups, Some(overlay)))
}

fn read(device: &dyn BlockDevice) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>), &'static str> {
    // It asks whether the superblock is one.
    let superblock = Ext2Superblock::read_from(device).map_err(device_error("Failed to read ext2 superblock"))?;
    if !superblock.is_whole() {
        log::warn!("ext4: not mounted: the superblock is damaged; check it with e2fsck");
        return Err("ext4 superblock is damaged");
    }
    let device_bytes = device.num_blocks().saturating_mul(device.block_size() as u64);
    if u64::from(superblock.s_blocks_count) * superblock.block_size() as u64 > device_bytes {
        log::warn!("ext2: {} blocks are more than the device has", { superblock.s_blocks_count });
        return Err("ext2 filesystem larger than its device");
    }
    if superblock.access() == Access::None {
        log::warn!("ext4: not mounted: features {:#x} and {:#x} have some that this kernel does not read",
            { superblock.s_feature_incompat }, { superblock.s_feature_ro_compat });
        return Err("ext2 features that this driver does not have");
    }
    let groups = Ext2BlockGroupDesc::read_table(device, &superblock).map_err(table_error)?;
    Ok((superblock, groups))
}

impl Replay {
    /// Read the journal in inode `ino`, up to the first transaction that was
    /// not completed.
    fn load(
        device: &dyn BlockDevice,
        superblock: &Ext2Superblock,
        groups: &[Ext2BlockGroupDesc],
        ino: u32,
    ) -> Result<Self, &'static str> {
        let size = superblock.block_size();
        let inode = Ext2Inode::read_from(device, ino, superblock, groups).map_err(device_error("Failed to read the ext4 journal"))?;
        let mut journal = Journal { device, superblock, inode, seed: None };
        let mut block = [0; 4096];
        let block = &mut block[..size];
        journal.read(0, block)?;
        let features = match long(block, 4) {
            4 => long(block, 0x28),
            _ => 0,
        };
        let (length, first) = (long(block, 0x10), long(block, 0x14));
        let fast = match long(block, 0x54) {
            _ if features & FAST == 0 => 0,
            0 => 256,
            count => count,
        };
        let end = length.saturating_sub(fast);
        let (mut sequence, mut at) = (long(block, 0x18), long(block, 0x1c));
        if long(block, 0) != MAGIC
            || !matches!(long(block, 4), 3 | 4)
            || long(block, 0xc) as usize != size
            || u64::from(length) * size as u64 > journal.inode.size()
            || first == 0
            || first >= end
            || at != 0 && !(first..end).contains(&at)
        {
            return Err(DAMAGED);
        }
        if features & !KNOWN != 0 {
            return Err("ext4 journal has features that this driver does not have");
        }
        if features & (CSUM_2 | CSUM_3) != 0 {
            journal.seed = Some(sum(!0, &[&block[0x30..0x40]]));
        }
        let mut copies = Vec::new();
        // A block, and the transaction that takes back the copies up to its own.
        let mut revoked: Vec<(u32, u32)> = Vec::new();
        let mut whole = (0, 0);
        let mut transaction = 0;
        // Every block of the ring is looked at once.
        let mut left = if at == 0 { 0 } else { end - first };
        let next = |at: u32| if at + 1 == end { first } else { at + 1 };
        'log: while left != 0 {
            left -= 1;
            journal.read(at, block)?;
            if long(block, 0) != MAGIC || long(block, 8) != sequence {
                break;
            }
            at = next(at);
            let limit = size - if journal.seed.is_some() { 4 } else { 0 };
            match long(block, 4) {
                1 => {
                    if !journal.is_whole(block, size - 4) {
                        break;
                    }
                    let wide = match features {
                        _ if features & CSUM_3 != 0 => 16,
                        _ if features & BIT_64 != 0 => 12,
                        _ => 8,
                    };
                    let mut tag = 12;
                    while tag + wide <= limit {
                        let (number, flags) = (long(block, tag), long(block, tag + 4));
                        let (high, expected) = match wide {
                            16 => (long(block, tag + 8), long(block, tag + 12)),
                            12 => (long(block, tag + 8), flags >> 16),
                            _ => (0, flags >> 16),
                        };
                        // Without numbers of 64 bits, the high half has anything.
                        let is_far = features & BIT_64 != 0 && high != 0;
                        if left == 0 || is_far || number >= superblock.s_blocks_count {
                            break 'log;
                        }
                        left -= 1;
                        let place = match journal.seed {
                            Some(seed) => {
                                let mut data = [0; 4096];
                                let place = journal.read(at, &mut data[..size])?;
                                let sum = sum(seed, &[&sequence.to_be_bytes(), &data[..size]]);
                                if expected != if wide == 16 { sum } else { sum & 0xffff } {
                                    break 'log;
                                }
                                place
                            }
                            None => get_block_num(device, &journal.inode, superblock, at)
                                .map_err(device_error("Failed to read the ext4 journal"))?
                                .ok_or(DAMAGED)?,
                        };
                        let later = Later {
                            block: number,
                            number: copies.len() as u32,
                            transaction,
                            at: place,
                            escaped: flags & ESCAPED != 0,
                        };
                        push(&mut copies, later)?;
                        at = next(at);
                        tag += wide + if flags & SAME == 0 { 16 } else { 0 };
                        if flags & LAST != 0 {
                            break;
                        }
                    }
                }
                2 => {
                    if !journal.is_whole(block, 0x10) {
                        break;
                    }
                    whole = (copies.len(), revoked.len());
                    transaction += 1;
                    sequence = sequence.wrapping_add(1);
                }
                5 => {
                    if !journal.is_whole(block, size - 4) {
                        break;
                    }
                    let end = (long(block, 12) as usize).min(limit);
                    let wide = if features & BIT_64 != 0 { 8 } else { 4 };
                    for number in block[..end].get(16..).unwrap_or(&[]).chunks_exact(wide) {
                        // The high half comes first.
                        push(&mut revoked, (long(number, wide - 4), transaction))?;
                    }
                }
                _ => break,
            }
        }
        copies.truncate(whole.0);
        revoked.truncate(whole.1);
        copies.sort_unstable_by_key(|copy: &Later| (copy.block, copy.number));
        revoked.sort_unstable();
        let mut kept = 0;
        for index in 0..copies.len() {
            let copy = copies[index];
            let is_last = copies.get(index + 1).is_none_or(|next| next.block != copy.block);
            let taken_back = revoked[..revoked.partition_point(|(block, _)| *block <= copy.block)]
                .last()
                .is_some_and(|(block, transaction)| *block == copy.block && *transaction >= copy.transaction);
            if is_last && !taken_back {
                copies[kept] = copy;
                kept += 1;
            }
        }
        copies.truncate(kept);
        Ok(Self { copies, each: (size / device.block_size()) as u64 })
    }
}

impl Overlay for Replay {
    fn read(
        &self,
        start: u64,
        count: usize,
        bytes: &mut [u8],
        read: &mut dyn FnMut(u64, usize, &mut [u8]) -> Result<(), BlockError>,
    ) -> Result<(), BlockError> {
        let size = bytes.len().checked_div(count).unwrap_or(0);
        let mut done = 0;
        while done < count {
            let at = start + done as u64;
            let (block, within) = (at / self.each, at % self.each);
            let next = self.copies.partition_point(|copy| u64::from(copy.block) < block);
            let copy = self.copies.get(next).filter(|copy| u64::from(copy.block) == block);
            let (from, most) = match (copy, self.copies.get(next)) {
                (Some(copy), _) => (u64::from(copy.at) * self.each + within, self.each - within),
                (None, Some(next)) => (at, u64::from(next.block) * self.each - at),
                (None, None) => (at, u64::MAX),
            };
            let length = most.min((count - done) as u64) as usize;
            let bytes = &mut bytes[done * size..(done + length) * size];
            read(from, length, bytes)?;
            if within == 0 && copy.is_some_and(|copy| copy.escaped) {
                bytes[..4].copy_from_slice(&MAGIC.to_be_bytes());
            }
            done += length;
        }
        Ok(())
    }
}
