//! Retry custody for suffixes and zero-link inodes. Reclamation walks the block tree from
//! its tail in bounded batches, so memory does not grow with file size. A
//! batch's bits stay excluded from allocation until its deletion metadata and
//! counts have been written.
//!
//! On a filesystem with a journal a batch is one step: its blocks leave the inode
//! and become free in one transaction, so that no barrier comes between, and the
//! journal keeps them from use until it has that. The file is on the list of
//! orphans until the last batch (`orphans`).

use super::file::TailBatch;
use super::{Ext2Fs, Ext2Inode};
use crate::block::{BlockDevice, BlockError};
use alloc::{sync::{Arc, Weak}, vec::Vec};
use spin::Mutex;

/// Bound one tail snapshot; the caller also budgets staging across orphans.
/// Each one waits for a barrier, so a big file goes in steps this long.
pub(super) const BATCH_BLOCKS: usize = 1024;

/// The blocks and inodes that are not handed out, whatever their bit says, each
/// with how many hold it: damage can make two files give the same one back.
/// What is given back is held until its bit and the counts are on the disk. A
/// write that fails can have landed, so until a next try has ended well nobody
/// else sets a bit that this try would clear. Without a next try it is held
/// until the volume is mounted anew.
static QUARANTINE: Mutex<Quarantine> = Mutex::new(Quarantine { held: Vec::new(), all: None });

/// An inode (`true`) or a block of a device.
type Number = (usize, bool, u32);

struct Quarantine {
    /// In order, each once.
    held: Vec<(Number, u32)>,
    /// A device of which nothing at all is handed out: something was to be held
    /// and there was no memory to say what.
    all: Option<usize>,
}

impl Quarantine {
    fn find(&self, number: Number) -> Result<usize, usize> {
        self.held.binary_search_by_key(&number, |(held, _)| *held)
    }

    /// One `hold` more of each. Much is held while many files go, so this moves only
    /// what comes behind the new ones.
    fn join(&mut self, device: usize, inode: bool, numbers: &[u32]) -> Result<(), &'static str> {
        let (held, count) = (&mut self.held, numbers.len());
        held.try_reserve(2 * count).map_err(|_| "No memory for ext2 reclamation")?;
        let all = held.len() + count;
        held.resize(all, ((0, false, 0), 0));
        held.extend(numbers.iter().map(|number| ((device, inode, *number), 1)));
        held[all..].sort_unstable();
        // From the end: the greater of the last old one and the last new one, until
        // each that is new has its place.
        let (mut old, mut new, mut is_again) = (all - count, count, false);
        while new > 0 {
            let place = old + new - 1;
            let from = if old > 0 && held[old - 1].0 > held[all + new - 1].0 {
                old -= 1;
                old
            } else {
                new -= 1;
                all + new
            };
            held[place] = held[from];
            is_again |= place + 1 < all && held[place].0 == held[place + 1].0;
        }
        is_again |= old > 0 && old < all && held[old - 1].0 == held[old].0;
        held.truncate(all);
        if is_again {
            held.dedup_by(|next, first| {
                let is_same = next.0 == first.0;
                first.1 += if is_same { next.1 } else { 0 };
                is_same
            });
        }
        Ok(())
    }

    /// Take one `hold` of each back.
    fn leave(&mut self, device: usize, inode: bool, numbers: &[u32]) {
        for number in numbers {
            if let Ok(at) = self.find((device, inode, *number)) {
                self.held[at].1 -= 1;
            }
        }
        self.held.retain(|(_, count)| *count != 0);
        self.give_room_back();
    }

    /// The room of the most that was ever held at once is not kept: many files that
    /// went together would have left 192 KB and more taken for good.
    fn give_room_back(&mut self) {
        if self.held.is_empty() {
            self.held = Vec::new();
        }
    }
}

/// Do not hand out `numbers`, inodes (`inode`) or blocks. Without the memory for
/// that none is held.
pub(super) fn hold<B: BlockDevice + ?Sized>(device: &B, inode: bool, numbers: &[u32]) -> Result<(), &'static str> {
    QUARANTINE.lock().join(device_key(device), inode, numbers)
}

