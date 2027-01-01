//! Filesystem operations at the VFS boundary (breenfs design section 1.1).
//! Paths, mount traversal and credential decisions belong to the VFS caller.
//! Backends take their own locks; inode numbers crossing this boundary are u64.

use crate::fs::{attrs::{InodeAttrs, Kgid, Kuid}, errno::Errno};
use crate::memory::file_map::{FillBatch, MapState};
use crate::syscall::errno::EOPNOTSUPP;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::{any::Any, sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}};
use spin::Mutex;

/// fallocate(2) mode bits shared with libbreenix.
pub mod falloc {
    pub const KEEP_SIZE: u32 = 0x01;
    pub const PUNCH_HOLE: u32 = 0x02;
    pub const ZERO_RANGE: u32 = 0x10;

    pub fn validate(mode: u32) -> Result<(), super::Errno> {
        use crate::syscall::errno::{EINVAL, EOPNOTSUPP};
        // COLLAPSE_RANGE, INSERT_RANGE, and unknown flags are unsupported.
        if mode & !(KEEP_SIZE | PUNCH_HOLE | ZERO_RANGE) != 0 {
            return Err(super::Errno(EOPNOTSUPP));
        }
        if mode & PUNCH_HOLE != 0 && mode != (KEEP_SIZE | PUNCH_HOLE) {
            return Err(super::Errno(EINVAL));
        }
        Ok(())
    }
}

pub use crate::fs::attrs::MountFlags;
pub mod acl;
pub mod attributes;
pub mod xattr;
pub mod format;
pub mod gone;
pub mod held_names;
#[cfg(feature = "fs_fault_inject")]
pub mod fault;
pub use format::{BootMount, Format, probe_mount};
#[cfg(not(test))]
pub mod boot;
#[cfg(not(test))]
pub use boot::*;

#[derive(Clone, Copy)]
pub enum Report { Allocation, State }

pub mod capability;
#[cfg(not(test))]
pub mod exec;
pub mod file;
#[cfg(not(test))]
pub mod disk_mount;
#[cfg(not(test))]
pub mod new_mount;
pub mod mount_request;
pub mod mount_table;
pub mod mountinfo;
pub mod fiemap;
pub mod freeze;
pub mod swap_files;
pub mod names;
pub mod open_retries;
pub mod path_cache;
pub mod write_bytes;
pub use write_bytes::{WriteBytes, WriteSource};
#[cfg(not(test))]
pub mod mount;
#[cfg(not(test))]
pub mod mount_ops;
#[cfg(not(test))]
pub mod places;
#[cfg(not(test))]
pub mod unmount;
#[cfg(not(test))]
pub use {mount::*, unmount::shutdown};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Regular,
    Directory,
    Symlink,
    CharDevice,
    BlockDevice,
    Fifo,
    Socket,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timestamp {
    pub sec: i64,
    pub nsec: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeTimes {
    pub atime: Timestamp,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    pub btime: Option<Timestamp>,
}

impl NodeTimes {
    /// relatime (mount(2)): a read at `now` refreshes an access time that is
    /// not after the last change, or is a day old.
    pub fn read_refreshes(&self, now: Timestamp) -> bool {
        const DAY: i64 = 86_400;
        let old = (self.atime.sec, self.atime.nsec);
        let since = |time: Timestamp| old <= (time.sec, time.nsec);
        since(self.mtime) || since(self.ctime) || now.sec.saturating_sub(self.atime.sec) >= DAY
    }
}

/// The bits of an inode number that name its tree, when one mounted storage
/// serves several (`breenfs::ops::TREE_TAGS`). 0 on every other filesystem.
pub const TREE_BITS: u64 = 3 << 62;

/// stat(2)'s `st_dev` for inode `ino` of storage `mount` (`VNode::mount`).
/// Each tree of a storage has its own number, since link(2) and rename(2)
/// refuse to cross between them, and binds of one tree share it. The tree is
/// in bits 28 and 29, which stay in the minor number.
pub const fn device_number(mount: usize, ino: u64) -> u64 {
    (mount as u64 + 1) | (ino & TREE_BITS) >> 34
}

/// The size of an inode as its filesystem has published it. The file's cache comes
/// to it a moment later (`Sizing`), and a fault on a page between the two sizes
/// sleeps until then. Only a `Sizing` changes it. What is known of the file's
/// capabilities is with it, since the opens of a file share this.
pub struct FileSize {
    published: AtomicU64,
    /// The changes under way, one inside another.
    changes: AtomicU32,
    pub capabilities: capability::Known,
}

impl FileSize {
    pub fn new(size: u64) -> Self {
        Self { published: AtomicU64::new(size), changes: AtomicU32::new(0), capabilities: capability::Known::new() }
    }

    pub fn load(&self, order: Ordering) -> u64 {
        self.published.load(order)
    }
}

/// A change of an inode's size, by its filesystem and under the lock that it changes
/// files with. The filesystem may publish a size ahead of the file's cache, and has to
/// do more in between that can fail. When this ends, on success, error, or a kill, the
/// cache comes to the size that is published by then, and whoever waits for that
/// wakes. Of changes inside one another, the last to end does it.
#[must_use = "the cache comes to the size when this is dropped"]
pub struct Sizing<'a>(&'a FileSize, &'a MapState);

impl Sizing<'_> {
    pub fn publish(&self, size: u64) {
        self.0.published.store(size, Ordering::Release);
    }
}

impl Drop for Sizing<'_> {
    fn drop(&mut self) {
        if self.0.changes.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.1.transition(self.0.load(Ordering::Acquire));
        }
    }
}

