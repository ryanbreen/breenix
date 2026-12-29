//! ext2 filesystem implementation
//!
//! The Second Extended Filesystem (ext2) is a classic Linux filesystem.
//! This module provides structures and functions for parsing ext2 filesystems.

mod acl;
pub mod adapter;
#[cfg(feature = "ext2_lock_race")]
pub mod lock_race;
#[cfg(feature = "fs_fault_inject")]
mod fault;
mod orphan_cache;
mod orphan_service;
use orphan_service::service_orphans;
mod mapped_service;
use mapped_service::service_mapped_writeback;
mod mapped_transfer;
pub mod block_group;
pub mod create_node;
pub mod dir;
pub mod errno;
mod ext4;
mod dir_names;
mod directory_io;
mod data_ops;
mod directory_extension;
mod durability;
mod fifo_times;
pub mod file;
pub mod generation;
pub mod inode;
mod inode_index;
mod journal;
pub mod live_inode;
pub(crate) use crate::block::mount_device;
pub(crate) mod mapped_io;
mod namespace_alloc;
mod namespace_ops;
mod path;
mod reclaim;
mod rename;
mod sectors;
mod stopped;
pub mod superblock;
mod volume;
mod xattr;
use volume::mount_volume;
pub mod writeback;
mod write;

pub use block_group::*;
pub use dir::*;
pub use file::*;
pub use inode::*;
pub use rename::RenameError;
pub use superblock::*;

mod format;
pub use format::FORMAT;

use crate::block::{claims::{Claim, Refused}, write_behind::Stopped, BlockDevice, BlockError};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use spin::RwLock;

use create_node::dir_entry_type;
use reclaim::PendingShrink;

/// What statfs reports for a mounted ext2 filesystem.
#[derive(Clone, Copy, Debug)]
pub struct FsStats {
    pub block_size: u64,
    pub blocks: u64,
    pub reserved_blocks: u64,
    pub free_blocks: u64,
    pub inodes: u64,
    pub free_inodes: u64,
}

/// A mounted ext2 filesystem instance
///
/// Holds the superblock, block group descriptors, and a reference
/// to the underlying block device for filesystem operations.
pub struct Ext2Fs {
    namespace: generation::Namespace,
    /// The filesystem superblock
    pub superblock: Ext2Superblock,
    /// Block group descriptors
    pub block_groups: Vec<Ext2BlockGroupDesc>,
    /// What a write that failed left to do (`link`).
    unlinked: crate::sync::SpinLock<Option<write::Unfinished>>,
    /// The underlying block device, through the mount's write fence and its
    /// copy of recently transferred blocks
    pub device: alloc::sync::Arc<mount_device::MountDevice>,
    /// Set when the tree was left inconsistent, or the disk refuses what the
    /// mount holds back (`stopped`).
    stopped: alloc::sync::Arc<Stopped>,
    /// Whether the writable mappings have been taken back since then.
    revoked: bool,
    /// Mount ID for VFS integration
    pub mount_id: usize,
    pub mount_pin: live_inode::MountPin,
    epochs: alloc::sync::Arc<durability::Epochs>,
    live_inodes: live_inode::LiveInodes,
    dir_names: dir_names::DirNames,
    orphan_reclaims: alloc::collections::BTreeMap<u32, Option<reclaim::Reclaim>>,
    finalization_cursor: u32,
    /// The last inode the cache service reached with budget left; the next
    /// pass starts after it.
    eviction_cursor: u32,
    shrink_reclaims: alloc::collections::BTreeMap<u32, PendingShrink>,
    /// The preallocations under way, and those that were given up.
    reserving: Vec<write::Reserving>,
    /// Set for a mount that mount(2) made: how it is to be left.
    volume: Option<volume::Volume>,
}

/// A live truncate caller owns its suffix work across mount-guard releases.
/// Dropping the ticket makes unfinished work available to the finalizer.
pub struct ShrinkTicket {
    inode: u32,
    mount: live_inode::MountPin,
    owner: alloc::sync::Arc<()>,
    // Drop the owner before allowing a pending kill to abandon this stack.
    _custody: crate::task::thread::KillCustody,
}

impl Drop for ShrinkTicket {
    fn drop(&mut self) { writeback::request(); }
}

pub(crate) const EXT2_READ_ONLY: &str = "Read-only filesystem";

/// Bitmap transitions suffix/orphan reclamation performs per write-guard hold.
const RECLAIM_BUDGET: usize = 1024;

use write::{step_blocks, STEP_BYTES};

/// How often a caller asks again for memory that a step was refused.
const MEMORY_TRIES: u32 = 10;

/// What a finalizer pass left behind.
pub(super) enum Finalize {
    /// No queued orphan remains.
    Idle,
    /// The budget ran out, or the room for what is held back; continue after
    /// releasing the guard.
    More,
    /// What was detached is to be on the disk before it can be freed: go on
    /// after a barrier, which waits without the guard (`after_barrier`).
    Barrier,
    /// An I/O step failed, or memory is short; retry after the service's delay.
    Retry,
}

impl Finalize {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Barrier, _) | (_, Self::Barrier) => Self::Barrier,
            (Self::Retry, _) | (_, Self::Retry) => Self::Retry,
            (Self::More, _) | (_, Self::More) => Self::More,
            _ => Self::Idle,
        }
    }
}

static ROOT_NAMESPACE: spin::Once<generation::Namespace> = spin::Once::new();

/// Root inode selected at mount time; unchanged throughout the boot.
pub fn root_inode() -> u32 { root_namespace().root }

pub fn root_namespace() -> generation::Namespace {
    ROOT_NAMESPACE.get().copied().unwrap_or(generation::Namespace::RAW)
}

impl Ext2Fs {
    pub fn namespace(&self) -> generation::Namespace { self.namespace }
}

impl generation::Tree for Ext2Fs {
    fn directory(&self, parent: u32, name: &str) -> Result<u32, &'static str> {
        let parent = self.read_inode(parent)?;
        let ino = self.lookup_in_dir(&parent, name)?.ok_or("missing userland directory")?;
        if !self.read_inode(ino)?.is_dir() { return Err("userland mount point is not a directory"); }
        Ok(ino)
    }

    fn contents(&self, parent: u32, name: &str) -> Result<Vec<u8>, &'static str> {
        let parent = self.read_inode(parent)?;
        let ino = self.lookup_in_dir(&parent, name)?.ok_or("missing userland completion record")?;
        let inode = self.read_inode(ino)?;
        if !inode.is_file() || inode.size() > 128 { return Err("invalid userland completion record"); }
        self.read_file_content(&inode)
    }
}