/// `hold` one that nobody is to have whatever happens. Returns whether nobody held
/// it before.
pub(super) fn hold_surely<B: BlockDevice + ?Sized>(device: &B, inode: bool, number: u32) -> bool {
    let is_first = !quarantined(device, inode, number);
    if hold(device, inode, &[number]).is_err() {
        log::warn!("ext2: no memory to keep a block or an inode from use, so nothing is handed out until the next mount");
        QUARANTINE.lock().all = Some(device_key(device));
    }
    is_first
}

/// Take one `hold` of each back.
fn let_go<B: BlockDevice + ?Sized>(device: &B, inode: bool, numbers: &[u32]) {
    QUARANTINE.lock().leave(device_key(device), inode, numbers);
}

/// Forget what was held of a device that is no longer mounted.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn forget<B: BlockDevice + ?Sized>(device: &B) {
    let (mut quarantine, key) = (QUARANTINE.lock(), device_key(device));
    quarantine.held.retain(|((of, _, _), _)| *of != key);
    quarantine.give_room_back();
    quarantine.all = quarantine.all.filter(|of| *of != key);
}

pub(super) fn quarantined<B: BlockDevice + ?Sized>(device: &B, inode: bool, number: u32) -> bool {
    let (quarantine, device) = (QUARANTINE.lock(), device_key(device));
    quarantine.all == Some(device) || quarantine.find((device, inode, number)).is_ok()
}

/// Set the bits of the blocks that are held in `map`, where the first bit is
/// block `first`.
pub(super) fn mark_quarantined<B: BlockDevice + ?Sized>(device: &B, first: u32, map: &mut [u8]) {
    let (quarantine, device) = (QUARANTINE.lock(), device_key(device));
    if quarantine.all == Some(device) {
        map.fill(0xff);
        return;
    }
    let from = quarantine.held.partition_point(|(number, _)| *number < (device, false, first));
    for ((_, _, number), _) in quarantine.held[from..].iter().take_while(|((of, inode, _), _)| *of == device && !inode) {
        let bit = (number - first) as usize;
        let Some(byte) = map.get_mut(bit / 8) else { break };
        *byte |= 1 << (bit % 8);
    }
}

/// A block of extended attributes starts with this and the count of the inodes
/// that share it, each 32 bits (Linux kernel documentation, ext4, "Extended
/// Attributes").
const XATTR_MAGIC: u32 = 0xEA02_0000;

/// A block of extended attributes as it is on the disk.
pub(super) struct Shared {
    block: u32,
    bytes: [u8; 4096],
}

impl Shared {
    /// None if there is no such block at `block`, or its checksum does not hold:
    /// then it is as good as lost, and stays for e2fsck.
    pub fn read(fs: &Ext2Fs, block: u32) -> Result<Option<Self>, &'static str> {
        if !(fs.superblock.s_first_data_block + 1..fs.superblock.s_blocks_count).contains(&block) {
            return Ok(None);
        }
        let mut shared = Self { block, bytes: [0; 4096] };
        let size = fs.superblock.block_size();
        super::file::read_ext2_block(fs.device.as_ref(), block, size, &mut shared.bytes[..size])
            .map_err(super::block_group::device_error("Failed to read inode"))?;
        if shared.word(0) != XATTR_MAGIC {
            return Ok(None);
        }
        if !super::xattr::is_whole(&fs.superblock, block, &shared.bytes[..size]) {
            log::warn!("ext4: the extended attributes in block {} are damaged, so it is not given back; check the disk with e2fsck", block);
            return Ok(None);
        }
        Ok(Some(shared))
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.bytes[at], self.bytes[at + 1], self.bytes[at + 2], self.bytes[at + 3]])
    }

    /// How many inodes have it.
    pub fn sharers(&self) -> u32 {
        self.word(4)
    }

    /// Write that it is one inode less.
    pub fn leave(&mut self, fs: &Ext2Fs) -> Result<(), &'static str> {
        let (left, size) = (self.sharers() - 1, fs.superblock.block_size());
        self.bytes[4..8].copy_from_slice(&left.to_le_bytes());
        super::xattr::finish(&fs.superblock, self.block, &mut self.bytes[..size]);
        super::file::write_ext2_block(fs.device.as_ref(), self.block, size, &self.bytes[..size])
            .map_err(super::block_group::device_error("Failed to write inode"))
    }
}

/// The block of extended attributes of an inode that is gone, across the tries
/// to give it back.
struct Attributes {
    /// Its number, or 0.
    block: u32,
    /// How many inodes had it when its count was to become one less.
    sharers: Option<u32>,
    /// Its bit, once this inode is the last one that had it. It is held then.
    release: Option<super::block_group::OrphanBlockRelease>,
    done: bool,
}

