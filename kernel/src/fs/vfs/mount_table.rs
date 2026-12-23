//! Mount identity and traversal, independent of the kernel's locking and backends.
use crate::fs::{attrs::MountFlags, errno::Errno};
use crate::syscall::errno::{EBUSY, EINVAL, ELOOP, ENOENT, ENOMEM, ENOSPC};
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

pub type InodeKey = (usize, u64);

/// A mount's live flags and its regular files open for writing. The table
/// shares it with the mount's open files, so a remount reaches files that are
/// already open. The flags change, and a writer is counted, under the table's
/// lock.
#[derive(Debug)]
pub struct MountState {
    flags: AtomicU8,
    writers: AtomicUsize,
}

/// A reference that keeps its mount busy (`MountTable::remove`).
pub type MountPin = Arc<MountState>;

impl MountState {
    fn pack(flags: MountFlags) -> u8 {
        flags.statvfs_bits() as u8
    }

    pub fn flags(&self) -> MountFlags {
        let bits = self.flags.load(Ordering::Acquire);
        MountFlags {
            read_only: bits & 1 != 0,
            nosuid: bits & 2 != 0,
            nodev: bits & 4 != 0,
            noexec: bits & 8 != 0,
        }
    }
}

/// An open file's hold on the mount it was opened through. A writer's hold
/// refuses a read-only remount until it is dropped (mount(2), EBUSY).
#[derive(Debug)]
pub struct MountHold {
    state: MountPin,
    writer: bool,
}

impl MountHold {
    pub fn flags(&self) -> MountFlags {
        self.state.flags()
    }

    /// Whether this counts as a writer: the open asked to write, and the
    /// mount was writable when it was held.
    pub fn writes(&self) -> bool {
        self.writer
    }

    /// Another hold on the same mount, not counted as a writer.
    pub fn again(&self) -> Self {
        MountHold { state: self.state.clone(), writer: false }
    }
}

impl Drop for MountHold {
    fn drop(&mut self) {
        if self.writer {
            self.state.writers.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

pub struct Entry<B> {
    pub id: usize,
    pub device_id: u64,
    /// The pathname the mount was made at, or last moved to. A rename above a
    /// mount point leaves it behind: a mount that covers a directory is found
    /// by `cover`, and named by `mount::mount_point`.
    pub path: Vec<u8>,
    pub kind: &'static str,
    pub backend: B,
    pub root: u64,
    pub cover: Option<InodeKey>,
    pub parent: Option<InodeKey>,
    pub bind: Option<InodeKey>,
    /// Made by mount(2)'s MS_BIND, so unmounting it only removes this entry.
    pub subtree: bool,
    pub source: Vec<u8>,
    /// Namespace custody is released after removal, outside the table lock.
    pub custody: Option<Arc<dyn Send + Sync>>,
    state: MountPin,
}

impl<B> Entry<B> {
    pub fn new(
        id: usize,
        path: Vec<u8>,
        kind: &'static str,
        flags: MountFlags,
        backend: B,
        root: u64,
        cover: Option<InodeKey>,
        parent: Option<InodeKey>,
    ) -> Self {
        Self {
            id,
            device_id: id as u64,
            path,
            kind,
            backend,
            root,
            cover,
            parent,
            bind: None,
            subtree: false,
            source: Vec::new(),
            custody: None,
            state: Arc::new(MountState {
                flags: AtomicU8::new(MountState::pack(flags)),
                writers: AtomicUsize::new(0),
            }),
        }
    }

    pub fn flags(&self) -> MountFlags {
        self.state.flags()
    }
}

/// What a system call under way will do to a directory it has claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// Mount on it, or show it as a bind's root.
    Mount,
    Removal,
}

pub struct MountTable<B> {
    entries: Vec<Entry<B>>,
    /// Directories claimed now, each named by its storage. A directory can
    /// have several claims of one kind, but not one of each kind.
    claims: Vec<(InodeKey, Claimed)>,
    next_id: usize,
}

impl<B> MountTable<B> {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            claims: Vec::new(),
            next_id: 1,
        }
    }

