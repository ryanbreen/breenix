#[path = "../../../kernel/src/fs/ext2/write.rs"]
mod disk_write;
pub mod write {
    pub struct Preallocation(super::disk_write::Preallocation);
    impl Preallocation {
        pub fn new(fs: &mut super::Ext2Fs, ino: u32, offset: u64, len: u64) -> Result<Self, &'static str> {
            super::disk_write::Preallocation::new(fs, ino, offset, len).map(Self)
        }
        pub fn succeeded(self, fs: &mut super::Ext2Fs) { self.0.succeeded(fs) }
        pub fn advance(&mut self, fs: &mut super::Ext2Fs, ino: u32, epoch: u64, clear: bool) -> Result<bool, &'static str> {
            self.0.advance(fs, ino, epoch, clear)
        }
    }
}
pub mod writeback {
    pub fn pause(_: u64) { std::thread::yield_now(); }
    std::thread_local! {
        /// The service, which a test can have look the moment that it is asked.
        pub static SERVICE: core::cell::RefCell<Option<Box<dyn Fn()>>> = const { core::cell::RefCell::new(None) };
    }
    pub fn request() { SERVICE.with_borrow(|service| service.as_ref().map(|look| look())); }
}
use crate::block::write_behind::Stopped;
pub use disk_write::STEP_BYTES;
#[path = "../../../kernel/src/fs/ext2/cached_write.rs"]
mod cached_write;
#[path = "file_map.rs"]
pub mod file_map;
pub use file_map::FileMap;
#[path = "../../../kernel/src/fs/ext2/data_ops.rs"]
mod data_ops;
#[path = "../../../kernel/src/fs/ext2/edit_xattr.rs"]
mod edit_xattr;
#[path = "../../../kernel/src/fs/ext2/ending.rs"]
pub mod ending;
#[path = "../../../kernel/src/fs/ext2/durability.rs"]
pub mod durability;
#[path = "../../../kernel/src/fs/ext2/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/fs/ext2/ext4.rs"]
mod ext4;
#[path = "../../../kernel/src/fs/ext2/extents.rs"]
mod extents;
#[path = "../../../kernel/src/fs/ext2/folders.rs"]
pub mod folders;
#[path = "../../../kernel/src/fs/ext2/groups.rs"]
pub mod groups;
#[path = "../../../kernel/src/fs/ext2/journal.rs"]
pub mod journal;
#[path = "../../../kernel/src/fs/ext2/orphans.rs"]
mod orphans;
#[path = "../../../kernel/src/fs/ext2/listed.rs"]
mod listed;
#[path = "../../../kernel/src/fs/ext2/replay.rs"]
mod replay;
#[path = "../../../kernel/src/fs/ext2/xattr.rs"]
mod xattr;
#[path = "../../../kernel/src/fs/ext2/acl.rs"]
pub mod acl;
#[path = "../../../kernel/src/fs/ext2/block_group.rs"]
pub mod block_group;
#[path = "../../../kernel/src/fs/ext2/file.rs"]
pub mod file;
#[path = "../../../kernel/src/fs/ext2/inode.rs"]
pub mod inode;
#[path = "../../../kernel/src/fs/ext2/dir.rs"]
pub mod dir;
#[path = "../../../kernel/src/fs/ext2/generation.rs"]
pub mod generation;
#[path = "../../../kernel/src/fs/ext2/path.rs"]
mod path;
#[path = "../../../kernel/src/fs/ext2/places.rs"]
mod places;
#[path = "../../../kernel/src/fs/ext2/create_node.rs"]
pub mod create_node;
#[path = "../../../kernel/src/fs/ext2/dir_names.rs"]
mod dir_names;
#[path = "../../../kernel/src/fs/ext2/directory_io.rs"]
mod directory_io;
#[path = "../../../kernel/src/fs/ext2/directory_extension.rs"]
mod directory_extension;
#[path = "../../../kernel/src/fs/ext2/reclaim.rs"]
pub mod reclaim;
#[path = "../../../kernel/src/fs/ext2/superblock.rs"]
pub mod superblock;
#[path = "../../../kernel/src/block/mount_device.rs"]
mod mount_device;
#[path = "../../../kernel/src/fs/ext2/sectors.rs"]
mod sectors;
#[path = "../../../kernel/src/block/cache.rs"]
pub mod cache;
#[path = "../../../kernel/src/fs/ext2/namespace_ops.rs"]
mod namespace_ops;
#[path = "../../../kernel/src/fs/ext2/namespace_alloc.rs"]
mod namespace_alloc;
#[path = "../../../kernel/src/fs/ext2/rename.rs"]
pub mod rename;
#[path = "live_inode.rs"]
pub mod live_inode;
#[path = "mapped_io_host.rs"]
pub mod mapped_io;
use mapped_io::data_commit_guard;
#[path = "../../../kernel/src/fs/ext2/mapped_transfer.rs"]
mod mapped_transfer;
/// The mapped transfer's group-count publication, for the host checks.
pub fn persist_mapped_counts(fs: &mut Ext2Fs, before: &[Ext2BlockGroupDesc]) -> Result<(), &'static str> {
    mapped_transfer::persist_counts(fs, before)
}
use create_node::dir_entry_type;
pub use block_group::*;
pub use inode::*;
pub use dir::*;
pub use superblock::*;
/// The kernel's open-inode registry, as directory_io.rs uses it. The harness
/// opens no files, so no inode has a live page-cache object to mark.
pub struct HostBarrier(Result<(), &'static str>);
impl HostBarrier {
    pub fn wait(self) -> Result<(), &'static str> { self.0 }
}
pub struct LiveInodes;
impl LiveInodes {
    pub fn publish_size(&self, inode: u32, size: u64) {
        if let Some(object) = self.get(inode) { object.map.transition(size); }
    }

    /// The file with pages in memory that a test has (`file_map::OPEN`).
    pub fn get(&self, inode: u32) -> Option<alloc::sync::Arc<LiveInode>> {
        file_map::OPEN.with_borrow(|open| open.clone().filter(|object| object.key.incarnation == inode.into()))
    }
}
pub struct FileKey {
    pub incarnation: u64,
}
pub struct LiveInode {
    pub key: FileKey,
    pub map: FileMap,
    pub orphan: core::sync::atomic::AtomicBool,
    pub size_epoch: core::sync::atomic::AtomicU64,
}
impl LiveInode {
    pub fn unused(&self) -> bool { true }

    pub fn sizing(&self) -> impl Sized {}

    // Namespace tests inspect the detached inode on disk; the kernel's
    // asynchronous orphan finalizer is outside this harness.
    pub fn defer(&self) {}
}
/// The inode that someone holds, and what its removal recorded.
pub mod recorded {
    use core::{any::Any, cell::{Cell, RefCell}};
    std::thread_local! {
        static HELD: Cell<Option<u64>> = const { Cell::new(None) };
        static PLACE: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
    }
    pub fn hold(ino: Option<u64>) { HELD.set(ino) }
    pub fn take() -> Option<Box<dyn Any>> { PLACE.take() }
    pub(super) fn held(ino: u32) -> bool { HELD.get() == Some(ino.into()) }
    pub(super) fn set<T: 'static>(place: T) { PLACE.replace(Some(Box::new(place))); }
}
fn content_privilege(mode: u16) -> u16 {
    0o4000 | if mode & 0o0010 != 0 { 0o2000 } else { 0 }
}
pub struct FsStats {
    pub block_size: u64,
    pub blocks: u64,
    pub reserved_blocks: u64,
    pub free_blocks: u64,
    pub inodes: u64,
    pub free_inodes: u64,
}
pub struct ShrinkTicket(u32, reclaim::Reclaim);
/// An inode without a name, between two tries to give it back.
pub struct Gone(u32, reclaim::Reclaim);

/// `Ext2Fs::device`. The kernel's is an `Arc<MountDevice>` (fs/ext2/mod.rs),
/// and `Ext2Fs::host_new` mounts through `MountDevice` and the system cache
/// the same way (`Mount`). Checks that build a mount on a bare disk, or swap
/// one in to inject faults, get `Bare`: a device the shim cannot see into,
/// so it has no `MountDevice` to forward to. A `Bare` can wrap a cached
/// mount (the live-health check's `Reads` does); `release_clean_data`
/// through it returns Ok(0) and leaves that mount's cache as it was, so a
/// check of the advice mounts with `Mount` and puts its probe below the
/// `MountDevice`.
pub enum HostDevice {
    Mount(Box<mount_device::MountDevice>),
    Bare(Box<dyn crate::block::BlockDevice>),
}
impl HostDevice {
    pub fn bare(device: Box<dyn crate::block::BlockDevice>) -> Self {
        Self::Bare(device)
    }

    /// The device as the kernel's `fs.device.as_ref()` gives it.
    pub fn as_ref(&self) -> &dyn crate::block::BlockDevice {
        &**self
    }

    pub fn seal(&self) {
        if let Self::Mount(mount) = self {
            mount.seal();
        }
    }

    /// As a remount asks for it.
    pub fn set_read_only(&self, read_only: bool) {
        if let Self::Mount(mount) = self {
            mount.set_read_only(read_only);
        }
    }

    /// Give the disk what the mount holds back.
    pub fn write_back(&self) -> Result<(), crate::block::BlockError> {
        match self {
            Self::Mount(mount) => {
                mount.close();
                mount.write_back()
            }
            Self::Bare(_) => Ok(()),
        }
    }

    fn mount(&self) -> Option<&mount_device::MountDevice> {
        if let Self::Mount(mount) = self { Some(mount) } else { None }
    }
    pub fn has_room_beside(&self, more: usize) -> bool { self.mount().is_none_or(|mount| mount.has_room_beside(more)) }
    pub fn make_room_beside(&self, more: usize) -> Result<(), crate::block::BlockError> {
        self.mount().map_or(Ok(()), |mount| mount.make_room_beside(more))
    }
    pub fn has_log(&self) -> bool { self.mount().is_some_and(|mount| mount.has_log()) }
    pub fn is_journaled(&self) -> bool { self.mount().is_some_and(|mount| mount.is_journaled()) }
    pub fn start_log(&self) -> Result<(), crate::block::BlockError> { self.mount().unwrap().start_log() }
    pub fn stop_log(&self) -> Result<(), crate::block::BlockError> { self.mount().unwrap().stop_log() }
    pub fn close(&self) {
        if let Some(mount) = self.mount() { mount.close(); }
    }
    pub fn want_commit(&self) {
        if let Some(mount) = self.mount() { mount.want_commit(); }
    }
    pub fn note_freed(&self, count: u32) {
        if let Some(mount) = self.mount() { mount.note_freed(count); }
    }
    pub fn freed(&self) -> u32 { self.mount().map_or(0, |mount| mount.freed()) }
    /// What the service does when much is held back.
    pub fn write_most(&self) -> Result<(), crate::block::BlockError> {
        self.close();
        self.mount().map_or(Ok(()), |mount| mount.write_most())
    }

    pub fn has_room(&self) -> bool {
        match self {
            Self::Mount(mount) => mount.has_room(),
            Self::Bare(_) => true,
        }
    }

    pub fn make_room(&self) -> Result<(), crate::block::BlockError> {
        match self {
            Self::Mount(mount) => mount.make_room(),
            Self::Bare(_) => Ok(()),
        }
    }

    /// The blocks that the disk does not have.
    pub fn held(&self) -> usize {
        match self {
            Self::Mount(mount) => mount.held(),
            Self::Bare(_) => 0,
        }
    }

    pub fn write_unlocked(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), crate::block::BlockError> {
        match self {
            Self::Mount(mount) => mount.write_unlocked(start, count, bytes),
            Self::Bare(device) => device.write_blocks(start, count, bytes),
        }
    }

    /// Nothing is read ahead from a disk without a mount's cache.
    pub fn has(&self, start: u64) -> bool {
        match self {
            Self::Mount(mount) => mount.has(start),
            Self::Bare(_) => true,
        }
    }

    /// The disk past the mount's copy of recent blocks.
    pub fn uncached(&self) -> &dyn crate::block::BlockDevice {
        match self {
            Self::Mount(mount) => mount.uncached(),
            Self::Bare(device) => device.as_ref(),
        }
    }

    pub fn into_inner(self) -> Box<dyn crate::block::BlockDevice> {
        match self {
            Self::Mount(mount) => mount,
            Self::Bare(device) => device,
        }
    }

    /// The kernel's `MountDevice::release_clean_data`, which
    /// `Ext2Adapter::advise_dontneed` calls on `fs.device`. That method is
    /// `pub(super)`, visible to the kernel's adapter in fs/ext2 but not to
    /// this harness's adapter module, so the call goes through here. `Bare`
    /// returns Ok(0), the value an uncached `MountDevice` returns, whether or
    /// not a cached mount sits inside it.
    pub fn release_clean_data(
        &self,
        inode: &Ext2Inode,
        superblock: &Ext2Superblock,
        offset: u64,
        len: u64,
    ) -> Result<usize, crate::block::BlockError> {
        match self {
            Self::Mount(mount) => mount.release_clean_data(inode, superblock, offset, len),
            Self::Bare(_) => Ok(0),
        }
    }
}
impl core::ops::Deref for HostDevice {
    type Target = dyn crate::block::BlockDevice;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Mount(mount) => mount.as_ref(),
            Self::Bare(device) => device.as_ref(),
        }
    }
}