/// An open inode. The opaque backend pin retains its incarnation; dropping it
/// must do no I/O. Opens of one incarnation share its size and mapping state.
pub struct VNode {
    pub mount: usize,
    pub ino: u64,
    pub incarnation: u64,
    pub size: Arc<FileSize>,
    pub map: MapState,
    pub filesystem: Arc<dyn FileSystem>,
    pub times: Mutex<NodeTimes>,
    backend_pin: Arc<dyn Any + Send + Sync>,
    /// A filled readahead window named this node: its drop takes the
    /// node's windows off the worker's list (`file_map::forget_windows`).
    readahead_windows: AtomicBool,
    _held: Held,
}

/// The inodes that the kernel holds open, for one process or for more, and those of
/// closed files that it keeps for the next open (/proc/sys/fs/inode-nr).
static HELD: crate::sync::tally::Tally = crate::sync::tally::Tally::new();

/// One of them.
struct Held;

impl Held {
    fn new() -> Self {
        HELD.add(1);
        Self
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.add(-1);
    }
}

pub fn inodes_held() -> usize {
    HELD.total()
}

impl VNode {
    pub fn new(
        mount: usize,
        ino: u64,
        incarnation: u64,
        size: u64,
        times: NodeTimes,
        filesystem: Arc<dyn FileSystem>,
        durable_epoch: u64,
        pin: Arc<dyn Any + Send + Sync>,
    ) -> Result<Self, Errno> {
        Ok(Self {
            mount,
            ino,
            incarnation,
            size: Arc::try_new(FileSize::new(size))
                .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?,
            map: MapState::new(size, durable_epoch, filesystem.clone())?,
            filesystem,
            times: Mutex::new(times),
            backend_pin: pin,
            readahead_windows: AtomicBool::new(false),
            _held: Held::new(),
        })
    }

    /// A VNode for an incarnation whose cache outlived its last VNode
    /// (docs/plans/e3-page-cache.md 4.2): the mount's cache index kept `map`,
    /// and the new VNode shares its pages.
    pub fn with_map(
        mount: usize,
        ino: u64,
        incarnation: u64,
        size: u64,
        times: NodeTimes,
        filesystem: Arc<dyn FileSystem>,
        map: MapState,
        pin: Arc<dyn Any + Send + Sync>,
    ) -> Result<Self, Errno> {
        map.adopt_filesystem(&filesystem);
        Ok(Self {
            mount,
            ino,
            incarnation,
            size: Arc::try_new(FileSize::new(size))
                .map_err(|_| Errno(crate::syscall::errno::ENOMEM))?,
            map,
            filesystem,
            times: Mutex::new(times),
            backend_pin: pin,
            readahead_windows: AtomicBool::new(false),
            _held: Held::new(),
        })
    }

    /// A VNode of an inode whose filesystem keeps the size and cache that
    /// the opens of one incarnation share. Makes no allocation.
    pub fn shared(
        mount: usize,
        ino: u64,
        incarnation: u64,
        size: Arc<FileSize>,
        times: NodeTimes,
        filesystem: Arc<dyn FileSystem>,
        map: MapState,
        pin: Arc<dyn Any + Send + Sync>,
    ) -> Self {
        Self {
            mount,
            ino,
            incarnation,
            size,
            map,
            filesystem,
            times: Mutex::new(times),
            backend_pin: pin,
            readahead_windows: AtomicBool::new(false),
            _held: Held::new(),
        }
    }

    /// Retain the backend observer while sharing the incarnation's cache.
    pub fn reopen(&self, times: NodeTimes, pin: Arc<dyn Any + Send + Sync>) -> Self {
        Self {
            mount: self.mount,
            ino: self.ino,
            incarnation: self.incarnation,
            size: self.size.clone(),
            map: self.map.clone(),
            filesystem: self.filesystem.clone(),
            times: Mutex::new(times),
            backend_pin: pin,
            readahead_windows: AtomicBool::new(false),
            _held: Held::new(),
        }
    }

    /// A second VNode of this incarnation that keeps its backend pin: a
    /// readahead window a read queues (docs/plans/e3-page-cache.md 8.2)
    /// holds the file through it, as an open does, until the worker runs it.
    pub fn share(&self) -> Result<Arc<Self>, Errno> {
        Arc::try_new(Self {
            mount: self.mount,
            ino: self.ino,
            incarnation: self.incarnation,
            size: self.size.clone(),
            map: self.map.clone(),
            filesystem: self.filesystem.clone(),
            times: Mutex::new(*self.times.lock()),
            backend_pin: self.backend_pin.clone(),
            readahead_windows: AtomicBool::new(false),
            _held: Held::new(),
        })
        .map_err(|_| Errno(crate::syscall::errno::ENOMEM))
    }

    /// Begin a change of the size.
    pub fn sizing(&self) -> Sizing<'_> {
        self.size.changes.fetch_add(1, Ordering::AcqRel);
        Sizing(&self.size, &self.map)
    }

    /// The file has this size now, and so has its cache, unless a `Sizing` around this
    /// has yet to end.
    pub fn resized(&self, size: u64) {
        if self.size.load(Ordering::Acquire) != size {
            self.sizing().publish(size);
        }
    }

    /// Borrow the backend's retained inode handle without changing its lifetime.
    pub fn pin<T: Any>(&self) -> Option<&T> {
        // A held directory can pin its canonical lookup node.
        let pin = self.backend_pin.downcast_ref::<VNode>().map_or(self, |node| node);
        pin.backend_pin.downcast_ref()
    }

    /// A filled window naming this node joined the readahead worker's
    /// resident list.
    pub(crate) fn note_readahead_window(&self) {
        self.readahead_windows.store(true, Ordering::Release);
    }
}