impl Ext2Fs {
    /// Create a new ext2 filesystem instance from a block device
    ///
    /// Reads and validates the superblock and block group descriptors. The
    /// mount keeps a write-through copy of the blocks it transfers.
    pub fn new(
        device: alloc::boxed::Box<dyn BlockDevice>,
        mount_id: usize,
    ) -> Result<Self, &'static str> {
        Self::mount(device, mount_id, true, false)
    }

    /// A mount that reads every block from the device: the fault-injection
    /// leg arms faults on blocks the mount has already read.
    #[cfg(feature = "fs_fault_inject")]
    pub fn new_uncached(
        device: alloc::boxed::Box<dyn BlockDevice>,
        mount_id: usize,
    ) -> Result<Self, &'static str> {
        Self::mount(device, mount_id, false, false)
    }

    fn mount(
        device: alloc::boxed::Box<dyn BlockDevice>,
        mount_id: usize,
        cached: bool,
        noload: bool,
    ) -> Result<Self, &'static str> {
        // Before the first read, so a writer cannot change what is read here.
        let claim = Claim::mount(device.extent()).map_err(|refused| match refused {
            Refused::Busy => "The disk is open for writing",
            Refused::NoMemory => "No memory for ext2 mount",
        })?;
        Self::mount_claimed(device, claim, mount_id, cached, noload)
    }

    fn mount_claimed(
        device: alloc::boxed::Box<dyn BlockDevice>,
        claim: Claim,
        mount_id: usize,
        cached: bool,
        noload: bool,
    ) -> Result<Self, &'static str> {
        // The allocator and file mappings use 512-byte device sectors.
        let device = sectors::of(device)?;
        let (superblock, block_groups, overlay) = journal::open(device.as_ref(), noload)?;
        let stopped = alloc::sync::Arc::try_new(Stopped::new(writeback::request))
            .map_err(|_| "No memory for ext2 mount")?;
        let mut device = mount_device::MountDevice::new(device, claim, stopped.clone(), cached);
        device.overlay = overlay;
        if superblock.access() == Access::Write
            && !device.hold_back(superblock.block_size(), step_blocks(&superblock, block_groups.len()), writeback::held_back)
        {
            return Err("No memory for ext2 mount");
        }
        let epochs = alloc::sync::Arc::try_new(durability::Epochs::new()).map_err(|_| "No memory for ext2 mount")?;
        let device = alloc::sync::Arc::try_new(device).map_err(|_| "No memory for ext2 mount")?;
        if superblock.access() == Access::Read {
            device.set_read_only(true);
        }
        Ok(Self {
            namespace: generation::Namespace::RAW,
            superblock,
            block_groups,
            unlinked: crate::sync::SpinLock::new(None),
            device,
            stopped,
            revoked: false,
            mount_id,
            mount_pin: live_inode::MountPin::new(mount_id)?,
            epochs,
            live_inodes: live_inode::LiveInodes::new(),
            dir_names: dir_names::DirNames::new(),
            orphan_reclaims: alloc::collections::BTreeMap::new(),
            finalization_cursor: 0,
            eviction_cursor: 0,
            shrink_reclaims: alloc::collections::BTreeMap::new(),
            reserving: Vec::new(),
            volume: None,
        })
    }

    /// s_state is durable before the mount is exposed to writers.
    fn activate(&mut self, name: &str) -> Result<(), &'static str> {
        let prior = if self.superblock.s_state == 1 { "clean" } else { "unclean" };
        crate::serial_println!("[storage] {} prior state={}", name, prior);
        self.mark_dirty()
    }

    /// Take the clean mark off a mount that can write.
    fn mark_dirty(&mut self) -> Result<(), &'static str> {
        if !self.is_read_only() {
            self.superblock.s_state &= !1;
            self.superblock.write_to(self.device.as_ref()).map_err(block_group::device_error("Failed to mark mount dirty"))?;
            self.sync()?;
        }
        Ok(())
    }

    pub fn is_read_only(&self) -> bool { self.device.is_read_only() }

    /// Every change begins with this, under the guard it is made under and
    /// before it reads what it changes.
    pub fn ensure_writable(&self) -> Result<(), &'static str> {
        if self.is_read_only() || self.stopped.is_set() { Err(EXT2_READ_ONLY) } else { self.link() }
    }

    /// Stop after a failure left the tree inconsistent: record the error in the
    /// superblock, then refuse every later change. Reads continue.
    fn fail_writes(&mut self) {
        self.superblock.s_state |= EXT2_ERROR_FS;
        let _ = self.superblock.write_to(self.device.as_ref());
        self.stopped.enter("An ext2 filesystem has an error");
    }

    /// EIO from fsync(2) and umount(2) of a mount that has stopped: the disk
    /// does not have all that was written.
    pub(crate) fn check_written(&self) -> Result<(), &'static str> {
        if self.stopped.is_set() { Err("Filesystem has errors; refusing clean shutdown") } else { Ok(()) }
    }

    /// The filesystem's size and what is free in it (statfs(2)). The free
    /// counts are the groups' own, which every allocation and every release
    /// changes as it happens; the superblock's total follows some of them
    /// only at the end of the operation.
    pub fn statfs(&self) -> FsStats {
        let (mut free_blocks, mut free_inodes) = (0, 0);
        for group in &self.block_groups {
            free_blocks += u64::from(group.bg_free_blocks_count);
            free_inodes += u64::from(group.bg_free_inodes_count);
        }
        FsStats {
            block_size: self.superblock.block_size() as u64,
            blocks: u64::from(self.superblock.s_blocks_count),
            reserved_blocks: u64::from(self.superblock.s_r_blocks_count),
            free_blocks,
            inodes: u64::from(self.superblock.s_inodes_count),
            free_inodes,
        }
    }

    /// The superblock and group descriptors as the device holds them, read
    /// past the mount's copy of recent blocks, for checks that compare the
    /// mount's counts with what reached the disk.
    pub fn persisted_metadata(&self) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>), &'static str> {
        self.device.write_back().map_err(block_group::device_error("Failed to flush filesystem"))?;
        let device = self.device.uncached();
        let superblock = Ext2Superblock::read_from(device).map_err(block_group::device_error("Failed to read superblock"))?;
        let groups = Ext2BlockGroupDesc::read_table(device, &superblock)
            .map_err(block_group::table_error)?;
        Ok((superblock, groups))
    }

    pub fn pin_inode(&self, inode_num: u32) -> Result<live_inode::FileHandle, &'static str> {
        let inode = self.read_inode(inode_num)?;
        self.pin_loaded_inode(inode_num, inode.size())
    }

    /// The caller read this inode under the same FS guard that protects the pin.
    pub(crate) fn pin_loaded_inode(
        &self,
        inode_num: u32,
        size: u64,
    ) -> Result<live_inode::FileHandle, &'static str> {
        self.live_inodes.pin(self.mount_pin, inode_num, size, self.write_epoch())
    }

    /// The live entry of an inode that someone holds.
    pub(crate) fn held_inode(&self, inode_num: u32) -> Option<alloc::sync::Arc<live_inode::LiveInode>> {
        self.live_inodes.get(inode_num).filter(|object| !object.unused())
    }

    /// Service metadata and unbound clean pages before the orphan commit window.
    fn finalize_metadata(&mut self) -> Finalize {
        if self.stopped.is_set() { return self.settle_stopped(); }
        if self.is_read_only() { return Finalize::Idle; }
        let mut budget = RECLAIM_BUDGET;
        // Those whose caller could not see to it, as it was killed.
        let given_up = loop {
            if !self.device.has_room() { break Finalize::More; }
            match self.given_up(None) {
                Ok(Some((ino, progress))) => {
                    self.shrink_reclaims.insert(ino, PendingShrink::new(progress, alloc::sync::Weak::new()));
                }
                Ok(None) => break Finalize::Idle,
                Err(_) => break Finalize::Retry,
            }
        };
        let mut outcome = self.finalize_shrinks(&mut budget).merge(given_up);
        let mut after = None;
        for _ in 0..live_inode::EVICTION_BATCH {
            let Some(object) = self.live_inodes.next_times(after).filter(|_| self.device.has_room()) else {
                break;
            };
            after = Some(object.key.inode);
            if self.flush_inode_times(object.key.inode).is_err() {
                outcome = Finalize::Retry;
            }
        }
        if self.live_inodes.next_times(after).is_some() {
            outcome = outcome.merge(Finalize::More);
        }
        let mut cache_budget = crate::memory::file_map::EVICT_BUDGET;
        let Some(evictions) = self.live_inodes.evictions(self.eviction_cursor) else {
            return outcome.merge(Finalize::Retry);
        };
        for object in &evictions {
            // Population retains its lease through binding publication. Do
            // not evict its newly read, still-unbound clean pages meanwhile.
            if object.data_io.load(Ordering::Acquire) {
                outcome = outcome.merge(Finalize::More);
                continue;
            }
            if cache_budget != 0 { self.eviction_cursor = object.key.inode; }
            if object.map.evict(&mut cache_budget) {
                outcome = outcome.merge(Finalize::More);
            }
        }
        // One pass takes a bounded batch of inodes; any left pending need
        // another pass even when every inode in this batch was emptied.
        if evictions.len() == live_inode::EVICTION_BATCH && self.live_inodes.evictions_pending() {
            outcome = outcome.merge(Finalize::More);
        }
        outcome
    }

    /// Advance only this captured cohort, preserving the transition budget.
    fn finalize_orphans(
        &mut self,
        objects: &[alloc::sync::Arc<live_inode::LiveInode>],
        budget: &mut usize,
    ) -> Finalize {
        if self.stopped.is_set() {
            return Finalize::Idle;
        }
        if *budget == 0 {
            return Finalize::More;
        }
        // An orphan's blocks are found through its inode.
        if self.link().is_err() {
            return Finalize::Retry;
        }
        let mut outcome = Finalize::Idle;
        let mut ready = Vec::new();
        if ready.try_reserve_exact(objects.len().min(32)).is_err() {
            return Finalize::Retry;
        }
        let mut staging_budget = RECLAIM_BUDGET;
        let mut visited = 0;
        for object in objects {
            if !self.live_inodes.is_pending(object) {
                continue;
            }
            if staging_budget == 0 || visited == 32 || !self.device.has_room() {
                outcome = outcome.merge(Finalize::More);
                break;
            }
            visited += 1;
            match self.stage_orphan(object, &mut staging_budget) {
                // No staged orphan may expose a free bit before its barrier.
                Ok(true) => outcome = outcome.merge(Finalize::Barrier),
                Ok(false) => ready.push(object.clone()),
                Err(reclaim::ReclaimError::Barrier | reclaim::ReclaimError::Retry | reclaim::ReclaimError::NoMemory) => {
                    outcome = outcome.merge(Finalize::Retry);
                }
                Err(reclaim::ReclaimError::Abandon(reason)) => {
                    log::warn!(
                        "ext2: leaving orphan inode {} allocated: {}",
                        object.key.inode,
                        reason
                    );
                    self.orphan_reclaims.remove(&object.key.inode);
                    self.live_inodes.remove(object);
                }
            }
        }
        for object in ready {
            if !object.unused() {
                continue;
            }
            if *budget == 0 || !self.device.has_room() {
                return outcome.merge(Finalize::More);
            }
            self.finalization_cursor = object.key.inode;
            match self.reclaim_orphan(&object, budget) {
                Ok(true) | Err(reclaim::ReclaimError::Abandon(_)) => {}
                Ok(false) => return outcome.merge(Finalize::More),
                Err(reclaim::ReclaimError::Barrier) => outcome = outcome.merge(Finalize::Barrier),
                Err(reclaim::ReclaimError::Retry | reclaim::ReclaimError::NoMemory) => outcome = outcome.merge(Finalize::Retry),
            }
        }
        if objects
            .iter()
            .any(|object| self.live_inodes.is_pending(object))
        {
            outcome = outcome.merge(Finalize::More);
        }
        outcome
    }

    /// Retry abandoned or failed shrinks without taking work from a live caller.
    fn finalize_shrinks(&mut self, budget: &mut usize) -> Finalize {
        let mut outcome = Finalize::Idle;
        // Walk the queue by key, with no copy of its keys (E1-15).
        use core::ops::Bound::{Excluded, Unbounded};
        let mut after = None;
        while let Some(ino) = match after {
            None => self.shrink_reclaims.keys().next().copied(),
            Some(last) => self.shrink_reclaims.range((Excluded(last), Unbounded)).next().map(|(&ino, _)| ino),
        } {
            after = Some(ino);
            if *budget == 0 || !self.device.has_room() {
                return outcome.merge(Finalize::More);
            }
            if self.shrink_reclaims[&ino].has_owner() {
                outcome = outcome.merge(Finalize::More);
                continue;
            }
            let mut pending = self.shrink_reclaims.remove(&ino).expect("queued shrink");
            match pending.advance(self, ino, budget) {
                Ok(true) => {}
                result => {
                    self.shrink_reclaims.insert(ino, pending);
                    outcome = outcome.merge(match result {
                        Ok(_) => Finalize::More,
                        Err(reclaim::ReclaimError::Barrier) => Finalize::Barrier,
                        Err(_) => Finalize::Retry,
                    });
                    if result.is_ok() { return outcome; }
                }
            }
        }
        outcome
    }

    /// Retain each detachment until the shared barrier and bitmap phase finish.
    fn stage_orphan(
        &mut self,
        object: &alloc::sync::Arc<live_inode::LiveInode>,
        budget: &mut usize,
    ) -> Result<bool, reclaim::ReclaimError> {
        let ino = object.key.inode;
        if self.shrink_reclaims.contains_key(&ino) {
            return Err(reclaim::ReclaimError::Retry);
        }
        // Allocate the custody slot before staging can modify disk pointers.
        self.orphan_reclaims.entry(ino).or_insert(None);
        let mut progress = match self.orphan_reclaims.get_mut(&ino).and_then(Option::take) {
            Some(progress) => progress,
            None => reclaim::Reclaim::prepare(self, ino)?,
        };
        let result = progress.stage(self, ino, budget);
        *self
            .orphan_reclaims
            .get_mut(&ino)
            .expect("reserved orphan custody") = Some(progress);
        result
    }

    /// Release an unobserved orphan's blocks and inode under the write guard,
    /// spending at most `budget` bitmap transitions. Returns `Ok(false)` when
    /// the budget ran out first; that and a retryable failure keep the staged
    /// progress for the finalizer to resume.
    fn reclaim_orphan(
        &mut self,
        object: &alloc::sync::Arc<live_inode::LiveInode>,
        budget: &mut usize,
    ) -> Result<bool, reclaim::ReclaimError> {
        let ino = object.key.inode;
        if self.shrink_reclaims.contains_key(&ino) {
            return Err(reclaim::ReclaimError::Retry);
        }
        self.orphan_reclaims.entry(ino).or_insert(None);
        let prepared = match self.orphan_reclaims.get_mut(&ino).and_then(Option::take) {
            Some(progress) => Ok(progress),
            None => reclaim::Reclaim::prepare(self, ino),
        };
        let result = prepared.and_then(|mut progress| {
            let result = progress.finish(self, ino, budget);
            if !matches!(result, Ok(true)) {
                *self
                    .orphan_reclaims
                    .get_mut(&ino)
                    .expect("reserved orphan custody") = Some(progress);
            }
            result
        });
        match &result {
            Ok(true) => {
                self.orphan_reclaims.remove(&ino);
                self.live_inodes.remove(object);
            }
            Err(reclaim::ReclaimError::Abandon(reason)) => {
                // The inode stays allocated on disk; stop retrying it.
                log::warn!("ext2: leaving orphan inode {} allocated: {}", ino, reason);
                self.live_inodes.remove(object);
            }
            Ok(false) | Err(reclaim::ReclaimError::Barrier | reclaim::ReclaimError::Retry | reclaim::ReclaimError::NoMemory) => {}
        }
        result
    }

    /// Failed shrink custody belongs to this inode; unrelated files remain usable.
    /// A mount that has stopped shrinks nothing more, and shows the file as it is.
    pub fn check_shrink(&self, inode_num: u32) -> Result<(), &'static str> {
        if self.stopped.is_set() { return Ok(()); }
        self.shrink_reclaims.get(&inode_num).map_or(Ok(()), |pending| Err(pending.reason()))
    }

    fn check_data_io(&self, ino: u32) -> Result<(), &'static str> {
        if self.live_inodes.get(ino).is_some_and(|o| o.data_io.load(Ordering::Acquire)) {
            Err("ext2 content mutation requires inode transfer wait")
        } else { Ok(()) }
    }

    /// Read an inode from the filesystem
    pub fn read_inode(&self, inode_num: u32) -> Result<Ext2Inode, &'static str> {
        let mut inode = Ext2Inode::read_from(
            self.device.as_ref(),
            inode_num,
            &self.superblock,
            &self.block_groups,
        )
        .map_err(|error| match error {
            BlockError::OutOfMemory => "No memory for inode read",
            _ => "Failed to read inode",
        })?;
        if let Some(object) = self.live_inodes.get(inode_num) {
            object.overlay_times(&mut inode);
        }
        Ok(inode)
    }

    pub fn flush_inode_times(&mut self, inode_num: u32) -> Result<(), &'static str> {
        let Some(object) = self.live_inodes.get(inode_num) else {
            return Ok(());
        };
        let atime = object.atime_pending.swap(0, Ordering::AcqRel);
        let mtime = object.mtime_pending.swap(0, Ordering::AcqRel);
        let ctime = object.ctime_pending.swap(0, Ordering::AcqRel);
        if atime == 0 && mtime == 0 && ctime == 0 {
            return Ok(());
        }
        let result = (|| {
            let mut inode = Ext2Inode::read_from(
                self.device.as_ref(),
                inode_num,
                &self.superblock,
                &self.block_groups,
            )
            .map_err(block_group::device_error("Failed to read inode"))?;
            fifo_times::apply(&mut inode, atime, mtime, ctime);
            self.write_inode_disk(inode_num, &inode)
        })();
        if result.is_err() {
            let _ = object.atime_pending.compare_exchange(
                0,
                atime,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            let _ = object.mtime_pending.compare_exchange(
                0,
                mtime,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            let _ = object.ctime_pending.compare_exchange(
                0,
                ctime,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        result
    }

    /// Read file content from an inode
    fn read_file_content(&self, inode: &Ext2Inode) -> Result<Vec<u8>, &'static str> {
        read_file(self.device.as_ref(), inode, &self.superblock)
            .map_err(block_group::device_error("Failed to read file content"))
    }

    /// External readers, including exec, use the resident inode cache while
    /// holding the same mount guard that protects the disk read.
    pub fn read_file_range_coherent(
        &self,
        ino: u32,
        inode: &Ext2Inode,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, &'static str> {
        let mut bytes = self.read_file_range(inode, offset, length)?;
        if let Some(object) = self.live_inodes.get(ino) {
            object.map.overlay(offset, &mut bytes)?;
        }
        Ok(bytes)
    }

    pub fn read_file_content_coherent(
        &self,
        ino: u32,
        inode: &Ext2Inode,
    ) -> Result<Vec<u8>, &'static str> {
        let mut bytes = self.read_file_content(inode)?;
        if let Some(object) = self.live_inodes.get(ino) {
            object.map.overlay(0, &mut bytes)?;
        }
        Ok(bytes)
    }

    /// `read_file_content_coherent`, read 64 KiB at a time. Before each
    /// chunk it asks `stop`, and gives up with `Ok(None)` when the reader no
    /// longer wants the content. The whole file's buffer is reserved once, at
    /// its exact size: a heap that cannot hold it is ENOMEM, never a panic.
    /// Other failures are EIO.
    pub fn read_file_content_coherent_unless(
        &self,
        ino: u32,
        inode: &Ext2Inode,
        stop: impl Fn() -> bool,
    ) -> Result<Option<Vec<u8>>, i32> {
        use crate::syscall::errno::{EIO, ENOMEM};
        const CHUNK: u64 = 64 * 1024;
        let size = inode.size();
        // The whole-file read's bound: no file holds more than the filesystem.
        let capacity = unsafe {
            core::ptr::read_unaligned(core::ptr::addr_of!(self.superblock.s_blocks_count)) as u64
        }
        .saturating_mul(self.superblock.block_size() as u64);
        if size > capacity {
            return Err(EIO);
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size as usize).map_err(|_| ENOMEM)?;
        while (bytes.len() as u64) < size {
            if stop() {
                return Ok(None);
            }
            let offset = bytes.len() as u64;
            let chunk = self
                .read_file_range_coherent(ino, inode, offset, CHUNK.min(size - offset) as usize)
                .map_err(|error| errno::errno(error).0)?;
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    }

    /// Clear what an unprivileged writer's content change clears, before a
    /// shared writable mapping lets its stores reach the file with no further
    /// system call (K4).
    pub(crate) fn drop_content_privilege(&mut self, ino: u32) -> Result<(), &'static str> {
        self.ensure_writable()?;
        let mut inode = self.read_inode(ino)?;
        let kill = content_privilege(inode.i_mode) & inode.i_mode;
        if !inode.is_file() || kill == 0 {
            return Ok(());
        }
        inode.i_mode &= !kill;
        inode.update_timestamps(false, false, true);
        self.write_inode(ino, &inode)
    }

    /// Exec must retain the mount write guard from this check through the
    /// coherent image copy, excluding new bindings and filesystem mutations.
    /// Existing shared bindings can write or gain write protection without it;
    /// their authority, not just their dirty pages, suppresses set-ID identity.
    pub fn exec_attrs(&mut self, ino: u32, inode: &Ext2Inode) -> crate::fs::attrs::InodeAttrs {
        let mut attrs = self.attrs_of(ino, inode);
        if self.live_inodes.get(ino).is_some_and(|object| object.map.may_change_exec_image()) {
            attrs.mode &= !(content_privilege(inode.i_mode) as u32);
        }
        attrs
    }

    /// Write data to a file at the specified offset
    ///
    /// # Arguments
    /// * `inode_num` - The inode number of the file to write to
    /// * `offset` - Starting byte offset within the file
    /// * `data` - Data to write
    ///
    /// # Returns
    /// * `Ok(bytes_written)` - Number of bytes written
    /// * `Err(msg)` - Error message if write failed
    pub fn write_file_range(
        &mut self,
        inode_num: u32,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, &'static str> {
        self.write_file_range_as(inode_num, offset, data, false)
    }

    /// User content changes clear execution privilege bits for unprivileged writers.
    pub fn write_file_range_as(
        &mut self,
        inode_num: u32,
        offset: u64,
        data: &[u8],
        unprivileged: bool,
    ) -> Result<usize, &'static str> {
        self.ensure_writable()?;
        self.check_data_io(inode_num)?;
        // Private mappings: give bound holes cache frames and reserve poison
        // room before the disk changes; afterwards only apply what ext2
        // published, which allocates nothing.
        let mapped = self.live_inodes.get(inode_num);
        if let Some(object) = &mapped {
            object.map.prepare_write(offset, data.len())?;
        }
        let result = self.write_file_range_disk(inode_num, offset, data, unprivileged, false);
        if let Some(object) = mapped {
            object.map.transition(object.size.load(Ordering::Acquire));
            match result {
                Ok(written) => object.map.commit_write(offset, data[..written].into()),
                Err(_) => object.map.invalidate(offset, data.len() as u64),
            }
            object.map.repair(self, inode_num.into());
        }
        result
    }

    /// Write a modified inode back to disk
    ///
    /// # Arguments
    /// * `inode_num` - The inode number to write
    /// * `inode` - The modified inode data
    pub fn write_inode(&mut self, inode_num: u32, inode: &Ext2Inode) -> Result<(), &'static str> {
        self.write_inode_as(inode_num, inode, inode::Behind::Stays, None)
    }

    /// `write_inode` as `Ext2Inode::write_with`.
    pub(crate) fn write_inode_as(
        &mut self,
        inode_num: u32,
        inode: &Ext2Inode,
        behind: inode::Behind,
        held: Option<&mut Vec<u8>>,
    ) -> Result<(), &'static str> {
        self.ensure_writable()?;
        let write = || {
            inode
                .write_with(self.device.as_ref(), inode_num, &self.superblock, &self.block_groups, behind, held)
                .map_err(block_group::device_error("Failed to write inode"))
        };
        if let Some(object) = self.live_inodes.get(inode_num) {
            object.map.note_disk_write(self.write_epoch());
            fifo_times::write_metadata(&object.ctime_pending, write)
        } else {
            write()
        }
    }

    fn write_inode_disk(&self, inode_num: u32, inode: &Ext2Inode) -> Result<(), &'static str> {
        inode
            .write_to(
                self.device.as_ref(),
                inode_num,
                &self.superblock,
                &self.block_groups,
            )
            .map_err(block_group::device_error("Failed to write inode"))
    }

    /// Create a new file in the filesystem
    ///
    /// # Arguments
    /// * `parent_inode_num` - Inode number of the parent directory
    /// * `name` - Name of the new file
    /// * `mode` - File permission bits (0o644, 0o755, etc.)
    /// * `uid`, `gid` - Owner and group of the new file
    ///
    /// # Returns
    /// * `Ok(inode_num)` - The inode number of the newly created file
    /// * `Err(msg)` - Error message if creation failed
    pub fn create_file(
        &mut self,
        parent_inode_num: u32,
        name: impl AsRef<[u8]>,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<u32, &'static str> {
        let name = name.as_ref();
        self.ensure_writable()?;
        // Validate name
        if name.is_empty() || name.len() > 255 {
            return Err("Invalid filename length");
        }
        if name.contains(&b'/') || name == b"." || name == b".." {
            return Err("Invalid filename");
        }

        // Read the parent directory inode
        let mut parent_inode = self.read_inode(parent_inode_num)?;
        if !parent_inode.is_dir() {
            return Err("Parent is not a directory");
        }

        let mut records = self.records_for(&parent_inode, name)?.ok_or("File already exists")?;
        self.make_directory_room(parent_inode_num, &mut parent_inode, records.base, &mut records.data, name.len())?;

        let mut new_inode = Ext2Inode::new_regular_file(mode, uid as u16, gid as u16);
        new_inode.set_owner(uid, gid);
        let new_inode_num = self.create_entry(
            parent_inode_num,
            &parent_inode,
            &records,
            name,
            new_inode,
            None,
            |_, ino| Ok(ino),
        )?;

        log::debug!("ext2: created file '{:?}' with inode {}", name, new_inode_num);
        Ok(new_inode_num)
    }

    pub(crate) fn dirty_handles(&self) -> Result<Vec<live_inode::FileHandle>, &'static str> {
        self.live_inodes.dirty_handles()
    }

    /// Everything written so far is on the disk, and outlasts its power. What
    /// need not keep the guard meanwhile has its `barrier` wait without it.
    pub fn sync(&self) -> Result<(), &'static str> {
        self.barrier().wait()
    }

    /// The epoch of a write made now (`durability::Epochs`).
    pub(crate) fn write_epoch(&self) -> u64 { self.epochs.open() }

    pub(crate) fn is_durable(&self, epoch: u64) -> bool { self.epochs.has(epoch) }

    /// Publish the new size and queue suffix reclamation. The caller must
    /// complete the returned ShrinkTicket before reporting success.
    pub fn begin_resize_file_as(
        &mut self,
        inode_num: u32,
        length: u64,
        unprivileged: bool,
    ) -> Result<Option<ShrinkTicket>, &'static str> {
        self.ensure_writable()?;
        self.check_data_io(inode_num)?;
        let custody = crate::task::thread::KillCustody::try_enter()
            .expect("ext2 resize requires its write guard custody");
        let owner = alloc::sync::Arc::try_new(()).map_err(|_| "No memory for resize owner")?;
        let mapped = self.live_inodes.get(inode_num);
        let before = mapped
            .as_ref()
            .map(|object| object.size.load(Ordering::Acquire));
        if let (Some(object), Some(before)) = (&mapped, before) {
            object.map.prepare_resize(before, length)?;
        }
        let result = self.resize_file_disk(inode_num, length, unprivileged).map(|progress| {
            progress.map(|progress| self.queue_shrink(inode_num, progress, owner, custody))
        });
        if let (Some(object), Some(before)) = (mapped, before) {
            // A shrink publishes its EOF before it can fail, so the published
            // size is followed on failure too.
            object.map.transition(object.size.load(Ordering::Acquire));
            let boundary = before.min(length);
            if result.is_err() && boundary % 4096 != 0 {
                // The tail zeroing of the boundary block may not have landed.
                object.map.invalidate(boundary, 1);
            }
            object.map.repair(self, inode_num.into());
        }
        result
    }

    fn queue_shrink(
        &mut self,
        inode: u32,
        progress: reclaim::Reclaim,
        owner: alloc::sync::Arc<()>,
        custody: crate::task::thread::KillCustody,
    ) -> ShrinkTicket {
        let ticket = ShrinkTicket { inode, mount: self.mount_pin, owner, _custody: custody };
        self.shrink_reclaims.insert(inode, PendingShrink::new(progress, alloc::sync::Arc::downgrade(&ticket.owner)));
        ticket
    }

    /// After a preallocation of `inode` that failed: take back what no other
    /// one of that file can still need. The ticket is as `begin_resize_file_as`'s.
    pub fn begin_give_back(&mut self, inode: u32) -> Result<Option<ShrinkTicket>, &'static str> {
        self.ensure_writable()?;
        let custody = crate::task::thread::KillCustody::try_enter()
            .expect("ext2 resize requires its write guard custody");
        let owner = alloc::sync::Arc::try_new(()).map_err(|_| "No memory for resize owner")?;
        Ok(self.given_up(Some(inode))?.map(|(ino, progress)| self.queue_shrink(ino, progress, owner, custody)))
    }

    /// Relatime: update after modification/change or once a day. Reload under
    /// the filesystem write lock rather than overwriting a reader's stale inode.
    pub fn update_atime(&mut self, inode_num: u32) -> Result<(), &'static str> {
        if self.is_read_only() || self.stopped.is_set() { return Ok(()); }
        let mut inode = self.read_inode(inode_num)?;
        let now = crate::time::current_unix_time() as u32;
        if inode.needs_atime_update() {
            inode.i_atime = now;
            // Relatime changes no mapped bytes or addressing. It must not
            // invalidate a snapshot's existing data durability certificate.
            self.write_inode_disk(inode_num, &inode)?;
        }
        Ok(())
    }

    /// Unlink (delete) a file from the filesystem
    ///
    /// This removes the directory entry and decrements the inode's link count.
    /// A zero-link inode remains allocated while external handles exist;
    /// task-context finalization reclaims it after the last observer leaves.
    ///
    /// # Arguments
    /// * `path` - Absolute path to the file to unlink
    ///
    /// # Returns
    /// * `Ok(())` - File was successfully unlinked
    /// * `Err(msg)` - Error message
    pub fn unlink_file(&mut self, path: &str) -> Result<(), &'static str> {
        // Must start with "/"
        if !path.starts_with('/') {
            return Err("Path must be absolute");
        }

        // Split path into parent directory and filename
        let (parent_path, filename) = match path.rfind('/') {
            Some(0) => ("/", &path[1..]), // File in root directory
            Some(idx) => (&path[..idx], &path[idx + 1..]),
            None => return Err("Invalid path"),
        };

        // Filename cannot be empty or contain special names
        if filename.is_empty() || filename == "." || filename == ".." {
            return Err("Invalid filename");
        }

        // Resolve parent directory
        let parent_inode_num = self.resolve_path(parent_path)?;
        self.unlink_in_dir(parent_inode_num, filename)
    }

    /// Create a new directory in the filesystem
    ///
    /// Creates a new directory with the specified name in the parent directory.
    /// The new directory will have "." and ".." entries initialized.
    ///
    /// # Arguments
    /// * `path` - Absolute path for the new directory
    /// * `mode` - Directory permission bits (e.g., 0o755)
    ///
    /// # Returns
    /// * `Ok(inode_num)` - The inode number of the newly created directory
    /// * `Err(msg)` - Error message if creation failed
    #[cfg(feature = "ext2_lock_race")]
    pub fn create_directory(&mut self, path: &str, mode: u16) -> Result<u32, &'static str> {
        self.create_directory_owned(path, mode, 0, 0)
    }

    pub fn create_directory_owned(
        &mut self,
        path: &str,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<u32, &'static str> {
        // Must be an absolute path
        if !path.starts_with('/') {
            return Err("Path must be absolute");
        }

        // Split path into parent directory and new directory name
        let (parent_path, dirname) = match path.rfind('/') {
            Some(0) => ("/", &path[1..]), // Directory in root
            Some(idx) => (&path[..idx], &path[idx + 1..]),
            None => return Err("Invalid path"),
        };

        // Validate name
        if dirname.is_empty() || dirname.len() > 255 {
            return Err("Invalid directory name length");
        }
        if dirname.contains('/') || dirname == "." || dirname == ".." {
            return Err("Invalid directory name");
        }

        // Resolve parent directory
        let parent_inode_num = self.resolve_path(parent_path)?;
        self.create_directory_in(parent_inode_num, dirname, mode, uid, gid)
    }

    /// Remove an empty directory from the filesystem
    ///
    /// This removes the directory if it is empty (contains only "." and "..").
    /// The entry is removed from the parent, the parent loses the link the
    /// directory's ".." gave it, and the directory, left with no link, is
    /// handed to the ext2 finalizer, which frees its blocks and its inode once
    /// and posts them to the group and superblock counts. Every write is
    /// planned, and everything allocated, before the disk changes; a failed
    /// write is undone as rename undoes one.
    ///
    /// # Arguments
    /// * `path` - Absolute path to the directory to remove
    ///
    /// # Returns
    /// * `Ok(())` - Directory was successfully removed
    /// * `Err(msg)` - Error message
    ///
    /// # Errors
    /// * "Path must be absolute" - Path doesn't start with "/"
    /// * "Cannot remove root directory" - Tried to remove "/"
    /// * "Not a directory" - Path refers to a non-directory
    /// * "Directory not empty" - Directory contains entries other than "." and ".."
    /// * "Path component not found" - Part of the path doesn't exist
    pub fn remove_directory(&mut self, path: &str) -> Result<(), &'static str> {
        // Must start with "/"
        if !path.starts_with('/') {
            return Err("Path must be absolute");
        }

        // Cannot remove root directory
        if path == "/" {
            return Err("Cannot remove root directory");
        }

        // Split path into parent directory and directory name
        let (parent_path, dir_name) = match path.rfind('/') {
            Some(0) => ("/", &path[1..]), // Directory in root
            Some(idx) => (&path[..idx], &path[idx + 1..]),
            None => return Err("Invalid path"),
        };

        // Directory name cannot be empty or special
        if dir_name.is_empty() || dir_name == "." || dir_name == ".." {
            return Err("Invalid directory name");
        }

        let parent_inode_num = self.resolve_path(parent_path)?;
        self.remove_directory_in(parent_inode_num, dir_name)
    }

    /// Create a hard link to an existing file
    ///
    /// Creates a new directory entry pointing to an existing inode,
    /// incrementing the inode's link count.
    ///
    /// # Arguments
    /// * `oldpath` - Absolute path to the existing file
    /// * `newpath` - Absolute path for the new link
    ///
    /// # Returns
    /// * `Ok(())` - Hard link was created successfully
    /// * `Err(msg)` - Error message
    ///
    /// # Errors
    /// * Path not absolute
    /// * Source file not found
    /// * Source is a directory (hard links to directories not allowed)
    /// * Destination already exists
    /// * Destination parent directory not found
    /// * No space in destination directory
    pub fn create_hard_link(&mut self, oldpath: &str, newpath: &str) -> Result<(), &'static str> {
        // Both paths must be absolute
        if !oldpath.starts_with('/') || !newpath.starts_with('/') {
            return Err("Paths must be absolute");
        }

        // Resolve the source path to get the inode. As on Linux, a final
        // symlink is linked itself.
        let source_inode_num = self.resolve_path_no_follow(oldpath)?;
        let (parent, name) = match newpath.rfind('/') {
            Some(0) => ("/", &newpath[1..]),
            Some(index) => (&newpath[..index], &newpath[index + 1..]),
            None => return Err("Invalid newpath"),
        };
        let parent = self.resolve_path(parent)?;
        self.link_in_dir(source_inode_num, parent, name)
    }

    /// Create a symbolic link
    ///
    /// Creates a new symbolic link at `linkpath` pointing to `target`.
    /// For short targets (<= 60 bytes), the target is stored inline in the inode
    /// (fast symlink). For longer targets, a data block is allocated.
    ///
    /// # Arguments
    /// * `target` - The target path the symlink points to
    /// * `linkpath` - Absolute path where the symlink will be created
    ///
    /// # Returns
    /// * `Ok(())` - Symlink was created successfully
    /// * `Err(msg)` - Error message
    pub fn create_symlink(&mut self, target: &str, linkpath: &str) -> Result<(), &'static str> {
        self.create_symlink_as(target, linkpath, 0, 0)
    }

    pub fn create_symlink_as(
        &mut self,
        target: &str,
        linkpath: &str,
        uid: u32,
        gid: u32,
    ) -> Result<(), &'static str> {
        // linkpath must be absolute
        if !linkpath.starts_with('/') {
            return Err("Path must be absolute");
        }

        // Split linkpath into parent directory and link name
        let (parent_path, link_name) = match linkpath.rfind('/') {
            Some(0) => ("/", &linkpath[1..]), // Link in root directory
            Some(idx) => (&linkpath[..idx], &linkpath[idx + 1..]),
            None => return Err("Invalid path"),
        };

        // Validate the link name
        if link_name.is_empty() || link_name.len() > 255 {
            return Err("Invalid filename length");
        }
        if link_name.contains('/') || link_name == "." || link_name == ".." {
            return Err("Invalid filename");
        }

        // Verify target is not empty
        if target.is_empty() {
            return Err("Symlink target cannot be empty");
        }
        // A target and its NUL must fit the one block a symlink holds (Linux
        // ext2 refuses a longer one the same way).
        if target.len() >= self.superblock.block_size() {
            return Err("Symlink target too long");
        }

        // Resolve parent directory
        let parent_inode_num = self.resolve_path(parent_path)?;
        self.create_symlink_in(target, parent_inode_num, link_name, uid, gid)
    }
}

