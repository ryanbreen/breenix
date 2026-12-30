//! Writes that a mount holds back, so that the disk gets each block once and
//! neighbors in one request.
//!
//! A filesystem without a journal keeps its tree sound by the order of its
//! writes: what a block refers to is on the disk before the block is. Here the
//! order is that of epochs, which reach the disk one after another, and of
//! ranks in each (`Role`). Inside one rank of one epoch no block refers to
//! another, so these go in the order of their places on the disk. A write that
//! fits neither its epoch nor a block that is there already begins the next
//! epoch, so the order in which the filesystem made its writes is always a safe
//! one to fall back to.
//!
//! What is held back has not been promised to anyone: `sync` writes all of it
//! and empties the disk's own cache. One such round serves everyone who asked
//! before it began, and its error reaches each of them.
//!
//! A block that the disk refuses twice stays here, with all that is held back
//! behind it. Whether the block was new, so that others refer to it and the disk
//! has a stranger's bytes in it, or the only copy of a page, is not known here.
//! So the mount stops (`Stopped`): nothing more is written, reads get what was
//! written, and each `sync` from then on fails.
//!
//! A power cut on a disk that takes writes out of order can leave a block of a
//! file that was being written with what it had before, even though its pointer
//! is there: nothing but a journal keeps ext2 from that, and e2fsck repairs the
//! tree and not such bytes. It was so before writes were held back too.
//!
//! Whoever writes with a lock that others of the mount wait for asks for room
//! before it takes that (`make_room`). Then no write waits with the lock: there
//! is a place for each block of one step, and memory for it when no one else has
//! any (`Held::spare`).
//!
//! On a filesystem with a journal the order is that of its commits instead
//! (`journaled`).

use super::{cache_kernel::SystemCache, BlockDevice, BlockError};
use crate::sync::{SleepLock, SpinLock};
use alloc::{boxed::Box, collections::VecDeque, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[path = "journaled.rs"]
mod journaled;
pub(crate) use journaled::Place;

/// What a block is to its filesystem. The order of the first seven is the order
/// in which an epoch's blocks are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Role {
    /// Bytes of a file, or a new block that nothing on the disk refers to.
    Data,
    /// Allocation bits, some of them now set. No block before this one in the
    /// epoch refers to what they stand for.
    Taken,
    /// How much is free: the superblock and the group descriptors.
    Counts,
    /// Pointers to blocks.
    Pointers,
    /// A directory's block that lost names. The inodes' counts follow.
    NamesGone,
    Inode,
    /// A directory's block with new names, whose inodes are there before.
    NamesNew,
    /// Allocation bits, some of them now clear: after every write that ended a
    /// use of what they stand for. Otherwise as `Taken`.
    Freed,
    /// Anything else: after all that was written before, and before all that
    /// is written later.
    Alone,
}

/// The most bytes of one request.
const RUN: usize = 256 * 1024;
/// The largest block of a filesystem.
const LARGEST: usize = 4096;
const NONE: u32 = u32::MAX;
/// Blocks copied per hold of the lock.
const STEP: usize = 8;

/// Whether a mount has stopped: its disk refused a block twice, or an operation
/// left the tree inconsistent and could not undo it. It takes no change then,
/// and what is in memory can still be read. A mount never leaves this state.
pub(crate) struct Stopped {
    since: AtomicBool,
    /// Whether its device takes no writes (`MountDevice::set_read_only`), which can change.
    /// Who may not wait for the mount's lock reads it here.
    read_only: AtomicBool,
    /// Told once, for what is to be done without the disk.
    wake: fn(),
}

impl Stopped {
    pub(crate) const fn new(wake: fn()) -> Self { Self { since: AtomicBool::new(false), read_only: AtomicBool::new(false), wake } }

    pub(crate) fn is_set(&self) -> bool { self.since.load(Ordering::Acquire) }

    pub(crate) fn is_read_only(&self) -> bool { self.read_only.load(Ordering::Acquire) }

    pub(crate) fn set_read_only(&self, read_only: bool) { self.read_only.store(read_only, Ordering::Release) }

    /// The one way into the state.
    pub(crate) fn enter(&self, why: &str) {
        if !self.since.swap(true, Ordering::AcqRel) {
            log::error!("{}: the filesystem takes no more changes, and what the disk does not have is lost with the mount", why);
            (self.wake)();
        }
    }
}

/// The disk in blocks of the filesystem, which are the cache's units then.
struct Blocks<'a> {
    disk: &'a dyn BlockDevice,
    /// Device blocks in one.
    each: usize,
    identity: usize,
}