impl Attributes {
    fn new(block: u32) -> Self {
        Self { block, sharers: None, release: None, done: block == 0 }
    }

    fn give_back(&mut self, fs: &mut Ext2Fs) -> Result<(), &'static str> {
        if !self.done && self.release.is_none() {
            self.done = self.leave(fs)?;
        }
        if self.done {
            return Ok(());
        }
        if let Some(release) = &mut self.release {
            let (_, freed) =
                release.publish(fs.device.as_ref(), &[self.block], &fs.superblock, &mut fs.block_groups, &mut 1)?;
            fs.superblock.increment_free_blocks(freed);
            fs.device.note_freed(freed);
        }
        self.done = true;
        Ok(())
    }

    /// Whether nothing is left to do, as others have the block. Otherwise it is
    /// to be released.
    fn leave(&mut self, fs: &Ext2Fs) -> Result<bool, &'static str> {
        let (block, device) = (self.block, fs.device.as_ref());
        let Some(mut shared) = Shared::read(fs, block)? else { return Ok(true) };
        let sharers = shared.sharers();
        // A write that failed can have landed. The count never rises, so with
        // less than before it did, or another inode is gone too: then it may
        // stay one too high, which loses a block but never one in use.
        if self.sharers.is_some_and(|before| sharers < before) {
            return Ok(true);
        }
        if sharers > 1 {
            self.sharers = Some(sharers);
            shared.leave(fs)?;
            return Ok(true);
        }
        let release = super::block_group::OrphanBlockRelease::prepare(device, &[block], &fs.superblock, &fs.block_groups)?;
        hold(device, false, &[block])?;
        self.release = Some(release);
        Ok(false)
    }
}

impl Ext2Fs {
    /// Give back a block of attributes that no inode on the disk names any more. If
    /// that cannot be done, the block stays out of use until e2fsck(8) finds it.
    pub(super) fn release_attributes(&mut self, block: u32) {
        let mut attributes = Attributes::new(block);
        let done = attributes.give_back(self).is_ok() && persist_counts(self).is_ok();
        if done {
            if attributes.release.is_some() {
                let_go(self.device.as_ref(), false, &[block]);
            }
        } else if self.device.is_journaled() {
            // A part of a step would reach the disk.
            self.fail_writes();
        } else {
            log::warn!("ext2: block {} of extended attributes could not be given back; check the disk with e2fsck", block);
        }
    }
}

/// What gives back no block of a file says why.
pub(super) const NAMED_TWICE: &str = "Block map names a block twice";

/// The inode with nothing but blocks in the words that point to blocks. Fast
/// symlinks keep their target there, and device, FIFO and socket inodes own no
/// blocks.
pub(super) fn mapped(mut inode: Ext2Inode, superblock: &super::Ext2Superblock) -> Ext2Inode {
    if !(inode.is_file() || inode.is_dir() || (inode.is_symlink() && !inode.is_fast_link(superblock))) {
        inode.i_block = [0; 15];
        inode.i_flags &= !super::ext4::EXTENTS;
    }
    inode
}

impl Ext2Fs {
    /// How many blocks the map of inode `ino` names. Every way that gives blocks
    /// of a file back asks this before it changes anything: a cut, a removal of
    /// the last name, a preallocation that failed, and a file without a name.
    /// When the map names one block twice, one of the two pointers can stay, and
    /// the block would go to another file while this one still has it. Which of
    /// them is right only a checker can tell, so nothing is given back then.
    pub(super) fn sound_map(&self, ino: u32, inode: &Ext2Inode) -> Result<usize, &'static str> {
        let names = super::file::tree_names(self.device.as_ref(), &self.superblock, &mapped(*inode, &self.superblock));
        if names == Err(super::extents::DAMAGED) {
            log::warn!("ext4: the tree of the blocks of inode {} is damaged, and keeps them; run e2fsck on this disk", ino);
            return Err(NAMED_TWICE);
        }
        names
            .map_err(super::block_group::device_error("Failed to read mapped block pointer"))?
            .map_err(|block| {
                log::warn!("ext2: inode {} names block {} twice, and keeps its blocks; run e2fsck on this disk", ino, block);
                NAMED_TWICE
            })
    }
}