/// A resident window names its node weakly. Once the node is gone no window
/// can reach its pages to retire them, so one left on the list would only keep
/// the node's allocation and its share of the readahead budget, until a later
/// window needed the room (DEV-357(4)(c)).
impl Drop for VNode {
    fn drop(&mut self) {
        if *self.readahead_windows.get_mut() {
            crate::memory::file_map::forget_windows(self);
        }
        if gone::any() {
            gone::leave(self);
        }
    }
}

impl core::fmt::Debug for VNode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VNode")
            .field("mount", &self.mount)
            .field("ino", &self.ino)
            .field("incarnation", &self.incarnation)
            .finish_non_exhaustive()
    }
}
/// Where a read through the page cache puts a file's bytes
/// (`FileSystem::read_direct`; docs/plans/seq-read-zero-copy-20261207.md). The
/// cache calls, per run of copies: `begin` holding only the file's I/O lock
/// shared; `ready` for each file page's bytes, holding no spin lock; `put` or
/// `zero` for those bytes under the file's map lock; and `end` before it may
/// sleep or return. Nothing between `begin` and `end` sleeps.
/// claim-lint:ok: tools/breenfs-host-tests/src/read_cache.rs checks this order on production `read_cached_into`.
pub trait ReadTarget {
    /// The bytes wanted, from the target's byte 0.
    fn wanted(&self) -> usize;
    /// The read is of `length` bytes, since the file ends there.
    fn clip(&mut self, _length: usize) {}
    /// Start a run of copies.
    fn begin(&mut self) {}
    /// End the run.
    fn end(&mut self) {}
    /// Whether bytes `[at, at + count)` can be written in this run. A target
    /// that cannot write them stops the read before them.
    fn ready(&mut self, _at: usize, _count: usize) -> bool {
        true
    }
    /// Copy `count` bytes from `src` to `[at, at + count)`, which `ready`
    /// accepted in this run.
    ///
    /// # Safety
    /// `src` is readable for `count` bytes.
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize);
    /// Write `count` bytes of 00 at `at`, which `ready` accepted in this run.
    fn zero(&mut self, at: usize, count: usize);
}

impl ReadTarget for [u8] {
    fn wanted(&self) -> usize {
        self.len()
    }
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        let target = &mut self[at..at + count];
        // SAFETY: `target` holds `count` bytes; `src` is readable for `count`
        // bytes by the method's contract, and cannot borrow this mutably
        // borrowed slice.
        unsafe { core::ptr::copy_nonoverlapping(src, target.as_mut_ptr(), count) };
    }
    fn zero(&mut self, at: usize, count: usize) {
        self[at..at + count].fill(0);
    }
}

impl<T: ReadTarget + ?Sized> ReadTarget for &mut T {
    fn wanted(&self) -> usize {
        (**self).wanted()
    }
    fn clip(&mut self, length: usize) {
        (**self).clip(length)
    }
    fn begin(&mut self) {
        (**self).begin()
    }
    fn end(&mut self) {
        (**self).end()
    }
    fn ready(&mut self, at: usize, count: usize) -> bool {
        (**self).ready(at, count)
    }
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        // SAFETY: the caller's promise is the inner target's.
        unsafe { (**self).put(at, src, count) }
    }
    fn zero(&mut self, at: usize, count: usize) {
        (**self).zero(at, count)
    }
}

/// Buffers of one size, but for the last, as one target.
pub struct Pieces<'a>(pub &'a mut [Vec<u8>]);

impl Pieces<'_> {
    fn each(&mut self, mut at: usize, count: usize, mut put: impl FnMut(&mut [u8], usize)) {
        let size = self.0[0].len();
        let mut done = 0;
        while done < count {
            let (piece, within) = (&mut self.0[at / size], at % size);
            let part = (count - done).min(size - within);
            put(&mut piece[within..within + part], done);
            done += part;
            at += part;
        }
    }
}

impl ReadTarget for Pieces<'_> {
    fn wanted(&self) -> usize {
        self.0.iter().map(Vec::len).sum()
    }
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        // SAFETY: `each` stays below `count` in `src`, which the method's
        // contract makes readable; the buffers are borrowed mutably.
        self.each(at, count, |part, done| unsafe {
            core::ptr::copy_nonoverlapping(src.add(done), part.as_mut_ptr(), part.len())
        });
    }
    fn zero(&mut self, at: usize, count: usize) {
        self.each(at, count, |part, _| part.fill(0));
    }
}

/// What a direct read did: `bytes` reached the target, and `blocked` says it
/// stopped there because the target could not take the next file page
/// (`ReadTarget::ready`), not at EOF or a failed page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectRead {
    pub bytes: usize,
    pub blocked: bool,
}