impl BlockDevice for Blocks<'_> {
    fn identity(&self) -> usize { self.identity }
    fn cache_units(&self) -> usize { self.each }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> { self.read_blocks(block, 1, buf) }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_blocks(start * self.each as u64, count * self.each, buf)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> { self.write_blocks(block, 1, buf) }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        self.disk.write_blocks(start * self.each as u64, count * self.each, buf)
    }
    fn max_single_write_bytes(&self) -> usize { self.disk.max_single_write_bytes() }
    fn max_write_window_bytes(&self) -> usize { self.disk.max_write_window_bytes() }
    fn block_size(&self) -> usize { self.disk.block_size() * self.each }
    // The last sectors of a disk that are no whole block are no filesystem's.
    fn num_blocks(&self) -> u64 { self.disk.num_blocks() / self.each as u64 }
    fn flush(&self) -> Result<(), BlockError> { self.disk.flush() }
}

/// One version of a block that the disk does not have yet.
struct Slot {
    block: u64,
    epoch: u64,
    role: Role,
    /// The next in its chain of `heads`, the newer version of a block first.
    next: u32,
    /// Whether it was written as `Role::Freed`.
    freed: bool,
    bytes: Vec<u8>,
}

struct Held {
    slots: Vec<Slot>,
    free: Vec<u32>,
    heads: Vec<u32>,
    /// The slots in the order they were filled, which is that of their epochs.
    order: VecDeque<u32>,
    /// The epoch that takes writes, and a bit for each role that it has.
    open: u64,
    roles: u16,
    /// Memory for as many blocks as one step can need, for when there is no
    /// other. What frees memory can be waiting for that step.
    spare: Vec<Vec<u8>>,
    /// Whether an epoch is a transaction of the journal. Then only `close` ends one.
    is_journaled: bool,
    /// The slots with something for the journal, and the most of them that fit in it,
    /// or 0 without one.
    logged: usize,
    most_logged: usize,
    /// How many blocks became free in the open transaction, and in those that ended.
    freed: [u32; 2],
}

impl Held {
    fn new(limit: usize, step: usize) -> Option<Self> {
        let mut held = Self {
            slots: Vec::new(), free: Vec::new(), heads: Vec::new(), order: VecDeque::new(), open: 1, roles: 0,
            spare: Vec::new(), is_journaled: false, logged: 0, most_logged: 0, freed: [0; 2],
        };
        held.spare.try_reserve_exact(step).ok()?;
        held.slots.try_reserve_exact(limit).ok()?;
        held.free.try_reserve_exact(limit).ok()?;
        held.order.try_reserve_exact(limit).ok()?;
        held.heads.try_reserve_exact(limit.next_power_of_two()).ok()?;
        held.heads.resize(limit.next_power_of_two(), NONE);
        Some(held)
    }

    fn used(&self) -> usize { self.slots.len() - self.free.len() }

    fn head(&self, block: u64) -> usize {
        // A run of neighbors fills the table without a collision.
        block as usize & (self.heads.len() - 1)
    }

    /// The newest version of `block`.
    fn find(&self, block: u64) -> Option<usize> {
        let mut at = self.heads[self.head(block)];
        while at != NONE {
            let slot = &self.slots[at as usize];
            if slot.block == block { return Some(at as usize); }
            at = slot.next;
        }
        None
    }

    fn has(&self, roles: &[Role]) -> bool { roles.iter().any(|role| self.roles & 1 << *role as u16 != 0) }

    /// Whatever comes later is written after all that is here.
    fn close(&mut self) {
        if self.roles != 0 {
            self.open += 1;
            self.roles = 0;
        }
    }

    /// The version of `block` that a write of `role` changes in place. Without
    /// one, the open epoch is one that a new version can go to.
    fn place(&mut self, block: u64, role: Role) -> Option<usize> {
        if self.is_journaled {
            let at = self.find(block).filter(|at| self.slots[*at].epoch == self.open)?;
            self.slots[at].freed |= role == Role::Freed;
            return Some(at);
        }
        let ends = match role {
            Role::Alone => true,
            Role::Freed => self.has(&[Role::Pointers, Role::NamesGone, Role::Inode, Role::NamesNew]),
            // The count of an inode with a name in one and none in the other
            // would be written between the two.
            Role::NamesGone => self.has(&[Role::NamesNew]),
            Role::NamesNew => self.has(&[Role::NamesGone]),
            _ => false,
        };
        if ends { self.close(); }
        let role = if role == Role::Freed { Role::Taken } else { role };
        let at = self.find(block).filter(|at| self.slots[*at].epoch == self.open)?;
        match (self.slots[at].role, role) {
            (there, role) if there == role => Some(at),
            // Nothing refers to a new block yet, so its pointers can be in it.
            (Role::Data, Role::Pointers) => Some(at),
            // A new directory's names come after its inode and theirs.
            (Role::Data, Role::NamesNew) => None,
            _ => {
                self.close();
                None
            }
        }
    }