// =============================================================================
// #728 — ext2 lock-discipline observability
// =============================================================================
//
// `ROOT_EXT2`/`HOME_EXT2` are `spin::RwLock`s whose contended acquisition
// busy-spins with no `try_*`-then-park fallback (spin 0.9.8's default relax
// strategy is a hardware pause, never an OS yield or park). The mechanism
// that makes a contended spin un-interruptible differs by arch, and both
// halves matter:
//   - On aarch64, every syscall dispatch that can contend these locks runs
//     with `context_count() > 0`, which is the same counter the timer
//     interrupt's own preemption decision gates on
//     (`can_schedule() == (context_count() == 0)`) — IRQs are normally
//     *unmasked* in an aarch64 syscall, so the timer still fires, it just
//     declines to switch away from the spinner.
//   - On x86, the syscall entry path (`syscall/entry.asm:29`, `cli`, no
//     `sti` before `rust_syscall_handler`) runs the entire syscall with
//     RFLAGS.IF = 0, so the timer interrupt cannot fire *at all* — a
//     stronger, more direct cause than the context_count mechanism (which
//     is also true on x86, but not the reason the spin cannot be preempted).
// Either way: the moment a contended acquisition's own holder is genuinely
// parked for block-device I/O completion (see
// `Completion::wait_timeout_uninterruptible`, `task/completion.rs`) while
// still holding the guard, a spinning contender is, for the duration of its
// spin, structurally exempt from the mechanism that would otherwise let the
// timer ISR preempt it and let the actual holder's completion get
// dispatched. See #728 for the full analysis.
//
// `ext2_spin_wait`/`ext2_spin_wait_write` below make that spin *observable*
// without changing its behavior: they still busy-spin forever with no yield
// and no park when contended — the same defect, just no longer silent. A
// spin that crosses `EXT2_SPIN_STALL_THRESHOLD_NS` prints one
// `EXT2_LOCK_SPIN_STALL` line (once per stall episode) and increments
// `EXT2_LOCK_SPIN_STALLS`, so a gate script can detect the livelock without
// a userspace watchdog — during the pathological case in question nothing
// userspace can run at all, so the spinner has to be its own observer (see
// `kernel::fs::ext2::lock_race` for the in-kernel repro leg that exercises
// this).
// claim-lint:ok: #728 original lock contention diagnosis and oracle.

