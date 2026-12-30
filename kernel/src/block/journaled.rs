//! The journal of ext4, as a mount writes it (Linux kernel documentation, "ext4
//! Data Structures and Algorithms", "Journal").
//!
//! 1. All that is written between two whole states of the filesystem is one
//!    transaction. Only who has the mount's lock knows such a state, and ends it
//!    (`close`), so a change is in the journal whole or not at all.
//! 2. The bytes of files go to their places first (data=ordered).
//! 3. The other blocks of all transactions that have ended go to the journal
//!    together, the newest version of each. A flush, a commit, and a flush later
//!    they outlast a loss of power, and then they go to their places.
//! 4. When the journal is full, its superblock says after a flush that it is empty.
//! 5. A place that the journal has a copy of and that then gets bytes of a file
//!    is revoked, or a replay would put the copy over them.
//! 6. What was freed is not used again before the commit (`keep_freed`), so what a
//!    replay brings back has its bytes.
//! 7. A step has room before it begins (`has_room`), here and in the journal.
//!
//! The mark that there is something to replay is on the disk from `start_log` to
//! `stop_log`. An error of the disk stops the mount (`Stopped`): what is written
//! then is what a loss of power leaves.

use super::{passing, BlockDevice, BlockError, Held, Role, SystemCache, WriteBehind, Writer, RUN, STEP};
use crate::fs::breenfs::crc32c::Crc32c;
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::sync::atomic::Ordering;

const MAGIC: u32 = 0xc03b_3998;
/// Kinds of its blocks.
const DESCRIPTOR: u32 = 1;
const COMMIT: u32 = 2;
const REVOCATIONS: u32 = 5;
/// Features: revocations, numbers of 64 bits, and the third form of checksums.
const REVOKE: u32 = 0x1;
const BIT_64: u32 = 0x2;
const CSUM_3: u32 = 0x10;
/// Flags of a tag: the copy began like a block of the journal, no identifier
/// follows, and no tag does.
const ESCAPED: u32 = 1;
const SAME: u32 = 2;
const LAST: u32 = 8;
/// The bytes of a block's header, and of the identifier in a descriptor.
const HEADER: usize = 12;
const UUID: usize = 16;

const NO_MEMORY: &str = "No memory for ext2 mount";

/// Where a journal is, and what the filesystem has.
pub(crate) struct Place {
    /// Its blocks in their order: the first of each run, and how many.
    pub(crate) runs: Vec<(u32, u32)>,
    /// Checksums, and numbers of 64 bits.
    pub(crate) has_sums: bool,
    pub(crate) is_wide: bool,
}

/// A version of a block that a transaction which has ended left.
#[derive(Clone, Copy)]
struct Entry {
    block: u64,
    epoch: u64,
    at: u32,
    /// Whether this version, or later any of its block, belongs in the journal.
    logged: bool,
}

/// How far the last commit is.
enum Stage {
    Whole,
    /// Its commit block is written, and the disk was not yet told to keep it.
    Written,
    /// The disk keeps it. Its blocks go to their places, from this entry on.
    Kept(usize),
}

pub(super) struct Log {
    runs: Vec<(u32, u32)>,
    has_sums: bool,
    is_wide: bool,
    /// Its superblock, and the start of its checksums.
    header: Vec<u8>,
    seed: u32,
    /// The part of it that has transactions, the next block there, and how many
    /// hold something that is not known to be at its place.
    first: u32,
    end: u32,
    head: u32,
    used: u32,
    sequence: u32,
    entries: Vec<Entry>,
    /// The blocks that it has a copy of, in their order, and room to add some.
    logged: Vec<u32>,
    spare: Vec<u32>,
    /// Those that got bytes of files since, for the next commit.
    revoked: Vec<u32>,
    stage: Stage,
    /// Whether something was written since the last flush that is to outlast it.
    is_dirty: bool,
}

fn long(bytes: &[u8], at: usize) -> u32 { u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) }

fn put(bytes: &mut [u8], at: usize, value: u32) { bytes[at..at + 4].copy_from_slice(&value.to_be_bytes()); }

fn sum(seed: u32, parts: &[&[u8]]) -> u32 {
    let mut crc = Crc32c::resume(seed);
    for part in parts { crc.update(part); }
    crc.running()
}

fn room<T>(count: usize) -> Result<Vec<T>, &'static str> {
    let mut items = Vec::new();
    items.try_reserve_exact(count).map_err(|_| NO_MEMORY)?;
    Ok(items)
}

