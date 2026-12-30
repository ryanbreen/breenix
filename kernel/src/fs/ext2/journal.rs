//! The journal of an ext3 or ext4 filesystem that was not unmounted (Linux
//! kernel documentation, "ext4 Data Structures and Algorithms", "Journal").
//!
//! A mount reads the whole journal first, and judges it (`Replay::load`). It is
//! whole up to its end, where a loss of power leaves a transaction without a
//! commit, or it is damaged: a block that belongs there does not hold, or
//! something newer lies behind the end. From a whole one each block goes to its
//! place, up to the last commit, before anything else is read (`replay`).
//!
//! Where that cannot be, nothing is ever written: such a block is read from the
//! journal, and the disk takes no writes for as long as it is mounted
//! (`MountDevice::seal`), whatever a superblock in the journal says. So it is with
//! a damaged journal, on a device that takes no writes, on a disk that another
//! host can have mounted, and with fast commits. These are not read, so the
//! filesystem is then whole, and as old as the last full commit, some seconds.

use super::{block_group::{device_error, table_error}, ext4::sum, file::get_block_num, mount_device::{MountDevice, Overlay}, Access, Ext2BlockGroupDesc, Ext2Inode, Ext2Superblock};
use super::errno::errno;
use crate::block::{write_behind::Place, BlockDevice, BlockError};
use crate::syscall::errno::ENOMEM;
use alloc::{boxed::Box, vec::Vec};

const MAGIC: u32 = 0xc03b_3998;
/// `s_feature_compat`: a commit has the CRC-32 of the transaction.
const CSUM_1: u32 = 0x1;
/// Features of the journal: numbers of 64 bits, checksums in two forms, and an
/// area of fast commits. The first six bits are known. The others of these are
/// revocations, and commits that are written without a wait for the rest, of
/// which one without the rest counts as damage here.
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
/// Blocks of the journal that one request reads.
pub(super) const AHEAD: usize = 32;

const DAMAGED: &str = "ext4 journal is damaged";
const NO_MEMORY: &str = "No memory for ext2 mount";

pub(super) fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// CRC-32 with the highest bit first, as a commit has it (`CSUM_1`). The
/// documentation names no order of the bits; this is what Linux writes.
fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut byte = 0;
        while byte < 256 {
            let mut crc = (byte as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                crc = crc << 1 ^ if crc >> 31 != 0 { 0x04c1_1db7 } else { 0 };
                bit += 1;
            }
            table[byte] = crc;
            byte += 1;
        }
        table
    };
    for byte in bytes {
        crc = crc << 8 ^ TABLE[(crc >> 24) as usize ^ *byte as usize];
    }
    crc
}

#[derive(Clone, Copy)]
pub(super) struct Later {
    pub(super) block: u32,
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
    pub(super) copies: Vec<Later>,
    /// Device blocks in one of the filesystem's.
    pub(super) each: u64,
    /// The block with the journal's superblock.
    pub(super) header: u32,
    /// Whether its superblock has a checksum.
    pub(super) summed: bool,
    /// The first transaction that is not whole, and the block of the journal
    /// that it starts at.
    pub(super) sequence: u32,
    pub(super) head: u32,
    /// Why the disk is to stay as it is.
    kept: Option<&'static str>,
}

struct Journal<'a> {
    device: &'a dyn BlockDevice,
    superblock: &'a Ext2Superblock,
    inode: Ext2Inode,
    /// The start of its checksums, if it has some.
    seed: Option<u32>,
    /// The first block behind it.
    end: u32,
    /// `count` blocks of it from `from` on, which lie at `place` and behind it.
    window: Vec<u8>,
    from: u32,
    count: u32,
    place: u32,
}