/// Wall-clock threshold (monotonic ns) past which a contended ext2 lock
/// acquisition is reported as stalled. Ordinary contention resolves in well
/// under a millisecond (either the fast `try_*` path succeeds immediately,
/// or a genuine holder releases quickly); a spin still running half a second
/// later is not "briefly contended," it is the #728 livelock shape.
const EXT2_SPIN_STALL_THRESHOLD_NS: u64 = 500_000_000;

/// Check the clock every 65536 spin iterations rather than every iteration,
/// so the observability itself never becomes the bottleneck it's measuring.
const EXT2_SPIN_POLL_MASK: u32 = 0xFFFF;

/// Running count of observed acquisition stalls (test/gate use). Read via
/// `ext2_lock_spin_stalls()`.
static EXT2_LOCK_SPIN_STALLS: AtomicU64 = AtomicU64::new(0);

/// Read the running count of #728 spin-stall episodes observed since boot.
///
/// Used by the `ext2_lock_race` repro leg and its gate script: on unfixed
/// (spin-only) lock code this reliably increments under a forced read/write
/// collision; on fixed code the same collision resolves by parking instead,
/// so the counter should stay flat.
pub fn ext2_lock_spin_stalls() -> u64 {
    EXT2_LOCK_SPIN_STALLS.load(Ordering::Relaxed)
}

#[inline]
fn ext2_now_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs as u64 * 1_000_000_000 + nanos as u64
}

/// Per-acquisition-attempt stall tracker shared by the read and write spin
/// loops below. Reports at most once per loop (`ext2_spin_wait`/
/// `ext2_spin_wait_write` each construct a fresh tracker per call).
struct Ext2SpinStallTracker {
    start_ns: u64,
    iterations: u32,
    reported: bool,
}

impl Ext2SpinStallTracker {
    fn new() -> Self {
        Self {
            start_ns: ext2_now_ns(),
            iterations: 0,
            reported: false,
        }
    }

    /// Call once per spin iteration. No-op after the first report, and cheap
    /// (no clock read) on all but 1-in-65536 iterations.
    fn tick(&mut self, lock_name: &str) {
        if self.reported {
            return;
        }
        self.iterations = self.iterations.wrapping_add(1);
        if self.iterations & EXT2_SPIN_POLL_MASK != 0 {
            return;
        }
        let elapsed = ext2_now_ns().saturating_sub(self.start_ns);
        if elapsed > EXT2_SPIN_STALL_THRESHOLD_NS {
            self.reported = true;
            EXT2_LOCK_SPIN_STALLS.fetch_add(1, Ordering::Relaxed);
            crate::serial_println!(
                "EXT2_LOCK_SPIN_STALL lock={} elapsed_ns={}",
                lock_name,
                elapsed
            );
        }
    }
}

/// Busy-spin until `try_acquire` succeeds. Behaviorally identical to calling
/// `spin::RwLock`'s own blocking `.read()` — no yield, no park — except that
/// a spin exceeding `EXT2_SPIN_STALL_THRESHOLD_NS` is reported once so the
/// condition is gate-visible. This is the fallback path both before and
/// after the #728 fix: pre-fix it is the *only* path (this function's
/// behavior on unfixed code, unchanged from the plain spin), post-fix it is
/// reached only when parking is unsafe (`ext2_lock_can_sleep()` false) or
/// the scheduler refuses to publish the wait. A pending SIGKILL ends the spin
/// as it ends a park: nothing is owned yet, so the syscall can unwind.
fn ext2_spin_wait<T>(
    interruptible: bool,
    lock_name: &str,
    mut try_acquire: impl FnMut() -> Option<T>,
) -> Result<T, &'static str> {
    let mut tracker = Ext2SpinStallTracker::new();
    loop {
        if let Some(v) = try_acquire() {
            return Ok(v);
        }
        if interruptible && crate::task::thread::current_kill_pending() {
            return Err(EXT2_ACQUIRE_KILLED);
        }
        tracker.tick(lock_name);
        core::hint::spin_loop();
    }
}

/// Busy-spin to acquire the write (upgraded) guard: first the upgradeable
/// slot, then the upgrade itself. Two phases because `spin::RwLock` only
/// allows one upgradeable-read guard at a time, and `try_upgrade()` returns
/// the guard back on failure (`Err(Self)`) rather than losing the slot.
/// Same behavioral contract as `ext2_spin_wait`: unchanged spin, now observed.
fn ext2_spin_wait_write(
    lock: &'static RwLock<Option<Ext2Fs>>,
    waiters: &'static crate::task::waitqueue::WaitQueue,
    lock_name: &str,
) -> Result<spin::RwLockWriteGuard<'static, Option<Ext2Fs>>, &'static str> {
    let upgradeable = ext2_spin_wait(true, lock_name, || lock.try_upgradeable_read())?;
    ext2_spin_wait_upgrade(true, upgradeable, waiters, lock_name)
}

/// Phase 2 of the write spin: busy-spin `try_upgrade()` starting from an
/// already-held upgradeable guard, until every existing reader has drained.
/// Factored out so the park path (`ext2_acquire_write`, below) can fall back
/// to spinning on an upgrade it already holds the slot for, without
/// releasing and re-racing for the upgradeable slot itself. A pending SIGKILL
/// gives the slot back and wakes the contenders it was holding off.
fn ext2_spin_wait_upgrade(
    interruptible: bool,
    mut upgradeable: spin::RwLockUpgradableGuard<'static, Option<Ext2Fs>>,
    waiters: &'static crate::task::waitqueue::WaitQueue,
    lock_name: &str,
) -> Result<spin::RwLockWriteGuard<'static, Option<Ext2Fs>>, &'static str> {
    let mut tracker = Ext2SpinStallTracker::new();
    loop {
        match upgradeable.try_upgrade() {
            Ok(write_guard) => return Ok(write_guard),
            Err(back) => upgradeable = back,
        }
        if interruptible && crate::task::thread::current_kill_pending() {
            drop(upgradeable);
            waiters.notify_all();
            return Err(EXT2_ACQUIRE_KILLED);
        }
        tracker.tick(lock_name);
        core::hint::spin_loop();
    }
}

// =============================================================================
// #728 — park instead of spin when it is safe to
// =============================================================================
//
// A contended acquisition parks on a per-lock WaitQueue instead of
// spinning whenever `ext2_lock_can_sleep()` is true — mirroring the
// established parking-on-contention precedent in this kernel
// (`drivers/virtio/block.rs`'s `BlockRequestGate`) and the syscall sleep
// path's own can-sleep check (`task/completion.rs`'s
// `syscall_sleep_path_available`), tightened to an exact `context_count()` of
// 1 so `schedule_current_wait()`'s unconditional enable-then-disable pairing
// (`task/waitqueue.rs`) can neither underflow nor leave preemption wedged on
// return. When it is not safe — no current thread, interrupt context,
// interrupts masked, more than one nested preempt-disable, or (aarch64) the
// timer not yet initialized — the accessor falls back to exactly the same
// spin `ext2_spin_wait`/`ext2_spin_wait_write` performed before this commit,
// which is always correct, just not livelock-proof. This is why the
// observer commit came first: the fallback spin path is unchanged code, and
// the same instrument measures both the pre-fix state (spin, always) and
// this fix's fallback edges (spin, sometimes).
//
// Each park is a timed wait of `EXT2_LOCK_PARK_TIMEOUT_NS`, using
// `begin_wait_if`'s enqueue-under-the-waitqueue-lock recheck (never
// the untimed `begin_wait`), so a missed wake degrades to a bounded
// retry rather than a permanent hang, matching this kernel's own lost-wake
// history (#584, #586, #589). A contender that may park keeps parking until
// it acquires the lock, rather than falling back to the spin after a fixed
// number of rounds. The spin holds the
// CPU with preemption disabled, and the holder it waits for can be asleep on
// block I/O with its guard held (the residual below), so a spin can only
// help a holder that is already on another CPU. Once one contender per CPU
// spins, the holder can never run again: under milestone 6's concurrent
// filesystem tests, readers woken ahead of an upgrade-waiting writer used up a
// fixed 32-round budget within seconds, and all four CPUs ended in the spin.
//
// Guards returned by the four accessors below are wrapped in
// `Ext2ReadGuard`/`Ext2WriteGuard`, which `Deref`/`DerefMut` transparently to
// `Option<Ext2Fs>` (every call site already only ever calls `.as_ref()`/
// `.as_mut()` on the guard, so no call site changes). Their `Drop` releases
// the inner `spin::RwLock` guard *first* and only then calls
// `notify_all()` — never holding ext2 state across the wake — so the lock order
// this file participates in is exactly `EXT2_STATE -> WAITQUEUE ->
// SCHEDULER`, matching `WaitQueue::notify_one`'s own
// `WAITQUEUE -> SCHEDULER` order (`task/waitqueue.rs`,
// `task/scheduler.rs`'s `with_scheduler`).
//
// Residual, disclosed rather than silently left: this fix closes the
// *contention* half of #728 (a contender no longer denies the CPU the actual
// holder's completion needs) but does not remove "ext2 guard held across a
// park" itself — `Completion::wait_timeout()`'s own documented precondition
// ("no locks are held") is still violated at every read/write-family call
// site enumerated in the #728 fix PR. Removing that pattern entirely
// (drop the guard before the block-device wait, re-validate on reacquire) is
// Option A in the #728 analysis, deliberately deferred to a follow-on: it
// touches the filesystem's core read/write/mutate paths and needs a real
// revalidation story for the in-memory allocator state
// (`Ext2Fs::block_groups`/`superblock`), which is real filesystem-correctness
// work, not a locking-primitive change.

/// Per-round park timeout. Bounded per C6 of the #728 pre-check: a missed
/// wake degrades to a retry at this granularity rather than a permanent
/// hang.
const EXT2_LOCK_PARK_TIMEOUT_NS: u64 = 200_000_000;

