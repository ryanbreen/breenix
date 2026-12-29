//! Retry custody for suffixes and zero-link inodes. Reclamation walks the block tree from
//! its tail in bounded batches, so memory does not grow with file size. A
//! batch's bits stay excluded from allocation until its deletion metadata and
//! counts have been written.

use super::file::TailBatch;
use super::{Ext2Fs, Ext2Inode};
use crate::block::{BlockDevice, BlockError};
use alloc::collections::BTreeSet;
use spin::Mutex;

/// Bound one tail snapshot; the caller also budgets staging across orphans.
/// Each one waits for a barrier, so a big file goes in steps this long.
pub(super) const BATCH_BLOCKS: usize = 1024;

static QUARANTINE: Mutex<BTreeSet<(usize, bool, u32)>> = Mutex::new(BTreeSet::new());

/// Forget what was held of a device that is no longer mounted.
#[cfg(not(test))]
pub(super) fn forget<B: BlockDevice + ?Sized>(device: &B) {
    let key = device_key(device);
    QUARANTINE.lock().retain(|(of, _, _)| *of != key);
}

/// A block of extended attributes starts with this and the count of the inodes
/// that share it, each 32 bits (Linux kernel documentation, ext4, "Extended
/// Attributes").
const XATTR_MAGIC: u32 = 0xEA02_0000;

/// One inode with the extended attributes in `block` is gone.
fn release_attributes(fs: &mut Ext2Fs, block: u32) -> Result<(), &'static str> {
    if !(fs.superblock.s_first_data_block + 1..fs.superblock.s_blocks_count).contains(&block) {
        return Ok(());
    }
    let size = fs.superblock.block_size();
    let mut bytes = [0u8; 4096];
    let device = fs.device.as_ref();
    super::file::read_ext2_block(device, block, size, &mut bytes[..size])
        .map_err(super::block_group::device_error("Failed to read inode"))?;
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    if word(0) != XATTR_MAGIC {
        return Ok(());
    }
    let sharers = word(4);
    if sharers > 1 {
        bytes[4..8].copy_from_slice(&(sharers - 1).to_le_bytes());
        return super::file::write_ext2_block(device, block, size, &bytes[..size])
            .map_err(super::block_group::device_error("Failed to write inode"));
    }
    super::block_group::free_block(device, block, &fs.superblock, &mut fs.block_groups)?;
    fs.superblock.increment_free_blocks(1);
    Ok(())
}

fn device_key<B: BlockDevice + ?Sized>(device: &B) -> usize {
    device.identity()
}

pub(super) fn quarantined<B: BlockDevice + ?Sized>(device: &B, inode: bool, number: u32) -> bool {
    QUARANTINE
        .lock()
        .contains(&(device_key(device), inode, number))
}

pub(super) enum ReclaimError {
    /// An I/O step failed; the staged progress resumes on the next attempt.
    Retry,
    /// The heap refused a tail batch, which returns before it is staged;
    /// `finish` reports this as more work rather than a failure, because a
    /// shrink has already published its EOF (E1-15 review C5).
    NoMemory,
    /// The inode cannot be reclaimed; it stays allocated on disk.
    Abandon(&'static str),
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
    keep: u64,
    free_inode: bool,
    inode_published: bool,
    /// The block of extended attributes still to be released, or 0.
    attributes: u32,
    inode_freed: bool,
    /// Inode bitmap write custody. Block bitmap custody belongs to `Batch`.
    write_attempted: bool,
}

impl Reclaim {
    pub fn prepare(fs: &Ext2Fs, ino: u32) -> Result<Self, ReclaimError> {
        let mut inode = fs.read_inode(ino).map_err(|_| ReclaimError::Retry)?;
        if inode.i_links_count != 0 {
            return Err(ReclaimError::Abandon("inode is linked"));
        }
        // Fast symlinks keep their target in i_block, and device, FIFO and
        // socket inodes own no blocks; none of their words are pointers.
        if !(inode.is_file() || inode.is_dir() || (inode.is_symlink() && !inode.is_fast_link(&fs.superblock))) {
            inode.i_block = [0; 15];
        }
        let attributes = inode.i_file_acl;
        inode.i_file_acl = 0;
        inode.i_size = 0;
        inode.i_dir_acl = 0;
        inode.i_dtime = crate::time::current_unix_time() as u32;
        QUARANTINE
            .lock()
            .insert((device_key(fs.device.as_ref()), true, ino));
        Ok(Self {
            inode,
            batch: None,
            tree_done: false,
            keep: 0,
            free_inode: true,
            inode_published: false,
            attributes,
            inode_freed: false,
            write_attempted: false,
        })
    }