impl Journal<'_> {
    fn find(&self, block: u32) -> Result<u32, &'static str> {
        let found = get_block_num(self.device, &self.inode, self.superblock, block);
        found.map_err(device_error("Failed to read the ext4 journal"))?.ok_or(DAMAGED)
    }

    fn read(&mut self, block: u32, bytes: &mut [u8]) -> Result<u32, &'static str> {
        if !(self.from..self.from + self.count).contains(&block) {
            self.fill(block)?;
        }
        let within = block - self.from;
        bytes.copy_from_slice(&self.window[within as usize * bytes.len()..][..bytes.len()]);
        Ok(self.place + within)
    }

    /// Read `block` and those behind it that lie behind it on the disk too.
    fn fill(&mut self, block: u32) -> Result<(), &'static str> {
        self.count = 0;
        (self.from, self.place) = (block, self.find(block)?);
        let mut count = 1;
        while count < AHEAD as u32
            && self.end.saturating_sub(block) > count
            && self.find(block + count).is_ok_and(|place| place.checked_sub(count) == Some(self.place))
        {
            count += 1;
        }
        let size = self.superblock.block_size();
        let each = size / self.device.block_size();
        let read = |count: u32, bytes: &mut [u8]| {
            self.device.read_blocks(u64::from(self.place) * each as u64, count as usize * each, &mut bytes[..count as usize * size])
        };
        // One that cannot be read may be behind the end.
        if count > 1 && read(count, &mut self.window).is_err() {
            count = 1;
        }
        if count == 1 {
            read(1, &mut self.window).map_err(device_error("Failed to read the ext4 journal"))?;
        }
        self.count = count;
        Ok(())
    }

    /// `read`, or None where the device cannot read it, or no block is there.
    fn look(&mut self, block: u32, bytes: &mut [u8]) -> Result<Option<u32>, &'static str> {
        match self.read(block, bytes) {
            Err(error) if errno(error).0 == ENOMEM => Err(error),
            place => Ok(place.ok()),
        }
    }

    /// Whether something that belongs behind the end of the last whole transaction
    /// is anywhere in it: a commit of the next one, `sequence`, or any block of a
    /// later one. A loss of power leaves neither. What else is there is older, and the
    /// newest of it not by more transactions than the journal has blocks: otherwise
    /// `sequence` itself is wrong.
    fn goes_on(&mut self, sequence: u32, first: u32, block: &mut [u8]) -> Result<bool, &'static str> {
        let mut newest = None;
        for at in first..self.end {
            if self.look(at, block)?.is_none() {
                return Ok(true);
            }
            let kind = long(block, 4);
            if long(block, 0) != MAGIC || !matches!(kind, 1 | 2 | 5) {
                continue;
            }
            let ahead = long(block, 8).wrapping_sub(sequence) as i32;
            if ahead > 0 || ahead == 0 && kind == 2 {
                return Ok(true);
            }
            newest = newest.max(Some(ahead));
        }
        Ok(newest.is_some_and(|ahead| ahead.unsigned_abs() > self.end))
    }

    /// Whether none of `copies`, which are in the order of their places, belongs to
    /// where one of the `length` blocks of the journal is: a replay that is cut off
    /// begins again from these.
    fn is_apart(&self, copies: &[Later], length: u32) -> Result<bool, &'static str> {
        for block in 0..length {
            match self.find(block) {
                Ok(place) if copies.binary_search_by_key(&place, |copy| copy.block).is_err() => {}
                Err(error) if errno(error).0 == ENOMEM => return Err(error),
                _ => return Ok(false),
            }
        }
        Ok(true)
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
/// can read it, after its journal was replayed, or with what is to be read from
/// there. With `noload` it is taken as it is without the journal. The device is
/// sealed where the disk is to stay as it is.
pub fn open(
    device: &MountDevice,
    noload: bool,
) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>, Option<Box<dyn Overlay>>), &'static str> {
    let (mut superblock, mut groups, is_whole) = read(device)?;
    let mut overlay: Option<Box<dyn Overlay>> = None;
    if noload {
        device.seal();
        if superblock.needs_replay() {
            log::warn!("ext4: this filesystem was not unmounted; what only its journal has is not shown");
        }
    }
    if !is_whole && noload {
        return Err(broken());
    }
    if superblock.needs_replay() && !noload {
        let mut replay = find(device, &superblock, &groups).inspect_err(|error| {
            log::warn!("ext4: not mounted: {}; check the disk with e2fsck, or mount it without its last changes with the option noload", error);
        })?;
        let (later, later_groups, is_whole) = read(&Replayed(device, &replay))?;
        if !is_whole {
            return Err(broken());
        }
        if later.block_size() as u64 != replay.each * device.block_size() as u64 {
            return Err(DAMAGED);
        }
        if replay.kept.is_none() && (superblock.is_guarded() || later.is_guarded()) {
            replay.kept = Some("another host can have mounted it");
        }
        if device.is_read_only() {
            replay.kept = replay.kept.or(Some("the device takes no writes"));
        }
        if let Some(why) = replay.kept {
            log::warn!("ext4: this filesystem was not unmounted, and its journal is not replayed: {}; read-only, with {} blocks from there",
                why, replay.copies.len());
            device.seal();
            (superblock, groups) = (later, later_groups);
            overlay = Some(Box::try_new(replay).map_err(|_| NO_MEMORY)?);
        } else {
            replay.write_back(device).map_err(device_error("Failed to replay the ext4 journal")).inspect_err(|error| {
                log::warn!("ext4: not mounted: {}; the next mount begins again", error);
            })?;
            log::info!("ext4: this filesystem was not unmounted; {} blocks were replayed from its journal", replay.copies.len());
            (superblock, groups, _) = read(device)?;
        }
    }
    // Linux counts what is free in the groups, and in the superblock only at an
    // unmount.
    superblock.count_free(&groups);
    if !device.is_read_only() && superblock.access() == Access::Write && !superblock.has_its_groups(&groups)? {
        log::warn!("ext2: the groups have their maps or inodes outside of the filesystem, or two in one place; read-only; check the disk with e2fsck");
        device.seal();
    }
    Ok((superblock, groups, overlay))
}