std::thread_local! {
    /// How much a mount with a journal can hold back.
    pub static HOST_ROOM: core::cell::Cell<usize> = const { core::cell::Cell::new(1 << 22) };
}

/// Of a mount that nothing has stopped.
pub(crate) fn host_stopped() -> alloc::sync::Arc<Stopped> { alloc::sync::Arc::new(Stopped::new(|| {})) }

pub struct Ext2Fs {
    pub device: HostDevice,
    pub(crate) stopped: alloc::sync::Arc<Stopped>,
    pub superblock: Ext2Superblock,
    pub block_groups: Vec<Ext2BlockGroupDesc>,
    unlinked: crate::sync::SpinLock<Option<disk_write::Unfinished>>,
    reserving: Vec<disk_write::Reserving>,
    listed: listed::Listed,
    durable_epoch: core::sync::atomic::AtomicU64,
    live_inodes: LiveInodes,
    dir_names: dir_names::DirNames,
    namespace: generation::Namespace,
}
impl Ext2Fs {
    pub fn persisted_metadata(&self) -> Result<(Ext2Superblock, Vec<Ext2BlockGroupDesc>), &'static str> {
        let sb = Ext2Superblock::read_from(self.device.as_ref()).map_err(|_| "Failed to read superblock")?;
        let groups = Ext2BlockGroupDesc::read_table(self.device.as_ref(), &sb)
            .map_err(|_| "Failed to read block group descriptors")?;
        Ok((sb, groups))
    }
    pub fn namespace(&self) -> generation::Namespace { self.namespace }
    pub fn host_set_namespace(&mut self, namespace: generation::Namespace) { self.namespace = namespace; }
    pub fn is_read_only(&self) -> bool { self.device.is_read_only() }
    pub fn keeps_atime(&self) -> bool { false }
    pub fn flush_inode_times(&mut self, _ino: u32) -> Result<(), &'static str> { Ok(()) }
    pub fn statfs(&self) -> FsStats {
        let (free_blocks, free_inodes) = self.block_groups.iter().fold((0u64, 0u64), |(b, i), g| {
            (b + u64::from(g.bg_free_blocks_count), i + u64::from(g.bg_free_inodes_count))
        });
        FsStats { block_size: self.superblock.block_size() as u64,
            blocks: self.superblock.s_blocks_count.into(), reserved_blocks: self.superblock.s_r_blocks_count.into(),
            free_blocks, inodes: self.superblock.s_inodes_count.into(), free_inodes }
    }
    pub fn ensure_writable(&self) -> Result<(), &'static str> {
        if self.is_read_only() || self.stopped.is_set() { return Err("Read-only filesystem"); }
        self.host_room();
        self.link()
    }

    /// The kernel waits for room before it takes the guard (`write_guard`).
    fn host_room(&self) {
        self.ask_for_freed();
        if !self.device.has_room() {
            self.device.close();
            let _ = self.device.make_room();
        }
    }

    pub fn pin_inode(&self, ino: u32) -> Result<live_inode::FileHandle, &'static str> {
        let inode = self.read_inode(ino)?;
        self.pin_loaded_inode(ino, inode.size())
    }

    // This table counts no holders: a test names the one (`recorded`).
    pub fn held_inode(&self, ino: u32) -> Option<alloc::sync::Arc<LiveInode>> {
        recorded::held(ino).then(|| alloc::sync::Arc::new(self.pin_loaded_inode(ino, 0).unwrap().object))
    }

    pub(crate) fn pin_loaded_inode(&self, ino: u32, _size: u64) -> Result<live_inode::FileHandle, &'static str> {
        Ok(live_inode::FileHandle {
            ino,
            object: LiveInode { key: FileKey { incarnation: ino.into() }, map: FileMap::default(), orphan: core::sync::atomic::AtomicBool::new(false), size_epoch: core::sync::atomic::AtomicU64::new(0) },
        })
    }
    // The host fixture completes reclaim synchronously; no shrink is pending.
    pub fn check_shrink(&self, _inode: u32) -> Result<(), &'static str> { Ok(()) }
    fn check_data_io(&self, _inode: u32) -> Result<(), &'static str> { Ok(()) }


    pub fn read_file_range_coherent(&self, _ino: u32, inode: &Ext2Inode, offset: u64, length: usize) -> Result<Vec<u8>, &'static str> {
        // This harness has no resident mapped pages to overlay.
        self.read_file_range(inode, offset, length)
    }
    pub fn write_file_range(&mut self, ino: u32, offset: u64, bytes: &[u8]) -> Result<usize, &'static str> {
        self.write_file_range_as(ino, offset, bytes, false)
    }
    // Disk-only counterpart of Ext2Fs::update_atime; the relatime predicate is
    // the production Ext2Inode::needs_atime_update shared by this harness.
    pub fn update_atime(&mut self, ino: u32) -> Result<(), &'static str> {
        if self.is_read_only() { return Ok(()); }
        let mut inode = self.read_inode(ino)?;
        if inode.needs_atime_update() {
            inode.i_atime = crate::time::current_unix_time() as u32;
            self.write_inode_disk(ino, &inode)?;
        }
        Ok(())
    }
    pub fn begin_resize_file_as(&mut self, ino: u32, size: u64, unprivileged: bool) -> Result<Option<ShrinkTicket>, &'static str> {
        self.ensure_writable()?;
        self.resize_file_disk(ino, size, unprivileged).map(|progress| progress.map(|p| ShrinkTicket(ino, p)))
    }

    pub fn begin_give_back(&mut self, ino: u32) -> Result<Option<ShrinkTicket>, &'static str> {
        self.ensure_writable()?;
        Ok(self.given_up(Some(ino))?.map(|(ino, progress)| ShrinkTicket(ino, progress)))
    }

    /// What the service's pass takes over of the preallocations that were given up.
    pub fn host_given_up(&mut self) -> Vec<(u32, ShrinkTicket)> {
        core::iter::from_fn(|| self.given_up(None).unwrap()).map(|(ino, progress)| (ino, ShrinkTicket(ino, progress))).collect()
    }

    /// One step of a shrink that its caller has left to the service: whether it
    /// was the last one, or what the file's writers are told meanwhile.
    pub fn advance_host_shrink(&mut self, ticket: ShrinkTicket) -> Result<bool, (&'static str, ShrinkTicket)> {
        let ShrinkTicket(ino, progress) = ticket;
        let mut pending = reclaim::PendingShrink::new(progress, alloc::sync::Weak::new());
        self.host_room();
        let mut result = pending.advance(self, ino, &mut 128);
        if matches!(result, Err(reclaim::ReclaimError::Barrier)) && self.sync().is_ok() {
            result = pending.advance(self, ino, &mut 128);
        }
        if matches!(result, Err(reclaim::ReclaimError::Barrier)) { pending.delay(); }
        assert_eq!(pending.holds_writers(), result.is_ok(), "a step that has to wait holds others up, or one that need not does not");
        result.map_err(|_| (pending.reason(), ShrinkTicket(ino, pending.into_progress())))
    }

    pub fn finish_host_shrink(&mut self, ticket: ShrinkTicket) -> Result<(), &'static str> {
        let ShrinkTicket(ino, mut progress) = ticket;
        while !self.host_finish(&mut progress, ino, &mut 128).map_err(|_| "Failed to reclaim resized suffix")? {}
        Ok(())
    }

    /// One step, with the room and the barrier that the kernel waits for without
    /// the guard.
    pub(crate) fn host_finish(&mut self, work: &mut reclaim::Reclaim, ino: u32, budget: &mut usize) -> Result<bool, reclaim::ReclaimError> {
        loop {
            self.host_room();
            match work.finish(self, ino, budget) {
                Err(reclaim::ReclaimError::Barrier) => self.sync().map_err(|_| reclaim::ReclaimError::Retry)?,
                result => return result,
            }
        }
    }

    /// Whether the finalizer leaves this file without a name as it is.
    pub fn host_leaves(&self, ino: u32) -> bool {
        matches!(reclaim::Reclaim::prepare(self, ino), Err(reclaim::ReclaimError::Abandon(_)))
    }

    pub fn host_gone(&self, ino: u32) -> Gone {
        Gone(ino, reclaim::Reclaim::prepare(self, ino).ok().unwrap())
    }

    /// Whether all of it is given back, and not stopped by an error.
    pub fn give_back(&mut self, gone: &mut Gone) -> bool {
        loop {
            match self.host_finish(&mut gone.1, gone.0, &mut 128) {
                Ok(false) => {}
                done => return done.is_ok(),
            }
        }
    }

    /// What the finalizer does once a file has no name and nobody has it open.
    /// On a damaged disk it may fail, but it ends.
    pub fn host_reclaim(&mut self, ino: u32) {
        let Ok(mut work) = reclaim::Reclaim::prepare(self, ino) else { return };
        for _ in 0..1 << 16 {
            match self.host_finish(&mut work, ino, &mut 256) {
                Ok(false) => {}
                Ok(true) | Err(_) => return,
            }
        }
        panic!("the reclaim of inode {ino} does not end");
    }

    /// One turn of the service for files without a name, which share its budget.
    pub fn host_turn(&mut self, gone: &mut Vec<Gone>, budget: usize) {
        let mut budget = budget;
        gone.retain_mut(|gone| !self.host_finish(&mut gone.1, gone.0, &mut budget).ok().unwrap());
    }

    /// After a replay each bitmap is as its group's descriptor says: its checksum, and how
    /// much is free. This leaves the cache, which all tests share, to others.
    pub fn host_check_maps(device: Box<dyn crate::block::BlockDevice>, what: &str) {
        let claim = crate::block::claims::Claim::mount(device.extent()).unwrap();
        let device = mount_device::MountDevice::new(device, claim, host_stopped(), false);
        let (sb, block_groups, _) = journal::open(&device, false).unwrap();
        let mut map = vec![0; sb.block_size()];
        for (index, group) in block_groups.iter().enumerate() {
            let before = index as u32 * sb.s_blocks_per_group + sb.s_first_data_block;
            let blocks = (sb.s_blocks_count - before).min(sb.s_blocks_per_group);
            for (inodes, count, free) in [(false, blocks, group.bg_free_blocks_count), (true, sb.s_inodes_per_group, group.bg_free_inodes_count)] {
                assert!(groups::read_map(&device, &sb, &block_groups, index, inodes, &mut map).unwrap(),
                    "{what}: the checksum of a map of group {index}, inodes: {inodes}");
                let clear = (0..count).filter(|bit| map[*bit as usize / 8] & 1 << (bit % 8) == 0).count();
                assert_eq!(clear, usize::from(free), "{what}: what is free in group {index}, inodes: {inodes}");
            }
        }
    }

    pub fn host_new(device: Box<dyn crate::block::BlockDevice>, superblock: Ext2Superblock, block_groups: Vec<Ext2BlockGroupDesc>) -> Self {
        // An earlier test's disk can have been at the same address.
        reclaim::forget(device.as_ref());
        let claim = crate::block::claims::Claim::mount(device.extent()).unwrap();
        let stopped = host_stopped();
        let device = mount_device::MountDevice::new(device, claim, stopped.clone(), true);
        Self::host_of(device, stopped, superblock, block_groups)
    }
    fn host_of(device: mount_device::MountDevice, stopped: alloc::sync::Arc<Stopped>, superblock: Ext2Superblock, block_groups: Vec<Ext2BlockGroupDesc>) -> Self {
        Self { device: HostDevice::Mount(Box::new(device)), stopped, superblock, block_groups, unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0), live_inodes: LiveInodes, dir_names: dir_names::DirNames::new(), namespace: generation::Namespace::RAW }
    }
    /// Hold back up to `room` bytes of writes, as every mount of the kernel does.
    pub fn host_hold_back(self, room: usize) -> Self {
        let step = disk_write::step_blocks(&self.superblock, self.block_groups.len());
        self.host_hold_back_in(room, step)
    }
    /// The same with steps of at most `step` blocks.
    pub fn host_hold_back_in(mut self, room: usize, step: usize) -> Self {
        if let HostDevice::Mount(device) = &mut self.device {
            device.host_hold_back(room, self.superblock.block_size(), step);
        }
        assert!(self.device.holds_back());
        self
    }
    /// A mount as the kernel makes it, or why there is none.
    pub fn host_open(device: Box<dyn crate::block::BlockDevice>, noload: bool) -> Result<Self, &'static str> {
        let mut fs = Self::host_replay(device, noload)?;
        if fs.device.has_log() { fs.mark_dirty()?; }
        Ok(fs)
    }

    /// The part of a mount that puts the disk in order, before it begins to write.
    pub fn host_replay(device: Box<dyn crate::block::BlockDevice>, noload: bool) -> Result<Self, &'static str> {
        reclaim::forget(device.as_ref());
        let claim = crate::block::claims::Claim::mount(device.extent()).unwrap();
        let stopped = host_stopped();
        let mut device = mount_device::MountDevice::new(device, claim, stopped.clone(), true);
        let (superblock, block_groups, overlay) = journal::open(&device, noload)?;
        device.overlay = overlay;
        if superblock.has_journal() && superblock.access() == Access::Write {
            device.host_hold_back(HOST_ROOM.get(), superblock.block_size(), disk_write::step_blocks(&superblock, block_groups.len()));
        }
        if superblock.access() == Access::Write {
            journal::prepare(&mut device, &superblock, &block_groups)?;
        }
        if superblock.access() == Access::Read {
            device.set_read_only(true);
        }
        let mut fs = Self::host_of(device, stopped, superblock, block_groups);
        fs.end_orphans()?;
        Ok(fs)
    }

    /// The end of a mount as the kernel makes it, in the state that was found.
    pub fn host_unmount(&mut self) -> Result<(), &'static str> {
        self.settle(self.superblock.s_state)?;
        self.device.set_read_only(true);
        Ok(())
    }
    /// Lay down a fixture directory's records, block by block.
    pub fn write_directory_for_host(&self, ino: u32, data: &[u8]) -> Result<(), &'static str> {
        let inode = self.read_inode(ino)?;
        let size = self.superblock.block_size();
        for (index, records) in data.chunks(size).enumerate() {
            let block = file::get_block_num(self.device.as_ref(), &inode, &self.superblock, index as u32)
                .map_err(|_| "map")?
                .ok_or("unmapped directory block")?;
            file::write_ext2_block(self.device.as_ref(), block, size, records).map_err(|_| "write")?;
        }
        Ok(())
    }
    /// The kernel's mount stops writing here; the harness disk has no write
    /// fence, so a test reads the disk to see what a failure left.
    fn fail_writes(&mut self) {
        if self.device.is_journaled() { self.stopped.enter("A test left the tree in pieces"); }
    }
    pub fn check_written(&self) -> Result<(), &'static str> {
        if self.stopped.is_set() { Err("Filesystem has errors; refusing clean shutdown") } else { Ok(()) }
    }
    pub fn dirty_handles(&self) -> Result<Vec<live_inode::FileHandle>, &'static str> { Ok(Vec::new()) }

    pub fn sync(&self) -> Result<(), &'static str> {
        self.device.close();
        self.device.flush().map_err(|_| "flush")?;
        self.durable_epoch.fetch_add(1, core::sync::atomic::Ordering::Release);
        Ok(())
    }

    /// The kernel's barrier waits without the guard; there is none here.
    pub fn barrier(&self) -> HostBarrier { HostBarrier(self.sync()) }

    pub fn write_epoch(&self) -> u64 {
        self.durable_epoch.load(core::sync::atomic::Ordering::Acquire)
    }
    /// Nothing is written here while a barrier runs, so each ends an epoch.
    pub fn is_durable(&self, epoch: u64) -> bool { epoch < self.write_epoch() }
    pub fn read_inode(&self, ino: u32) -> Result<Ext2Inode, &'static str> {
        Ext2Inode::read_from(
            self.device.as_ref(),
            ino,
            &self.superblock,
            &self.block_groups,
        )
        .map_err(|error| match error {
            crate::block::BlockError::OutOfMemory => "No memory for inode read",
            _ => "read",
        })
    }
    fn write_inode_disk(&self, ino: u32, inode: &Ext2Inode) -> Result<(), &'static str> {
        inode
            .write_to(self.device.as_ref(), ino, &self.superblock, &self.block_groups)
            .map_err(|_| "write")
    }
    pub fn write_inode(&mut self, ino: u32, inode: &Ext2Inode) -> Result<(), &'static str> {
        self.write_inode_as(ino, inode, inode::Behind::Stays, None)
    }
    pub(crate) fn write_inode_as(&mut self, ino: u32, inode: &Ext2Inode, behind: inode::Behind, held: Option<&mut Vec<u8>>) -> Result<(), &'static str> {
        inode
            .write_with(self.device.as_ref(), ino, &self.superblock, &self.block_groups, behind, held)
            .map_err(|_| "write")
    }
}
#[cfg(test)]
pub(crate) mod reclaim_checks {
    use super::*;
    use crate::block;
    use std::sync::{Arc, Mutex};
    struct Disk {
        data: Arc<Mutex<Vec<u8>>>,
        fail: Arc<Mutex<Option<u64>>>,
    }
    impl block::BlockDevice for Disk {
        fn read_block(&self, b: u64, out: &mut [u8]) -> Result<(), block::BlockError> {
            let i = b as usize * 512;
            out.copy_from_slice(&self.data.lock().unwrap()[i..i + out.len()]);
            Ok(())
        }
        fn write_block(&self, b: u64, input: &[u8]) -> Result<(), block::BlockError> {
            let i = b as usize * 512;
            self.data.lock().unwrap()[i..i + input.len()].copy_from_slice(input);
            let mut fail = self.fail.lock().unwrap();
            if *fail == Some(b) {
                *fail = None;
                return Err(block::BlockError::IoError);
            }
            Ok(())
        }
        fn block_size(&self) -> usize {
            512
        }
        fn num_blocks(&self) -> u64 {
            4096
        }
        fn flush(&self) -> Result<(), block::BlockError> {
            Ok(())
        }
    }
    struct BarrierDisk {
        disk: Disk,
        flushes: Arc<core::sync::atomic::AtomicUsize>,
        fail_flush: Arc<core::sync::atomic::AtomicBool>,
    }
    impl block::BlockDevice for BarrierDisk {
        fn read_block(&self, b: u64, out: &mut [u8]) -> Result<(), block::BlockError> {
            block::BlockDevice::read_block(&self.disk, b, out)
        }
        fn write_block(&self, b: u64, input: &[u8]) -> Result<(), block::BlockError> {
            block::BlockDevice::write_block(&self.disk, b, input)
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 4096 }
        fn flush(&self) -> Result<(), block::BlockError> {
            self.flushes.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if self.fail_flush.load(core::sync::atomic::Ordering::Relaxed) {
                Err(block::BlockError::IoError)
            } else { Ok(()) }
        }
    }