    fn insert(&mut self, block: u64, role: Role, bytes: Vec<u8>) {
        let freed = role == Role::Freed;
        let role = if role == Role::Freed { Role::Taken } else { role };
        let head = self.head(block);
        let slot = Slot { block, epoch: self.open, role, next: self.heads[head], freed, bytes };
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at as usize] = slot;
                at
            }
            None => {
                self.slots.push(slot);
                self.slots.len() as u32 - 1
            }
        };
        self.heads[head] = at;
        self.order.push_back(at);
        self.roles |= 1 << role as u16;
        self.logged += usize::from(role != Role::Data);
        if role == Role::Alone && !self.is_journaled { self.close(); }
    }

    fn remove(&mut self, at: u32) -> Vec<u8> {
        self.leave(at);
        self.free.push(at);
        let slot = &mut self.slots[at as usize];
        self.logged -= usize::from(slot.role != Role::Data);
        core::mem::take(&mut slot.bytes)
    }

    /// Nobody finds this version any more.
    fn leave(&mut self, at: u32) {
        let head = self.head(self.slots[at as usize].block);
        let next = self.slots[at as usize].next;
        if self.heads[head] == at {
            self.heads[head] = next;
        } else {
            let mut before = self.heads[head] as usize;
            while self.slots[before].next != at { before = self.slots[before].next as usize; }
            self.slots[before].next = next;
        }
    }
}

/// What the one who writes has in hand.
struct Writer {
    /// Slots of one epoch in the order of their writes: role, block, and slot.
    batch: Vec<(Role, u64, u32)>,
    next: usize,
    bytes: Vec<u8>,
    log: Option<journaled::Log>,
}

pub(crate) struct WriteBehind {
    /// Its address names the mount's blocks in the cache.
    held: Box<SpinLock<Held>>,
    /// The slots in use, for a look without the lock.
    used: AtomicUsize,
    limit: usize,
    /// The most blocks of one step under the mount's lock.
    step: usize,
    each: usize,
    size: usize,
    writer: SleepLock<Writer>,
    stopped: Arc<Stopped>,
    /// Rounds of `sync`: those that began, the last that ended, and the last
    /// of those that failed.
    round: SleepLock<()>,
    begun: AtomicU64,
    ended: AtomicU64,
    failed: AtomicU64,
    /// Told of the first block that is held back, and (true) when half of the
    /// room is used.
    wake: fn(bool),
    /// Whether there is no room before the next commit (`want_commit`).
    wanted: AtomicBool,
}

/// The disk did not refuse this: the same write can succeed later.
fn passing(error: BlockError) -> bool { matches!(error, BlockError::OutOfMemory | BlockError::KillClaimed) }

impl WriteBehind {
    /// Room for `bytes` in blocks of `size`, and for twice the `step` at least.
    /// None without the memory for it.
    pub(crate) fn new(
        disk: &dyn BlockDevice, size: usize, bytes: usize, step: usize, stopped: Arc<Stopped>, wake: fn(bool),
    ) -> Option<Self> {
        let sector = disk.block_size();
        if sector == 0 || size > LARGEST || size % sector != 0 { return None; }
        let limit = (bytes / size).max(2 * step);
        let mut writer = Writer { batch: Vec::new(), next: 0, bytes: Vec::new(), log: None };
        writer.batch.try_reserve_exact(limit).ok()?;
        writer.bytes.try_reserve_exact(RUN).ok()?;
        let behind = Self {
            held: Box::try_new(SpinLock::new(Held::new(limit, step)?)).ok()?,
            used: AtomicUsize::new(0),
            limit,
            step,
            each: size / sector,
            size,
            writer: SleepLock::new(writer),
            stopped,
            round: SleepLock::new(()),
            begun: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            wake,
            wanted: AtomicBool::new(false),
        };
        behind.refill().then_some(behind)
    }

    /// Memory for one block, if there is some.
    fn block(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(self.size).is_ok().then_some(bytes)
    }

    /// Whether `Held::spare` is full now.
    fn refill(&self) -> bool {
        loop {
            if self.held.lock().spare.len() >= self.step { return true; }
            let Some(bytes) = self.block() else { return false };
            let mut held = self.held.lock();
            if held.spare.len() < self.step { held.spare.push(bytes); }
        }
    }