/// Let `device` know which blocks are the filesystem's own, those of its journal and of
/// its file for orphans among them, which no other file gets then
/// (`BlockDevice::check_place`).
fn keep_own(device: &mut MountDevice, superblock: &Ext2Superblock, groups: &[Ext2BlockGroupDesc], journal: Option<&Ext2Inode>) -> Result<(), &'static str> {
    let failed = device_error("its journal or its file for orphans cannot be read");
    let orphans = superblock.file_for_orphans().filter(|ino| *ino != 0);
    let orphans = orphans.map(|ino| Ext2Inode::read_from(device, ino, superblock, groups)).transpose().map_err(&failed)?;
    let mut parts = superblock.own_blocks(groups)?;
    for inode in journal.into_iter().chain(&orphans) {
        let (mut left, mut is_short) = (superblock.s_blocks_count, false);
        super::file::walk_blocks(&*device, superblock, inode, &mut |first, count| {
            let (first, end) = (u64::from(first), u64::from(first) + u64::from(count));
            if let Some(last) = parts.last_mut().filter(|last| last.1 == first) {
                last.1 = end;
            } else if parts.try_reserve(1).is_ok() {
                parts.push((first, end));
            } else {
                is_short = true;
            }
            left = left.saturating_sub(count);
            left != 0 && !is_short
        }).map_err(&failed)?;
        if is_short {
            return Err(NO_MEMORY);
        }
    }
    parts.sort_unstable();
    if parts.windows(2).any(|two| two[0].1 > two[1].0) {
        return Err("its journal or its file for orphans is damaged");
    }
    // Most of them touch the next.
    let runs = || parts.chunk_by(|one, next| one.1 == next.0).map(|run| (run[0].0, run[run.len() - 1].1));
    let each = (superblock.block_size() / device.block_size()) as u64;
    let mut own = Vec::new();
    own.try_reserve_exact(runs().count()).map_err(|_| NO_MEMORY)?;
    own.extend(runs().map(|(from, end)| (from * each, end * each)));
    device.keep_own(own);
    Ok(())
}