/// A pinned transfer excludes content mutations until dropped. Data I/O holds
/// no process-manager or mapping lock. Publication takes the filesystem guard
/// before entering the caller's short process-manager section.
pub trait MappingIo: Any {
    fn as_any(&self) -> &dyn Any;
    fn size(&self) -> u64;
    /// The file bytes at `offset`, at most `length`; fewer past EOF.
    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, Errno>;
    /// The file bytes at `offset` into `bytes`, returning how many there
    /// were; the rest of `bytes` (past EOF) is 00. One call may cover several
    /// pages, so a backend can read them as one run. The default asks `read`
    /// for at most one page at a time, as population did before runs: a
    /// backend's `read` may refuse a larger request (ext2 refuses one larger
    /// than its volume) that its page reads would satisfy.
    fn read_into(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno> {
        const PAGE: usize = 4096;
        let mut done = 0;
        while done < bytes.len() {
            let want = (bytes.len() - done).min(PAGE);
            let at = offset.checked_add(done as u64).ok_or(Errno(crate::syscall::errno::EINVAL))?;
            let read = self.read(at, want)?;
            let length = read.len().min(want);
            bytes[done..done + length].copy_from_slice(&read[..length]);
            done += length;
            if length < want {
                break;
            }
        }
        bytes[done..].fill(0);
        Ok(done)
    }
    fn needs_flush(&self) -> bool;
    /// Generation that accepted the most recent writeback run, for
    /// backends that publish staged data in transactions.
    fn staged_writeback_generation(&self) -> Option<u64> {
        None
    }
    fn sync(&self, first: u64, last: u64) -> Result<(), Errno>;
    fn publish(&self, bind: &mut dyn FnMut(bool) -> Result<(), Errno>) -> Result<(), Errno>;
}

/// Read repair while the backend caller already holds mutation exclusion.
/// Reserved for mutation completion; see docs/fs/breenfs-design.md section 1.1.
pub trait MappingRead {
    fn read_mapping_page(&self, ino: u64, offset: u64, length: usize) -> Result<Vec<u8>, Errno>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEnt {
    pub ino: u64,
    pub kind: NodeKind,
    pub name: Vec<u8>,
}

/// A directory entry whose name the backend lends for the sink's call only
/// (`FileSystem::readdir_names`), so a reply can be built without one heap
/// copy of each name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirName<'a> {
    pub ino: u64,
    pub kind: NodeKind,
    pub name: &'a [u8],
}

impl DirName<'_> {
    pub fn try_to_owned(self) -> Result<DirEnt, Errno> {
        let mut name = Vec::new();
        name.try_reserve_exact(self.name.len()).map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
        name.extend_from_slice(self.name);
        Ok(DirEnt { ino: self.ino, kind: self.kind, name })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeAttrs {
    pub ino: u64,
    pub kind: NodeKind,
    pub attrs: InodeAttrs,
    pub nlink: u64,
    pub size: u64,
    /// Allocated sectors of 512 bytes (st_blocks).
    pub blocks: u64,
    pub rdev: u64,
    pub times: NodeTimes,
    /// Inode flags (`attrs::inode_flags`); 0 on a filesystem that does not keep them.
    pub flags: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SetAttr {
    /// Recheck permission inputs after acquiring mutation exclusion or waiting.
    /// A mismatch returns EAGAIN without changing the inode.
    pub expected: Option<InodeAttrs>,
    pub mode: Option<u16>,
    pub uid: Option<Kuid>,
    pub gid: Option<Kgid>,
    pub atime: Option<Timestamp>,
    pub mtime: Option<Timestamp>,
}

/// Permission bits and ownership have already been decided by the VFS.
#[derive(Clone, Copy, Debug)]
pub enum NewNode<'a> {
    Regular { attrs: InodeAttrs },
    Directory { attrs: InodeAttrs },
    Symlink { attrs: InodeAttrs, target: &'a [u8] },
    CharDevice { attrs: InodeAttrs, rdev: u64 },
    BlockDevice { attrs: InodeAttrs, rdev: u64 },
    Fifo { attrs: InodeAttrs },
    Socket { attrs: InodeAttrs },
}

/// The VFS checked access using this victim and parent policy snapshot.
/// A backend rechecks it under mutation exclusion, after any wait, and returns
/// EAGAIN without mutation if it changed. The caller then repeats lookup and
/// its credential checks. Only the parent is held: pinning the victim would
/// itself keep a removed directory's inode until the caller let go of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remove {
    pub directory: bool,
    pub expected: u64,
    pub owner: Kuid,
    pub parent: InodeAttrs,
}
/// The pages of a range of a file, for cachestat(2): in memory, dirty, and on the way to the disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CachedPages {
    pub cached: u64,
    pub dirty: u64,
    pub writeback: u64,
}
pub use fiemap::FileExtent;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameMode {
    Replace,
    NoReplace,
    Exchange,
}
/// Pure VFS policy, called under backend mutation exclusion on fresh attributes.
/// These callbacks must not acquire filesystem or process-manager locks.
pub type LinkCheck<'a> = dyn Fn(NodeAttrs, NodeAttrs) -> Result<(), Errno> + 'a;
pub type RenameCheck<'a> =
    dyn Fn(NodeAttrs, NodeAttrs, NodeAttrs, Option<NodeAttrs>) -> Result<(), Errno> + 'a;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteAt {
    Offset(u64),
    Append,
    /// At the end, if that is a multiple of this: O_DIRECT with O_APPEND.
    AlignedAppend(u32),
}

impl WriteAt {
    /// Where the write goes in a file of `size` bytes, asked under the lock
    /// that keeps the size until the write is done. open(2), O_DIRECT: EINVAL
    /// for a misaligned one.
    pub fn offset(self, size: u64) -> Result<u64, Errno> {
        match self {
            Self::Offset(offset) => Ok(offset),
            Self::AlignedAppend(unit) if size % u64::from(unit) != 0 => Err(Errno(crate::syscall::errno::EINVAL)),
            Self::Append | Self::AlignedAppend(_) => Ok(size),
        }
    }
}
/// The caller snapshots its resource limit and credential decision before locking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteReq {
    pub at: WriteAt,
    pub limit: u64,
    pub clear_setid: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteResult {
    /// Offset selected under the backend's write guard, including for append.
    pub offset: u64,
    pub bytes: usize,
    /// The request was shortened by the caller's file-size limit.
    pub limited: bool,
}