/// Running count of acquisition attempts that actually parked (queued on a
/// `WaitQueue` and called `schedule_current_wait()`), as opposed to
/// resolving on the fast `try_*` path or falling back to the spin. Read via
/// `ext2_lock_parks()`.
///
/// Exists so a green race-leg run can prove the park path was *entered*,
/// not merely that no stall was observed — the absence of a stall is also
/// what a contender that parked and then never woke up looks like before
/// its round timeout elapses, so "no stall" alone does not distinguish
/// "the fix worked" from "the fix parked and got lucky on the timeout."
/// (B4 of the #728 review.)
///
/// This is a single global counter, not per-caller: a race-leg run reads it
/// as a *delta* across its own window (see `ext2_lock_race.rs`'s
/// `run_one()`), which proves "some ext2 acquisition parked somewhere
/// during this window," not "this specific race's own contenders parked."
/// On the race-leg's dedicated boot profile nothing else touches ext2
/// concurrently, so a nonzero delta is strong corroboration in practice —
/// but it is corroboration, not per-thread proof (review round-2 finding
/// M5). Making it per-race (e.g. recording the contenders' own tids)
/// remains a real improvement, not done here.
static EXT2_LOCK_PARKS: AtomicU64 = AtomicU64::new(0);

/// Read the running count of successful park entries since boot. See
/// `EXT2_LOCK_PARKS`.
pub fn ext2_lock_parks() -> u64 {
    EXT2_LOCK_PARKS.load(Ordering::Relaxed)
}

/// #748: set once the very first successful ext2 lock park has been
/// observed since boot. Companion to `EXT2_LOCK_PARKS` above, not a
/// replacement for it — this exists purely so a gate script (or a human
/// tailing the serial log) can grep for the `EXT2_LOCK_PARK_FIRST` line
/// `ext2_record_park()` prints below and stop watching the instant it
/// appears, instead of waiting for `ext2_lock_race`'s own leg to fully
/// resolve and join. On x86 under #748's pathological in-leg pace that join
/// can take on the order of hours, even though the underlying park event
/// this line reports is expected (by the leg's own construction: a 100ms
/// head start against a 3s hold) to happen within the leg's first second of
/// real progress.
static EXT2_LOCK_PARK_FIRST_LOGGED: AtomicBool = AtomicBool::new(false);

/// Record one successful park entry (`EXT2_LOCK_PARKS`), and — the first
/// time only, across the whole kernel's boot — print a marker line proving
/// the park path was actually entered at least once. Called from both
/// `ext2_acquire` and `ext2_acquire_write`'s `Queued` arms instead of a raw
/// `EXT2_LOCK_PARKS.fetch_add` (`tests/ext2_lock_structure.rs` pins that
/// routing) so the marker can never be silently reintroduced-missing on one
/// path while present on the other.
/// #748 (`ext2_lock_race` test leg only): re-arm `EXT2_LOCK_PARK_FIRST_LOGGED`
/// so the *next* park anywhere in the kernel prints again, scoping the
/// marker to a specific window instead of "the whole boot's first-ever
/// park" — see `ext2_lock_race.rs`'s `run_one()`, which calls this
/// immediately before spawning each race attempt's holder/contender
/// kthreads. This exists as defense-in-depth against a *hypothetical*
/// pre-leg park: `ext2_lock_race`'s `boot_tests` profile runs a battery of
/// other tests before this leg's own call site, and if any of them ever
/// contends the ext2 lock incidentally, it would otherwise consume the
/// one-shot marker before the leg's own holder/contender ever run, leaving
/// the leg's own construction — the actual #728 repro shape this oracle
/// exists to prove — with no independent signal of its own. (No such
/// pre-leg park has actually been observed on x86 to date: reading
/// `kernel/src/main.rs`, the tombstone-join gate that was once suspected of
/// producing one is the literal last call in the `boot_tests` battery,
/// immediately preceding this leg's own entry point — adjacent, not
/// "earlier in the same boot" as a prior draft of this comment claimed.
/// Kept for the next test the battery grows, or a reordering, since the
/// re-arm is unconditionally correct and costs one atomic store per race
/// attempt.)
/// Test-only in practice (the only caller is behind the `ext2_lock_race`
/// feature) but left ordinarily compiled, matching `ext2_lock_parks()`'s
/// own always-available pattern.
pub fn ext2_reset_lock_park_first_marker() {
    EXT2_LOCK_PARK_FIRST_LOGGED.store(false, Ordering::Relaxed);
}

#[inline]
fn ext2_record_park(lock_name: &str) {
    let parks = EXT2_LOCK_PARKS.fetch_add(1, Ordering::Relaxed) + 1;
    if EXT2_LOCK_PARK_FIRST_LOGGED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        crate::serial_println!("EXT2_LOCK_PARK_FIRST lock={} parks={}", lock_name, parks);
    }
}

/// Returns true when it is safe for a contended ext2 lock acquisition to
/// park instead of spin. See the module docs above for the full rationale;
/// this mirrors `block_request_gate_can_sleep()`
/// (`drivers/virtio/block.rs`) and `syscall_sleep_path_available()`
/// (`task/completion.rs`) — including the arch split those two precedents
/// already use: aarch64 gates on `interrupts_enabled()` (see below), x86
/// does not.
///
/// # Why x86 does *not* check `interrupts_enabled()`
///
/// Every x86 syscall enters through `INT 0x80` on an interrupt gate with an
/// explicit `cli` (`syscall/entry.asm:29`) and there is no `sti` anywhere on
/// the path down into this file — RFLAGS.IF is unconditionally 0 for the
/// entire duration of every x86 syscall, including the ~44 fs/syscall sites
/// that call the four accessors below. An `interrupts_enabled()` conjunct
/// here would make this predicate false at every one of them, permanently,
/// which reduces the fix to a no-op on the arch #728 was reported on. IF=0
/// is not a no-park condition on x86 the way DAIR.I-masked is on aarch64
/// (C3): the x86 park primitive `schedule_current_wait()` calls on every
/// loop iteration is `arch_halt_with_interrupts()` ==
/// `X86Cpu::halt_with_interrupts()` == `enable_and_hlt` — the atomic
/// `sti; hlt` sequence — so parking *from* IF=0 is exactly the normal,
/// expected entry state; the primitive itself is what turns interrupts back
/// on, at the halt, so the timer ISR can wake the thread. Every block-device
/// read already parks this same way, from this same IF=0 syscall state, via
/// `block_request_gate_can_sleep()` (x86: `context_count() > 0`, no IF
/// check) and `syscall_sleep_path_available()` (x86: `context_count() > 0`,
/// no IF check) — this predicate now matches both.
///
/// aarch64 syscalls are the opposite: `syscall_entry.S` unmasks DAIF before
/// `rust_syscall_handler` runs, so IRQs are normally *unmasked* in an
/// aarch64 syscall, and a caller that masks them anyway (C3) needs exactly
/// this check to stay a hard no-park. That is why the check is aarch64-only rather than deleted
/// outright: on aarch64 it is load-bearing; on x86 it is never anything but
/// unconditionally false, so keeping it there defeats the fix.
///
/// # x86's liveness dependency: why this predicate requires `== 1`, not `> 0`
///
/// (Review round-2 finding M2.) A parked x86 thread is `BlockedOnIO`
/// (`schedule_current_wait()`, `task/waitqueue.rs`), and
/// `per_cpu::can_schedule()` (`kernel/src/per_cpu.rs:1051`) deliberately
/// does **not** include `BlockedOnIO` in the small set of thread states
/// that bypass its `current_preempt == 0` guard — only `Blocked`,
/// `BlockedOnSignal`, `BlockedOnChildExit`, `BlockedOnTimer`, and
/// `Terminated` do (see that function's own long-form comment, and #666/
/// #508, the tracked gap this leaves for the general case). So the timer
/// ISR's `check_need_resched_and_switch` can only take a parked x86 ext2
/// thread off the CPU through `can_schedule()`'s
/// `(current_preempt == 0 && need_resched_set)` clause — the
/// exception-cleanup and returning-to-userspace/idle clauses do not apply
/// to a thread halted mid-syscall. That clause needs `context_count() == 0`
/// exactly, and the only reason it ever reaches 0 here is that
/// `schedule_current_wait()` calls `preemption_release()` before its halt loop,
/// unwinding the *one* level of nesting this predicate insists on via its
/// own `== 1` (not `>= 1` or `> 0`) check below. Weakening this check to
/// `> 0` (admitting a caller with, say, two nested `preemption_hold()`
/// guards) would still enter the park loop, but `preemption_release()`'s single
/// decrement would leave `context_count() == 1` on return — a park that can
/// never be scheduled away by the only clause that can reach it, silently
/// turning every round into a full `EXT2_LOCK_PARK_TIMEOUT_NS` timeout.
/// Pinned in the structural ratchet (`tests/ext2_lock_structure.rs`).
#[inline]
fn ext2_lock_can_sleep() -> bool {
    // The park contract decides (`task::park::context`, E2.2): a context that
    // may park and holds a braked baseline, so the one level the park's sleep
    // releases is the syscall brake or a `park::Braked` worker's (ext2
    // writeback). That keeps the conditions this gate tested before E2.2: no
    // interrupt context, the ARM64 timer running, IRQs unmasked unless the
    // baseline masks them (x86 syscalls do, so the x86 arm needs no IF
    // check), and exactly the baseline held.
    crate::task::park::sleepable_braked()
}

fn ext2_schedule_current_wait() {
    crate::task::waitqueue::schedule_current_wait();
}

/// Try the fast (uncontended) path, then park until acquired when it's safe
/// to, otherwise fall back to the unchanged spin. A pending SIGKILL ends
/// acquisition before any mount state is owned, so the syscall can unwind.
/// Shared by the read and
/// write acquisition paths below via the closures they pass.
/// `lock_name` is used only for the `ext2_record_park()` marker below (the
/// same name each caller already passes to its own `ext2_spin_wait*` spin
/// fallback). `counted` says that a failed try counts a reader for a moment.
fn ext2_acquire<T>(
    interruptible: bool,
    waiters: &'static crate::task::waitqueue::WaitQueue,
    lock_name: &str,
    counted: bool,
    mut try_acquire: impl FnMut() -> Option<T>,
    spin_fallback: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    if interruptible && crate::task::thread::current_kill_pending() { return Err(EXT2_ACQUIRE_KILLED); }
    if let Some(v) = try_acquire() {
        return Ok(v);
    }

    if ext2_lock_can_sleep() {
        // A reader that does not get in has still been counted for a moment.
        // An upgrader that saw the count parks for a reader that never held
        // the lock, so no guard's drop wakes it: this does. Every later try
        // runs under the queue's lock, where no upgrader can see its count.
        if counted {
            waiters.notify_all();
        }
        loop {
            if interruptible && crate::task::thread::current_kill_pending() { return Err(EXT2_ACQUIRE_KILLED); }

            let deadline = ext2_now_ns() + EXT2_LOCK_PARK_TIMEOUT_NS;
            // The recheck closure runs under the waitqueue lock, atomically
            // with publishing our BlockedOnIO state: a release that lands
            // between our failed `try_acquire()` above and this enqueue is
            // not lost, because either the closure now takes the lock
            // (Mismatch) or it still observes it held, in which case we are
            // safely enqueued before the holder can possibly release again.
            let mut got = None;
            let outcome = waiters.begin_wait_if(
                crate::task::thread::ThreadState::BlockedOnIO,
                Some(deadline),
                || {
                    got = try_acquire();
                    got.is_none()
                },
            );
            if let Some(v) = got {
                return Ok(v);
            }

            match outcome {
                crate::task::waitqueue::PrepareOutcome::Mismatch => continue,
                crate::task::waitqueue::PrepareOutcome::PublishFailed
                | crate::task::waitqueue::PrepareOutcome::OutOfMemory => break,
                crate::task::waitqueue::PrepareOutcome::Queued => {
                    ext2_record_park(lock_name);
                    ext2_schedule_current_wait();
                    waiters.leave();
                }
            }
        }
    }

    spin_fallback()
}

pub(crate) const EXT2_ACQUIRE_KILLED: &str = "ext2 acquisition interrupted by SIGKILL";

/// How long a thread a kill has claimed parks between checks of its claim.
const EXT2_KILL_CLAIM_RECHECK_NS: u64 = 1_000_000;

/// Open the calling thread's kill custody before it acquires an ext2 mount
/// lock (#1025). A thread a kill has already claimed must not acquire the
/// lock at all: its termination discards its kernel continuation, guard
/// included, and the lock would stay held. On SMP the claim can land while
/// the thread runs on another CPU, so it waits here, parked on the mount's
/// queue, until either the termination takes it off the CPU for good or the
/// claim is withdrawn because the kill was deferred.
fn ext2_kill_custody(
    waiters: &'static crate::task::waitqueue::WaitQueue,
) -> crate::task::thread::KillCustody {
    loop {
        if let Some(custody) = crate::task::thread::KillCustody::try_enter() {
            return custody;
        }
        if !ext2_lock_can_sleep() {
            core::hint::spin_loop();
            continue;
        }
        let outcome = waiters.begin_wait_if(
            crate::task::thread::ThreadState::BlockedOnIO,
            Some(ext2_now_ns() + EXT2_KILL_CLAIM_RECHECK_NS),
            || true,
        );
        if let crate::task::waitqueue::PrepareOutcome::Queued = outcome {
            ext2_schedule_current_wait();
            waiters.leave();
        }
    }
}