/// What this mount writes goes through the filesystem's journal, if it has one
/// (`block::journaled`), and never over the filesystem's own blocks for a file. Where
/// that cannot be, the disk stays as it is.
pub fn prepare(device: &mut MountDevice, superblock: &Ext2Superblock, groups: &[Ext2BlockGroupDesc]) -> Result<(), &'static str> {
    if device.is_read_only() {
        return Ok(());
    }
    let prepared = (|| {
        let failed = device_error("its journal cannot be read");
        let journal = superblock.journal().map(|ino| Ext2Inode::read_from(device, ino, superblock, groups)).transpose().map_err(&failed)?;
        keep_own(device, superblock, groups, journal.as_ref())?;
        let Some(inode) = journal.filter(|_| superblock.has_journal()) else { return Ok(()) };
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut blocks = 0;
        let mut is_short = false;
        super::file::for_each_data_run(device, &inode, superblock, 0, 0, |first, count| {
            blocks += u64::from(count);
            if let Some((_, length)) = runs.last_mut().filter(|(start, length)| start + length == first) {
                *length += count;
            } else if runs.try_reserve(1).is_ok() {
                runs.push((first, count));
            } else {
                is_short = true;
            }
        }).map_err(failed)?;
        if is_short {
            return Err(NO_MEMORY);
        }
        // A hole would shift all that is behind it.
        if blocks * (superblock.block_size() as u64) < inode.size() || superblock.s_blocks_per_group == 0 {
            return Err("its journal is damaged");
        }
        device.prepare_log(Place { runs, has_sums: superblock.seed().is_some(), is_wide: superblock.has_wide_numbers() })
    })();
    match prepared {
        Err(error) if errno(error).0 == ENOMEM => Err(error),
        Err(why) => {
            log::warn!("ext4: {}; read-only; check the disk with e2fsck", why);
            device.seal();
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

fn broken() -> &'static str {
    log::warn!("ext4: not mounted: the superblock is damaged; check the disk with e2fsck");
    "ext4 superblock is damaged"
}

/// What the journal has.
fn find(device: &dyn BlockDevice, superblock: &Ext2Superblock, groups: &[Ext2BlockGroupDesc]) -> Result<Replay, &'static str> {
    let ino = superblock.journal().ok_or("ext4 journal is on another disk")?;
    // The filesystem can have grown since its superblock was written.
    let most = device.num_blocks() / (superblock.block_size() / device.block_size()) as u64;
    let replay = Replay::load(device, superblock, groups, ino, most)?;
    let blocks = Ext2Superblock::read_from(&Replayed(device, &replay)).map_or(0, |later| later.s_blocks_count);
    match replay.copies.last() {
        // It has a block behind the end of the filesystem, and so is damaged.
        Some(last) if last.block >= blocks => Replay::load(device, superblock, groups, ino, superblock.s_blocks_count.into()),
        _ => Ok(replay),
    }
}

/// The superblock, the groups, and whether the superblock is as it was written.
/// One that is not can still tell where the journal is.
fn read(device: &dyn BlockDevice) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>, bool), &'static str> {
    // It asks whether the superblock is one.
    let mut superblock = Ext2Superblock::read_from(device).map_err(device_error("Failed to read ext2 superblock"))?;
    let is_whole = superblock.is_whole() || superblock.mend();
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
    if !is_whole && !superblock.needs_replay() {
        return Err(broken());
    }
    let groups = Ext2BlockGroupDesc::read_table(device, &superblock).map_err(table_error)?;
    Ok((superblock, groups, is_whole))
}

