//! Runtime inode identity. The mounted filesystem owns the table; external
//! handles count observers independently of that owner. Drop never performs I/O.

use super::inode_index::InodeIndex;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

static NEXT_MOUNT: AtomicU64 = AtomicU64::new(1);
static NEXT_INCARNATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileKey {
    pub mount_instance: u64,
    pub inode: u32,
    pub incarnation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountPin {
    pub mount_id: usize,
    pub instance: u64,
}

fn identity(next: &AtomicU64) -> Result<u64, &'static str> {
    next.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        value.checked_add(1)
    })
    .map_err(|_| "ext2 identity space exhausted")
}

impl MountPin {
    pub(super) fn new(mount_id: usize) -> Result<Self, &'static str> {
        Ok(Self {
            mount_id,
            instance: identity(&NEXT_MOUNT)?,
        })
    }

    pub fn verify(&self, fs: &super::Ext2Fs) -> Result<(), &'static str> {
        if fs.mount_id != self.mount_id || fs.mount_pin != *self {
            return Err("Stale ext2 mount identity");
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct LiveInode {
    pub key: FileKey,
    pub mount: MountPin,
    pub vnode: crate::fs::vfs::VNode,
    pub size_epoch: AtomicU64,
    pub atime_pending: AtomicU64,
    pub mtime_pending: AtomicU64,
    pub ctime_pending: AtomicU64,
    pub(super) data_io: AtomicBool,
    external_handles: AtomicUsize,
    pending: AtomicBool,
    pub(super) orphan: AtomicBool,
}

impl core::ops::Deref for LiveInode {
    type Target = crate::fs::vfs::VNode;
    fn deref(&self) -> &Self::Target {
        &self.vnode
    }
}
impl LiveInode {
    pub fn touch(&self, read: bool) {
        let now = super::fifo_times::encode(crate::time::current_unix_time_coarse() as u32);
        if read {
            self.atime_pending.store(now, Ordering::Release);
        } else {
            self.mtime_pending.store(now, Ordering::Release);
            self.ctime_pending.store(now, Ordering::Release);
        }
        super::writeback::request();
    }
    fn times_pending(&self) -> bool {
        self.atime_pending.load(Ordering::Acquire) != 0
            || self.mtime_pending.load(Ordering::Acquire) != 0
            || self.ctime_pending.load(Ordering::Acquire) != 0
    }
    pub(super) fn overlay_times(&self, inode: &mut super::Ext2Inode) {
        super::fifo_times::apply(
            inode,
            self.atime_pending.load(Ordering::Acquire),
            self.mtime_pending.load(Ordering::Acquire),
            self.ctime_pending.load(Ordering::Acquire),
        );
    }

    pub(super) fn unused(&self) -> bool {
        self.external_handles.load(Ordering::Acquire) == 0
    }

    /// Queue this orphan for the finalizer service.
    pub(super) fn defer(&self) {
        self.pending.store(true, Ordering::Release);
        super::writeback::request_orphan();
    }

    pub(super) fn publish_size(&self, size: u64) {
        if self.size.load(Ordering::Acquire) != size {
            self.resized(size);
            self.size_epoch.fetch_add(1, Ordering::Release);
        }
    }
}

#[derive(Debug)]
pub struct FileHandle {
    pub(crate) object: Arc<LiveInode>,
}

impl core::ops::Deref for FileHandle {
    type Target = crate::fs::vfs::VNode;
    fn deref(&self) -> &Self::Target {
        &self.object.vnode
    }
}
impl FileHandle {
    fn acquire(object: Arc<LiveInode>) -> Self {
        object.external_handles.fetch_add(1, Ordering::AcqRel);
        Self { object }
    }

    pub fn verify(&self, fs: &super::Ext2Fs) -> Result<u32, &'static str> {
        self.object.mount.verify(fs)?;
        if self.object.key.mount_instance != self.object.mount.instance {
            return Err("Stale ext2 inode mount identity");
        }
        // A counted handle prevents reclamation/reuse under the same FS guard.
        // No resident/identity index lock belongs on the empty-cache I/O path.
        Ok(self.object.key.inode)
    }

    /// Give up the only external handle without deferring it. The caller
    /// holds the filesystem write guard and reclaims the orphan itself; no
    /// other handle can appear because an unlinked inode has no path.
    pub(super) fn release_sole(self) -> Result<Arc<LiveInode>, Self> {
        if self
            .object
            .external_handles
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(self);
        }
        let handle = core::mem::ManuallyDrop::new(self);
        // SAFETY: the handle is never dropped, so its Arc is moved out once.
        Ok(unsafe { core::ptr::read(&handle.object) })
    }
}