fn device_key<B: BlockDevice + ?Sized>(device: &B) -> usize {
    device.identity()
}

pub(super) enum ReclaimError {
    /// What was detached is not on the disk yet: go on after a barrier.
    Barrier,
    /// An I/O step failed; the staged progress resumes on the next attempt.
    Retry,
    /// The heap refused a step, and the progress is as with `Retry`. A shrink
    /// has already published its EOF, so for its caller this is no failure
    /// (E1-15 review C5). It is not more work either, which someone would wait
    /// for: while memory is short, there is no end to that.
    NoMemory,
    /// The inode cannot be reclaimed; it stays allocated on disk.
    Abandon(&'static str),
}

fn failed(error: BlockError) -> ReclaimError {
    if error == BlockError::OutOfMemory { ReclaimError::NoMemory } else { ReclaimError::Retry }
}

fn unfinished(error: &'static str) -> ReclaimError {
    if super::errno::errno(error).0 == crate::syscall::errno::ENOMEM { ReclaimError::NoMemory } else { ReclaimError::Retry }
}

/// The suffix of a file that a shrink is to give back, between two steps.
pub(super) struct PendingShrink {
    progress: Reclaim,
    /// The system call that works on it; without one the service does.
    owner: Weak<()>,
    /// Why a step could not be done, once that was so.
    delayed: Option<&'static str>,
}

impl PendingShrink {
    pub fn new(progress: Reclaim, owner: Weak<()>) -> Self {
        Self { progress, owner, delayed: None }
    }

    #[cfg(test)]
    pub fn into_progress(self) -> Reclaim {
        self.progress
    }

    pub fn has_owner(&self) -> bool {
        self.owner.strong_count() != 0
    }

    pub fn is_of(&self, owner: &Arc<()>) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(owner))
    }

    /// `Reclaim::finish`, which notes why it could not go on.
    pub fn advance(&mut self, fs: &mut Ext2Fs, ino: u32, budget: &mut usize) -> Result<bool, ReclaimError> {
        let result = self.progress.finish(fs, ino, budget);
        match result {
            Ok(_) | Err(ReclaimError::Barrier) => {}
            Err(ReclaimError::NoMemory) => self.delayed = Some("No memory to reclaim resized suffix"),
            Err(_) => self.delay(),
        }
        result
    }

    /// A step of it could not be done.
    pub fn delay(&mut self) {
        self.delayed = Some("Unfinished ext2 shrink after I/O failure");
    }

    /// Whether others that change the filesystem wait for this to end. They do
    /// not for what waits itself, for its disk or for memory.
    pub fn holds_writers(&self) -> bool {
        self.has_owner() || self.delayed.is_none()
    }

    /// Why this file cannot be written meanwhile.
    pub fn reason(&self) -> &'static str {
        self.delayed.unwrap_or("Unfinished ext2 shrink after I/O failure")
    }
}

struct Batch {
    tail: TailBatch,
    published: bool,
    staged_epoch: Option<u64>,
    next: usize,
    release: Option<super::block_group::OrphanBlockRelease>,
}

pub(super) struct Reclaim {
    inode: Ext2Inode,
    batch: Option<Batch>,
    tree_done: bool,
    /// How many blocks the map can still name (`sound_map`).
    named: usize,
    keep: u64,
    free_inode: bool,
    inode_published: bool,
    attributes: Attributes,
    inode_freed: bool,
    /// Inode bitmap write custody. Block bitmap custody belongs to `Batch`.
    write_attempted: bool,
    /// The step under way has changed something, and is not whole yet.
    is_begun: bool,
}

impl Ext2Fs {
    /// Whether what was detached in `epoch` is so on the disk before anything that is
    /// written now: a journal keeps the order.
    fn outlasts(&self, epoch: u64) -> bool {
        self.device.is_journaled() || self.is_durable(epoch)
    }
}