    pub fn allocate_id(&mut self) -> Result<usize, Errno> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Errno(ENOSPC))?;
        Ok(id)
    }

    pub fn insert(&mut self, entry: Entry<B>) -> Result<(), Errno> {
        if self.entries.iter().any(|m| m.id == entry.id) || self.taken(&entry.path, entry.cover) {
            return Err(Errno(EBUSY));
        }
        self.entries.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        self.next_id = self.next_id.max(entry.id.checked_add(1).ok_or(Errno(ENOSPC))?);
        self.entries.push(entry);
        Ok(())
    }

    /// Whether something is mounted there already: on the directory `cover`,
    /// or at the same name when either mount covers no directory.
    fn taken(&self, path: &[u8], cover: Option<InodeKey>) -> bool {
        self.entries.iter().any(|m| match (m.cover, cover) {
            (Some(theirs), Some(ours)) => theirs == ours,
            _ => m.path == path,
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry<B>> {
        self.entries.iter()
    }
    pub fn get(&self, id: usize) -> Option<&Entry<B>> {
        self.entries.iter().find(|m| m.id == id)
    }
    /// statfs identity belongs to the mount, independently of backend type or device.
    pub fn fsid(&self, id: usize) -> Option<[i32; 2]> {
        self.get(id).map(|entry| {
            let id = entry.id as u64;
            [id as i32, (id >> 32) as i32]
        })
    }
    pub fn device_id(&self, id: usize) -> Option<u64> {
        self.get(id).map(|entry| entry.device_id)
    }
    pub fn get_mut(&mut self, id: usize) -> Option<&mut Entry<B>> {
        self.entries.iter_mut().find(|m| m.id == id)
    }

    pub fn pin(&self, id: usize) -> Result<MountPin, Errno> {
        Ok(self.get(id).ok_or(Errno(ENOENT))?.state.clone())
    }

    /// Hold mount `id` for an open file. One opened for writing counts as a
    /// writer unless the mount is read-only, when its caller refuses the open.
    pub fn hold(&self, id: usize, writes: bool) -> Result<MountHold, Errno> {
        Ok(Self::held(self.pin(id)?, writes))
    }

    /// Hold the mount `held` holds, which may have left the table, for
    /// another open of its file.
    pub fn hold_again(&self, held: &MountHold, writes: bool) -> MountHold {
        Self::held(held.state.clone(), writes)
    }

    fn held(state: MountPin, writes: bool) -> MountHold {
        let writer = writes && !state.flags().read_only;
        if writer {
            state.writers.fetch_add(1, Ordering::AcqRel);
        }
        MountHold { state, writer }
    }

    /// Replace the mount's flags (mount(2), MS_REMOUNT). "source cannot be
    /// remounted read-only, because it still holds files open for writing"
    /// is EBUSY.
    pub fn set_flags(&mut self, id: usize, flags: MountFlags) -> Result<(), Errno> {
        let state = &self.get(id).ok_or(Errno(ENOENT))?.state;
        if flags.read_only && state.writers.load(Ordering::Acquire) != 0 {
            return Err(Errno(EBUSY));
        }
        state.flags.store(MountState::pack(flags), Ordering::Release);
        Ok(())
    }

    /// The backend can take no more writes: the mount becomes read-only
    /// whatever is open through it. Whether that changed its flags.
    pub fn force_read_only(&mut self, id: usize) -> Option<bool> {
        let state = &self.get(id)?.state;
        Some(state.flags.fetch_or(1, Ordering::AcqRel) & 1 == 0)
    }

    /// Files open for writing through the mount.
    pub fn writers(&self, id: usize) -> usize {
        self.get(id).map_or(0, |entry| entry.state.writers.load(Ordering::Acquire))
    }

    /// Move mount `id` to `path` (mount(2), MS_MOVE). The mounts below it cover
    /// its directories, so they go along. A refusal leaves the table as it was.
    /// Returns the custody of the directory the mount covered before, for
    /// release outside the lock.
    pub fn relocate(
        &mut self,
        id: usize,
        path: Vec<u8>,
        cover: InodeKey,
        parent: InodeKey,
        custody: Option<Arc<dyn Send + Sync>>,
    ) -> Result<Option<Arc<dyn Send + Sync>>, Errno> {
        let moving = self.get(id).ok_or(Errno(ENOENT))?;
        // "source was not a mount, or was '/'": only a mount that covers a
        // directory can leave it.
        if moving.cover.is_none() {
            return Err(Errno(EINVAL));
        }
        // "target is a descendant of source": follow the mounts that contain
        // the target up to the namespace root.
        let mut above = Some(cover.0);
        while let Some(at) = above {
            if at == id {
                return Err(Errno(ELOOP));
            }
            above = self.get(at).and_then(|entry| entry.parent).map(|key| key.0).filter(|next| *next != at);
        }
        if self.taken(&path, Some(cover)) {
            return Err(Errno(EBUSY));
        }
        let entry = self.get_mut(id).ok_or(Errno(ENOENT))?;
        entry.path = path;
        entry.cover = Some(cover);
        entry.parent = Some(parent);
        Ok(core::mem::replace(&mut entry.custody, custody))
    }

    pub fn set_bind(&mut self, id: usize, target: InodeKey) -> Result<(), Errno> {
        if target.0 == id || self.get(target.0).is_none() {
            return Err(Errno(EINVAL));
        }
        let entry = self.get_mut(id).ok_or(Errno(ENOENT))?;
        entry.bind = Some(target);
        entry.root = target.1;
        Ok(())
    }

    pub fn enter(&self, key: InodeKey) -> Option<InodeKey> {
        self.entries
            .iter()
            .find(|m| m.cover == Some(key))
            .map(|m| (m.id, m.root))
    }

    /// The one name of a directory that several mounts of its storage show.
    fn stored(&self, (id, ino): InodeKey) -> InodeKey {
        (self.get(id).and_then(|m| m.bind).map_or(id, |(storage, _)| storage), ino)
    }

    /// Claim directory `key`, so that no mount is made on a directory while it
    /// is removed. EBUSY while the other kind of claim is held, and for the
    /// removal of a directory that a mount covers or shows as its root.
    /// Returns the name to `release` it by.
    pub fn claim(&mut self, key: InodeKey, claimed: Claimed) -> Result<InodeKey, Errno> {
        let key = self.stored(key);
        let in_use = || {
            self.entries.iter().any(|m| {
                m.cover.map(|cover| self.stored(cover)) == Some(key) || m.bind == Some(key)
            })
        };
        if self.claims.iter().any(|(at, other)| *at == key && *other != claimed)
            || claimed == Claimed::Removal && in_use()
        {
            return Err(Errno(EBUSY));
        }
        self.claims.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        self.claims.push((key, claimed));
        Ok(key)
    }

    pub fn release(&mut self, key: InodeKey, claimed: Claimed) {
        if let Some(at) = self.claims.iter().position(|held| *held == (key, claimed)) {
            self.claims.swap_remove(at);
        }
    }

    pub fn remove(&mut self, id: usize, force: bool) -> Result<Entry<B>, Errno> {
        let at = self
            .entries
            .iter()
            .position(|m| m.id == id)
            .ok_or(Errno(ENOENT))?;
        let children = self.entries.iter().any(|m| {
            m.id != id && (m.cover.is_some_and(|k| k.0 == id) || m.bind.is_some_and(|k| k.0 == id))
        });
        if children || !force && Arc::strong_count(&self.entries[at].state) != 1 {
            return Err(Errno(EBUSY));
        }
        Ok(self.entries.remove(at))
    }

    pub fn find_mount(&self, path: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .filter(|m| within(path, &m.path))
            .max_by_key(|m| m.path.len())
            .map(|m| m.id)
    }
}

fn within(path: &[u8], prefix: &[u8]) -> bool {
    prefix == b"/"
        || path.starts_with(prefix) && matches!(path.get(prefix.len()), None | Some(b'/'))
}

/// Render the backend's retained first cause in /proc/mounts options.
pub fn append_failure_options(options: &mut alloc::string::String, failure: Option<(&'static str, i32)>) {
    use core::fmt::Write;
    if let Some((branch, errno)) = failure {
        write!(options, ",failure={branch},failure_errno={errno}").expect("string write");
    }
}