    /// The shortened inode is already on disk. Keep its prefix and its inode
    /// allocation. The truncating syscall drains it across bounded guard holds;
    /// failed I/O retains custody and prevents data writes or resizing.
    pub fn shrink(inode: Ext2Inode, keep: u64) -> Self {
        Self {
            inode,
            batch: None,
            tree_done: false,
            keep,
            free_inode: false,
            inode_published: true,
            attributes: 0,
            inode_freed: false,
            write_attempted: false,
        }
    }

    /// Stage a bounded tail without freeing any bitmap bit. Multiple orphans
    /// can share the barrier between this phase and `finish`. Partial failures
    /// retain the tail and quarantine; a retry stages it again before freeing.
    pub fn stage(&mut self, fs: &Ext2Fs, ino: u32, budget: &mut usize) -> Result<bool, ReclaimError> {
        if self.tree_done { return Ok(false); }
        let key = device_key(fs.device.as_ref());
        if !self.free_inode {
            self.inode = fs.read_inode(ino).map_err(|_| ReclaimError::Retry)?;
        }
        if self.batch.is_none() {
            if *budget == 0 { return Ok(false); }
            let tail = super::file::take_tail_blocks(
                fs.device.as_ref(),
                &fs.superblock,
                self.inode.i_block,
                BATCH_BLOCKS.min(*budget),
                self.keep,
            )
            .map_err(|error| if error == BlockError::OutOfMemory { ReclaimError::NoMemory } else { ReclaimError::Retry })?;
            *budget -= tail.blocks.len().max(1);
            let mut quarantine = QUARANTINE.lock();
            for block in &tail.blocks {
                quarantine.insert((key, false, *block));
            }
            drop(quarantine);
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
            // No bitmap bit is freed until no disk pointer names it.
            super::file::write_pointer_blocks(
                fs.device.as_ref(),
                fs.superblock.block_size(),
                &batch.tail.edits,
            )
            .map_err(|_| ReclaimError::Retry)?;
            let mut published = *inode;
            published.i_block = batch.tail.pointers;
            let sectors = (fs.superblock.block_size() / 512) as u32;
            published.i_blocks = published
                .i_blocks
                .saturating_sub(batch.tail.blocks.len() as u32 * sectors);
            published
                .write_to(fs.device.as_ref(), ino, &fs.superblock, &fs.block_groups)
                .map_err(|_| ReclaimError::Retry)?;
            // The mount guard excludes barriers during these writes.
            // Any later successful barrier certifies the whole detachment.
            batch.staged_epoch = Some(fs.durable_epoch());
            *inode = published;
            self.inode_published = true;
        }
        Ok(batch.staged_epoch == Some(fs.durable_epoch()) && !batch.published)
    }

    /// Advance reclamation by at most `budget` bitmap transitions. Returns
    /// `Ok(true)` after the suffix counts persist, and for an orphan after its
    /// inode allocation is released as well.
    pub fn finish(
        &mut self,
        fs: &mut Ext2Fs,
        ino: u32,
        budget: &mut usize,
    ) -> Result<bool, ReclaimError> {
        match self.finish_steps(fs, ino, budget) {
            // A refused batch leaves the progress as it was; the caller
            // resumes it as it does after its budget runs out.
            Err(ReclaimError::NoMemory) => Ok(false),
            result => result,
        }
    }