impl Log {
    /// The bytes of a tag, and how many a descriptor has of them here: with their
    /// copies, and a block for the commit, they are one request.
    fn tag(&self) -> usize { if self.has_sums { 16 } else { 8 + if self.is_wide { 4 } else { 0 } } }

    /// The bytes at the end of a block for its checksum.
    fn tail(&self) -> usize { if self.has_sums { 4 } else { 0 } }

    fn tags(&self, size: usize) -> usize { ((size - HEADER - self.tail() - UUID) / self.tag()).min(RUN / size - 2) }

    /// How many revocations one block has.
    fn revocations(&self, size: usize) -> usize { (size - HEADER - 4 - self.tail()) / if self.is_wide { 8 } else { 4 } }

    /// The blocks that a transaction takes.
    fn need(&self, size: usize, copies: usize, revoked: usize) -> usize {
        copies + copies.div_ceil(self.tags(size)) + revoked.div_ceil(self.revocations(size)) + 1
    }

    /// One block stays free, so the newest transaction never ends at the oldest.
    fn capacity(&self) -> usize { (self.end - self.first - 1) as usize }

    /// The place of block `at`, and how many lie behind it there.
    fn place(&self, mut at: u32) -> Option<(u32, u32)> {
        for (start, count) in &self.runs {
            if at < *count { return Some((start + at, count - at)); }
            at -= count;
        }
        None
    }

    /// Finish a block with the header of `kind`, whose bytes behind that are there.
    fn finish(&self, block: &mut [u8], kind: u32, sum_at: usize) {
        put(block, 0, MAGIC);
        put(block, 4, kind);
        put(block, 8, self.sequence);
        if self.has_sums {
            let sum = sum(self.seed, &[block]);
            put(block, sum_at, sum);
        }
    }

    fn header(&mut self, start: u32) {
        let header = &mut self.header;
        put(header, 0x18, self.sequence);
        put(header, 0x1c, start);
        // Where the next transaction begins while it is empty.
        put(header, 0x58, self.head);
        if self.has_sums {
            header[0xfc..0x100].fill(0);
            let sum = sum(!0, &[&header[..1024]]);
            put(header, 0xfc, sum);
        }
    }

    /// The entries of the blocks that are logged come behind the others, with the
    /// newest version of each block before its older ones.
    fn sort(&mut self) -> usize {
        self.entries.sort_unstable_by_key(|entry| (entry.block, Reverse(entry.epoch)));
        for versions in self.entries.chunk_by_mut(|one, next| one.block == next.block) {
            let logged = versions.iter().any(|entry| entry.logged);
            versions.iter_mut().for_each(|entry| entry.logged = logged);
        }
        self.entries.sort_unstable_by_key(|entry| (entry.logged, entry.block, Reverse(entry.epoch)));
        self.entries.partition_point(|entry| !entry.logged)
    }

    /// Bytes of files go to the places of `entries`: which of these the journal has
    /// a copy of.
    fn note_bytes(&mut self, count: usize) {
        for index in 0..count {
            let block = self.entries[index].block as u32;
            if let Ok(at) = self.logged.binary_search(&block) {
                self.logged.remove(at);
                // As many as `logged` ever had.
                self.revoked.push(block);
            }
        }
    }

    /// The journal has a copy of each of `entries`.
    fn note_copies(&mut self) {
        self.spare.clear();
        let mut old = self.logged.iter().copied().peekable();
        for versions in self.entries.chunk_by(|one, next| one.block == next.block) {
            let block = versions[0].block as u32;
            while let Some(before) = old.next_if(|old| *old < block) { self.spare.push(before); }
            let _ = old.next_if_eq(&block);
            self.spare.push(block);
        }
        self.spare.extend(old);
        core::mem::swap(&mut self.logged, &mut self.spare);
        self.revoked.clear();
    }
}