/// Write-acquisition variant of `ext2_acquire`: acquires the upgradeable
/// slot via `ext2_acquire` (park-capable, generic), then parks waiting for
/// the upgrade itself while *continuing to hold* the upgradeable guard
/// across every retry round — never releasing and re-racing for the
/// upgradeable slot between rounds. This is what preserves the writer
/// fairness `root_fs_write()`'s doc comment promises (the UPGRADED bit keeps
/// blocking new readers for the whole wait, not just between our park
/// rounds) — C8 of the #728 pre-check.
fn ext2_acquire_write(
    interruptible: bool,
    lock: &'static RwLock<Option<Ext2Fs>>,
    waiters: &'static crate::task::waitqueue::WaitQueue,
    lock_name: &str,
) -> Result<spin::RwLockWriteGuard<'static, Option<Ext2Fs>>, &'static str> {
    let mut upgradeable = ext2_acquire(
        interruptible,
        waiters,
        lock_name,
        false,
        || lock.try_upgradeable_read(),
        || ext2_spin_wait(interruptible, lock_name, || lock.try_upgradeable_read()),
    )?;

    // Fast path: no readers in the way at all.
    upgradeable = match upgradeable.try_upgrade() {
        Ok(w) => return Ok(w),
        Err(back) => back,
    };

    if !ext2_lock_can_sleep() {
        return ext2_spin_wait_upgrade(interruptible, upgradeable, waiters, lock_name);
    }

    loop {
        if interruptible && crate::task::thread::current_kill_pending() {
            drop(upgradeable);
            waiters.notify_all();
            return Err(EXT2_ACQUIRE_KILLED);
        }
        // `slot` lets the `FnOnce` recheck closure below hand the
        // upgradeable guard back out (its own signature can only return
        // `bool`) via a captured-by-reference `Option`, so we never drop it
        // and re-race for the upgradeable position between rounds.
        let mut slot = Some(upgradeable);
        let mut upgraded: Option<spin::RwLockWriteGuard<'static, Option<Ext2Fs>>> = None;
        let deadline = ext2_now_ns() + EXT2_LOCK_PARK_TIMEOUT_NS;
        let outcome = waiters.begin_wait_if(
            crate::task::thread::ThreadState::BlockedOnIO,
            Some(deadline),
            || {
                let held = slot.take().expect("slot populated at recheck");
                match held.try_upgrade() {
                    Ok(w) => {
                        upgraded = Some(w);
                        false // Mismatch: got it, don't enqueue.
                    }
                    Err(back) => {
                        slot = Some(back);
                        true // readers still present: enqueue and block.
                    }
                }
            },
        );

        if let Some(w) = upgraded {
            return Ok(w);
        }
        upgradeable = slot
            .take()
            .expect("slot repopulated by cond on Mismatch/Queued");

        match outcome {
            crate::task::waitqueue::PrepareOutcome::Mismatch => continue,
            crate::task::waitqueue::PrepareOutcome::PublishFailed
            | crate::task::waitqueue::PrepareOutcome::OutOfMemory => {
                return ext2_spin_wait_upgrade(interruptible, upgradeable, waiters, lock_name);
            }
            crate::task::waitqueue::PrepareOutcome::Queued => {
                ext2_record_park(lock_name);
                ext2_schedule_current_wait();
                waiters.leave();
            }
        }
    }
}

/// Wraps a `spin::RwLockReadGuard` on `ROOT_EXT2`/`HOME_EXT2`. Transparent
/// `Deref` to `Option<Ext2Fs>` — every call site only ever calls `.as_ref()`
/// on the guard it gets back, so this needs no call-site changes. Releases
/// the inner guard before waking parked contenders (see module docs above).
pub struct Ext2ReadGuard {
    inner: Option<spin::RwLockReadGuard<'static, Option<Ext2Fs>>>,
    waiters: &'static crate::task::waitqueue::WaitQueue,
    /// Opened before the acquisition and closed after `Drop` releases the
    /// lock, so a SIGKILL never abandons a holder or a queued waiter (#1025).
    _custody: crate::task::thread::KillCustody,
}

impl core::ops::Deref for Ext2ReadGuard {
    type Target = Option<Ext2Fs>;
    fn deref(&self) -> &Option<Ext2Fs> {
        self.inner.as_ref().expect("Ext2ReadGuard used after drop")
    }
}

impl Drop for Ext2ReadGuard {
    fn drop(&mut self) {
        self.inner = None;
        // Readers and the upgrading writer share this queue. Its front may
        // be a reader that UPGRADED still excludes; waking only that entry
        // strands the eligible upgrader until the 200 ms retry deadline.
        // Recheck the shared queue after releasing the guard, including the
        // writer even when an ineligible reader was queued ahead of it.
        self.waiters.notify_all();
    }
}

/// Wraps a `spin::RwLockWriteGuard` on `ROOT_EXT2`/`HOME_EXT2`. Transparent
/// `Deref`/`DerefMut` to `Option<Ext2Fs>` — every call site only ever calls
/// `.as_mut()` on the guard it gets back, so this needs no call-site
/// changes. Releases the inner guard before waking parked contenders (see
/// module docs above).
pub struct Ext2WriteGuard {
    inner: Option<spin::RwLockWriteGuard<'static, Option<Ext2Fs>>>,
    slot: &'static MountSlot,
    /// Opened before the acquisition and closed after `Drop` releases the
    /// lock, so a SIGKILL never abandons a holder or a queued waiter (#1025).
    _custody: crate::task::thread::KillCustody,
}

impl Ext2WriteGuard {
    /// The device, when a step is to wait for room for what it holds back.
    fn full(&self) -> Option<alloc::sync::Arc<mount_device::MountDevice>> {
        self.as_ref().filter(|fs| !fs.device.has_room()).map(|fs| fs.device.clone())
    }

    /// Whether a long write is to let go of the guard between two of its pieces:
    /// there is no room for the next, or a reader waits.
    pub fn is_wanted(&self) -> bool {
        self.slot.readers.load(Ordering::Acquire) != 0 || self.full().is_some()
    }

    /// Go on with a long write to `file` once the readers that wait have had
    /// their turn, and there is room for more of it. Meanwhile others have the
    /// mount, and can read what of the write is there, but nobody else changes
    /// the file.
    pub fn give_way(self, file: &live_inode::FileHandle) -> Result<Self, &'static str> {
        let device = self.full();
        let slot = self.slot;
        let lease = mapped_io::Lease::take(file);
        drop(self);
        if let Some(device) = device {
            device.make_room().map_err(block_group::device_error("Failed to write file data"))?;
        }
        let guard = fs_write_raw(slot)?.wait_for_shrink_writer()?;
        drop(lease);
        Ok(guard)
    }

    /// Wait for this inode's detached transfer, without holding the namespace.
    pub fn wait_for_inode(mut self, ino: u32) -> Result<Self, &'static str> {
        let _wait_custody = crate::task::thread::KillCustody::try_enter()
            .expect("inode transfer wait retains guard custody");
        let slot = self.slot;
        let pin = self.as_ref().ok_or("Missing mount")?.mount_pin;
        loop {
            let fs = self.as_ref().ok_or("Missing mount")?;
            pin.verify(fs)?;
            let object = fs.live_inodes.get(ino);
            let Some(object) = object.filter(|o| o.data_io.load(Ordering::Acquire)) else { return Ok(self); };
            let waiters = &slot.waiters;
            drop(self);
            wait_for_data_io(waiters, &object);
            self = fs_write_raw(slot)?.wait_for_shrink_writer()?;
        }
    }

    /// O_CREAT|O_TRUNC may find a file created since its absent-name lookup.
    /// Recheck the entry after each lease wait, while retaining its parent pin.
    pub fn wait_for_entry_data(mut self, parent: &live_inode::FileHandle, name: &[u8]) -> Result<Self, &'static str> {
        loop {
            let fs = self.as_ref().ok_or("Missing mount")?;
            let parent = fs.read_inode(parent.verify(fs)?)?;
            let Some(ino) = fs.lookup_in_dir_bytes(&parent, name)? else { return Ok(self); };
            if fs.check_data_io(ino).is_ok() { return Ok(self); }
            self = self.wait_for_inode(ino)?;
        }
    }

    /// Finish this syscall's suffix, keeping errors with their producer.
    /// Readers may run between batches; other mutators wait for the ticket.
    /// While memory stays short the service has the rest: the file ends where
    /// it is to end already, and nobody waits.
    pub fn finish_shrink(mut self, ticket: ShrinkTicket) -> Result<Self, &'static str> {
        let slot = self.slot;
        let mut refusals = 0;
        loop {
            let fs = self.as_mut().ok_or("Missing ext2 mount")?;
            ticket.mount.verify(fs)?;
            // The file ends where it is to end, and its disk does not know that.
            fs.check_written()?;
            let mut pending = fs.shrink_reclaims.remove(&ticket.inode).ok_or("Missing ext2 shrink")?;
            assert!(pending.is_of(&ticket.owner));
            let mut budget = RECLAIM_BUDGET;
            let result = pending.advance(fs, ticket.inode, &mut budget);
            if matches!(result, Ok(true)) { return Ok(self); }
            fs.shrink_reclaims.insert(ticket.inode, pending);
            match result {
                Ok(_) => {}
                // Others have the mount while the disk empties its cache.
                Err(reclaim::ReclaimError::Barrier) => {
                    let barrier = fs.barrier();
                    drop(self);
                    let ended = barrier.wait();
                    self = fs_write_raw(slot)?;
                    if let Err(error) = ended {
                        let fs = self.as_mut().ok_or("Missing ext2 mount")?;
                        ticket.mount.verify(fs)?;
                        if let Some(pending) = fs.shrink_reclaims.get_mut(&ticket.inode) { pending.delay(); }
                        return Err(error);
                    }
                    continue;
                }
                Err(reclaim::ReclaimError::NoMemory) if refusals == MEMORY_TRIES => return Ok(self),
                Err(reclaim::ReclaimError::NoMemory) => refusals += 1,
                Err(_) => return Err("Failed to reclaim resized suffix"),
            }
            if crate::task::thread::current_kill_pending() { return Err(EXT2_ACQUIRE_KILLED); }
            drop(self);
            writeback::pause(1_000_000);
            self = fs_write_raw(slot)?;
        }
    }

    /// Preserve writer serialization while allowing unrelated readers through.
    /// A killed caller's healthy work ends before a new mutator enters, and it
    /// is the mutator that ends it: it can be the service itself, or hold a file
    /// that the service waits for. So only a system call that still works on its
    /// own suffix is waited for. Suffixes that failed, or that lack memory,
    /// retain their per-inode retry policy.
    fn wait_for_shrink_writer(mut self) -> Result<Self, &'static str> {
        let _wait_custody = crate::task::thread::KillCustody::try_enter()
            .expect("ext2 writer wait requires its write guard custody");
        let slot = self.slot;
        let pin = self.as_ref().map(|fs| fs.mount_pin);
        loop {
            let Some(fs) = self.as_mut() else {
                return if pin.is_none() { Ok(self) } else { Err("ext2 mount changed during shrink wait") };
            };
            if let Some(pin) = pin { pin.verify(fs)?; }
            if fs.stopped.is_set() || !fs.shrink_reclaims.values().any(PendingShrink::holds_writers) {
                return Ok(self);
            }
            if fs.device.has_room() && fs.shrink_reclaims.values().any(|p| p.holds_writers() && !p.has_owner()) {
                let mut budget = RECLAIM_BUDGET;
                let outcome = fs.finalize_shrinks(&mut budget);
                // Readers have their turn, and a barrier waits without the guard.
                after_barrier(self, outcome);
            } else {
                drop(self);
                writeback::pause(1_000_000);
            }
            self = fs_write_raw(slot)?;
        }
    }
}

impl core::ops::Deref for Ext2WriteGuard {
    type Target = Option<Ext2Fs>;
    fn deref(&self) -> &Option<Ext2Fs> {
        self.inner.as_ref().expect("Ext2WriteGuard used after drop")
    }
}

impl core::ops::DerefMut for Ext2WriteGuard {
    fn deref_mut(&mut self) -> &mut Option<Ext2Fs> {
        self.inner.as_mut().expect("Ext2WriteGuard used after drop")
    }
}

impl Drop for Ext2WriteGuard {
    fn drop(&mut self) {
        self.inner = None;
        // Unlike a read-guard drop, releasing the write/upgradeable slot
        // can unblock several distinct waiter kinds at once (every queued
        // try_read(), plus the next try_upgradeable_read()), so this side
        // keeps the full broadcast notify_all().
        //
        // A `has_waiters()`-gated fast path was tried here and removed
        // (see `Ext2ReadGuard::drop`'s comment for the full correction):
        // `has_waiters()` takes the same `WaitQueue` lock `notify_all()`
        // does, so gating on it does not skip a lock acquisition on the
        // uncontended path and adds a second one on the contended path.
        self.slot.waiters.notify_all();
    }
}

/// Each mounted volume has its own namespace lock and wait queue.
struct MountSlot {
    fs: RwLock<Option<Ext2Fs>>,
    waiters: crate::task::waitqueue::WaitQueue,
    /// How many readers did not get in at once, and wait.
    readers: AtomicUsize,
    id: AtomicUsize,
    /// `BlockDevice::stacked` of its device, for a caller that may not wait.
    stacked: AtomicBool,
    /// An unmount that has not ended yet stopped the writes.
    stopped: AtomicBool,
    /// Its filesystem has stopped, and `settle_stopped` has seen that: no
    /// mapping stores into a file. For a caller that may not wait.
    no_stores: AtomicBool,
    /// Its last mount has left the table. The filesystem goes with the last
    /// open file.
    retired: AtomicBool,
    next: AtomicPtr<MountSlot>,
    read_name: &'static str,
    write_name: &'static str,
    commit_name: &'static str,
}

impl MountSlot {
    const fn new(read_name: &'static str, write_name: &'static str, commit_name: &'static str) -> Self {
        Self {
            fs: RwLock::new(None),
            waiters: crate::task::waitqueue::WaitQueue::new(),
            readers: AtomicUsize::new(0),
            id: AtomicUsize::new(usize::MAX),
            stacked: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            no_stores: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            next: AtomicPtr::new(core::ptr::null_mut()),
            read_name,
            write_name,
            commit_name,
        }
    }

    fn id(&self) -> usize {
        self.id.load(Ordering::Acquire)
    }
}

static ROOT_SLOT: MountSlot = MountSlot::new("ROOT_EXT2_read", "ROOT_EXT2_write", "ROOT_EXT2_data_commit");
static HOME_SLOT: MountSlot = MountSlot::new("HOME_EXT2_read", "HOME_EXT2_write", "HOME_EXT2_data_commit");
// Keep the legacy boot initializers and lock-free mount queries tied to their slots.
static ROOT_EXT2: &RwLock<Option<Ext2Fs>> = &ROOT_SLOT.fs;
static HOME_EXT2: &RwLock<Option<Ext2Fs>> = &HOME_SLOT.fs;
static ROOT_MOUNT_ID: &AtomicUsize = &ROOT_SLOT.id;
static HOME_MOUNT_ID: &AtomicUsize = &HOME_SLOT.id;