impl Replay {
    /// Read the journal in inode `ino`, all of it, up to the first transaction that
    /// was not completed. It is damaged where that one was completed, or is not
    /// the last. A copy of a block that is not below `most` is damage too.
    fn load(
        device: &dyn BlockDevice,
        superblock: &Ext2Superblock,
        groups: &[Ext2BlockGroupDesc],
        ino: u32,
        most: u64,
    ) -> Result<Self, &'static str> {
        let size = superblock.block_size();
        let inode = Ext2Inode::read_from(device, ino, superblock, groups).map_err(device_error("Failed to read the ext4 journal"))?;
        let mut window = Vec::new();
        window.try_reserve_exact(AHEAD * size).map_err(|_| NO_MEMORY)?;
        window.resize(AHEAD * size, 0);
        let mut journal = Journal { device, superblock, inode, seed: None, end: 0, window, from: 0, count: 0, place: 0 };
        let mut block = [0; 4096];
        let block = &mut block[..size];
        let header = journal.read(0, block)?;
        let (features, has_sums) = match long(block, 4) {
            4 => (long(block, 0x28), long(block, 0x24) & CSUM_1 != 0),
            _ => (0, false),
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
            || length > superblock.s_blocks_count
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
            if !is_header(block) {
                return Err(DAMAGED);
            }
            journal.seed = Some(sum(!0, &[&block[0x30..0x40]]));
        }
        journal.end = end;
        let mut copies = Vec::new();
        // A block, and the transaction that takes back the copies up to its own.
        let mut revoked: Vec<(u32, u32)> = Vec::new();
        // Up to the last commit, with the block behind it.
        let mut whole = (0, 0, at.max(first));
        let mut transaction = 0;
        // The CRC-32 of the transaction so far.
        let mut crc = !0;
        let mut left = if at == 0 { 0 } else { end - first };
        let next = |at: u32| if at + 1 == end { first } else { at + 1 };
        // Why it stops: a commit that does not hold, and a block that cannot be
        // read, are damage. For all else, what comes behind it decides.
        let is_broken = 'log: loop {
            if left == 0 {
                break false;
            }
            left -= 1;
            if journal.look(at, block)?.is_none() {
                break true;
            }
            if long(block, 0) != MAGIC || long(block, 8) != sequence {
                break false;
            }
            at = next(at);
            let limit = size - if journal.seed.is_some() { 4 } else { 0 };
            match long(block, 4) {
                1 => {
                    if !journal.is_whole(block, size - 4) {
                        break false;
                    }
                    // With the second form of checksums a tag has two more
                    // bytes. The documentation does not tell, and Linux finds
                    // nothing in a journal without them (tools/ext2-host-tests/
                    // linux/version2.py).
                    let wide = match features {
                        _ if features & CSUM_3 != 0 => 16,
                        _ => 8 + if features & BIT_64 != 0 { 4 } else { 0 } + if features & CSUM_2 != 0 { 2 } else { 0 },
                    };
                    if has_sums {
                        crc = crc32(crc, block);
                    }
                    let mut tag = 12;
                    while tag + wide <= limit {
                        let (number, flags) = (long(block, tag), long(block, tag + 4));
                        let (high, expected) = match wide {
                            16 => (long(block, tag + 8), long(block, tag + 12)),
                            12 | 14 => (long(block, tag + 8), flags >> 16),
                            _ => (0, flags >> 16),
                        };
                        // Without numbers of 64 bits, the high half has anything.
                        let is_far = features & BIT_64 != 0 && high != 0;
                        if left == 0 || is_far || u64::from(number) >= most {
                            break 'log false;
                        }
                        left -= 1;
                        let mut data = [0; 4096];
                        let Some(place) = journal.look(at, &mut data[..size])? else { break 'log true };
                        if has_sums {
                            crc = crc32(crc, &data[..size]);
                        }
                        if let Some(seed) = journal.seed {
                            let sum = sum(seed, &[&sequence.to_be_bytes(), &data[..size]]);
                            if expected != if wide == 16 { sum } else { sum & 0xffff } {
                                break 'log false;
                            }
                        }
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
                    // A CRC-32 is of the first kind and has four bytes.
                    let is_same = !has_sums || journal.seed.is_some() || block[12..14] == [1, 4] && long(block, 0x10) == crc;
                    if !journal.is_whole(block, 0x10) {
                        // Behind its first sector a commit has zeros. Where it has
                        // what was there before it, only that sector was written.
                        block[512..].fill(0);
                        break !journal.is_whole(block, 0x10);
                    }
                    if !is_same {
                        break true;
                    }
                    whole = (copies.len(), revoked.len(), at);
                    crc = !0;
                    transaction += 1;
                    sequence = sequence.wrapping_add(1);
                }
                5 => {
                    let wide = if features & BIT_64 != 0 { 8 } else { 4 };
                    let numbers = block[..limit].get(16..long(block, 12) as usize).filter(|numbers| numbers.len() % wide == 0);
                    let Some(numbers) = numbers.filter(|_| journal.is_whole(block, size - 4)) else { break false };
                    for number in numbers.chunks_exact(wide) {
                        // The high half comes first.
                        let is_far = wide == 8 && long(number, 0) != 0;
                        let number = long(number, wide - 4);
                        if is_far || u64::from(number) >= most {
                            break 'log false;
                        }
                        push(&mut revoked, (number, transaction))?;
                    }
                }
                _ => break false,
            }
        };
        let mut is_damaged = is_broken || journal.goes_on(sequence, first, block)?;
        if is_damaged {
            log::warn!("ext4: the journal is damaged in transaction {}: that one and those behind it are not shown", sequence);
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
        is_damaged = is_damaged || !journal.is_apart(&copies, length)?;
        let kept = if is_damaged {
            Some("it is damaged; check the disk with e2fsck")
        } else if fast != 0 {
            Some("it can have fast commits, which this kernel does not read")
        } else {
            None
        };
        Ok(Self {
            copies,
            each: (size / device.block_size()) as u64,
            header,
            summed: journal.seed.is_some(),
            sequence,
            head: whole.2,
            kept,
        })
    }
}

/// Whether the superblock of a journal is as it was written.
pub(super) fn is_header(block: &[u8]) -> bool {
    sum_header(block) == long(block, 0xfc)
}

pub(super) fn sum_header(block: &[u8]) -> u32 {
    sum(!0, &[&block[..0xfc], &[0; 4], &block[0x100..1024]])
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