    fn blocks<'a>(&self, disk: &'a dyn BlockDevice) -> Blocks<'a> {
        Blocks { disk, each: self.each, identity: &raw const *self.held as usize }
    }

    /// Whether the disk has all that was written.
    pub(crate) fn is_empty(&self) -> bool { self.used() == 0 }

    /// The blocks that the disk does not have.
    pub(crate) fn used(&self) -> usize { self.used.load(Ordering::Acquire) }

    /// Whether one more step of the mount needs neither the disk nor memory.
    pub(crate) fn has_room(&self) -> bool { self.has_room_beside(0) }

    /// The same with `more` blocks held back besides.
    pub(crate) fn has_room_beside(&self, more: usize) -> bool {
        if self.used() + more + self.step > self.limit { return false; }
        let held = self.held.lock();
        held.spare.len() >= self.step && (!held.is_journaled
            || (held.logged + more + self.step <= held.most_logged && !self.wanted.load(Ordering::Acquire)))
    }

    /// Give back the cache's clean copies of the device blocks from `start` to
    /// `end`; how many device blocks that were.
    pub(crate) fn release_clean(&self, cache: &SystemCache, disk: &dyn BlockDevice, start: u64, end: u64) -> usize {
        /// Blocks released per hold of the cache's state lock.
        const RELEASE_RUN: usize = 32;
        let each = self.each as u64;
        let blocks = self.blocks(disk);
        (start.div_ceil(each)..end / each).step_by(RELEASE_RUN)
            .map(|first| cache.release_clean_range(&blocks, first, (end / each - first).min(RELEASE_RUN as u64)) * self.each)
            .sum()
    }

    /// The end of the mount: the cache has no block of it any more.
    pub(crate) fn forget(&self, cache: &SystemCache) { cache.forget_device(&raw const *self.held as usize); }

    pub(crate) fn read(
        &self, cache: &SystemCache, disk: &dyn BlockDevice, start: u64, count: usize, buf: &mut [u8],
    ) -> Result<(), BlockError> {
        let sector = self.size / self.each;
        let (each, mut start, mut buf) = (self.each as u64, start, &mut buf[..count * sector]);
        while !buf.is_empty() {
            let skip = (start % each) as usize;
            let whole = buf.len() / self.size;
            if skip == 0 && whole != 0 {
                let (now, rest) = buf.split_at_mut(whole * self.size);
                self.read_whole(cache, disk, start / each, now)?;
                (start, buf) = (start + whole as u64 * each, rest);
                continue;
            }
            let len = (self.size - skip * sector).min(buf.len());
            let (now, rest) = buf.split_at_mut(len);
            if start / each >= disk.num_blocks() / each {
                disk.read_blocks(start, len / sector, now)?;
            } else {
                self.read_part(cache, disk, start / each, skip * sector, now)?;
            }
            (start, buf) = (start + (len / sector) as u64, rest);
        }
        Ok(())
    }

    /// Whether a read of `start` needs no disk.
    pub(crate) fn has(&self, cache: &SystemCache, disk: &dyn BlockDevice, start: u64) -> bool {
        let block = start / self.each as u64;
        (!self.is_empty() && self.held.lock().find(block).is_some()) || cache.status(&self.blocks(disk), block).is_some()
    }

    /// The bytes from `skip` on in `block`: an inode, or a few pointers.
    fn read_part(&self, cache: &SystemCache, disk: &dyn BlockDevice, block: u64, skip: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        if self.copy_part(cache, disk, block, skip, buf) {
            cache.count_hits(self.each);
            return Ok(());
        }
        self.read_part_of_disk(cache, disk, block, skip, buf)
    }

    fn copy_part(&self, cache: &SystemCache, disk: &dyn BlockDevice, block: u64, skip: usize, buf: &mut [u8]) -> bool {
        if !self.is_empty() {
            let held = self.held.lock();
            if let Some(at) = held.find(block) {
                buf.copy_from_slice(&held.slots[at].bytes[skip..][..buf.len()]);
                return true;
            }
        }
        let Some(copy) = cache.pin(&self.blocks(disk), block) else { return false };
        buf.copy_from_slice(&copy[skip..][..buf.len()]);
        true
    }

    #[inline(never)] // Its block of stack is only for what the cache does not have.
    fn read_part_of_disk(&self, cache: &SystemCache, disk: &dyn BlockDevice, block: u64, skip: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        let mut whole = [0u8; LARGEST];
        self.read_whole(cache, disk, block, &mut whole[..self.size])?;
        buf.copy_from_slice(&whole[skip..][..buf.len()]);
        Ok(())
    }

    /// The first of the blocks from `first` on that are held back, copied to
    /// `buf`, and the ones after these that are not: how many of each.
    fn copy_held(&self, first: u64, buf: &mut [u8]) -> (usize, usize) {
        let count = buf.len() / self.size;
        if self.is_empty() { return (0, count); }
        let held = self.held.lock();
        let mut there = 0;
        while there < count.min(STEP) {
            let Some(at) = held.find(first + there as u64) else { break };
            buf[there * self.size..][..self.size].copy_from_slice(&held.slots[at].bytes);
            there += 1;
        }
        let mut missing = 0;
        while there + missing < count.min(RUN / self.size) && held.find(first + (there + missing) as u64).is_none() {
            missing += 1;
        }
        (there, missing)
    }

    /// The caller keeps writers of these blocks away, so one that is not held
    /// back when this looks is on the disk.
    fn read_whole(&self, cache: &SystemCache, disk: &dyn BlockDevice, first: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let blocks = self.blocks(disk);
        let (mut at, mut read) = (0, 0);
        while at < buf.len() {
            let block = first + (at / self.size) as u64;
            let (there, missing) = self.copy_held(block, &mut buf[at..]);
            at += there * self.size;
            let (mut block, end) = (block + there as u64, at + missing * self.size);
            // What the cache has is not to wait for a request of another.
            while at < end {
                let Some(copy) = cache.pin(&blocks, block) else { break };
                buf[at..at + self.size].copy_from_slice(&copy);
                (at, block) = (at + self.size, block + 1);
            }
            if at < end {
                cache.read_blocks(&blocks, block, (end - at) / self.size, &mut buf[at..end])?;
                read += end - at;
                at = end;
            }
        }
        cache.count_hits((at - read) / self.size * self.each);
        Ok(())
    }

    /// Take a write of whole or partial blocks. The caller has checked that it
    /// lies on the disk and that the mount takes writes. One that `waits` has no
    /// lock that others of the mount wait for, and leaves them the room for a
    /// step. Any other is `OutOfMemory` rather than wait.
    pub(crate) fn write(
        &self, cache: &SystemCache, disk: &dyn BlockDevice, role: Role, start: u64, bytes: &[u8], waits: bool,
    ) -> Result<(), BlockError> {
        let sector = self.size / self.each;
        let each = self.each as u64;
        let (mut start, mut bytes) = (start, bytes);
        while !bytes.is_empty() {
            let skip = (start % each) as usize * sector;
            let len = (self.size - skip).min(bytes.len());
            if start / each >= disk.num_blocks() / each { return Err(BlockError::OutOfBounds); }
            self.put(cache, disk, role, start / each, skip, &bytes[..len], waits)?;
            (start, bytes) = (start + (len / sector) as u64, &bytes[len..]);
        }
        Ok(())
    }

    /// `bytes` from `skip` on in `block`.
    #[allow(clippy::too_many_arguments)]
    fn put(
        &self, cache: &SystemCache, disk: &dyn BlockDevice, role: Role, block: u64, skip: usize, bytes: &[u8], waits: bool,
    ) -> Result<(), BlockError> {
        {
            let mut held = self.held.lock();
            if let Some(at) = held.place(block, role) {
                held.slots[at].bytes[skip..skip + bytes.len()].copy_from_slice(bytes);
                return Ok(());
            }
        }
        if bytes.len() == self.size {
            self.put_new(cache, disk, role, block, bytes, waits)
        } else {
            self.put_part(cache, disk, role, block, skip, bytes, waits)
        }
    }

    #[inline(never)] // Its block of stack is only for the few writes of a part.
    #[allow(clippy::too_many_arguments)]
    fn put_part(
        &self, cache: &SystemCache, disk: &dyn BlockDevice, role: Role, block: u64, skip: usize, bytes: &[u8], waits: bool,
    ) -> Result<(), BlockError> {
        let mut whole = [0u8; LARGEST];
        self.read_whole(cache, disk, block, &mut whole[..self.size])?;
        whole[skip..skip + bytes.len()].copy_from_slice(bytes);
        self.put_new(cache, disk, role, block, &whole[..self.size], waits)
    }

    fn put_new(
        &self, cache: &SystemCache, disk: &dyn BlockDevice, role: Role, block: u64, bytes: &[u8], waits: bool,
    ) -> Result<(), BlockError> {
        let kept = if waits { self.step } else { 0 };
        let mut copy = self.block();
        loop {
            let mut held = self.held.lock();
            // Others can have closed the epoch meanwhile, or added to it.
            if let Some(at) = held.place(block, role) {
                held.slots[at].bytes.copy_from_slice(bytes);
                return Ok(());
            }
            if held.used() + kept < self.limit && (copy.is_some() || held.spare.len() > kept) {
                let Some(mut copy) = copy.take().or_else(|| held.spare.pop()) else { return Err(BlockError::OutOfMemory) };
                copy.extend_from_slice(bytes);
                held.insert(block, role, copy);
                let used = held.used();
                self.used.store(used, Ordering::Release);
                drop(held);
                if used == 1 || used == self.limit / 2 { (self.wake)(used != 1); }
                return Ok(());
            }
            drop(held);
            if self.stopped.is_set() { return Err(BlockError::IoError); }
            if !waits { return Err(BlockError::OutOfMemory); }
            self.make_room_beside(1, cache, disk)?;
            copy = copy.or_else(|| self.block());
            if copy.is_none() {
                // What the disk takes gives its memory back.
                self.write_back(cache, disk)?;
                copy = Some(self.block().ok_or(BlockError::OutOfMemory)?);
            }
        }
    }

    /// The one way to the disk. It can refuse a request once and take it then;
    /// what it refuses twice stops the mount.
    fn request(&self, cache: &SystemCache, disk: &dyn BlockDevice, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let blocks = self.blocks(disk);
        let refused = |error: &BlockError| !passing(*error);
        let mut written = cache.write_through_blocks(&blocks, block, bytes);
        if written.as_ref().is_err_and(refused) {
            written = cache.write_through_blocks(&blocks, block, bytes);
        }
        if written.as_ref().is_err_and(refused) { self.stopped.enter("The disk refused a write twice"); }
        written
    }

    /// Give the disk all that was held back when this began.
    pub(crate) fn write_back(&self, cache: &SystemCache, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        // With a journal, something can be to be revoked though no block waits.
        if self.is_journaled() { return self.write_journaled(cache, disk, || true); }
        self.write_while(cache, disk, || !self.is_empty())
    }

    /// The same until only a small part of the room is in use.
    pub(crate) fn write_most(&self, cache: &SystemCache, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        self.write_while(cache, disk, || self.used() > self.limit / 8)
    }

    /// Wait until this `has_room_beside`. The caller has no lock that others of the
    /// mount wait for.
    pub(crate) fn make_room_beside(&self, more: usize, cache: &SystemCache, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        // What the disk takes leaves its memory to the spare blocks.
        self.write_while(cache, disk, || !(self.refill() && self.has_room_beside(more)))?;
        if self.refill() { Ok(()) } else { Err(BlockError::OutOfMemory) }
    }

    /// `write_back`, unless `needed` is false, also once another has written.
    fn write_while(&self, cache: &SystemCache, disk: &dyn BlockDevice, needed: impl Fn() -> bool) -> Result<(), BlockError> {
        if self.is_journaled() { return self.write_journaled(cache, disk, needed); }
        if self.stopped.is_set() { return Err(BlockError::IoError); }
        if !needed() { return Ok(()); }
        let mut writer = self.writer.lock();
        if !needed() { return Ok(()); }
        let last = {
            let mut held = self.held.lock();
            held.close();
            held.open - 1
        };
        loop {
            if self.stopped.is_set() { return Err(BlockError::IoError); }
            if writer.next == writer.batch.len() && !self.take_epoch(&mut writer, last) { return Ok(()); }
            self.write_run(cache, disk, &mut writer)?;
        }
    }

    /// The oldest epoch, unless it is later than `last`.
    fn take_epoch(&self, writer: &mut Writer, last: u64) -> bool {
        writer.batch.clear();
        writer.next = 0;
        let mut epoch = None;
        loop {
            let mut held = self.held.lock();
            for _ in 0..64 {
                let next = held.order.front().copied().map(|at| (at, &held.slots[at as usize]))
                    .filter(|(_, slot)| slot.epoch <= last && epoch.is_none_or(|epoch| epoch == slot.epoch));
                let Some((at, slot)) = next else {
                    drop(held);
                    writer.batch.sort_unstable();
                    return !writer.batch.is_empty();
                };
                epoch = Some(slot.epoch);
                writer.batch.push((slot.role, slot.block, at));
                held.order.pop_front();
            }
        }
    }

    /// One request, with the blocks of one role that lie together.
    fn write_run(&self, cache: &SystemCache, disk: &dyn BlockDevice, writer: &mut Writer) -> Result<(), BlockError> {
        let Writer { batch, next, bytes, .. } = writer;
        let run = &batch[*next..];
        let (role, first, _) = run[0];
        let count = run.iter().take(RUN / self.size).enumerate()
            .take_while(|(i, (its, block, _))| *its == role && *block == first + *i as u64).count();
        let run = &run[..count];
        bytes.clear();
        for part in run.chunks(STEP) {
            // A closed epoch's slots change no more, and only the writer takes them away.
            let held = self.held.lock();
            for (.., at) in part { bytes.extend_from_slice(&held.slots[*at as usize].bytes); }
        }
        self.request(cache, disk, first, bytes)?;
        for part in run.chunks(STEP) {
            let mut old: [Vec<u8>; STEP] = Default::default();
            let mut held = self.held.lock();
            for ((.., at), old) in part.iter().zip(&mut old) {
                let mut bytes = held.remove(*at);
                if held.spare.len() < self.step {
                    bytes.clear();
                    held.spare.push(bytes);
                } else {
                    *old = bytes;
                }
            }
            self.used.store(held.used(), Ordering::Release);
        }
        *next += count;
        Ok(())
    }

    /// Everything written before this call is on the disk, and outlasts its
    /// power. It holds no lock that a reader or a writer of the mount waits for.
    pub(crate) fn sync(&self, cache: &SystemCache, disk: &dyn BlockDevice) -> Result<(), BlockError> {
        let mine = self.begun.load(Ordering::Acquire) + 1;
        let _round = self.round.lock();
        if self.ended.load(Ordering::Acquire) >= mine {
            return if self.failed.load(Ordering::Acquire) >= mine { Err(BlockError::IoError) } else { Ok(()) };
        }
        let round = self.begun.fetch_add(1, Ordering::AcqRel) + 1;
        // Also a mount that holds nothing back can have stopped.
        let result = self.write_back(cache, disk).and_then(|()| {
            if self.is_journaled() { return self.keep_rest(cache, disk); }
            let result = disk.flush();
            cache.count_flush();
            result
        });
        match result {
            // It ended for this caller alone; the next one tries again.
            Err(error) if passing(error) => return result,
            Err(_) => self.failed.store(round, Ordering::Release),
            Ok(()) => {}
        }
        self.ended.store(round, Ordering::Release);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{super::cache_kernel::system_cache, *};
    use std::sync::{Condvar, Mutex};

    const SIZE: usize = 1024;

    /// The most blocks of a step here.
    const LEAST: usize = 16;

    /// Notes the first byte of each block that is written, and refuses some.
    #[derive(Default)]
    struct Disk {
        written: Mutex<Vec<(u64, u8)>>,
        refuses: Vec<u64>,
        /// Refuses so many requests, and takes them after that.
        once: AtomicUsize,
        /// How many flushes began, and how many may end.
        flushes: Mutex<(usize, usize)>,
        turn: Condvar,
        refuses_flush: usize,
    }

    impl Disk {
        fn let_flushes(&self, count: usize) {
            self.flushes.lock().unwrap().1 = count;
            self.turn.notify_all();
        }
        fn wait_for_flush(&self, count: usize) {
            drop(self.turn.wait_while(self.flushes.lock().unwrap(), |(begun, _)| *begun < count).unwrap());
        }
    }

    impl BlockDevice for Disk {
        fn read_block(&self, _: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            buf.fill(0);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> { self.write_blocks(block, 1, buf) }
        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            let blocks = start / 2..(start + count as u64) / 2;
            let once = self.once.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok();
            if once || blocks.clone().any(|block| self.refuses.contains(&block)) { return Err(BlockError::IoError); }
            self.written.lock().unwrap().extend(blocks.zip(buf.chunks(SIZE)).map(|(block, bytes)| (block, bytes[0])));
            Ok(())
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 4096 }
        fn flush(&self) -> Result<(), BlockError> {
            let mut flushes = self.flushes.lock().unwrap();
            flushes.0 += 1;
            let mine = flushes.0;
            self.turn.notify_all();
            drop(self.turn.wait_while(flushes, |(_, may)| *may < mine).unwrap());
            if mine == self.refuses_flush { Err(BlockError::IoError) } else { Ok(()) }
        }
    }

    /// Ends as a mount does. The next one can be at the same address, and would
    /// find these blocks in the cache as its own.
    struct Mount(WriteBehind);

    impl core::ops::Deref for Mount {
        type Target = WriteBehind;
        fn deref(&self) -> &WriteBehind { &self.0 }
    }

    impl Drop for Mount {
        fn drop(&mut self) { self.0.forget(system_cache()); }
    }

    fn behind(disk: &Disk) -> Mount {
        Mount(WriteBehind::new(disk, SIZE, 64 * SIZE, LEAST, Arc::new(Stopped::new(|| {})), |_| {}).unwrap())
    }

    fn write(behind: &WriteBehind, disk: &Disk, role: Role, block: u64, byte: u8) -> Result<(), BlockError> {
        behind.write(system_cache(), disk, role, block * 2, &[byte; SIZE], false)
    }

    #[test]
    fn a_round_serves_all_who_asked_before_it_and_fails_for_each() {
        let disk = Disk { refuses_flush: 2, ..Disk::default() };
        let behind = behind(&disk);
        let sync = || behind.sync(system_cache(), &disk);
        let asked = AtomicUsize::new(0);
        std::thread::scope(|threads| {
            let first = threads.spawn(sync);
            disk.wait_for_flush(1);
            // The round under way can have begun before what these wrote.
            let later: Vec<_> = (0..4).map(|_| threads.spawn(|| {
                asked.fetch_add(1, Ordering::SeqCst);
                sync()
            })).collect();
            while asked.load(Ordering::SeqCst) < 4 { std::thread::yield_now(); }
            std::thread::sleep(std::time::Duration::from_millis(100));
            disk.let_flushes(2);
            assert_eq!(first.join().unwrap(), Ok(()));
            for one in later { assert_eq!(one.join().unwrap(), Err(BlockError::IoError)); }
        });
        assert_eq!(disk.flushes.lock().unwrap().0, 2, "each asked the disk");
        disk.let_flushes(3);
        assert_eq!(sync(), Ok(()));
    }

    #[test]
    fn what_the_disk_refuses_is_kept_and_nothing_stands_on_it() {
        // The bytes of a file, a new block that its pointers were put in, and pointers.
        for (role, then) in [(Role::Data, None), (Role::Data, Some(Role::Pointers)), (Role::Pointers, None)] {
            let disk = Disk { refuses: vec![40], ..Disk::default() };
            disk.let_flushes(usize::MAX);
            let behind = behind(&disk);
            write(&behind, &disk, Role::Data, 20, 1).unwrap();
            write(&behind, &disk, role, 40, 2).unwrap();
            if let Some(role) = then { write(&behind, &disk, role, 40, 2).unwrap(); }
            write(&behind, &disk, Role::Taken, 8, 3).unwrap();
            write(&behind, &disk, Role::Inode, 41, 4).unwrap();
            // It is not for the first who asks alone.
            for _ in 0..3 { assert_eq!(behind.sync(system_cache(), &disk), Err(BlockError::IoError)); }
            assert_eq!(behind.write_back(system_cache(), &disk), Err(BlockError::IoError));
            assert!(behind.stopped.is_set());
            let written = disk.written.lock().unwrap().clone();
            assert!(!written.iter().any(|(block, _)| *block == 41), "{role:?}: an inode without its block");
            // The one copy of a page that went to a swap file, or of a mapped one.
            let mut now = [0; SIZE];
            for (block, byte) in [(20, 1), (40, 2), (41, 4)] {
                behind.read(system_cache(), &disk, block * 2, 2, &mut now).unwrap();
                assert_eq!(now, [byte; SIZE], "{role:?}: block {block}");
            }
        }
    }

    #[test]
    fn a_disk_that_refuses_once_does_not_stop_the_mount() {
        let disk = Disk { once: AtomicUsize::new(1), ..Disk::default() };
        disk.let_flushes(usize::MAX);
        let behind = behind(&disk);
        write(&behind, &disk, Role::Data, 20, 1).unwrap();
        assert_eq!(behind.sync(system_cache(), &disk), Ok(()));
        assert!(!behind.stopped.is_set() && behind.is_empty());
    }

    #[test]
    fn a_step_has_room_and_never_goes_to_the_disk_itself() {
        let disk = Disk::default();
        let behind = behind(&disk);
        let written = || disk.written.lock().unwrap().len();
        // One without the mount's lock leaves the room of a step, and waits.
        for block in 0..48 { behind.write(system_cache(), &disk, Role::Data, block * 2, &[1; SIZE], true).unwrap(); }
        assert!(behind.has_room() && written() == 0);
        // The step that began then takes all of it.
        for block in 100..100 + LEAST as u64 { write(&behind, &disk, Role::Data, block, 1).unwrap(); }
        assert!(!behind.has_room() && written() == 0);
        // One that needs more than it said gets an error, and nobody waits.
        assert_eq!(write(&behind, &disk, Role::Data, 200, 1), Err(BlockError::OutOfMemory));
        assert_eq!(written(), 0);
        behind.write(system_cache(), &disk, Role::Data, 400, &[1; SIZE], true).unwrap();
        assert!(behind.has_room() && written() == 64);
        behind.make_room_beside(0, system_cache(), &disk).unwrap();
        assert_eq!(written(), 64, "room was made that was there");
        // Room for a step, and none for one more block beside it.
        for block in 300..347 { behind.write(system_cache(), &disk, Role::Data, block * 2, &[1; SIZE], true).unwrap(); }
        assert!(behind.has_room() && behind.used() == 48 && written() == 64);
        behind.write(system_cache(), &disk, Role::Data, 800, &[1; SIZE], true).unwrap();
        assert_eq!((behind.used(), written()), (1, 112));
    }

    #[test]
    fn the_cache_counts_what_was_read_from_memory_and_each_flush() {
        const COUNT: usize = 32;
        let disk = Disk::default();
        disk.let_flushes(usize::MAX);
        let behind = behind(&disk);
        for block in 0..COUNT as u64 { write(&behind, &disk, Role::Data, block, 1).unwrap(); }
        // Other tests have the same cache.
        let mut now = [0; COUNT * SIZE];
        for _ in ["held back", "on the disk, with a copy"] {
            let before = system_cache().counters();
            behind.read(system_cache(), &disk, 0, 2 * COUNT, &mut now).unwrap();
            assert_eq!(now, [1; COUNT * SIZE]);
            assert!(system_cache().counters().hits.count - before.hits.count >= 2 * COUNT as u64);
            behind.sync(system_cache(), &disk).unwrap();
            let after = system_cache().counters();
            assert!(after.flushes.count > before.flushes.count);
        }
    }

    #[test]
    fn the_disk_gets_the_last_version_of_a_block_in_the_order_of_the_roles() {
        let disk = Disk::default();
        let behind = behind(&disk);
        for (role, block, byte) in [(Role::NamesNew, 5, 1), (Role::Inode, 6, 1), (Role::Pointers, 7, 1), (Role::Taken, 8, 1),
            (Role::Data, 21, 1), (Role::Data, 20, 1), (Role::Inode, 6, 2), (Role::Pointers, 21, 3),
            // After the inode, which had used them.
            (Role::Freed, 8, 4), (Role::Alone, 1, 5), (Role::Data, 22, 6)] {
            write(&behind, &disk, role, block, byte).unwrap();
        }
        let mut now = [0; SIZE];
        behind.read(system_cache(), &disk, 16, 2, &mut now).unwrap();
        assert_eq!(now, [4; SIZE]);
        behind.write_back(system_cache(), &disk).unwrap();
        assert_eq!(*disk.written.lock().unwrap(), [(20, 1), (21, 3), (8, 1), (7, 1), (6, 2), (5, 1), (8, 4), (1, 5), (22, 6)]);
        assert!(behind.is_empty());
    }
}