/// A resource-limit refusal is distinct from a backend's maximum-file-size error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError {
    FileSizeLimit,
    Filesystem(Errno),
}
impl WriteError {
    pub fn errno(self) -> Errno {
        match self {
            Self::FileSizeLimit => Errno(crate::syscall::errno::EFBIG),
            Self::Filesystem(errno) => errno,
        }
    }
}
impl From<Errno> for WriteError {
    fn from(errno: Errno) -> Self { Self::Filesystem(errno) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XattrSet {
    Upsert,
    Create,
    Replace,
}

pub fn dense_region(size: u64, start: u64, data: bool) -> Result<u64, Errno> {
    if start >= size {
        return Err(Errno(crate::syscall::errno::ENXIO));
    }
    Ok(if data { start } else { size })
}

pub enum Xattr<'a> {
    Get {
        name: &'a [u8],
        value: &'a mut [u8],
    },
    List {
        names: &'a mut [u8],
    },
    Set {
        name: &'a [u8],
        value: &'a [u8],
        mode: XattrSet,
    },
    Remove {
        name: &'a [u8],
    },
}

/// How a filesystem's file data reaches the page cache
/// (docs/plans/e3-page-cache.md 6.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachePolicy {
    /// The backend fills cache frames itself (`FileSystem::fill`); from E3-7
    /// its `read` and `write` go through the cache.
    Native,
    /// `read` and `write` call the backend, and the cache holds only the
    /// pages mappings and exec need, filled through the transfer's reads.
    MappedOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatFs {
    pub magic: u64,
    pub block_size: u64,
    pub blocks: u64,
    pub free_blocks: u64,
    pub available_blocks: u64,
    pub inodes: u64,
    pub free_inodes: u64,
    pub max_name_len: u64,
    pub flags: MountFlags,
}

/// Object-safe filesystem interface. Unsupported groups refuse operations
/// explicitly while an adapter's staged migration is in progress.
pub trait FileSystem: core::any::Any + Send + Sync {
    // Mount
    fn kind(&self) -> Result<&'static str, Errno>;
    fn root(&self) -> Result<u64, Errno>;
    /// Whether its device's sectors are a file on another filesystem
    /// (`BlockDevice::stacked`).
    fn stacked(&self) -> bool { false }
    /// Whether an operation of it that says ENOMEM has changed nothing, so that it
    /// can be made again: a write, a new name, a removal, and a new size.
    fn refuses_unchanged(&self) -> bool { false }
    /// Whether its record of an inode shares the size of the inode's VNodes, so
    /// that one share is left when no VNode is (`gone`).
    fn keeps_size(&self) -> bool { false }
    /// The disk it is on (`block::claims::Extent::disk`), if it is on one.
    fn disk(&self) -> Option<usize> { None }
    /// The sectors it is on, for a second mount of them to find it.
    fn extent(&self) -> Option<crate::block::claims::Extent> { None }
    fn statfs(&self) -> Result<StatFs, Errno>;
    fn sync(&self) -> Result<(), Errno>;
    /// Verify mounted storage with backend I/O before a watchdog feed.
    fn check_live(&self) -> Result<(), Errno> { Err(Errno(EOPNOTSUPP)) }
    /// Hold mutation exclusion while a watchdog fault leaves scheduling alive.
    #[cfg(feature = "watchdog_fault_inject")]
    fn hold_writer(&self, held: &dyn Fn()) -> Result<(), Errno> { let _ = held; Err(Errno(EOPNOTSUPP)) }
    fn init_service(&self) -> Result<(), Errno> { Ok(()) }
    /// FIFREEZE (fsfreeze(8), `freeze::FreezeGate`): halt changes, write
    /// out what is dirty, and hold new writers until `thaw`. A filesystem
    /// that cannot freeze answers EOPNOTSUPP.
    fn freeze(&self) -> Result<(), Errno> { Err(Errno(EOPNOTSUPP)) }
    /// FITHAW: release a freeze; EINVAL when the filesystem is not frozen.
    fn thaw(&self) -> Result<(), Errno> { Err(Errno(EOPNOTSUPP)) }
    /// Write out what is dirty and stop. A frozen filesystem has nothing dirty:
    /// it stops without a write, and stays frozen.
    fn shutdown(&self, _name: &str, _deadline: u64) -> Result<(), Errno> { Err(Errno(EOPNOTSUPP)) }
    /// Whether umount2(2) can stop it, as it can a filesystem on a disk that
    /// mount(2) made.
    fn unmountable(&self) -> bool { false }
    /// After `shutdown`: no mount shows it any more. Its device goes with this.
    fn unmounted(&self) {}
    /// Write out and release the staged root volume it serves beside its own
    /// (docs/metal/paired-generations.md 3.1), whose last mount has gone.
    fn end_staged(&self) -> Result<(), Errno> { Err(Errno(EOPNOTSUPP)) }
    /// An orderly power transition must preserve every final sync error.
    fn requested_shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.shutdown(name, deadline)
    }
    fn report(&self, _report: Report, _name: &str, _text: &mut alloc::string::String) -> Result<(), Errno> { Ok(()) }
    /// Snapshot retained mapped pages for a failed suite memory check.
    fn report_mapping_cache(&self, _text: &mut alloc::string::String) -> Result<(), Errno> { Ok(()) }
    /// Diagnostic counters only; must not wait for mutation exclusion.
    fn mutation_costs(&self, _name: &str, _text: &mut alloc::string::String) -> Result<(), Errno> { Ok(()) }
    /// First latched backend failure, read without the mount-table lock. A list of mounts asks
    /// a mounted filesystem for this, for `shows_read_only`, `sync_flags`, and `super_options`:
    /// they wait for no disk, and for no lock that is held while one works.
    fn failure(&self) -> Option<(&'static str, i32)> { None }
    fn read_only(&self) -> Result<bool, Errno>;
    /// `read_only` for such a list.
    fn shows_read_only(&self) -> Result<bool, Errno> { self.read_only() }
    /// Change the filesystem's own options for mount(2)'s MS_REMOUNT, after
    /// the caller found no file open for writing if `read_only`. By default a
    /// filesystem has no options: the mount's flags make it read-only,
    /// and one whose storage cannot be written stays so (mount(2), EROFS).
    fn remount(&self, read_only: bool, data: &[u8]) -> Result<(), Errno> {
        if !data.is_empty() {
            return Err(Errno(crate::syscall::errno::EINVAL));
        }
        if !read_only && self.read_only()? {
            return Err(Errno(crate::syscall::errno::EROFS));
        }
        Ok(())
    }
    /// The mount options sync and dirsync, as the inode flags SYNC and DIRSYNC
    /// (`attrs::inode_flags`), which each file and each directory here then has.
    fn sync_flags(&self) -> u32 {
        0
    }
    /// The options after "rw" or "ro" in proc_pid_mountinfo(5)'s super
    /// options, each with its leading comma.
    fn super_options(&self, _out: &mut dyn core::fmt::Write) -> core::fmt::Result { Ok(()) }
    fn max_file_size(&self) -> Result<u64, Errno>;
    /// Backend controls on a retained node. Implementations validate user
    /// pointers through userptr before copying request-specific arguments.
    fn ioctl(&self, _node: &VNode, _request: u64, _arg: u64) -> Result<u64, Errno> {
        Err(Errno(crate::syscall::errno::ENOTTY))
    }
    // Inode
    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno>;
    /// Read the metadata needed for a directory open without populating the
    /// pathname cache. Backends without that cache use their usual lookup.
    fn getattr_for_directory_open(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        self.getattr(ino)
    }
    fn setattr(&self, ino: u64, attrs: SetAttr) -> Result<(), Errno>;
    /// The inode flags (`attrs::inode_flags`, ioctl_iflags(2)) this filesystem
    /// stores. When it stores no flags (0), FS_IOC_GETFLAGS and
    /// FS_IOC_SETFLAGS are ENOTTY.
    fn inode_flags(&self) -> u32 {
        0
    }
    /// Whether `write` itself refuses what a file's inode flags forbid
    /// (`attrs::inode_flags::may_write`), so that a write need not ask for its
    /// attributes first.
    fn write_checks_flags(&self) -> bool {
        false
    }
    /// Replace `ino`'s inode flags with `flags` and set its ctime, if they
    /// are still `expected`; EAGAIN otherwise. The caller checked the change.
    fn set_inode_flags(&self, _ino: u64, _expected: u32, _flags: u32) -> Result<(), Errno> {
        Err(Errno(crate::syscall::errno::ENOTTY))
    }
    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno>;
    // Names
    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno>;
    /// Lookup and retain the child under the same namespace exclusion, so its
    /// inode number cannot be recycled between lookup and open.
    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno>;
    /// Only backends that invalidate cached observations opt in.
    fn pathname_cache(&self, _ino: u64) -> Option<&path_cache::PathCache> { None }
    /// Consume bookkeeping for directory pins just released by the VFS.
    fn release_path_pins(&self) -> Result<(), Errno> { Ok(()) }
    /// Give back the in-memory caches this mount keeps by design within its
    /// bounds (decoded metadata, cached inodes); a later access refills them
    /// from storage. Test control's cache release calls it.
    fn release_caches(&self) -> Result<(), Errno> { Ok(()) }
    /// Queue stream timestamps without I/O, allocation or blocking locks.
    /// Safe while the caller holds a FIFO entry lock, including under PM.
    fn touch(&self, node: &VNode, read: bool);
    /// Parent inode exposed by `..`, including the backend's selected namespace.
    fn parent(&self, dir: u64) -> Result<u64, Errno>;
    /// The cookie returned is after the last accepted entry. A sink returning
    /// false leaves that entry for the next call. Each entry carries its next
    /// cookie so a caller can collect a batch in one traversal. Dots belong to VFS.
    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno>;
    /// `readdir` with each name lent to the sink for its call. A backend that
    /// can lend names without copying them overrides this; `readdir` stays
    /// the contract both follow.
    fn readdir_names(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.readdir(dir, cookie, &mut |entry, next| {
            sink(DirName { ino: entry.ino, kind: entry.kind, name: &entry.name }, next)
        })
    }
    /// `readdir_names` from a position of getdents64, whose first two are the
    /// dots, and whether the directory has no entry at or past the position
    /// returned. A backend that reads the parent and the entries in one step,
    /// or knows the end when it sees it, overrides this.
    fn list(
        &self,
        dir: u64,
        pos: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<(u64, bool), Errno> {
        file::list_dots_first(self, dir, pos, sink)
    }
    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno>;
    /// Create a regular file or socket at an absent name. Check VFS policy on the current
    /// parent, then prepare the VNode and caller's open state before publishing
    /// the name. An existing name returns EEXIST; any failure leaves it absent.
    /// A filesystem with a pathname cache returns EEXIST before `check` runs
    /// and before any error an open of an existing name would not see (EROFS):
    /// an O_CREAT open may reach here for a name its cache missed
    /// (`OpenCache::Probe`) and then resolves the name again.
    /// Callbacks must not acquire filesystem or process-manager locks.
    fn create_open(
        &self,
        dir: u64,
        name: &[u8],
        kind: NodeKind,
        check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno>;
    /// Refuse directory hard links with EPERM. Check VFS policy before mutation.
    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno>;
    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno>;
    /// An ordinary unlink can authorize and remove a non-directory in the
    /// backend walk. Decline for directories that may cover mounts or
    /// when this backend needs the regular VFS lookup.
    fn unlink_file(
        &self, _dir: u64, _name: &[u8], _check: &dyn Fn(NodeAttrs, InodeAttrs) -> Result<(), Errno>,
    ) -> Option<Result<(), Errno>> { None }
    /// Refuse a directory moved into itself or a descendant with EINVAL.
    /// Check VFS policy after waits and before changing either entry.
    fn rename(
        &self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        mode: RenameMode,
        check: &RenameCheck<'_>,
    ) -> Result<(), Errno>;
    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno>;
    // lseek(2) permits a dense view when a backend has no extent map.
    fn seek_region(&self, node: &VNode, start: u64, data: bool) -> Result<u64, Errno> {
        dense_region(self.getattr(node.ino)?.size, start, data)
    }
    /// FS_IOC_FIEMAP and FIBMAP (ioctl_fiemap(2), ioctl_list(2)): the
    /// filesystem's block size and the runs mapping a byte of the file at or
    /// after `start`, in file order, at most `limit` of them.
    fn map_extents(&self, _node: &VNode, _start: u64, _limit: usize) -> Result<(u32, Vec<FileExtent>), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// cachestat(2): the pages from `first` up to `last` of a regular file in memory.
    fn cached(&self, node: &VNode, first: u64, last: u64) -> Result<CachedPages, Errno> {
        Ok(node.map.counts(first, last))
    }
    /// Whether FIEMAP_FLAG_XATTR is answered here, by `attribute_extent`.
    fn maps_attributes(&self) -> bool {
        false
    }
    /// The run with the extended attributes of a file that has some.
    fn attribute_extent(&self, _node: &VNode) -> Result<Option<FileExtent>, Errno> {
        Ok(None)
    }
    /// FS_IOC_GETVERSION: the number that tells this file from one that had its inode before.
    fn version(&self, _node: &VNode) -> Result<u32, Errno> {
        Err(Errno(crate::syscall::errno::ENOTTY))
    }
    /// For swapon(2): whether every byte below the end of the file has its
    /// place, and none is in a hole.
    fn is_whole(&self, node: &VNode) -> Result<bool, Errno> {
        const RUNS: usize = 128;
        let (size, mut end) = (self.getattr(node.ino)?.size, 0);
        while end < size {
            let before = end;
            for run in self.map_extents(node, end, RUNS)?.1 {
                if run.logical > end {
                    return Ok(false);
                }
                end = end.max(run.logical.saturating_add(run.length));
            }
            if end == before {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn read_atime(&self, node: &VNode, off: u64, buf: &mut [u8], _atime: bool) -> Result<usize, Errno> {
        self.read(node, off, buf)
    }
    /// `read_atime` into buffers of one size, but for the last, in turn. A
    /// filesystem that changes files makes this one read: no write or
    /// truncation comes between two of the buffers. An error after some bytes
    /// ends the read with those.
    fn read_pieces(&self, node: &VNode, off: u64, pieces: &mut [Vec<u8>], atime: bool) -> Result<usize, Errno> {
        let mut done = 0;
        for piece in pieces {
            match self.read_atime(node, off + done as u64, piece, atime) {
                Ok(read) => done += read,
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            }
            if done % piece.len().max(1) != 0 {
                break;
            }
        }
        Ok(done)
    }
    // Data
    fn read(&self, _node: &VNode, _off: u64, _buf: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// `read` into `target` without a kernel buffer, for a filesystem whose
    /// reads go through the page cache. A filesystem whose reads do not
    /// declines, and the caller reads through `read`.
    fn read_direct(&self, _node: &VNode, _off: u64, _target: &mut dyn ReadTarget) -> Option<Result<DirectRead, Errno>> {
        None
    }
    /// Write `bytes` as one write: the offset of an append is chosen, and
    /// other changes of the file are kept out, once for all of them.
    fn write_from(&self, _node: &VNode, _req: WriteReq, _bytes: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        Err(Errno(EOPNOTSUPP).into())
    }
    /// `write_from` a kernel buffer.
    fn write(&self, node: &VNode, req: WriteReq, buf: &[u8]) -> Result<WriteResult, WriteError> {
        self.write_from(node, req, buf.into())
    }
    /// Promote a lookup to a working directory or directory descriptor.
    fn hold_directory(&self, node: Arc<VNode>) -> Result<Arc<VNode>, Errno> {
        Ok(node)
    }
    /// fallocate(2). Backends implementing only plain allocation reject flags.
    fn fallocate(&self, node: &VNode, mode: u32, offset: u64, len: u64, clear_setid: bool) -> Result<(), Errno> {
        if mode != 0 { return Err(Errno(EOPNOTSUPP)); }
        self.preallocate(node, offset, len, clear_setid)
    }
    /// Reserve storage for this byte range without changing its existing contents.
    fn preallocate(
        &self, _node: &VNode, _offset: u64, _len: u64, _clear_setid: bool,
    ) -> Result<(), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// Evaluate VFS policy on fresh metadata after waiting for mutation exclusion.
    /// A policy error leaves the inode and mappings unchanged.
    fn resize(
        &self, _node: &VNode, _size: u64, _clear_setid: bool,
        _check: &dyn Fn(NodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    fn fsync(&self, _node: &VNode, _data_only: bool) -> Result<(), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// fsync through an open file description, which records in `seen` the
    /// node's writeback error sequence it last saw (`MapState::wb_err_seq`,
    /// docs/plans/e3-page-cache.md 11.6). A filesystem that keeps the
    /// sequence reports each failure once per description.
    fn fsync_description(
        &self,
        node: &VNode,
        data_only: bool,
        _seen: &core::sync::atomic::AtomicU64,
    ) -> Result<(), Errno> {
        self.fsync(node, data_only)
    }
    fn writeback_pages(
        &self,
        _node: &VNode,
        _page: u64,
        _bytes: &[u8],
        _io: &dyn MappingIo,
    ) -> Result<(), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    fn mapping_io(&self, _node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// Publish a lazy private mapping using the descriptor's open node.
    /// The backend takes the mapping binding gate before filesystem exclusion.
    /// `Ok(false)` leaves `bind` uncalled for the normal transfer path.
    fn try_publish_lazy_private(
        &self,
        _node: &Arc<VNode>,
        _bind: &mut dyn FnMut(bool) -> Result<(), Errno>,
    ) -> Result<bool, Errno> {
        Ok(false)
    }
    fn cache_policy(&self) -> CachePolicy {
        CachePolicy::MappedOnly
    }
    /// `POSIX_FADV_DONTNEED` below the page cache: a filesystem whose read
    /// data lives in a cache of its own (ext2's, in the block cache) gives
    /// back that cache's clean copies of `[offset, offset + len)` (`len` 0: to
    /// the end of the file), so a later read of the range reaches the device.
    /// Advice: it returns no error. Called with no lock held.
    fn advise_dontneed(&self, _node: &VNode, _offset: u64, _len: u64) {}
    /// Fill `pages`, consecutive file pages of `node` that a population
    /// claimed, and report each one Data, Hole or Error; a page left
    /// unreported is EIO (docs/plans/e3-page-cache.md 6.1). Called with no
    /// page-cache or VM lock held, with the transfer `io` its caller holds;
    /// the backend may sleep and take its own locks. An error fails the
    /// whole batch. The default reads through `io` (`CachePolicy::MappedOnly`).
    fn fill(&self, _node: &VNode, io: &dyn MappingIo, pages: &mut FillBatch) -> Result<(), Errno> {
        crate::memory::file_map::fill_by_reads(io, pages)
    }
    fn clear_mapping_privilege(&self, _node: &VNode) -> Result<(), Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// Must be nonblocking and safe under PROCESS_MANAGER, including on drop.
    fn request_eviction(&self) {}
    /// Whether a new shared mapping of `node` may not gain write authority
    /// now, because a store through it would bypass a freeze. Called under
    /// the file's map lock: nonblocking and safe under PROCESS_MANAGER.
    fn refuses_shared_write(&self, _node: &VNode) -> bool { false }
    /// Whether it writes nothing more, as its disk failed: no shared mapping
    /// becomes writable, and a store through one is SIGBUS. As nonblocking.
    fn has_stopped(&self) -> bool { false }
    /// Whether a page that a shared mapping stores into needs `reserve` first.
    /// As nonblocking.
    fn reserves(&self) -> bool { false }
    /// Give page `page` of the file the blocks that its write-back needs, so that
    /// this never finds the disk full, and say so to the file's map
    /// (`note_reserved`) before any of them can go again. Called with no
    /// page-cache or VM lock held.
    fn reserve(&self, _node: &VNode, _page: u64) -> Result<(), Errno> { Ok(()) }
    /// Internal callers use the filesystem's unrestricted attribute interface.
    fn xattr(&self, ino: u64, op: Xattr<'_>) -> Result<usize, Errno> {
        self.xattr_as(ino, op, None)
    }
    /// `syscall::xattr::perform` passes the caller's effective credentials here.
    fn xattr_as(&self, _ino: u64, _op: Xattr<'_>, _cred: Option<&crate::fs::permissions::Credentials>) -> Result<usize, Errno> {
        Err(Errno(EOPNOTSUPP))
    }
    /// The access ACL of `ino` or, with `default`, its default ACL (acl(5)),
    /// for a check `InodeAttrs::acl` says needs it; empty without one. It
    /// comes with the attributes it was read under: the mode holds the
    /// entries the permission bits stand for, so a check pairs the entries
    /// only with those attributes (`vfs::acl`). A filesystem without ACL
    /// support leaves inodes unmarked, so a check does not call this.
    fn posix_acl(
        &self,
        _ino: u64,
        _default: bool,
    ) -> Result<Option<(InodeAttrs, crate::fs::attrs::posix_acl::Acl)>, Errno> {
        Ok(None)
    }
    /// After the VFS creates `ino` in `dir` with an owner-only interim mode
    /// and no umask, a filesystem with POSIX ACLs applies acl(5) "OBJECT
    /// CREATION AND DEFAULT ACLs": with a default ACL on `dir`, `ino` takes
    /// its access ACL (and, for a directory, its default ACL) and the mode
    /// the requested `bits` and that ACL give, in one mutation. When `dir`
    /// has lost its default ACL since the create, the object stays as it was
    /// created. A filesystem without ACL support leaves directories
    /// unmarked, so the VFS does not call this.
    fn inherit_acls(&self, _dir: u64, _ino: u64, _bits: u32) -> Result<(), Errno> {
        Ok(())
    }
}