impl Reclaim {
    pub fn prepare(fs: &Ext2Fs, ino: u32) -> Result<Self, ReclaimError> {
        let mut inode = mapped(fs.read_inode(ino).map_err(unfinished)?, &fs.superblock);
        if inode.i_links_count != 0 {
            return Err(ReclaimError::Abandon("inode is linked"));
        }
        let named = fs.sound_map(ino, &inode).map_err(|error| {
            if error == NAMED_TWICE { ReclaimError::Abandon(error) } else { unfinished(error) }
        })?;
        let attributes = Attributes::new(inode.i_file_acl);
        inode.i_size = 0;
        inode.i_dir_acl = 0;
        if !fs.device.is_journaled() {
            inode.i_file_acl = 0;
            inode.i_dtime = crate::time::current_unix_time() as u32;
        }
        hold(fs.device.as_ref(), true, &[ino]).map_err(unfinished)?;
        Ok(Self {
            inode,
            batch: None,
            tree_done: false,
            named,
            keep: 0,
            free_inode: true,
            inode_published: false,
            attributes,
            inode_freed: false,
            write_attempted: false,
            is_begun: false,
        })
    }

    /// The shortened inode is already on disk. Keep its prefix and its inode
    /// allocation. The truncating syscall drains it across bounded guard holds;
    /// failed I/O retains custody and prevents data writes or resizing. `named` is
    /// what `sound_map` said before the shrink changed anything.
    pub fn shrink(inode: Ext2Inode, keep: u64, named: usize) -> Self {
        Self {
            inode,
            batch: None,
            tree_done: false,
            named,
            keep,
            free_inode: false,
            inode_published: true,
            attributes: Attributes::new(0),
            inode_freed: false,
            write_attempted: false,
            is_begun: false,
        }
    }

    /// Stage a bounded tail without freeing any bitmap bit. Multiple orphans
    /// can share the barrier between this phase and `finish`. Partial failures
    /// retain the tail and quarantine; a retry stages it again before freeing.
    pub fn stage(&mut self, fs: &Ext2Fs, ino: u32, budget: &mut usize) -> Result<bool, ReclaimError> {
        // With a journal nothing is detached before the step that frees it.
        if fs.device.is_journaled() { Ok(false) } else { self.detach(fs, ino, budget) }
    }

    /// The next blocks that are to go, up to `most`. The bitmaps of a step have room
    /// for some that lie in many groups.
    fn tail(&self, fs: &Ext2Fs, most: usize) -> Result<TailBatch, ReclaimError> {
        let take = |most| super::file::take_tail_blocks(fs.device.as_ref(), &fs.superblock, &self.inode, most, self.keep).map_err(failed);
        let tail = take(most)?;
        let group = |block: &u32| block.wrapping_sub(fs.superblock.s_first_data_block) / fs.superblock.s_blocks_per_group;
        let few = super::STEP_BYTES / fs.superblock.block_size();
        let changes = tail.blocks.windows(2).filter(|pair| group(&pair[0]) != group(&pair[1])).count();
        if fs.device.is_journaled() && changes >= few { take(few) } else { Ok(tail) }
    }

    fn detach(&mut self, fs: &Ext2Fs, ino: u32, budget: &mut usize) -> Result<bool, ReclaimError> {
        if self.tree_done { return Ok(false); }
        if !self.free_inode {
            self.inode = fs.read_inode(ino).map_err(unfinished)?;
        }
        if self.batch.is_none() {
            if *budget == 0 { return Ok(false); }
            // One more than there are shows a map that changed.
            let least = super::extents::LEAST;
            let tail = self.tail(fs, BATCH_BLOCKS.min(*budget).min(self.named + least).max(least))?;
            if tail.blocks.len() > self.named {
                // Another file has a pointer block of this one, and wrote it since.
                log::warn!("ext2: the block map of inode {} changed, and keeps the rest; run e2fsck on this disk", ino);
                self.tree_done = true;
                return Err(ReclaimError::Retry);
            }
            hold(fs.device.as_ref(), false, &tail.blocks).map_err(unfinished)?;
            self.named -= tail.blocks.len();
            *budget = budget.saturating_sub(tail.blocks.len().max(1));
            self.batch = Some(Batch {
                tail,
                published: false,
                staged_epoch: None,
                next: 0,
                release: None,
            });
        }
        let Self { inode, batch, .. } = self;
        let batch = batch.as_mut().expect("reclamation batch staged");
        let old_pointers = inode.i_block;
        if !batch.published && batch.staged_epoch.is_none()
            && (!self.inode_published
                || !batch.tail.blocks.is_empty()
                || batch.tail.pointers != old_pointers
                || !batch.tail.edits.is_empty())
        {
            if fs.device.is_journaled() {
                // What could still be refused comes before the first change.
                super::block_group::read_maps(fs.device.as_ref(), &batch.tail.blocks, &fs.superblock, &fs.block_groups).map_err(unfinished)?;
            }
            self.is_begun = true;
            // No bitmap bit is freed until no disk pointer names it.
            super::file::write_pointer_blocks(
                fs.device.as_ref(),
                fs.superblock.block_size(),
                &batch.tail.edits,
            )
            .map_err(failed)?;
            let mut published = *inode;
            published.i_block = batch.tail.pointers;
            published.add_blocks(&fs.superblock, -(batch.tail.blocks.len() as i64));
            if self.free_inode && fs.device.is_journaled() {
                published.i_dtime = fs.next_listed(ino);
            }
            published
                .write_to(fs.device.as_ref(), ino, &fs.superblock, &fs.block_groups)
                .map_err(failed)?;
            // The mount guard excludes barriers during these writes.
            // Any later successful barrier certifies the whole detachment.
            batch.staged_epoch = Some(fs.write_epoch());
            *inode = published;
            self.inode_published = true;
        }
        Ok(batch.staged_epoch.is_some_and(|epoch| !fs.outlasts(epoch)) && !batch.published)
    }