impl Clone for FileHandle {
    fn clone(&self) -> Self {
        Self::acquire(self.object.clone())
    }
}

impl Drop for FileHandle {
    fn drop(&mut self) {
        // Only an orphan's last observer leaves work behind, and any last one
        // that outlived its mount. Unused linked inodes are pruned by the next
        // pin and never wake the finalizer.
        if self.object.external_handles.fetch_sub(1, Ordering::AcqRel) == 1 {
            if self.object.orphan.load(Ordering::Acquire) {
                self.object.defer();
            }
            #[cfg(not(test))]
            if super::volume::any_retired() {
                super::writeback::request();
            }
        }
    }
}

/// Unused linked entries one pin examines for retirement.
const PRUNE_PER_PIN: usize = 2;
/// Inodes one ext2 service pass evicts file-mapping cache pages from.
pub const EVICTION_BATCH: usize = 32;

struct Table {
    objects: InodeIndex<Arc<LiveInode>>,
    prune_cursor: u32,
}

impl Table {
    /// Retire unused linked entries from a rotating window, so a pin costs a
    /// bounded number of lookups however many entries the table holds. A pin
    /// examines more entries than it can add, so stale entries do not pile up.
    fn prune(&mut self) {
        use core::ops::Bound::{Excluded, Included, Unbounded};
        let mut stale = [0u32; PRUNE_PER_PIN];
        let mut found = 0;
        let cursor = self.prune_cursor;
        for (&inode, object) in self
            .objects
            .range((Excluded(cursor), Unbounded))
            .chain(self.objects.range((Unbounded, Included(cursor))))
            .take(PRUNE_PER_PIN)
        {
            self.prune_cursor = inode;
            if object.unused()
                && !object.orphan.load(Ordering::Acquire)
                && !object.map.nonempty()
                && !object.times_pending()
            {
                stale[found] = inode;
                found += 1;
            }
        }
        for inode in &stale[..found] {
            self.objects.remove(inode);
        }
    }
}

pub(super) struct LiveInodes {
    table: Mutex<Table>,
}

impl LiveInodes {
    pub fn new() -> Self {
        Self {
            table: Mutex::new(Table {
                objects: InodeIndex::new(),
                prune_cursor: 0,
            }),
        }
    }