    type BarrierFixture = (Ext2Fs, Arc<Mutex<Vec<u8>>>, Arc<core::sync::atomic::AtomicUsize>, Arc<core::sync::atomic::AtomicBool>);
    fn two_orphans() -> BarrierFixture {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_free_blocks_count = 510;
        sb.s_inodes_count = 128;
        sb.s_free_inodes_count = 126;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        group.bg_block_bitmap = 3;
        group.bg_inode_bitmap = 4;
        group.bg_free_blocks_count = 510;
        group.bg_free_inodes_count = 126;
        {
            let mut bytes = data.lock().unwrap();
            bytes[3 * 4096 + 2] = 0x30;
            bytes[4 * 4096] = 3;
        }
        let flushes = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        let fail_flush = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let mut fs = Ext2Fs {
            stopped: host_stopped(), device: HostDevice::bare(Box::new(BarrierDisk {
                disk: Disk { data: data.clone(), fail: Arc::new(Mutex::new(None)) },
                flushes: flushes.clone(), fail_flush: fail_flush.clone(),
            })),
            superblock: sb, block_groups: vec![group],
            unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0),
            live_inodes: LiveInodes,
            dir_names: dir_names::DirNames::new(),
            namespace: generation::Namespace::RAW,
        };
        for ino in 1..=2 {
            let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
            inode.i_links_count = 0;
            inode.i_size = 4096;
            inode.i_blocks = 8;
            inode.i_block[0] = 19 + ino;
            fs.write_inode(ino, &inode).unwrap();
        }
        (fs, data, flushes, fail_flush)
    }

    fn allocated_pair(data: &Arc<Mutex<Vec<u8>>>) -> (u8, u8) {
        let bytes = data.lock().unwrap();
        (bytes[3 * 4096 + 2], bytes[4 * 4096])
    }

    struct BitmapDisk {
        disk: Disk,
        bitmap_writes: Arc<core::sync::atomic::AtomicUsize>,
        barriers: Arc<core::sync::atomic::AtomicUsize>,
    }
    impl block::BlockDevice for BitmapDisk {
        fn read_block(&self, b: u64, out: &mut [u8]) -> Result<(), block::BlockError> {
            self.disk.read_block(b, out)
        }
        fn write_block(&self, b: u64, input: &[u8]) -> Result<(), block::BlockError> {
            if (24..32).contains(&b) {
                assert!(self.barriers.load(core::sync::atomic::Ordering::Relaxed) > 0,
                    "bitmap release preceded the pointer-detachment barrier");
                self.bitmap_writes.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            self.disk.write_block(b, input)
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 4096 }
        fn flush(&self) -> Result<(), block::BlockError> {
            self.barriers.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
    }

    type TailFixture = (Ext2Fs, Arc<Mutex<Vec<u8>>>, Arc<Mutex<Option<u64>>>, Arc<core::sync::atomic::AtomicUsize>);
    fn populated_orphan_tail() -> TailFixture {
        let (mut fs, data, _, _) = two_orphans();
        fs.superblock.s_free_blocks_count = 446;
        fs.block_groups[0].bg_free_blocks_count = 446;
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_links_count = 0;
        inode.i_size = 76 * 4096;
        inode.i_blocks = 65 * 8;
        inode.i_block[12] = 20;
        {
            let mut bytes = data.lock().unwrap();
            bytes[3 * 4096..4 * 4096].fill(0);
            for block in [20, 21].into_iter().chain(100..164) {
                bytes[3 * 4096 + block / 8] |= 1 << (block % 8);
            }
            bytes[20 * 4096..21 * 4096].fill(0);
            for index in 0..64 {
                bytes[20 * 4096 + index * 4..20 * 4096 + index * 4 + 4]
                    .copy_from_slice(&(100 + index as u32).to_le_bytes());
            }
        }
        fs.write_inode(1, &inode).unwrap();
        let fail = Arc::new(Mutex::new(None));
        let writes = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        fs.device = HostDevice::bare(Box::new(BitmapDisk {
            disk: Disk { data: data.clone(), fail: fail.clone() },
            bitmap_writes: writes.clone(),
            barriers: Arc::new(core::sync::atomic::AtomicUsize::new(0)),
        }));
        (fs, data, fail, writes)
    }

    #[test]
    fn orphan_tail_coalesces_bitmap_writes_within_the_transition_budget() {
        let (mut fs, data, _, writes) = populated_orphan_tail();
        let mut progress = reclaim::Reclaim::prepare(&fs, 1).ok().unwrap();
        let mut budget = 64;
        assert!(!fs.host_finish(&mut progress, 1, &mut budget).ok().unwrap());
        assert_eq!(budget, 0);
        assert_eq!(writes.load(core::sync::atomic::Ordering::Relaxed), 8,
            "one staged tail in one group must publish its 4 KiB bitmap once");
        assert_eq!(fs.statfs().free_blocks, 510);
        let bytes = data.lock().unwrap();
        for block in 100..164 { assert_eq!(bytes[3 * 4096 + block / 8] & (1 << (block % 8)), 0); }
        assert_eq!(bytes[3 * 4096 + 2] & 0x30, 0x30, "pointer block and other inode still own their bits");
    }

    #[test]
    fn orphan_bitmap_batch_resumes_with_a_smaller_budget_and_a_new_allocation() {
        let (mut fs, data, fail, _) = populated_orphan_tail();
        let mut progress = reclaim::Reclaim::prepare(&fs, 1).ok().unwrap();
        *fail.lock().unwrap() = Some(24);
        assert!(matches!(fs.host_finish(&mut progress, 1, &mut 64), Err(reclaim::ReclaimError::Retry)));
        assert_eq!(fs.statfs().free_blocks, 446, "failed bitmap publication posted counts");
        // Another operation allocates an unrelated bit after the guard release.
        data.lock().unwrap()[3 * 4096 + 250 / 8] |= 1 << (250 % 8);
        fs.superblock.s_free_blocks_count -= 1;
        fs.block_groups[0].bg_free_blocks_count -= 1;
        let mut budget = 1;
        assert!(!fs.host_finish(&mut progress, 1, &mut budget).ok().unwrap());
        assert_eq!(budget, 0);
        assert_eq!(fs.statfs().free_blocks, 446, "resume exceeded the new transition budget");
        while !fs.host_finish(&mut progress, 1, &mut 7).ok().unwrap() {}
        assert_eq!(fs.statfs().free_blocks, 510);
        assert_eq!(fs.statfs().free_inodes, 127);
        assert_ne!(data.lock().unwrap()[3 * 4096 + 250 / 8] & (1 << (250 % 8)), 0,
            "resuming a partial write overwrote a later allocation");
    }

    #[test]
    fn two_orphan_detachments_share_one_barrier_before_bitmap_release() {
        let (mut fs, data, flushes, _) = two_orphans();
        let mut a = reclaim::Reclaim::prepare(&fs, 1).ok().expect("first orphan");
        let mut b = reclaim::Reclaim::prepare(&fs, 2).ok().expect("second orphan");
        assert!(a.stage(&fs, 1, &mut 128).ok().expect("stage first"));
        assert!(b.stage(&fs, 2, &mut 128).ok().expect("stage second"));
        assert_eq!(allocated_pair(&data), (0x30, 3));
        for ino in 1..=2 {
            let pointers = fs.read_inode(ino).unwrap().i_block;
            assert_eq!(pointers, [0; 15]);
        }
        fs.sync().unwrap();
        assert!(fs.host_finish(&mut a, 1, &mut 128).ok().expect("free first"));
        assert!(fs.host_finish(&mut b, 2, &mut 128).ok().expect("free second"));
        assert_eq!(flushes.load(core::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(allocated_pair(&data), (0, 0));
        let counts = (fs.superblock.s_free_blocks_count, fs.superblock.s_free_inodes_count);
        assert_eq!(counts, (512, 128));
    }

    #[test]
    fn failed_shared_barrier_keeps_both_orphans_allocated_until_success() {
        let (mut fs, data, flushes, fail_flush) = two_orphans();
        let mut a = reclaim::Reclaim::prepare(&fs, 1).ok().expect("first orphan");
        let mut b = reclaim::Reclaim::prepare(&fs, 2).ok().expect("second orphan");
        a.stage(&fs, 1, &mut 128).ok().expect("stage first");
        b.stage(&fs, 2, &mut 128).ok().expect("stage second");
        fail_flush.store(true, core::sync::atomic::Ordering::Relaxed);
        assert!(fs.sync().is_err());
        assert!(fs.host_finish(&mut a, 1, &mut 128).is_err());
        assert!(fs.host_finish(&mut b, 2, &mut 128).is_err());
        assert_eq!(allocated_pair(&data), (0x30, 3));
        let counts = (fs.superblock.s_free_blocks_count, fs.superblock.s_free_inodes_count);
        assert_eq!(counts, (510, 126));
        fail_flush.store(false, core::sync::atomic::Ordering::Relaxed);
        assert!(fs.host_finish(&mut a, 1, &mut 128).ok().expect("free first after recovery"));
        assert!(fs.host_finish(&mut b, 2, &mut 128).ok().expect("free second after recovery"));
        assert_eq!(flushes.load(core::sync::atomic::Ordering::Relaxed), 4);
        assert_eq!(allocated_pair(&data), (0, 0));
        let counts = (fs.superblock.s_free_blocks_count, fs.superblock.s_free_inodes_count);
        assert_eq!(counts, (512, 128));
    }

    #[test]
    fn orphan_staging_spends_the_shared_budget_before_detaching_more_blocks() {
        let (mut fs, data, _, _) = two_orphans();
        let mut inode = fs.read_inode(1).unwrap();
        inode.i_block[12] = 30;
        inode.i_size = 82 * 4096;
        inode.i_blocks = 72 * 8;
        fs.write_inode(1, &inode).unwrap();
        {
            let mut bytes = data.lock().unwrap();
            for (i, block) in (40u32..110).enumerate() {
                bytes[30 * 4096 + i * 4..30 * 4096 + i * 4 + 4]
                    .copy_from_slice(&block.to_le_bytes());
            }
            for block in core::iter::once(30u32).chain(40..110) {
                bytes[3 * 4096 + block as usize / 8] |= 1 << (block % 8);
            }
        }
        fs.block_groups[0].bg_free_blocks_count = 439;
        fs.superblock.s_free_blocks_count = 439;
        let mut a = reclaim::Reclaim::prepare(&fs, 1).ok().unwrap();
        let mut b = reclaim::Reclaim::prepare(&fs, 2).ok().unwrap();
        let mut budget = 10;
        assert!(a.stage(&fs, 1, &mut budget).ok().unwrap());
        assert_eq!(budget, 0);
        assert!(!b.stage(&fs, 2, &mut budget).ok().unwrap());
        let b_pointer = fs.read_inode(2).unwrap().i_block[0];
        assert_eq!(b_pointer, 21);
        fs.sync().unwrap();
        assert!(!fs.host_finish(&mut a, 1, &mut 128).ok().unwrap());
        let free = fs.block_groups[0].bg_free_blocks_count;
        assert_eq!(free, 449);
        while !fs.host_finish(&mut a, 1, &mut 128).ok().unwrap() {}
        assert!(fs.host_finish(&mut b, 2, &mut 128).ok().unwrap());
        let free = fs.block_groups[0].bg_free_blocks_count;
        assert_eq!(free, 512);
    }

    #[test]
    fn full_disk_write_returns_enospc() {
        use crate::{fs::errno::Errno, syscall::errno::ENOSPC};
        // Exercise the production allocator, disk-write publication and errno
        // boundary used by write and pwrite, at direct and indirect offsets.
        for (offset, free) in [(0, 0), (12 * 4096, 0), (12 * 4096, 1)] {
            let (mut fs, data, _, _) = two_orphans();
            fs.write_inode(1, &Ext2Inode::new_regular_file(0o600, 0, 0)).unwrap();
            data.lock().unwrap()[3 * 4096..4 * 4096].fill(0xff);
            if free == 1 {
                // Enough for the data block, but not its indirect pointer block.
                data.lock().unwrap()[3 * 4096 + 5] &= !1;
            }
            fs.block_groups[0].bg_free_blocks_count = free;
            fs.superblock.s_free_blocks_count = free as u32;
            let error = fs.write_file_range_disk(1, offset, &[0x5a], false, false).unwrap_err();
            assert_eq!(errno::errno(error), Errno(ENOSPC), "offset {offset}: {error}");
            assert_eq!(fs.read_inode(1).unwrap().size(), 0);
        }
    }

    /// A reclaim that finds no memory waits, which it cannot do for the length
    /// of a write, as the write holds the mount.
    #[test]
    fn a_write_to_a_full_disk_leaves_no_blocks_to_reclaim() {
        let (mut fs, data, _, _) = two_orphans();
        fs.write_inode(1, &Ext2Inode::new_regular_file(0o600, 0, 0)).unwrap();
        data.lock().unwrap()[3 * 4096..3 * 4096 + 3].copy_from_slice(&[0xff, 0xff, 0x3f]);
        fs.block_groups[0].bg_free_blocks_count = 2;
        file::REFUSE_TAIL_BATCH.with(|refuse| refuse.set(true));
        let _ = fs.write_file_range_disk(1, 0, &[0x5a; 4 * 4096], false, false);
        assert!(file::REFUSE_TAIL_BATCH.with(|refuse| refuse.replace(false)), "the write reclaimed under its guard");
    }

    #[test]
    fn fallocate_reserves_holes_without_replacing_file_bytes() {
        const BLOCK: u64 = 4096;
        let (mut fs, data, _, _) = two_orphans();
        {
            let mut bytes = data.lock().unwrap();
            // The orphan fixture allocates its data blocks only. Mark its
            // metadata blocks used too before exercising the allocator.
            bytes[3 * 4096..3 * 4096 + 3].copy_from_slice(&[0xff, 0xff, 0x3f]);
        }
        fs.block_groups[0].bg_free_blocks_count = 490;
        fs.superblock.s_free_blocks_count = 490;
        let mut inode = fs.read_inode(1).unwrap();
        inode.i_block[0] = 0;
        inode.i_block[1] = 20;
        inode.i_size = BLOCK as u32;
        fs.write_inode(1, &inode).unwrap();
        fs.write_file_range(1, BLOCK, b"keep").unwrap();
        let free = fs.statfs().free_blocks;
        let start = BLOCK - 1;
        let len = 2 * BLOCK;
        // A failed extending write may have reached the device past EOF.
        data.lock().unwrap()[20 * 4096 + 4..21 * 4096].fill(0x5a);
        let mut allocation = write::Preallocation::new(&mut fs, 1, start, len).unwrap();
        assert!(allocation.advance(&mut fs, 1, 0, false).unwrap());
        let inode = fs.read_inode(1).unwrap();
        assert_eq!(inode.size(), start + len);
        assert_eq!(fs.statfs().free_blocks, free - 2);
        assert_eq!(fs.read_file_range(&inode, start, 6).unwrap(), b"\0keep\0");
        assert_eq!(fs.read_file_range(&inode, 2 * BLOCK, 1).unwrap(), b"\0");
        // A write into the formerly sparse block still succeeds on a full disk.
        data.lock().unwrap()[3 * 4096..4 * 4096].fill(0xff);
        fs.block_groups[0].bg_free_blocks_count = 0;
        fs.superblock.s_free_blocks_count = 0;
        assert_eq!(fs.write_file_range(1, 2 * BLOCK + 5, b"new").unwrap(), 3);
        assert_eq!(fs.read_inode(1).unwrap().size(), start + len);
    }

    #[test]
    fn fallocate_yields_with_old_eof_and_rechecks_after_truncate() {
        const BLOCK: u64 = 4096;
        let (mut fs, data, _, _) = two_orphans();
        data.lock().unwrap()[3 * 4096..3 * 4096 + 3].copy_from_slice(&[0xff, 0xff, 0x3f]);
        fs.block_groups[0].bg_free_blocks_count = 490;
        fs.superblock.s_free_blocks_count = 490;
        let mut inode = fs.read_inode(1).unwrap();
        inode.i_block[0] = 20;
        inode.i_block[1] = 0;
        inode.i_size = 1;
        fs.write_inode(1, &inode).unwrap();
        data.lock().unwrap()[20 * 4096..21 * 4096].fill(0x5a);
        let free = fs.statfs().free_blocks;
        let end = 24 * BLOCK;
        let mut allocation = write::Preallocation::new(&mut fs, 1, 0, end).unwrap();

        assert!(!allocation.advance(&mut fs, 1, 0, false).unwrap());
        let batch = fs.read_inode(1).unwrap();
        assert_eq!(batch.size(), 1, "an interrupted batch must preserve EOF");
        assert!(fs.statfs().free_blocks < free, "the batch must make progress");
        assert!(fs.statfs().free_blocks > free - 24, "one batch must leave work to do");

        // Model a truncate between mount-guard acquisitions, followed by retry.
        let mut reclaim = fs.resize_file_disk(1, 0, false).unwrap().unwrap();
        reclaim.stage(&fs, 1, &mut 128).ok().unwrap();
        fs.sync().unwrap();
        assert!(fs.host_finish(&mut reclaim, 1, &mut 128).ok().unwrap());
        while !allocation.advance(&mut fs, 1, 1, false).unwrap() {}
        let inode = fs.read_inode(1).unwrap();
        assert_eq!(inode.size(), end);
        assert_eq!(fs.statfs().free_blocks, free - 24);
    }

    // E1-15 review C5: a truncate publishes its shorter EOF before it
    // reclaims the suffix. A refused tail batch is retried, not reported as
    // the I/O failure that makes the truncate fail after it took effect. It is
    // not reported as more work either, for which everyone would wait as long
    // as memory is short.
    #[test]
    fn refused_tail_batch_is_retried_after_the_eof_moved() {
        const BLOCK: u64 = 4096;
        let (mut fs, data, _, _) = two_orphans();
        data.lock().unwrap()[3 * 4096..3 * 4096 + 3].copy_from_slice(&[0xff, 0xff, 0x3f]);
        fs.block_groups[0].bg_free_blocks_count = 490;
        fs.superblock.s_free_blocks_count = 490;
        let mut inode = fs.read_inode(1).unwrap();
        inode.i_block[0] = 20;
        inode.i_block[1] = 0;
        inode.i_size = BLOCK as u32;
        fs.write_inode(1, &inode).unwrap();
        let free = fs.statfs().free_blocks;
        let reclaim = fs.resize_file_disk(1, 0, false).unwrap().unwrap();
        assert_eq!(fs.read_inode(1).unwrap().size(), 0, "the shrink did not publish its EOF");
        let owner = Arc::new(());
        let mut pending = reclaim::PendingShrink::new(reclaim, Arc::downgrade(&owner));
        for _ in 0..3 {
            file::REFUSE_TAIL_BATCH.with(|refuse| refuse.set(true));
            let refused = pending.advance(&mut fs, 1, &mut 128);
            assert!(!file::REFUSE_TAIL_BATCH.with(|refuse| refuse.get()), "the reclaim took no tail batch");
            assert!(matches!(refused, Err(reclaim::ReclaimError::NoMemory)), "a refused tail batch is told as something else");
        }
        assert!(pending.holds_writers(), "another change came before the caller gave up");
        drop(owner);
        assert!(!pending.holds_writers(), "every writer waits until there is memory");
        assert_eq!(errno::errno(pending.reason()).0, crate::syscall::errno::ENOMEM);
        assert!(matches!(pending.advance(&mut fs, 1, &mut 128), Err(reclaim::ReclaimError::Barrier)));
        fs.sync().unwrap();
        assert!(pending.advance(&mut fs, 1, &mut 128).ok().unwrap(), "the retry did not finish");
        assert_eq!(fs.statfs().free_blocks, free + 1, "the suffix block was not freed");
    }

    #[test]
    fn pending_orphans_release_exhausted_space_for_the_next_allocation() {
        let (mut fs, data, _, _) = two_orphans();
        data.lock().unwrap()[3 * 4096..4 * 4096].fill(0xff);
        fs.block_groups[0].bg_free_blocks_count = 0;
        fs.superblock.s_free_blocks_count = 0;
        assert_eq!(allocate_block(fs.device.as_ref(), &fs.superblock, &mut fs.block_groups),
            Err("No free blocks available"));
        let mut a = reclaim::Reclaim::prepare(&fs, 1).ok().unwrap();
        let mut b = reclaim::Reclaim::prepare(&fs, 2).ok().unwrap();
        let mut staging = 128;
        a.stage(&fs, 1, &mut staging).ok().unwrap();
        b.stage(&fs, 2, &mut staging).ok().unwrap();
        fs.sync().unwrap();
        assert!(fs.host_finish(&mut a, 1, &mut 128).ok().unwrap());
        assert!(fs.host_finish(&mut b, 2, &mut 128).ok().unwrap());
        let first = allocate_block(fs.device.as_ref(), &fs.superblock, &mut fs.block_groups).unwrap();
        let second = allocate_block(fs.device.as_ref(), &fs.superblock, &mut fs.block_groups).unwrap();
        assert_eq!((first, second), (20, 21));
        let free = fs.block_groups[0].bg_free_blocks_count;
        assert_eq!(free, 0);
    }

    #[test]
    fn linked_inode_is_not_reclaimed() {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_inodes_count = 128;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        let mut fs = Ext2Fs {
            stopped: host_stopped(), device: HostDevice::bare(Box::new(Disk {
                data,
                fail: Arc::new(Mutex::new(None)),
            })),
            superblock: sb,
            block_groups: vec![group],
            unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0),
            live_inodes: LiveInodes,
            dir_names: dir_names::DirNames::new(),
            namespace: generation::Namespace::RAW,
        };
        fs.write_inode(1, &Ext2Inode::new_regular_file(0o600, 0, 0))
            .unwrap();
        match reclaim::Reclaim::prepare(&fs, 1) {
            Err(reclaim::ReclaimError::Abandon(reason)) => assert_eq!(reason, "inode is linked"),
            _ => panic!("linked inode accepted"),
        }
    }
    #[test]
    fn orphan_directory_releases_inode_bitmap() {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_inodes_count = 128;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        group.bg_inode_bitmap = 4;
        group.bg_free_inodes_count = 127;
        group.bg_used_dirs_count = 1;
        data.lock().unwrap()[4 * 4096] = 1;
        let mut fs = Ext2Fs { stopped: host_stopped(), device: HostDevice::bare(Box::new(Disk { data: data.clone(),
            fail: Arc::new(Mutex::new(None)) })), superblock: sb, block_groups: vec![group], unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0), live_inodes: LiveInodes, dir_names: dir_names::DirNames::new(), namespace: generation::Namespace::RAW };
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_mode = EXT2_S_IFDIR | 0o700;
        // remove_directory commits the namespace and zero-link inode before
        // handing it to the finalizer; exercise that finalizer here.
        inode.i_links_count = 0;
        fs.write_inode(1, &inode).unwrap();
        let mut progress = reclaim::Reclaim::prepare(&fs, 1).ok().expect("prepare orphan directory");
        assert!(fs.host_finish(&mut progress, 1, &mut 1).ok().expect("reclaim empty directory"));
        assert_eq!(data.lock().unwrap()[4 * 4096], 0);
        let free = fs.block_groups[0].bg_free_inodes_count;
        assert_eq!(free, 128);
        let directories = fs.block_groups[0].bg_used_dirs_count;
        assert_eq!(directories, 0);
        let links = fs.read_inode(1).unwrap().i_links_count;
        assert_eq!(links, 0);
    }
    #[test]
    fn edit_only_shrink_drops_wild_child_and_rebuilds_sector_count() {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_inodes_count = 128;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_block[0] = 100;
        inode.i_block[12] = 20;
        inode.i_file_acl = 50;
        inode.i_size = 13 * 4096;
        inode.i_blocks = 99 * 8;
        {
            let mut bytes = data.lock().unwrap();
            bytes[20 * 4096..20 * 4096 + 4].copy_from_slice(&101u32.to_le_bytes());
            bytes[20 * 4096 + 4..20 * 4096 + 8].copy_from_slice(&512u32.to_le_bytes());
        }
        let mut fs = Ext2Fs { stopped: host_stopped(), device: HostDevice::bare(Box::new(Disk { data: data.clone(),
            fail: Arc::new(Mutex::new(None)) })), superblock: sb, block_groups: vec![group], unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0), live_inodes: LiveInodes, dir_names: dir_names::DirNames::new(), namespace: generation::Namespace::RAW };
        fs.write_inode(1, &inode).unwrap();
        let mut progress = reclaim::Reclaim::shrink(inode, 13, fs.sound_map(1, &inode).unwrap());
        inode.i_links_count = 2;
        inode.i_mtime = 42;
        fs.write_inode(1, &inode).unwrap();
        assert!(fs.host_finish(&mut progress, 1, &mut 128).unwrap_or(false));
        let inode = fs.read_inode(1).unwrap();
        let sectors = inode.i_blocks;
        let links = inode.i_links_count;
        let mtime = inode.i_mtime;
        assert_eq!((sectors, links, mtime), (4 * 8, 2, 42));
        assert_eq!(&data.lock().unwrap()[20 * 4096 + 4..20 * 4096 + 8], &[0; 4]);
        assert_eq!(file::get_block_num(fs.device.as_ref(), &inode, &fs.superblock, 13).unwrap(), None);
    }
    #[test]
    fn shrink_resumes_after_a_bitmap_write_lands_but_reports_error() {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let fail = Arc::new(Mutex::new(None));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_inodes_count = 128;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        sb.s_free_blocks_count = 380;
        sb.s_free_inodes_count = 127;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_block_bitmap = 3;
        group.bg_inode_bitmap = 4;
        group.bg_inode_table = 8;
        group.bg_free_blocks_count = 380;
        group.bg_free_inodes_count = 127;
        let mut inode = Ext2Inode::new_regular_file(0o600, 0, 0);
        inode.i_block[0] = 100;
        inode.i_block[12] = 20;
        inode.i_size = 14 * 4096;
        inode.i_blocks = 132 * 8;
        {
            let mut bytes = data.lock().unwrap();
            for block in std::iter::once(20).chain(100..231) {
                bytes[3 * 4096 + block / 8] |= 1 << (block % 8);
            }
            bytes[4 * 4096] = 1;
            for i in 0..130 {
                bytes[20 * 4096 + i * 4..20 * 4096 + i * 4 + 4]
                    .copy_from_slice(&(101 + i as u32).to_le_bytes());
            }
        }
        let mut fs = Ext2Fs {
            stopped: host_stopped(), device: HostDevice::bare(Box::new(Disk {
                data: data.clone(),
                fail: fail.clone(),
            })),
            superblock: sb,
            block_groups: vec![group],
            unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0),
            live_inodes: LiveInodes,
            dir_names: dir_names::DirNames::new(),
            namespace: generation::Namespace::RAW,
        };
        fs.write_inode(1, &inode).unwrap();
        let mut progress = reclaim::Reclaim::shrink(inode, 14, fs.sound_map(1, &inode).unwrap());
        *fail.lock().unwrap() = Some(3 * 8);
        assert!(matches!(
            fs.host_finish(&mut progress, 1, &mut 7),
            Err(reclaim::ReclaimError::Retry)
        ));
        let mut passes = 0;
        while !fs.host_finish(&mut progress, 1, &mut 7).unwrap_or(false) {
            passes += 1;
            assert!(passes < 40);
        }
        let free = fs.superblock.s_free_blocks_count;
        assert_eq!(free, 508);
        let inode = fs.read_inode(1).unwrap();
        let sectors = inode.i_blocks;
        assert_eq!(sectors, 4 * 8);
        assert_eq!(inode.size(), 14 * 4096);
        assert_eq!(
            file::get_block_num(fs.device.as_ref(), &inode, &fs.superblock, 13).unwrap(),
            Some(102)
        );
        assert_eq!(
            file::get_block_num(fs.device.as_ref(), &inode, &fs.superblock, 14).unwrap(),
            None
        );
        let mut orphan = inode;
        orphan.i_links_count = 0;
        fs.write_inode(1, &orphan).unwrap();
        let mut progress = reclaim::Reclaim::prepare(&fs, 1).ok().unwrap();
        while !fs.host_finish(&mut progress, 1, &mut 2).unwrap_or(false) {}
        let free = fs.superblock.s_free_blocks_count;
        let free_inodes = fs.superblock.s_free_inodes_count;
        assert_eq!(free, 512);
        assert_eq!(free_inodes, 128);
    }
    #[test]
    fn unix_node_prepare_failure_leaves_directory_unchanged() {
        let (mut fs, data, _, _) = two_orphans();
        let mut parent = Ext2Inode::new_regular_file(0o777, 0, 0);
        parent.i_mode = 0o40777; parent.i_size = 4096; parent.i_blocks = 8; parent.i_block[0] = 21;
        fs.write_inode(2, &parent).unwrap();
        {
            let mut bytes = data.lock().unwrap();
            let dir = &mut bytes[21*4096..22*4096]; dir.fill(0);
            dir[4..6].copy_from_slice(&4096u16.to_le_bytes());
        }
        let before = fs.read_directory(&parent).unwrap();
        assert_eq!(fs.create_node_prepared(2, b"sock\xff", 0o140755, 0, 0, 0, |_, _| Err::<(), _>("No memory for inode pin")), Err("No memory for inode pin"));
        assert_eq!(fs.read_directory(&parent).unwrap(), before);
        let ino = fs.create_node_prepared(2, b"sock\xff", 0o140755, 0, 0, 0, |fs, ino| {
            assert_eq!(dir::find_inode_bytes(&fs.read_directory(&parent)?, b"sock\xff"), Ok(None));
            Ok(ino)
        }).unwrap();
        assert_eq!(dir::find_inode_bytes(&fs.read_directory(&parent).unwrap(), b"sock\xff"), Ok(Some(ino)));
        let mode = fs.read_inode(ino).unwrap().i_mode;
        assert_eq!(mode, 0o140755);
    }
    /// A directory (inode 2, block 21) with room, on a disk whose writes can
    /// be made to fail after they land.
    pub(crate) fn directory_fixture() -> (Ext2Fs, Arc<Mutex<Vec<u8>>>, Arc<Mutex<Option<u64>>>) {
        let data = Arc::new(Mutex::new(vec![0; 512 * 4096]));
        let fail = Arc::new(Mutex::new(None));
        let mut sb = Ext2Superblock::from_bytes(&[0; 1024]).unwrap();
        sb.s_blocks_count = 512;
        sb.s_free_blocks_count = 490;
        sb.s_inodes_count = 128;
        sb.s_free_inodes_count = 126;
        sb.s_log_block_size = 2;
        sb.s_blocks_per_group = 512;
        sb.s_inodes_per_group = 128;
        let mut group: Ext2BlockGroupDesc = unsafe { core::mem::zeroed() };
        group.bg_inode_table = 8;
        group.bg_block_bitmap = 3;
        group.bg_inode_bitmap = 4;
        group.bg_free_blocks_count = 490;
        group.bg_free_inodes_count = 126;
        {
            let mut bytes = data.lock().unwrap();
            bytes[3 * 4096..3 * 4096 + 2].fill(0xff);
            bytes[3 * 4096 + 2] = 0x3f;
            bytes[4 * 4096] = 3;
            let dir = &mut bytes[21 * 4096..22 * 4096];
            dir[4..6].copy_from_slice(&4096u16.to_le_bytes());
        }
        let mut fs = Ext2Fs {
            stopped: host_stopped(), device: HostDevice::bare(Box::new(Disk { data: data.clone(), fail: fail.clone() })),
            superblock: sb,
            block_groups: vec![group],
            unlinked: crate::sync::SpinLock::new(None), reserving: Vec::new(), listed: listed::Listed::default(), durable_epoch: core::sync::atomic::AtomicU64::new(0),
            live_inodes: LiveInodes,
            dir_names: dir_names::DirNames::new(),
            namespace: generation::Namespace::RAW,
        };
        let mut parent = Ext2Inode::new_regular_file(0o777, 0, 0);
        parent.i_mode = 0o40777;
        parent.i_links_count = 2;
        parent.i_size = 4096;
        parent.i_blocks = 8;
        parent.i_block[0] = 21;
        fs.write_inode(2, &parent).unwrap();
        fs.superblock.write_to(fs.device.as_ref()).unwrap();
        Ext2BlockGroupDesc::write_table(fs.device.as_ref(), &fs.superblock, &fs.block_groups).unwrap();
        (fs, data, fail)
    }

    #[test]
    fn path_dot_requires_directory_in_flat_and_generation_roots() {
        let (mut fs, _, _) = directory_fixture();
        fs.create_node(2, "file", 0o100644, 0, 0, 0).unwrap();
        for generation in [false, true] {
            if generation {
                // Select the same directory through a non-flat inode so the
                // namespace branch is exercised using real ext2 records.
                let root = fs.read_inode(2).unwrap();
                fs.write_inode(100, &root).unwrap();
                fs.namespace = generation::Namespace { root: 100, etc: 101, data: 102, shared: 0, mutable: [0; 6] };
            }
            assert_eq!(fs.resolve_path("/file/."), Err("Not a directory in path"));
            assert_eq!(fs.resolve_path_no_follow("/file/."), Err("Not a directory in path"));
            assert_eq!(fs.resolve_path("/./."), Ok(fs.namespace.root));
            assert_eq!(fs.resolve_path("/../."), Ok(fs.namespace.root));
        }
    }

    #[test]
    fn generation_root_binds_the_shared_store() {
        let (mut fs, _, _) = directory_fixture();
        // A generation tree, and the partition's store, as real ext2 records.
        let generation = fs.create_node(2, "generation", 0o40755, 0, 0, 0).unwrap();
        let etc = fs.create_node(generation, "etc", 0o40755, 0, 0, 0).unwrap();
        let own = fs.create_node(generation, generation::SHARED, 0o40700, 0, 0, 0).unwrap();
        let data = fs.create_node(2, "root", 0o40700, 0, 0, 0).unwrap();
        let store = fs.create_node(2, generation::SHARED, 0o40700, 0, 0, 0).unwrap();
        let store_etc = fs.create_node(store, "etc", 0o40755, 0, 0, 0).unwrap();
        let key = fs.create_node(store_etc, "ssh_host_ed25519_key", 0o100600, 0, 0, 0).unwrap();
        fs.namespace = generation::Namespace { root: generation, etc, data, shared: store, mutable: [0; 6] };
        assert_eq!(fs.resolve_path("/.breenix-shared"), Ok(store));
        assert_eq!(fs.resolve_path("/.breenix-shared/etc/ssh_host_ed25519_key"), Ok(key));
        assert_eq!(fs.resolve_path("/.breenix-shared/.."), Ok(generation));
        assert_eq!(fs.resolve_path("/.breenix-shared/../etc"), Ok(etc));
        // Without the store, an entry of the generation's own is what the name finds.
        fs.namespace = generation::Namespace { shared: 0, ..fs.namespace };
        assert_eq!(fs.resolve_path("/.breenix-shared"), Ok(own));
        assert!(fs.resolve_path("/.breenix-shared/etc").is_err());
    }

    #[test]
    fn create_whose_entry_write_fails_leaves_the_disk_as_it_was() {
        let (mut fs, data, fail) = directory_fixture();
        let before = data.lock().unwrap().clone();
        // The directory block's first sector lands, then reports an error.
        *fail.lock().unwrap() = Some(21 * 8);
        let created = fs.create_node(2, "f", 0o100644, 0, 0, 0);
        assert_eq!(created, Err("Failed to write new directory entry"));
        assert!(*data.lock().unwrap() == before, "a failed create changed the disk");
        let counts = (fs.superblock.s_free_inodes_count, fs.block_groups[0].bg_free_inodes_count);
        assert_eq!(counts, (126, 126));
        let ino = fs.create_node(2, "f", 0o100644, 0, 0, 0).unwrap();
        let parent = fs.read_inode(2).unwrap();
        assert_eq!(dir::find_inode_bytes(&fs.read_directory(&parent).unwrap(), b"f"), Ok(Some(ino)));
    }

    #[test]
    fn create_whose_count_write_fails_takes_the_name_back_out() {
        let (mut fs, data, fail) = directory_fixture();
        let before = data.lock().unwrap().clone();
        // The superblock, the plan's last write, lands and reports an error.
        *fail.lock().unwrap() = Some(2);
        assert!(fs.create_node(2, "f", 0o100644, 0, 0, 0).is_err());
        assert!(*data.lock().unwrap() == before, "a failed create changed the disk");
        let parent = fs.read_inode(2).unwrap();
        assert_eq!(dir::find_inode_bytes(&fs.read_directory(&parent).unwrap(), b"f"), Ok(None));
    }

    #[test]
    fn unix_node_raw_directory_names_remain_distinct() {
        let mut dir = vec![0;4096]; dir[4..6].copy_from_slice(&4096u16.to_le_bytes());
        dir::add_directory_entry_bytes(&mut dir, 17, b"s\xfe", dir::EXT2_FT_SOCK).unwrap();
        dir::add_directory_entry_bytes(&mut dir, 18, b"s\xff", dir::EXT2_FT_SOCK).unwrap();
        assert_eq!(dir::find_inode_bytes(&dir, b"s\xfe"), Ok(Some(17)));
        assert_eq!(dir::find_inode_bytes(&dir, b"s\xff"), Ok(Some(18)));
    }

}

#[path = "cache_tests.rs"]
mod cache_tests;