/// The first slot of every other mount. The list only grows, so it is read
/// without a lock, and a slot whose filesystem is gone serves the next mount.
static MORE_SLOTS: AtomicPtr<MountSlot> = AtomicPtr::new(core::ptr::null_mut());

fn more_slots() -> impl Iterator<Item = &'static MountSlot> {
    // SAFETY: a slot in the list was leaked by `take_slot`, and is only shared.
    let slot = |at: &AtomicPtr<MountSlot>| unsafe { at.load(Ordering::Acquire).as_ref::<'static>() };
    core::iter::successors(slot(&MORE_SLOTS), move |last| slot(&last.next))
}

fn mount_slots() -> impl Iterator<Item = &'static MountSlot> {
    [&ROOT_SLOT, &HOME_SLOT].into_iter().chain(more_slots().filter(|slot| slot.id() != usize::MAX))
}

/// A slot for mount `id`, whose filesystem the caller puts there.
fn take_slot(id: usize) -> Result<&'static MountSlot, &'static str> {
    let free = |slot: &&MountSlot| {
        slot.id.compare_exchange(usize::MAX, id, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    };
    if let Some(slot) = more_slots().find(free) {
        return Ok(slot);
    }
    let slot = MountSlot::new("EXT2_read", "EXT2_write", "EXT2_data_commit");
    slot.id.store(id, Ordering::Relaxed);
    let slot = alloc::boxed::Box::into_raw(
        alloc::boxed::Box::try_new(slot).map_err(|_| "No memory for ext2 mount")?);
    // SAFETY: it was leaked here, and no one takes it back.
    let shared: &'static MountSlot = unsafe { &*slot };
    let mut first = MORE_SLOTS.load(Ordering::Relaxed);
    loop {
        shared.next.store(first, Ordering::Relaxed);
        match MORE_SLOTS.compare_exchange_weak(first, slot, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Ok(shared),
            Err(now) => first = now,
        }
    }
}

fn slot_for(pin: live_inode::MountPin) -> Result<&'static MountSlot, &'static str> {
    mount_slots().find(|slot| slot.id() == pin.mount_id).ok_or("Unknown ext2 mount")
}

/// Route only to an installed mount whose VFS ID and lifetime token match.
pub fn read_mount(pin: live_inode::MountPin) -> Result<Ext2ReadGuard, &'static str> {
    let guard = read_slot(slot_for(pin)?)?;
    pin.verify(guard.as_ref().ok_or("ext2 mount unavailable")?)?;
    Ok(guard)
}

pub fn write_mount(pin: live_inode::MountPin) -> Result<Ext2WriteGuard, &'static str> {
    let guard = fs_write(slot_for(pin)?)?;
    pin.verify(guard.as_ref().ok_or("ext2 mount unavailable")?)?;
    Ok(guard)
}

/// Give the disk what the mount holds back, without its guard: whether some is
/// left that a later try can write.
fn write_held(slot: &'static MountSlot) -> bool {
    let Ok(device) = read_slot(slot).map(|guard| guard.as_ref().map(|fs| fs.device.clone())) else { return true };
    device.is_some_and(|device| {
        let _ = device.write_back();
        device.is_behind()
    })
}

/// Take ext2's synchronization guard without requiring a writable mount.
pub(super) fn sync_mount_guard(pin: live_inode::MountPin) -> Result<Ext2WriteGuard, &'static str> {
    let guard = fs_sync_guard(slot_for(pin)?)?;
    pin.verify(guard.as_ref().ok_or("ext2 mount unavailable")?)?;
    Ok(guard)
}

/// Initialize the root ext2 filesystem
///
/// Mounts the ext2 disk as the root filesystem.
/// VFS has selected this device by its format magic.
///
/// This should be called during kernel initialization after block
/// device driver initialization.
fn mount_root_device(device: alloc::boxed::Box<dyn BlockDevice>) -> Result<alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>, &'static str> {
    let mount_id = crate::fs::vfs::mount::allocate_id().map_err(|_| "Mount id exhausted")?;
    mount_root_with_flags(device, mount_id, crate::fs::attrs::MountFlags::default())
}

fn mount_root_with_flags(
    device: alloc::boxed::Box<dyn BlockDevice>,
    mount_id: usize,
    flags: crate::fs::attrs::MountFlags,
) -> Result<alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>, &'static str> {
    let fs = Ext2Fs::new(device, mount_id)?;

    #[cfg(target_arch = "aarch64")]
    let fs = {
        let mut fs = fs;
        if let Some(id) = crate::boot::intent::root_generation()? {
            fs.namespace = generation::select(&fs, id)?;
        }
        ROOT_NAMESPACE.call_once(|| fs.namespace);
        fs
    };

    #[cfg(target_arch = "x86_64")]
    let fs = {
        let mut fs = fs;
        if crate::block::root_on_system_partition() {
            if let Some(id) = crate::boot::intent::userland() {
                fs.namespace = generation::select(&fs, id)?;
            }
        }
        ROOT_NAMESPACE.call_once(|| fs.namespace);
        fs
    };

    crate::drivers::device_class::storage_read();

    // Read packed struct fields safely before logging
    let blocks_count =
        unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(fs.superblock.s_blocks_count)) };
    let inodes_count =
        unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(fs.superblock.s_inodes_count)) };
    log::info!(
        "ext2: Mounted root filesystem - {} blocks, {} inodes, block size {}",
        blocks_count,
        inodes_count,
        fs.superblock.block_size()
    );

    // Store globally
    let mut installed = ROOT_EXT2.write();
    if installed
        .as_ref()
        .is_some_and(|old| old.live_inodes.is_pinned() || !old.shrink_reclaims.is_empty())
    {
        return Err("Root ext2 mount is pinned");
    }
    let mut fs = fs;
    // The backend and the registration, which can be refused, come before
    // activation writes s_state (E1-15 review M2). Lookups through the new
    // entries wait on this slot's guard until the install below.
    let backend = alloc::sync::Arc::try_new(adapter::Ext2Adapter::new(fs.mount_pin))
        .map_err(|_| "No memory for ext2 mount")?;
    crate::fs::vfs::mount::register_with(|table| {
        backend.register_root(&fs, flags, table,
            || crate::fs::vfs::mount::Backend::Fs(backend.clone()))
    }).map_err(|_| "Mount registration failed")?;
    if let Err(error) = fs.activate("root") {
        let _ = crate::fs::vfs::mount::register_with(|table| {
            backend.remove_root(table);
            Ok(())
        });
        return Err(error);
    }
    ROOT_MOUNT_ID.store(fs.mount_id, Ordering::Release);
    *installed = Some(fs);

    Ok(backend)
}

/// Access the root ext2 filesystem for read-only operations
///
/// Multiple readers can hold this lock concurrently, allowing parallel
/// exec, file reads, getdents, and stat operations without contention.
pub fn root_fs_read() -> Result<Ext2ReadGuard, &'static str> {
    read_slot(&ROOT_SLOT)
}

/// One of `MountSlot::readers`.
struct WaitingReader(&'static AtomicUsize);

impl WaitingReader {
    fn new(readers: &'static AtomicUsize) -> Self {
        readers.fetch_add(1, Ordering::AcqRel);
        Self(readers)
    }
}

impl Drop for WaitingReader {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); }
}

fn read_slot(slot: &'static MountSlot) -> Result<Ext2ReadGuard, &'static str> {
    let custody = ext2_kill_custody(&slot.waiters);
    let mut waiting = None;
    let inner = ext2_acquire(
        true,
        &slot.waiters,
        slot.read_name,
        true,
        || {
            let inner = slot.fs.try_read();
            if inner.is_none() { waiting.get_or_insert_with(|| WaitingReader::new(&slot.readers)); }
            inner
        },
        || ext2_spin_wait(true, slot.read_name, || slot.fs.try_read()),
    )?;
    drop(waiting);
    Ok(Ext2ReadGuard {
        inner: Some(inner),
        waiters: &slot.waiters,
        _custody: custody,
    })
}

/// Access the root ext2 filesystem for write operations
///
/// Exclusive access — blocks all readers and other writers.
/// Use only for operations that modify filesystem state: create, truncate,
/// rename, link, unlink, mkdir, rmdir, write.
///
/// Uses upgradeable_read() + upgrade() to prevent writer starvation.
/// spin::RwLock is reader-preferring: write() spins until all readers release,
/// but new readers can keep arriving indefinitely. The upgradeable guard sets
/// the UPGRADED bit, which causes try_read() to reject new readers. The writer
/// then only waits for existing readers to drain, guaranteeing forward progress.
pub fn root_fs_write() -> Result<Ext2WriteGuard, &'static str> {
    fs_write(&ROOT_SLOT)
}