    /// Caller holds the selected filesystem guard through path lookup and pin.
    /// `epoch` is that of the mount's writes now.
    pub fn pin(&self, mount: MountPin, inode: u32, size: u64, epoch: u64) -> Result<FileHandle, &'static str> {
        let mut table = self.table.lock();
        // A count can only rise from zero here, under this lock, so unused
        // linked entries are safe to drop; orphans stay until reclaimed.
        table.prune();
        let object = if let Some(object) = table.objects.get(&inode) {
            // An entry kept while unused may predate a size change the caller
            // has just read under the guard.
            object.map.resync_unbound(size);
            object.clone()
        } else {
            let incarnation = identity(&NEXT_INCARNATION)?;
            let filesystem = Arc::try_new(super::adapter::Ext2Adapter::new(mount))
                .map_err(|_| "No memory for inode filesystem")?;
            let vnode = crate::fs::vfs::VNode::new(
                mount.mount_id,
                inode.into(),
                incarnation,
                size,
                crate::fs::vfs::NodeTimes::default(),
                filesystem,
                epoch,
                Arc::try_new(()).map_err(|_| "No memory for inode pin")?,
            )
            .map_err(|_| "No memory for inode mapping state")?;
            let object = Arc::try_new(LiveInode {
                key: FileKey {
                    mount_instance: mount.instance,
                    inode,
                    incarnation,
                },
                mount,
                vnode,
                size_epoch: AtomicU64::new(0),
                atime_pending: AtomicU64::new(0),
                mtime_pending: AtomicU64::new(0),
                ctime_pending: AtomicU64::new(0),
                data_io: AtomicBool::new(false),
                external_handles: AtomicUsize::new(0),
                pending: AtomicBool::new(false),
                orphan: AtomicBool::new(false),
            })
            .map_err(|_| "No memory for ext2 inode object")?;
            table.objects.insert(inode, object.clone())?;
            object
        };
        let handle = FileHandle::acquire(object);
        drop(table);
        // The inode can have a size that a write which failed did not publish, and
        // its file can be mapped, so this may sleep.
        handle.object.publish_size(size);
        Ok(handle)
    }

    pub(super) fn next_times(&self, after: Option<u32>) -> Option<Arc<LiveInode>> {
        self.table
            .lock()
            .objects
            .values()
            .find(|object| {
                after.is_none_or(|ino| object.key.inode > ino)
                    && !object.orphan.load(Ordering::Acquire)
                    && object.times_pending()
            })
            .cloned()
    }

    /// The live entry for `inode`, if one exists.
    pub fn get(&self, inode: u32) -> Option<Arc<LiveInode>> {
        self.table.lock().objects.get(&inode).cloned()
    }

    /// Up to `EVICTION_BATCH` entries whose file-mapping cache holds pages
    /// no binding covers or awaits writeback, in key order starting after
    /// `after` and wrapping, so entries that stay pending cannot keep later
    /// ones out of every batch.
    ///
    /// A refused batch room, taken before the lock, returns no batch.
    pub fn evictions(&self, after: u32) -> Option<alloc::vec::Vec<Arc<LiveInode>>> {
        use core::ops::Bound::{Excluded, Included, Unbounded};
        let mut batch = alloc::vec::Vec::new();
        batch.try_reserve_exact(EVICTION_BATCH).ok()?;
        let table = self.table.lock();
        batch.extend(table
            .objects
            .range((Excluded(after), Unbounded))
            .chain(table.objects.range((Unbounded, Included(after))))
            .map(|(_, object)| object)
            .filter(|object| {
                !object.orphan.load(Ordering::Acquire)
                    && (object.map.eviction_pending() || object.map.writeback_pending())
            })
            .take(EVICTION_BATCH)
            .cloned());
        Some(batch)
    }

    /// Whether any entry's file-mapping cache still awaits eviction.
    pub fn evictions_pending(&self) -> bool {
        self.table.lock().objects.values().any(|object| {
            !object.orphan.load(Ordering::Acquire)
                && (object.map.eviction_pending() || object.map.writeback_pending())
        })
    }

    pub(super) fn active_data_inode(&self) -> Option<u32> {
        self.table.lock().objects.values()
            .find(|object| object.data_io.load(Ordering::Acquire))
            .map(|object| object.key.inode)
    }

    pub fn publish_size(&self, inode: u32, size: u64) {
        if let Some(object) = self.get(inode) {
            object.publish_size(size);
        }
    }

    /// Snapshot dirty mappings without resurrecting an unused orphan. A live
    /// orphan's count must be incremented atomically against the last drop.
    pub(crate) fn dirty_handles(&self) -> Result<alloc::vec::Vec<FileHandle>, &'static str> {
        let table = self.table.lock();
        let mut handles = alloc::vec::Vec::new();
        for object in table
            .objects
            .values()
            .filter(|object| object.map.has_dirty())
        {
            handles
                .try_reserve(1)
                .map_err(|_| "Out of memory for sync handles")?;
            if object.orphan.load(Ordering::Acquire) {
                if object
                    .external_handles
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                        if count == 0 {
                            None
                        } else {
                            count.checked_add(1)
                        }
                    })
                    .is_err()
                {
                    continue;
                }
                handles.push(FileHandle {
                    object: object.clone(),
                });
            } else {
                handles.push(FileHandle::acquire(object.clone()));
            }
        }
        Ok(handles)
    }

    /// Up to 32 unused orphans awaiting finalization, after `after` and
    /// wrapping; a refused batch room returns no batch.
    pub fn pending(&self, after: u32) -> Option<alloc::vec::Vec<Arc<LiveInode>>> {
        use core::ops::Bound::{Excluded, Included, Unbounded};
        const BATCH: usize = 32;
        let mut batch = alloc::vec::Vec::new();
        batch.try_reserve_exact(BATCH).ok()?;
        let table = self.table.lock();
        batch.extend(table
            .objects
            .range((Excluded(after), Unbounded))
            .chain(table.objects.range((Unbounded, Included(after))))
            .map(|(_, object)| object)
            .filter(|object| object.unused() && object.pending.load(Ordering::Acquire))
            .take(BATCH)
            .cloned());
        Some(batch)
    }

    /// Whether any unused orphan awaits finalization.
    pub fn has_pending(&self) -> bool {
        self.table.lock().objects.values()
            .any(|object| object.unused() && object.pending.load(Ordering::Acquire))
    }

    /// Capture the current cohort for a settled accounting observation.
    /// Reserve the table's upper bound while locked: last-handle drops can
    /// publish pending flags without taking this lock.
    pub fn pending_snapshot(&self) -> Result<alloc::vec::Vec<Arc<LiveInode>>, &'static str> {
        let table = self.table.lock();
        let mut objects = alloc::vec::Vec::new();
        objects
            .try_reserve(table.objects.len())
            .map_err(|_| "No memory for ext2 accounting")?;
        objects.extend(
            table
                .objects
                .values()
                .filter(|object| object.unused() && object.pending.load(Ordering::Acquire))
                .cloned(),
        );
        Ok(objects)
    }

    /// A captured Arc may outlive completed reclamation and inode reuse.
    pub fn is_pending(&self, object: &Arc<LiveInode>) -> bool {
        object.unused()
            && object.pending.load(Ordering::Acquire)
            && self
                .table
                .lock()
                .objects
                .get(&object.key.inode)
                .is_some_and(|entry| Arc::ptr_eq(entry, object))
    }

    pub fn remove(&self, object: &Arc<LiveInode>) {
        let mut table = self.table.lock();
        if object.unused()
            && table
                .objects
                .get(&object.key.inode)
                .is_some_and(|entry| Arc::ptr_eq(entry, object))
        {
            table.objects.remove(&object.key.inode);
        }
    }

    /// The first entry after `inode`.
    pub(super) fn next(&self, inode: u32) -> Option<Arc<LiveInode>> {
        use core::ops::Bound::{Excluded, Unbounded};
        self.table.lock().objects.range((Excluded(inode), Unbounded)).next().map(|(_, object)| object.clone())
    }

    /// For a filesystem that writes nothing more: forget the files that have no
    /// name and that nobody has open, with at most `budget` of their pages.
    /// Whether more of them remain.
    pub(super) fn drop_orphans(&self, budget: &mut usize) -> bool {
        let mut after = 0;
        loop {
            let Some(orphans) = self.pending(after) else { return true };
            let Some(last) = orphans.last() else { return false };
            if last.key.inode <= after { return true; }
            after = last.key.inode;
            for object in &orphans {
                if *budget == 0 || object.map.discard_unobserved(budget) { return true; }
                self.remove(object);
            }
            // What they held goes here, without the table's lock: a directory has
            // the one that it was in, which can be such a file too.
        }
    }

    /// For a filesystem that no mount shows any more and that writes nothing:
    /// drop the pages, at most `budget`, of the inodes that nobody has open.
    /// They cannot be written, and nobody can read them. Whether more of them
    /// remain, or an open file.
    pub(super) fn let_go(&self, budget: &mut usize) -> bool {
        if self.drop_orphans(budget) { return true; }
        let table = self.table.lock();
        let mut held = false;
        for object in table.objects.values() {
            held |= !object.unused() || object.map.discard_unobserved(budget);
        }
        held
    }

    /// Whether an external handle or an unreclaimed orphan still depends on
    /// this mount. Unused linked entries awaiting pruning do not count.
    pub fn is_pinned(&self) -> bool {
        self.table.lock().objects.values().any(|object| {
            !object.unused() || object.orphan.load(Ordering::Acquire) || object.map.nonempty()
        })
    }
}