    /// Advance reclamation by about `budget` bitmap transitions, while there is
    /// room for what the mount holds back. Returns `Ok(true)` after the suffix
    /// counts persist, and for an orphan after its inode allocation is released as
    /// well. It waits for no disk: `Barrier` says that one is to come first.
    ///
    /// With a journal the filesystem is whole after it, as others can end the
    /// transaction then: all that it detached is free, and counted. A mount whose disk
    /// does not let it come to that stops, and writes none of it.
    pub fn finish(
        &mut self,
        fs: &mut Ext2Fs,
        ino: u32,
        budget: &mut usize,
    ) -> Result<bool, ReclaimError> {
        self.is_begun = false;
        let result = self.advance(fs, ino, budget);
        if result.is_err() && self.is_begun && fs.device.is_journaled() {
            fs.fail_writes();
        }
        result
    }

    fn advance(&mut self, fs: &mut Ext2Fs, ino: u32, budget: &mut usize) -> Result<bool, ReclaimError> {
        while !self.tree_done {
            if *budget == 0 || !fs.device.has_room() { return Ok(false); }
            let mut staging_budget = BATCH_BLOCKS.min(*budget);
            self.detach(fs, ino, &mut staging_budget)?;
            let batch = self.batch.as_mut().expect("reclamation batch staged");
            if !batch.published {
                if batch.staged_epoch.is_some_and(|epoch| !fs.outlasts(epoch)) {
                    // Cached writes may reorder. Detachments must be durable
                    // before the allocation bitmap can expose their blocks.
                    return Err(ReclaimError::Barrier);
                }
                batch.published = true;
            }
            // With a journal it goes at once, as it was detached in this step, and has
            // its room.
            let mut whole = batch.tail.blocks.len() - batch.next;
            let is_whole = fs.device.is_journaled();
            if is_whole { *budget = budget.saturating_sub(whole); }
            let budget = if is_whole { &mut whole } else { &mut *budget };
            while batch.next < batch.tail.blocks.len() {
                if !is_whole && (*budget == 0 || !fs.device.has_room()) {
                    return Ok(false);
                }
                let blocks = &batch.tail.blocks[batch.next..];
                if batch.release.is_none() {
                    batch.release = Some(super::block_group::OrphanBlockRelease::prepare(
                        fs.device.as_ref(), &blocks[..blocks.len().min(*budget)],
                        &fs.superblock, &fs.block_groups,
                    ).map_err(unfinished)?);
                }
                let release = batch.release.as_mut().expect("bitmap release prepared");
                let (count, freed) = release.publish(
                    fs.device.as_ref(), blocks, &fs.superblock, &mut fs.block_groups, budget,
                ).map_err(unfinished)?;
                fs.superblock.increment_free_blocks(freed);
                fs.device.note_freed(freed);
                batch.next += count;
                if release.is_empty() { batch.release = None; }
            }
            if !batch.tail.blocks.is_empty() {
                persist_counts(fs)?;
            }
            self.is_begun = false;
            let_go(fs.device.as_ref(), false, &batch.tail.blocks);
            self.tree_done = batch.tail.complete;
            self.batch = None;
            if !self.tree_done && self.free_inode { return Ok(false); }
        }
        if !self.free_inode {
            // Rebuild from the retained tree rather than preserving historical
            // i_blocks drift or charging pointers dropped as out of range.
            // The inode is read again: while this waited, others could go on
            // and change its mode, its owner, or its names.
            self.inode = fs.read_inode(ino).map_err(unfinished)?;
            let retained = super::file::count_tree_blocks(
                fs.device.as_ref(),
                &fs.superblock,
                &self.inode,
            )
            .map_err(failed)?;
            self.inode.count_blocks(&fs.superblock, retained + u32::from(self.inode.i_file_acl != 0));
            // One without a name stays on the list until it is gone.
            if self.inode.i_links_count != 0 {
                fs.leave_list(ino, &mut self.inode).map_err(unfinished)?;
            }
            self.is_begun = true;
            self.inode
                .write_to(fs.device.as_ref(), ino, &fs.superblock, &fs.block_groups)
                .map_err(failed)?;
            return Ok(true);
        }
        if !self.inode_freed {
            if *budget == 0 || (fs.device.is_journaled() && !fs.device.has_room()) {
                return Ok(false);
            }
            *budget -= 1;
            let had_attributes = !self.attributes.done;
            self.attributes.give_back(fs).map_err(unfinished)?;
            self.is_begun |= had_attributes;
            let released = super::inode::release_orphan_inode(
                fs.device.as_ref(),
                ino,
                &fs.superblock,
                &mut fs.block_groups,
                &mut self.write_attempted,
            );
            self.is_begun |= self.write_attempted;
            if released.map_err(unfinished)? {
                fs.superblock.increment_free_inodes();
                if self.inode.is_dir() {
                    super::inode::note_directory_freed(ino, &fs.superblock, &mut fs.block_groups);
                }
            } else {
                log::warn!("ext2: orphan inode {} was not allocated", ino);
            }
            self.write_attempted = false;
            self.inode_freed = true;
            self.is_begun = true;
        }
        if fs.device.is_journaled() {
            fs.leave_list(ino, &mut self.inode).map_err(unfinished)?;
            self.inode.i_file_acl = 0;
            self.inode.i_dtime = crate::time::current_unix_time() as u32;
            self.inode.write_to(fs.device.as_ref(), ino, &fs.superblock, &fs.block_groups).map_err(failed)?;
        }
        persist_counts(fs)?;
        if self.attributes.release.is_some() {
            let_go(fs.device.as_ref(), false, &[self.attributes.block]);
        }
        let_go(fs.device.as_ref(), true, &[ino]);
        Ok(true)
    }
}