impl WriteBehind {
    /// Take the journal at `place` for later (`start_log`), or say why it is not
    /// one that this mount can write.
    pub(crate) fn prepare_log(&mut self, disk: &dyn BlockDevice, place: Place) -> Result<(), &'static str> {
        const DAMAGED: &str = "its journal is damaged";
        let size = self.size;
        let mut header = room(size)?;
        header.resize(size, 0);
        let Place { runs, has_sums, is_wide } = place;
        let blocks: u32 = runs.iter().map(|(_, count)| count).sum();
        let at = runs.first().ok_or(DAMAGED)?.0;
        self.blocks(disk).read_blocks(at.into(), 1, &mut header).map_err(|_| DAMAGED)?;
        let (length, first) = (long(&header, 0x10), long(&header, 0x14));
        let features = long(&header, 0x28);
        if long(&header, 0) != MAGIC || long(&header, 0xc) as usize != size || length > blocks || first == 0 || first >= length {
            return Err(DAMAGED);
        }
        if long(&header, 4) != 4 || features & !(REVOKE | BIT_64 | 4 | 8 | CSUM_3) != 0 || long(&header, 0x2c) != 0 || long(&header, 0x40) > 1 {
            return Err("its journal has a form or features that this kernel does not write");
        }
        if features & (8 | CSUM_3) != 0 && sum(!0, &[&header[..0xfc], &[0; 4], &header[0x100..1024]]) != long(&header, 0xfc) {
            return Err(DAMAGED);
        }
        if long(&header, 0x1c) != 0 || long(&header, 0x20) != 0 {
            return Err("its journal says that something is wrong");
        }
        let limit = self.limit;
        let mut log = Log {
            has_sums, is_wide, first, end: length, head: first, used: 0,
            seed: sum(!0, &[&header[0x30..0x40]]),
            // What is there still can have the number that it says is next.
            sequence: long(&header, 0x18).wrapping_add(1),
            runs, header,
            entries: room(limit)?,
            logged: Vec::new(), spare: Vec::new(), revoked: Vec::new(),
            stage: Stage::Whole, is_dirty: false,
        };
        let held = (log.capacity()).min(4 * limit);
        (log.logged, log.spare, log.revoked) = (room(held)?, room(held)?, room(held)?);
        let left = log.capacity().saturating_sub(2 + held.div_ceil(log.revocations(size)));
        let most = left - left.div_ceil(log.tags(size) + 1);
        if most.min(held) < self.step { return Err("its journal is too small"); }
        self.held.get_mut().most_logged = most.min(held);
        self.writer.get_mut().log = Some(log);
        Ok(())
    }

    /// Whether it has a journal, in use or not.
    pub(crate) fn has_log(&self) -> bool { self.held.lock().most_logged != 0 }

    /// Whether what is written goes through the journal.
    pub(crate) fn is_journaled(&self) -> bool { self.held.lock().is_journaled }

    /// Begin to use the journal. The caller has the mount's lock, all that was
    /// written is on the disk, and the filesystem's superblock says there that
    /// something is to be replayed.
    pub(crate) fn start_log(&self, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        let mut writer = self.writer.lock();
        let log = writer.log.as_mut().ok_or(BlockError::Unsupported)?;
        (log.used, log.stage) = (0, Stage::Whole);
        put(&mut log.header, 0x24, 0);
        put(&mut log.header, 0x28, REVOKE | if log.is_wide { BIT_64 } else { 0 } | if log.has_sums { CSUM_3 } else { 0 });
        log.header[0x50..0x54].copy_from_slice(&[if log.has_sums { 4 } else { 0 }, 0, 0, 0]);
        self.write_header(disk, log, log.head)?;
        self.held.lock().is_journaled = true;
        Ok(())
    }

    /// The end of `start_log`: the journal is empty, and everything is at its place.
    /// The caller has the mount's lock, and has made a `sync` with it.
    pub(crate) fn stop_log(&self, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        let mut writer = self.writer.lock();
        let log = writer.log.as_mut().ok_or(BlockError::Unsupported)?;
        if !self.is_empty() { return Err(BlockError::IoError); }
        self.keep(disk)?;
        self.write_header(disk, log, 0)?;
        log.logged.clear();
        log.revoked.clear();
        self.held.lock().is_journaled = false;
        Ok(())
    }

    /// Write the journal's superblock, which says that the oldest transaction is at
    /// `start`, or that there is none.
    fn write_header(&self, disk: &dyn BlockDevice, log: &mut Log, start: u32) -> Result<(), BlockError> {
        log.header(start);
        let place = log.place(0).ok_or(BlockError::OutOfBounds)?.0;
        self.ask(|| self.blocks(disk).write_blocks(place.into(), 1, &log.header))?;
        self.keep(disk)
    }

    /// A request past the cache, with the second try that `request` has.
    fn ask(&self, mut request: impl FnMut() -> Result<(), BlockError>) -> Result<(), BlockError> {
        let refused = |error: &BlockError| !passing(*error);
        let mut done = request();
        if done.as_ref().is_err_and(refused) { done = request(); }
        if done.as_ref().is_err_and(refused) { self.stopped.enter("The disk refused a write of the journal twice"); }
        done
    }

    /// Everything that was written outlasts a loss of power.
    fn keep(&self, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        // A flush that failed can have lost what it was for, so a second says nothing.
        let kept = disk.flush();
        if kept.as_ref().is_err_and(|error| !passing(*error)) { self.stopped.enter("The disk did not keep the journal"); }
        kept
    }

    /// The open transaction ends here. The caller has the mount's lock, in a whole
    /// state of the filesystem.
    pub(crate) fn close(&self) {
        let mut held = self.held.lock();
        if held.is_journaled {
            held.close();
            held.freed[1] += core::mem::take(&mut held.freed[0]);
        }
    }

    /// The disk is to get all that has ended, also when there is room (`make_room`).
    pub(crate) fn want_commit(&self) { self.wanted.store(true, Ordering::Release); }

    /// `count` blocks of the filesystem became free just now.
    pub(crate) fn note_freed(&self, count: u32) {
        let mut held = self.held.lock();
        if held.is_journaled { held.freed[0] += count; }
    }

    /// How many blocks are free that `keep_freed` still keeps.
    pub(crate) fn freed(&self) -> u32 { self.held.lock().freed.iter().sum() }

    /// Set the bits in `map`, the bitmap in the blocks of the device from `start` on,
    /// that were cleared and that a replay could set again.
    pub(crate) fn keep_freed(&self, cache: &SystemCache, disk: &dyn BlockDevice, start: u64, map: &mut [u8]) {
        let block = start / self.each as u64;
        let mut was_freed = false;
        {
            let held = self.held.lock();
            if !held.is_journaled { return; }
            let mut at = held.heads[held.head(block)];
            while let Some(slot) = held.slots.get(at as usize) {
                if slot.block == block {
                    was_freed |= slot.freed;
                    map.iter_mut().zip(&slot.bytes).for_each(|(map, was)| *map |= was);
                }
                at = slot.next;
            }
        }
        if !was_freed { return; }
        let mut home = [0; super::LARGEST];
        match cache.read_blocks(&self.blocks(disk), block, 1, &mut home[..self.size]) {
            Ok(()) => map.iter_mut().zip(&home).for_each(|(map, was)| *map |= was),
            // Nothing is free that cannot be told from what is not.
            Err(_) => map.fill(0xff),
        }
    }

    /// Give the disk what the transactions that have ended left, as far as it is
    /// `needed`: first the bytes of files, and then a commit with the rest.
    pub(super) fn write_journaled(&self, cache: &SystemCache, disk: &dyn BlockDevice, needed: impl Fn() -> bool) -> Result<(), BlockError> {
        if self.stopped.is_set() { return Err(BlockError::IoError); }
        if !needed() { return Ok(()); }
        let mut writer = self.writer.lock();
        let Writer { bytes, log, .. } = &mut *writer;
        let log = log.as_mut().ok_or(BlockError::Unsupported)?;
        self.end_commit(cache, disk, log, bytes)?;
        if !needed() { return Ok(()); }
        let (last, freed) = {
            let held = self.held.lock();
            (held.open - 1, held.freed[1])
        };
        self.gather(log, last);
        let count = log.sort();
        if count != 0 {
            log.is_dirty = true;
            log.note_bytes(count);
            let written = self.put_home(cache, disk, &log.entries[..count], &mut 0, bytes);
            self.purge();
            log.entries.drain(..count);
            written?;
        }
        if !needed() { return Ok(()); }
        self.commit(cache, disk, log, bytes)?;
        self.end_commit(cache, disk, log, bytes)?;
        self.held.lock().freed[1] -= freed;
        self.wanted.store(false, Ordering::Release);
        Ok(())
    }

    /// The versions of all blocks from the transactions up to `last`.
    fn gather(&self, log: &mut Log, last: u64) {
        log.entries.clear();
        let mut from = 0;
        loop {
            let held = self.held.lock();
            let some = held.order.iter().skip(from).take(64);
            from += some.len();
            if some.len() == 0 { return; }
            // There is room for as many as there are slots.
            log.entries.extend(some.map(|at| (*at, &held.slots[*at as usize])).filter(|(_, slot)| slot.epoch <= last)
                .map(|(at, slot)| Entry { block: slot.block, epoch: slot.epoch, at, logged: slot.role != Role::Data }));
        }
    }

    /// Write the newest version of each block in `entries`, from `next` on, to its
    /// place, and let go of all its versions.
    fn put_home(&self, cache: &SystemCache, disk: &dyn BlockDevice, entries: &[Entry], next: &mut usize, bytes: &mut Vec<u8>) -> Result<(), BlockError> {
        while *next < entries.len() {
            if self.stopped.is_set() { return Err(BlockError::IoError); }
            let first = entries[*next].block;
            bytes.clear();
            let mut end = *next;
            while bytes.len() < RUN && end < entries.len() {
                let held = self.held.lock();
                for _ in 0..STEP {
                    let block = first + (bytes.len() / self.size) as u64;
                    if bytes.len() == RUN || entries.get(end).is_none_or(|entry| entry.block != block) { break; }
                    bytes.extend_from_slice(&held.slots[entries[end].at as usize].bytes);
                    while entries.get(end).is_some_and(|entry| entry.block == block) { end += 1; }
                }
                if entries.get(end).is_none_or(|entry| entry.block != first + (bytes.len() / self.size) as u64) { break; }
            }
            self.request(cache, disk, first, bytes)?;
            for part in entries[*next..end].chunks(STEP) {
                let mut old: [Vec<u8>; STEP] = Default::default();
                let mut held = self.held.lock();
                for (entry, old) in part.iter().zip(&mut old) {
                    let mut bytes = held.unlink(entry.at);
                    if held.spare.len() < self.step {
                        bytes.clear();
                        held.spare.push(bytes);
                    } else {
                        *old = bytes;
                    }
                }
            }
            *next = end;
        }
        Ok(())
    }

    /// The slots that `put_home` emptied can be used again.
    fn purge(&self) {
        let mut left = self.held.lock().order.len();
        while left != 0 {
            let mut held = self.held.lock();
            for _ in 0..left.min(64) {
                let Some(at) = held.order.pop_front() else { break };
                if held.slots[at as usize].epoch == 0 { held.free.push(at) } else { held.order.push_back(at) }
            }
            left -= left.min(64);
            self.used.store(held.used(), Ordering::Release);
        }
    }

    /// Put the newest versions of the blocks in `Log::entries` into the journal, and
    /// what is revoked.
    fn commit(&self, cache: &SystemCache, disk: &dyn BlockDevice, log: &mut Log, bytes: &mut Vec<u8>) -> Result<(), BlockError> {
        let size = self.size;
        let copies = log.entries.chunk_by(|one, next| one.block == next.block).count();
        // A copy in this transaction is the newest, and a revocation would take it back.
        let Log { entries, revoked, .. } = log;
        revoked.retain(|block| entries.binary_search_by_key(&u64::from(*block), |entry| entry.block).is_err());
        if copies == 0 && log.revoked.is_empty() { return Ok(()); }
        if log.need(size, copies, log.revoked.len()) > log.capacity() - log.used as usize || log.logged.len() + copies > log.logged.capacity() {
            // All that it has is at its place, once the disk keeps that.
            self.keep(disk)?;
            self.write_header(disk, log, log.head)?;
            (log.used, log.is_dirty) = (0, false);
            log.logged.clear();
            log.revoked.clear();
            if copies == 0 { return Ok(()); }
        }
        let need = log.need(size, copies, log.revoked.len());
        if need > log.capacity() {
            self.stopped.enter("A change was larger than the journal");
            return Err(BlockError::IoError);
        }
        let start = log.head;
        let mut at = log.head;
        let mut versions = log.entries.chunk_by(|one, next| one.block == next.block).peekable();
        let mut takings = log.revoked.chunks(log.revocations(size)).peekable();
        let each = log.tags(size);
        while versions.peek().is_some() {
            bytes.clear();
            bytes.resize(size, 0);
            let mut tag = HEADER;
            let mut left = each;
            while left != 0 && versions.peek().is_some() {
                // Versions that have ended change no more, and only the writer takes them away.
                let held = self.held.lock();
                for versions in versions.by_ref().take(left.min(STEP)) {
                    bytes.extend_from_slice(&held.slots[versions[0].at as usize].bytes);
                    // Its number stays in the descriptor until the checksum is there.
                    put(bytes, tag, versions[0].block as u32);
                    tag += log.tag() + if left == each { UUID } else { 0 };
                    left -= 1;
                }
            }
            let (descriptor, copies) = bytes.split_at_mut(size);
            let mut tag = HEADER;
            let count = copies.len() / size;
            for (index, copy) in copies.chunks_exact_mut(size).enumerate() {
                let mut flags = if index == 0 { 0 } else { SAME } | if index + 1 == count { LAST } else { 0 };
                if long(copy, 0) == MAGIC {
                    copy[..4].fill(0);
                    flags |= ESCAPED;
                }
                put(descriptor, tag + 4, flags);
                if log.has_sums { put(descriptor, tag + 12, sum(log.seed, &[&log.sequence.to_be_bytes(), copy])); }
                tag += log.tag();
                if index == 0 {
                    descriptor[tag..tag + UUID].copy_from_slice(&log.header[0x30..0x40]);
                    tag += UUID;
                }
            }
            log.finish(descriptor, DESCRIPTOR, size - 4);
            if versions.peek().is_none() && takings.peek().is_none() { bytes.resize(bytes.len() + size, 0); }
            at = self.put_log(disk, log, at, bytes)?;
        }
        while let Some(blocks) = takings.next() {
            let wide = if log.is_wide { 8 } else { 4 };
            bytes.clear();
            bytes.resize(size, 0);
            put(bytes, HEADER, (HEADER + 4 + blocks.len() * wide) as u32);
            for (block, place) in blocks.iter().zip(bytes[HEADER + 4..].chunks_exact_mut(wide)) { put(place, wide - 4, *block); }
            log.finish(bytes, REVOCATIONS, size - 4);
            if takings.peek().is_none() { bytes.resize(2 * size, 0); }
            at = self.put_log(disk, log, at, bytes)?;
        }
        self.keep(disk)?;
        cache.count_flush();
        // Zeros are at its place already, so it differs there in one sector, and is
        // there or not.
        at = if at == log.first { log.end - 1 } else { at - 1 };
        bytes.clear();
        bytes.resize(size, 0);
        bytes[0x30..0x38].copy_from_slice(&crate::time::current_unix_time().to_be_bytes());
        log.finish(bytes, COMMIT, 0x10);
        at = self.put_log(disk, log, at, bytes)?;
        let ring = log.end - log.first;
        log.used += (at + ring - start) % ring;
        log.head = at;
        log.stage = Stage::Written;
        Ok(())
    }

    /// Write `bytes` to the blocks of the journal from `at` on: the one behind them.
    fn put_log(&self, disk: &dyn BlockDevice, log: &Log, mut at: u32, mut bytes: &[u8]) -> Result<u32, BlockError> {
        while !bytes.is_empty() {
            let (place, together) = log.place(at).ok_or(BlockError::OutOfBounds)?;
            let count = (bytes.len() / self.size).min(together.min(log.end - at) as usize);
            let (now, rest) = bytes.split_at(count * self.size);
            self.ask(|| self.blocks(disk).write_blocks(place.into(), count, now))?;
            at += count as u32;
            if at == log.end { at = log.first; }
            bytes = rest;
        }
        Ok(at)
    }

    /// What is left to do of a commit whose last block is written.
    fn end_commit(&self, cache: &SystemCache, disk: &dyn BlockDevice, log: &mut Log, bytes: &mut Vec<u8>) -> Result<(), BlockError> {
        if matches!(log.stage, Stage::Written) {
            self.keep(disk)?;
            cache.count_flush();
            log.is_dirty = false;
            log.sequence = log.sequence.wrapping_add(1);
            log.note_copies();
            log.stage = Stage::Kept(0);
        }
        let Log { stage, entries, .. } = log;
        if let Stage::Kept(next) = stage {
            let written = self.put_home(cache, disk, entries, next, bytes);
            self.purge();
            written?;
            entries.clear();
            *stage = Stage::Whole;
        }
        Ok(())
    }

    /// Bytes of files that were written after the last commit outlast a loss of power
    /// too, as no commit had to come after them.
    pub(super) fn keep_rest(&self, cache: &SystemCache, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        let mut writer = self.writer.lock();
        if let Some(log) = writer.log.as_mut().filter(|log| log.is_dirty) {
            self.keep(disk)?;
            cache.count_flush();
            log.is_dirty = false;
        }
        Ok(())
    }
}

impl Held {
    /// Take the bytes of a version away. Its slot is free once `purge` has seen it.
    fn unlink(&mut self, at: u32) -> Vec<u8> {
        self.leave(at);
        let slot = &mut self.slots[at as usize];
        slot.epoch = 0;
        self.logged -= usize::from(slot.role != Role::Data);
        core::mem::take(&mut slot.bytes)
    }
}