    fn finish_steps(
        &mut self,
        fs: &mut Ext2Fs,
        ino: u32,
        budget: &mut usize,
    ) -> Result<bool, ReclaimError> {
        let key = device_key(fs.device.as_ref());
        while !self.tree_done {
            if *budget == 0 { return Ok(false); }
            let mut staging_budget = BATCH_BLOCKS.min(*budget);
            self.stage(fs, ino, &mut staging_budget)?;
            let batch = self.batch.as_mut().expect("reclamation batch staged");
            if !batch.published {
                if batch.staged_epoch == Some(fs.durable_epoch()) {
                    // Cached writes may reorder. Detachments must be durable
                    // before the allocation bitmap can expose their blocks.
                    fs.sync().map_err(|_| ReclaimError::Retry)?;
                }
                batch.published = true;
            }
            while batch.next < batch.tail.blocks.len() {
                if *budget == 0 {
                    return Ok(false);
                }
                let blocks = &batch.tail.blocks[batch.next..];
                if batch.release.is_none() {
                    batch.release = Some(super::block_group::OrphanBlockRelease::prepare(
                        fs.device.as_ref(), &blocks[..blocks.len().min(*budget)],
                        &fs.superblock, &fs.block_groups,
                    ).map_err(|_| ReclaimError::Retry)?);
                }
                let release = batch.release.as_mut().expect("bitmap release prepared");
                let (count, freed) = release.publish(
                    fs.device.as_ref(), blocks, &fs.superblock, &mut fs.block_groups, budget,
                ).map_err(|_| ReclaimError::Retry)?;
                fs.superblock.increment_free_blocks(freed);
                batch.next += count;
                if release.is_empty() { batch.release = None; }
            }
            if !batch.tail.blocks.is_empty() {
                persist_counts(fs)?;
            }
            let mut quarantine = QUARANTINE.lock();
            for block in &batch.tail.blocks {
                quarantine.remove(&(key, false, *block));
            }
            drop(quarantine);
            self.tree_done = batch.tail.complete;
            self.batch = None;
            if !self.tree_done && self.free_inode { return Ok(false); }
        }
        if !self.free_inode {
            // Rebuild from the retained tree rather than preserving historical
            // i_blocks drift or charging pointers dropped as out of range.
            let retained = super::file::count_tree_blocks(
                fs.device.as_ref(),
                &fs.superblock,
                self.inode.i_block,
            )
            .map_err(|_| ReclaimError::Retry)?;
            self.inode.i_blocks = (retained + u32::from(self.inode.i_file_acl != 0))
                * (fs.superblock.block_size() / 512) as u32;
            self.inode
                .write_to(fs.device.as_ref(), ino, &fs.superblock, &fs.block_groups)
                .map_err(|_| ReclaimError::Retry)?;
            return Ok(true);
        }
        if !self.inode_freed {
            if *budget == 0 {
                return Ok(false);
            }
            *budget -= 1;
            if self.attributes != 0 {
                release_attributes(fs, self.attributes).map_err(|_| ReclaimError::Retry)?;
                self.attributes = 0;
            }
            if super::inode::release_orphan_inode(
                fs.device.as_ref(),
                ino,
                &fs.superblock,
                &mut fs.block_groups,
                &mut self.write_attempted,
            )
            .map_err(|_| ReclaimError::Retry)?
            {
                fs.superblock.increment_free_inodes();
                if self.inode.is_dir() {
                    super::inode::note_directory_freed(ino, &fs.superblock, &mut fs.block_groups);
                }
            } else {
                log::warn!("ext2: orphan inode {} was not allocated", ino);
            }
            self.write_attempted = false;
            self.inode_freed = true;
        }
        persist_counts(fs)?;
        QUARANTINE.lock().remove(&(key, true, ino));
        Ok(true)
    }
}

fn persist_counts(fs: &Ext2Fs) -> Result<(), ReclaimError> {
    fs.superblock
        .write_to(fs.device.as_ref())
        .map_err(|_| ReclaimError::Retry)?;
    super::Ext2BlockGroupDesc::write_table(fs.device.as_ref(), &fs.superblock, &fs.block_groups)
        .map_err(|_| ReclaimError::Retry)
}