fn persist_counts(fs: &Ext2Fs) -> Result<(), ReclaimError> {
    fs.superblock
        .write_to(fs.device.as_ref())
        .map_err(failed)?;
    super::Ext2BlockGroupDesc::write_table(fs.device.as_ref(), &fs.superblock, &fs.block_groups)
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Beside a map that is slower and plain, with numbers that are held twice.
    #[test]
    fn what_is_held_is_in_order_with_its_counts() {
        let mut quarantine = Quarantine { held: Vec::new(), all: None };
        let mut plain = std::collections::BTreeMap::<Number, u32>::new();
        let (mut held, mut random) = (Vec::<(bool, Vec<u32>)>::new(), 1u32);
        let mut next = |below: u32| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 8) % below
        };
        for _ in 0..4000 {
            if next(100) < 53 {
                let (inode, first) = (next(4) == 0, next(3000));
                let numbers: Vec<u32> = (0..next(40)).map(|at| if first % 2 == 0 { first + at } else { next(3000) }).collect();
                quarantine.join(7, inode, &numbers).unwrap();
                numbers.iter().for_each(|number| *plain.entry((7, inode, *number)).or_default() += 1);
                held.push((inode, numbers));
            } else if !held.is_empty() {
                let (inode, numbers) = held.swap_remove(next(held.len() as u32) as usize);
                quarantine.leave(7, inode, &numbers);
                numbers.iter().for_each(|number| *plain.get_mut(&(7, inode, *number)).unwrap() -= 1);
                plain.retain(|_, count| *count != 0);
            }
            assert!(quarantine.held.iter().copied().eq(plain.iter().map(|(number, count)| (*number, *count))));
        }
        assert!(held.len() > 50);
        held.iter().for_each(|(inode, numbers)| quarantine.leave(7, *inode, numbers));
        assert_eq!(quarantine.held.capacity(), 0, "room was kept for nothing");
    }
}