/// Acquire exclusive access without performing another inode's reclamation.
fn fs_write_raw(slot: &'static MountSlot) -> Result<Ext2WriteGuard, &'static str> {
    write_guard(slot, true, slot.write_name)
}

/// Let the readers go first that wait already. Someone who writes all the time
/// is back at the guard before the first of them has woken, and would keep them
/// out for many turns. A reader that gets in at once is none of these, so they
/// do not keep a writer out, and no writer waits here for long. Two waits are
/// left as they are: one writer that was queued already goes before a reader, and
/// the first use of a bitmap that is not in memory reads it with the guard.
fn readers_first(slot: &'static MountSlot) {
    const LONGEST_NS: u64 = 1_000_000;
    if slot.readers.load(Ordering::Acquire) == 0 || !ext2_lock_can_sleep() { return; }
    let deadline = ext2_now_ns().saturating_add(LONGEST_NS);
    while ext2_now_ns() < deadline {
        let outcome = slot.waiters.begin_wait_if(
            crate::task::thread::ThreadState::BlockedOnIO,
            Some(deadline),
            || slot.readers.load(Ordering::Acquire) != 0,
        );
        // The end of a reader's turn wakes this.
        let crate::task::waitqueue::PrepareOutcome::Queued = outcome else { return };
        ext2_schedule_current_wait();
        slot.waiters.leave();
    }
}

/// The guard, with room for what a change holds back. Whoever waited for room
/// with it would have everyone else wait too, and for a flush that is under way,
/// since a disk may take no write meanwhile. When the disk makes no room,
/// whoever changes something gets that error.
fn write_guard(slot: &'static MountSlot, interruptible: bool, name: &str) -> Result<Ext2WriteGuard, &'static str> {
    readers_first(slot);
    let mut room = Ok(());
    loop {
        let custody = ext2_kill_custody(&slot.waiters);
        let inner = ext2_acquire_write(interruptible, &slot.fs, &slot.waiters, name)?;
        let guard = Ext2WriteGuard { inner: Some(inner), slot, _custody: custody };
        let Some(device) = guard.full().filter(|_| room.is_ok()) else { return Ok(guard) };
        drop(guard);
        room = device.make_room();
    }
}

/// What a turn under `guard` left behind, once the barrier that it may ask for
/// has ended. Others have the mount meanwhile, and after a barrier that failed
/// no writer waits for the shrinks that nobody works on: they are tried again.
fn after_barrier(guard: Ext2WriteGuard, outcome: Finalize) -> Finalize {
    if !matches!(outcome, Finalize::Barrier) { return outcome; }
    let slot = guard.slot;
    let Some(barrier) = guard.as_ref().map(Ext2Fs::barrier) else { return Finalize::Idle };
    drop(guard);
    if barrier.wait().is_ok() { return Finalize::More; }
    if let Some(fs) = fs_write_raw(slot).ok().as_mut().and_then(|guard| guard.as_mut()) {
        fs.shrink_reclaims.values_mut().filter(|pending| !pending.has_owner()).for_each(PendingShrink::delay);
    }
    Finalize::Retry
}

/// Finish a reserved transfer even after SIGKILL became pending. The transfer
/// owns kill custody until its bitmap/pointer outcome has been published.
fn data_commit_guard(pin: live_inode::MountPin) -> Ext2WriteGuard {
    let slot = slot_for(pin).expect("live transfer mount remains installed");
    write_guard(slot, false, slot.commit_name).expect("noninterruptible data commit")
}

fn wait_for_data_io(waiters: &crate::task::waitqueue::WaitQueue, object: &live_inode::LiveInode) {
    use crate::task::waitqueue::PrepareOutcome;
    let outcome = waiters.begin_wait_if(
        crate::task::thread::ThreadState::BlockedOnIO,
        Some(ext2_now_ns().saturating_add(EXT2_LOCK_PARK_TIMEOUT_NS)),
        || object.data_io.load(Ordering::Acquire),
    );
    if let PrepareOutcome::Queued = outcome {
        ext2_schedule_current_wait();
        waiters.leave();
    }
}

fn fs_sync_guard(slot: &'static MountSlot) -> Result<Ext2WriteGuard, &'static str> {
    fs_write_raw(slot)?.wait_for_shrink_writer()
}

fn allocation_pressure(fs: &Ext2Fs) -> bool {
    let stats = fs.statfs();
    stats.free_blocks <= (stats.blocks / 16).max(128) || stats.free_inodes <= 32
}

fn fs_write(slot: &'static MountSlot) -> Result<Ext2WriteGuard, &'static str> {
    let guard = fs_write_raw(slot)?;
    if let Some(fs) = guard.as_ref() { fs.ensure_writable()?; }
    let guard = guard.wait_for_shrink_writer()?;
    let pressure = guard.as_ref().is_some_and(allocation_pressure);
    if pressure {
        drop(guard);
        // Last-observer reclamation must not turn rm followed by allocation
        // into ENOSPC solely because the background service has not run yet.
        if let Ok(guard) = reclaim_fs_write(slot, true) {
            return guard.wait_for_shrink_writer();
        }
        // Failed I/O keeps allocations quarantined; normal operations report
        // their own errors rather than exposing those allocations for reuse.
        fs_write_raw(slot)?.wait_for_shrink_writer()
    } else {
        Ok(guard)
    }
}

/// Settle the orphan cohort present at an allocation-counter observation.
/// Later removals do not extend this operation. Each pass keeps the normal
/// bitmap-transition budget, and pauses happen without the mount guard.
/// The returned guard excludes reclamation while counters and their disk
/// counterparts are read. I/O errors retain custody and reach the reader.
fn accounting_fs_write(slot: &'static MountSlot) -> Result<Ext2WriteGuard, &'static str> {
    reclaim_fs_write(slot, false)
}

/// Give back the blocks of the files removed before now, so that statfs(2)
/// counts them as free. Without that, after an error of the disk, it counts
/// what there is.
pub(super) fn settle(pin: live_inode::MountPin) {
    let pending = read_mount(pin).is_ok_and(|guard| {
        guard.as_ref().is_some_and(|fs| fs.ensure_writable().is_ok() && fs.live_inodes.has_pending())
    });
    if pending {
        let _ = slot_for(pin).and_then(accounting_fs_write);
    }
}

/// Accounting drains the captured cohort; allocation only needs the existing
/// pressure thresholds restored. Both retain the same per-pass disk budgets,
/// mount identity checks and finite snapshot of the pending cohort.
fn reclaim_fs_write(slot: &'static MountSlot, pressure_only: bool) -> Result<Ext2WriteGuard, &'static str> {
    let mut guard = fs_write_raw(slot)?;
    let pin = guard.as_ref().map(|fs| fs.mount_pin);
    let objects = guard
        .as_ref()
        .map(|fs| fs.live_inodes.pending_snapshot())
        .transpose()?
        .unwrap_or_default();
    let mut cohort_at = 0;
    loop {
        let cohort_end = (cohort_at + 32).min(objects.len());
        let result = if let Some(fs) = guard.as_mut() {
            if let Some(pin) = pin {
                pin.verify(fs)?;
            }
            if pressure_only && !allocation_pressure(fs) { return Ok(guard); }
            let mut budget = RECLAIM_BUDGET;
            fs.finalize_orphans(&objects[cohort_at..cohort_end], &mut budget)
        } else {
            if pin.is_some() {
                return Err("ext2 mount changed during accounting");
            }
            Finalize::Idle
        };
        match result {
            Finalize::Barrier => {
                if matches!(after_barrier(guard, result), Finalize::Retry) {
                    writeback::request();
                    return Err("Failed to settle ext2 allocation counters");
                }
                guard = fs_write_raw(slot)?;
            }
            Finalize::Idle if cohort_end == objects.len() => return Ok(guard),
            Finalize::Idle => {
                cohort_at = cohort_end;
                drop(guard);
                writeback::pause(1_000_000);
                guard = fs_write_raw(slot)?;
            }
            Finalize::Retry => {
                writeback::request();
                return Err("Failed to settle ext2 allocation counters");
            }
            Finalize::More => {
                drop(guard);
                writeback::pause(1_000_000);
                guard = fs_write_raw(slot)?;
            }
        }
    }
}

/// Check if the root filesystem is mounted
///
/// Read from the published mount ID, not through `root_fs_read()`: it takes
/// no guard, so it can neither spin behind a writer (the #728 shape) nor
/// report "not mounted" to a caller whose acquisition a SIGKILL ended.
pub fn is_mounted() -> bool {
    ROOT_MOUNT_ID.load(Ordering::Acquire) != usize::MAX
}

/// Mount the legacy home device with its existing flags and namespace.
fn mount_home_device(device: alloc::boxed::Box<dyn BlockDevice>) -> Result<alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>, &'static str> {
    // Register with VFS mount system
    let mount_id = crate::fs::vfs::mount::allocate_id().map_err(|_| "Mount id exhausted")?;

    // Create the ext2 filesystem instance
    let fs = Ext2Fs::new(device, mount_id)?;

    // Read packed struct fields safely before logging
    let blocks_count =
        unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(fs.superblock.s_blocks_count)) };
    log::info!(
        "ext2: Mounted home filesystem at /home - {} blocks, block size {}",
        blocks_count,
        fs.superblock.block_size()
    );

    // Store globally
    let mut installed = HOME_EXT2.write();
    if installed
        .as_ref()
        .is_some_and(|old| old.live_inodes.is_pinned() || !old.shrink_reclaims.is_empty())
    {
        return Err("Home ext2 mount is pinned");
    }
    let mut fs = fs;
    // The backend and the mount path are allocated before activation writes
    // s_state (E1-15).
    let backend = alloc::sync::Arc::try_new(adapter::Ext2Adapter::new(fs.mount_pin))
        .map_err(|_| "No memory for ext2 mount")?;
    let path = adapter::owned(b"/home").map_err(|_| "No memory for ext2 mount")?;
    let flags = adapter::Ext2Adapter::mount_flags(&fs, crate::fs::vfs::mount::HOME_FLAGS);
    let root = u64::from(fs.namespace.root);
    let root_id = crate::fs::vfs::mount::find_mount("/").ok_or("Missing root mount")?;
    let root_fs = crate::fs::vfs::mount::filesystem(root_id).map_err(|_| "Missing root filesystem")?;
    let root_ino = root_fs.root().map_err(|_| "Missing root inode")?;
    let home_ino = root_fs.lookup(root_ino, b"home").map_err(|_| "Missing home directory")?;
    let (cover, parent) = (Some((root_id, home_ino)), Some((root_id, root_ino)));
    crate::fs::vfs::mount::register(crate::fs::vfs::mount::MountPoint::new(
        mount_id, path, "ext2", flags, crate::fs::vfs::mount::Backend::Fs(backend.clone()),
        root, cover, parent)).map_err(|_| "Mount registration failed")?;
    // Registration, which can be refused, precedes activation's s_state
    // write (E1-15 review M2).
    if let Err(error) = fs.activate("home") {
        let _ = crate::fs::vfs::mount::unmount(mount_id, true);
        return Err(error);
    }
    HOME_MOUNT_ID.store(fs.mount_id, Ordering::Release);
    *installed = Some(fs);

    Ok(backend)
}

/// Register an ext2 volume at the cover selected by the explicit boot plan.
fn mount_explicit_device(
    device: alloc::boxed::Box<dyn BlockDevice>,
    point: &crate::fs::vfs::format::ExplicitMount<'_>,
) -> Result<alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>, crate::fs::errno::Errno> {
    use crate::fs::vfs::mount;
    if point.path == "/" {
        return mount_root_with_flags(device, point.id, point.flags).map_err(errno::errno);
    }

    let mut fs = Ext2Fs::new(device, point.id).map_err(errno::errno)?;
    // The backend and the mount path are allocated before activation writes
    // s_state (E1-15).
    let backend = alloc::sync::Arc::try_new(adapter::Ext2Adapter::new(fs.mount_pin))
        .map_err(|_| crate::fs::errno::Errno(crate::syscall::errno::ENOMEM))?;
    let path = adapter::owned(point.path.as_bytes())?;
    let root = fs.namespace.root.into();
    let slot = if point.path == "/home" { &HOME_SLOT } else { take_slot(point.id).map_err(errno::errno)? };
    let mut installed = fs_write_raw(slot).map_err(errno::errno)?;
    mount::register(mount::MountPoint::new(
        point.id, path, "ext2", adapter::Ext2Adapter::mount_flags(&fs, point.flags),
        mount::Backend::Fs(backend.clone()), root, point.cover, point.parent,
    ))?;
    // Registration, which can be refused, precedes activation's s_state
    // write (E1-15 review M2).
    if let Err(error) = fs.activate(point.path) {
        let _ = mount::unmount(point.id, true);
        return Err(errno::errno(error));
    }
    *installed = Some(fs);
    slot.id.store(point.id, Ordering::Release);
    Ok(backend)
}

/// Access the home ext2 filesystem for read-only operations
pub fn home_fs_read() -> Result<Ext2ReadGuard, &'static str> {
    read_slot(&HOME_SLOT)
}

/// Access the home ext2 filesystem for write operations
///
/// Uses upgradeable_read() + upgrade() to prevent writer starvation (same as root_fs_write).
pub fn home_fs_write() -> Result<Ext2WriteGuard, &'static str> {
    fs_write(&HOME_SLOT)
}

/// Check if the home filesystem is mounted. Lock-free, as `is_mounted()`.
pub fn is_home_mounted() -> bool {
    home_mount_id().is_some()
}

/// Get the mount_id of the home filesystem, if mounted.
///
/// Used by FD-based syscall dispatch to determine which filesystem a file
/// descriptor belongs to, ahead of the guard the syscall then takes. Read
/// from the published mount ID, as `is_mounted()`.
pub fn home_mount_id() -> Option<usize> {
    let id = HOME_MOUNT_ID.load(Ordering::Acquire);
    (id != usize::MAX).then_some(id)
}

/// The set-ID bits an unprivileged change to a file's content clears:
/// set-user-ID, and set-group-ID when group execute makes it one.
fn content_privilege(mode: u16) -> u16 {
    0o4000 | if mode & 0o0010 != 0 { 0o2000 } else { 0 }
}

impl Ext2Fs {
    fn mapped_writeback_handles(&self) -> Result<Vec<live_inode::FileHandle>, &'static str> {
        if self.is_read_only() || self.stopped.is_set() { return Ok(Vec::new()); }
        let objects = self.live_inodes.evictions(self.eviction_cursor)
            .ok_or("No memory for writeback handles")?;
        let mut handles = Vec::new();
        handles.try_reserve_exact(objects.len()).map_err(|_| "No memory for writeback handles")?;
        for object in objects {
            handles.push(self.pin_loaded_inode(object.key.inode, object.size.load(Ordering::Acquire))?);
        }
        Ok(handles)
    }
}

/// File-mapping cache pages became unbound: have the ext2 service retire them.
/// Safe from binding drops, which can run under the process manager.
pub(crate) fn request_map_eviction() {
    writeback::request();
}

/// PID 1 calls after reaping user processes: write back mappings, finish
/// deferred inode work, flush, persist clean superblocks and fence new writes.
/// The mount guard serializes the transition with the writeback kthread.
fn shutdown_mount(pin: live_inode::MountPin, name: &str, deadline: u64) -> Result<(), &'static str> {
    let slot = slot_for(pin)?;
    let mut buffer = crate::memory::file_map::writeback_buffer()?;
    {
        let handles = {
            let guard = read_slot(slot)?;
            match guard.as_ref() {
                Some(fs) if fs.volume.is_some() => {
                    fs.check_written()?;
                    if fs.is_read_only() { return Ok(()); }
                    fs.dirty_handles()?
                }
                Some(fs) if !fs.is_read_only() => {
                    fs.check_written()?;
                    fs.dirty_handles()?
                }
                _ => return Ok(()),
            }
        };
        for handle in &handles {
            crate::memory::file_map::sync_range_with_buffer(handle, 0, u64::MAX, &mut buffer)?;
        }
        let mut tries = MEMORY_TRIES;
        loop {
            if ext2_now_ns() >= deadline { return Err("Filesystem shutdown deadline expired"); }
            let mut guard = fs_sync_guard(slot)?;
            while let Some(ino) = guard.as_ref().and_then(|fs| fs.live_inodes.active_data_inode()) {
                guard = guard.wait_for_inode(ino)?;
            }
            let fs = guard.as_mut().ok_or("Filesystem disappeared during shutdown")?;
            fs.check_written()?;
            let progress = fs.finalize_metadata().merge(fs.finalize_pending_orphans());
            match progress {
                Finalize::Barrier => {
                    if matches!(after_barrier(guard, progress), Finalize::Retry) {
                        return Err("Filesystem finalization failed");
                    }
                    continue;
                }
                // It can be memory that is short for a moment.
                Finalize::Retry if tries != 0 && fs.check_written().is_ok() => {
                    tries -= 1;
                    drop(guard);
                    writeback::pause(10_000_000);
                    continue;
                }
                Finalize::Retry => return Err("Filesystem finalization failed"),
                Finalize::More => { drop(guard); writeback::pause(1_000_000); continue; }
                Finalize::Idle => {}
            }
            if fs.volume.is_some() {
                fs.leave_volume()?;
                slot.stopped.store(true, Ordering::Release);
                break;
            }
            if fs.superblock.s_state & EXT2_ERROR_FS != 0 {
                return Err("Filesystem has errors; refusing clean shutdown");
            }
            fs.mark_clean()?;
            fs.device.set_read_only(true);
            crate::fs::vfs::mount::remount_read_only(fs.mount_id)?;
            crate::serial_println!("[shutdown] {} clean read-only", name);
            break;
        }
    }
    Ok(())
}

/// Settle accounting before sampling, and read persisted values past the cache.
/// Report text with fallible growth, so a refused allocation is ENOMEM
/// rather than a heap abort (E1-15, #3357's renderer rows).
struct ReportText<'a>(&'a mut alloc::string::String);
impl core::fmt::Write for ReportText<'_> {
    fn write_str(&mut self, part: &str) -> core::fmt::Result {
        self.0.try_reserve(part.len()).map_err(|_| core::fmt::Error)?;
        self.0.push_str(part);
        Ok(())
    }
}

fn report_mount(pin: live_inode::MountPin, report: crate::fs::vfs::Report,
    name: &str, text: &mut alloc::string::String) -> Result<(), &'static str> {
    use core::fmt::Write;
    let text = &mut ReportText(text);
    match report {
        crate::fs::vfs::Report::Allocation => {
            let guard = accounting_fs_write(slot_for(pin)?)?;
            pin.verify(guard.as_ref().ok_or("Missing mount")?)?;
            let fs = guard.as_ref().ok_or("Missing mount")?;
            let (disk, groups) = fs.persisted_metadata()?;
            let free = fs.superblock.s_free_blocks_count;
            let disk_free = disk.s_free_blocks_count;
            let group_free: u64 = fs.block_groups.iter().map(|g| g.bg_free_blocks_count as u64).sum();
            let disk_group_free: u64 = groups.iter().map(|g| g.bg_free_blocks_count as u64).sum();
            writeln!(text, "{} {} {} {} {} {}", name, fs.superblock.block_size(),
                free, disk_free, group_free, disk_group_free).map_err(|_| "No memory for ext2 report")?;
        }
        crate::fs::vfs::Report::State => {
            let guard = read_mount(pin)?;
            let fs = guard.as_ref().ok_or("Missing mount")?;
            fs.device.write_back().map_err(block_group::device_error("Failed to flush filesystem"))?;
            let sb = Ext2Superblock::read_from(fs.device.uncached()).map_err(block_group::device_error("Failed to read disk state"))?;
            writeln!(text, "{} mounted={}", name,
                if sb.s_state == 0 { "dirty" } else if sb.s_state == 1 { "clean" } else { "error" })
                .map_err(|_| "No memory for ext2 report")?;
        }
    }
    Ok(())
}
