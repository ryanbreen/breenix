//! Mount identity and traversal, independent of the kernel's locking and backends.
use crate::fs::{attrs::MountFlags, errno::Errno};
use crate::syscall::errno::{EAGAIN, EBUSY, EINVAL, ELOOP, ENOENT, ENOMEM, ENOSPC, EPERM};
use alloc::{sync::{Arc, Weak}, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

pub type InodeKey = (usize, u64);

/// A mount's live flags and its regular files open for writing. The table
/// shares it with the mount's open files, so a remount reaches files that are
/// already open. The flags change, and a writer is counted, under the table's
/// lock.
#[derive(Debug)]
pub struct MountState {
    /// The mount's number, which no other mount is ever given.
    id: usize,
    flags: AtomicU8,
    writers: AtomicUsize,
    /// The table has given up its own reference, or is about to
    /// (`MountTable::detach`).
    detached: AtomicBool,
    /// Called when the last user of a detached mount has gone, wherever that was: under
    /// any lock, or in an interrupt.
    last: fn(),
}

/// A counted use. There is no other kind, and it ends when this is dropped and in no other
/// way. The drop that leaves none wakes whoever waits for that.
#[derive(Debug)]
pub struct MountPin(Used);

#[derive(Debug)]
enum Used {
    /// A user's of a mount: an open file, a mapping, a working or root directory, a running
    /// program, and a system call from where its walk steps onto the mount each have one. An
    /// ordinary unmount is refused while there is one (`MountTable::take`), and a detached
    /// mount lives until the last goes.
    Mount(Arc<MountState>),
    /// The kernel's own, of a filesystem and so of all its mounts: a sync, a remount, a
    /// shutdown. The end of the filesystem waits for it, and the unmount of one of several
    /// mounts does not.
    Filesystem(Arc<Filesystem>),
}

/// What the mounts of one filesystem share, and what makes them one: a read-only view of a
/// volume and the binds of its writer too, which have a `storage` each (`Entry::join`).
#[derive(Debug)]
struct Filesystem {
    /// The mount that it was made as, which can have gone while another shows it.
    number: usize,
    /// The kernel's uses, and `AWAITED`.
    uses: AtomicUsize,
    /// Called when the last of them has ended and somebody was told of it before.
    unused: fn(),
    /// A caller got the error of a filesystem that has stopped for good.
    told: AtomicBool,
}

/// Somebody was told that a filesystem is in use, and is woken when it is not.
const AWAITED: usize = 1 << (usize::BITS - 1);

impl Filesystem {
    /// Whether the kernel uses it. Who hears that it does is woken by the end of the last use.
    fn in_use(&self) -> bool {
        if self.uses.load(Ordering::Acquire) & !AWAITED == 0 {
            return false;
        }
        // The last use can have ended since. One that ends from here on sees the mark.
        self.uses.fetch_or(AWAITED, Ordering::AcqRel) & !AWAITED != 0
    }

    fn end_use(&self) {
        if self.uses.fetch_sub(1, Ordering::AcqRel) == AWAITED | 1 {
            // Who is told of a new use from here on is woken too, and asks again.
            self.uses.fetch_and(!AWAITED, Ordering::AcqRel);
            (self.unused)();
        }
    }
}

impl MountPin {
    fn of(filesystem: &Arc<Filesystem>) -> Self {
        filesystem.uses.fetch_add(1, Ordering::AcqRel);
        MountPin(Used::Filesystem(filesystem.clone()))
    }

    fn mount(&self) -> Option<&MountState> {
        match &self.0 {
            Used::Mount(state) => Some(state),
            Used::Filesystem(_) => None,
        }
    }

    /// The number of the mount in use, and for a filesystem's use one that no mount has.
    pub fn id(&self) -> usize {
        self.mount().map_or(usize::MAX, |state| state.id)
    }

    pub fn flags(&self) -> MountFlags {
        self.mount().map_or(MountFlags::default(), MountState::flags)
    }
}

impl Clone for MountPin {
    fn clone(&self) -> Self {
        match &self.0 {
            Used::Mount(state) => MountPin(Used::Mount(state.clone())),
            Used::Filesystem(filesystem) => Self::of(filesystem),
        }
    }
}

impl Drop for MountPin {
    fn drop(&mut self) {
        // The last use of a detached mount is told by its state (`MountState::drop`).
        if let Used::Filesystem(filesystem) = &self.0 {
            filesystem.end_use();
        }
    }
}

impl Drop for MountState {
    fn drop(&mut self) {
        if self.detached.load(Ordering::Acquire) {
            (self.last)();
        }
    }
}

impl MountState {
    fn new(id: usize, flags: MountFlags, last: fn()) -> Self {
        Self {
            id,
            flags: AtomicU8::new(Self::pack(flags)),
            writers: AtomicUsize::new(0),
            detached: AtomicBool::new(false),
            last,
        }
    }

    fn pack(flags: MountFlags) -> u8 {
        flags.statvfs_bits() as u8
    }

    fn flags(&self) -> MountFlags {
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
    on: MountPin,
    writer: bool,
}

impl MountHold {
    /// The hold of a file that is not opened for writing.
    pub fn reading(on: MountPin) -> Self {
        MountHold { on, writer: false }
    }

    /// The mount held, which may have left the table.
    pub fn id(&self) -> usize {
        self.on.id()
    }

    pub fn flags(&self) -> MountFlags {
        self.on.flags()
    }

    /// The use, for a user that outlives the open file.
    pub fn pin(&self) -> &MountPin {
        &self.on
    }

    /// Whether this counts as a writer: the open asked to write, and the
    /// mount was writable when it was held.
    pub fn writes(&self) -> bool {
        self.writer
    }

    /// Another hold on the same mount, which counts as a writer if this one does. The mount
    /// does not become read-only meanwhile, since this one is there.
    pub fn same(&self) -> Self {
        let on = self.on.clone();
        if let Some(state) = on.mount().filter(|_| self.writer) {
            state.writers.fetch_add(1, Ordering::AcqRel);
        }
        MountHold { on, writer: self.writer }
    }

    /// Another hold on the same mount, not counted as a writer.
    pub fn again(&self) -> Self {
        Self::reading(self.on.clone())
    }
}

impl Drop for MountHold {
    fn drop(&mut self) {
        if let Some(state) = self.on.mount().filter(|_| self.writer) {
            state.writers.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// The mount namespace the boot makes. Every other one is a copy of a
/// namespace, with a number of its own (`MountTable::copy_space`).
pub const INITIAL: usize = 0;

/// Whether mounts and unmounts on a mount would spread (mount_namespaces(7)). No mount has a
/// peer here, a copy of a shared one either, so that nothing spreads yet: a shared mount
/// is a peer group of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Propagation {
    #[default]
    Private,
    /// The number of its peer group.
    Shared(u32),
    /// Private, and no bind copies it.
    Unbindable,
}

/// The file that a mount shows, and holds.
pub trait OneFile: Send + Sync {
    /// Its pathname in its filesystem, as proc_pid_mountinfo(5) has it as the mount's root.
    fn path(&self) -> Result<Vec<u8>, Errno>;
}

/// The table's hold on a mount.
enum Held {
    /// The mount has a name, which counts as one user.
    Named(Arc<MountState>),
    /// A detached mount belongs to its users alone.
    Detached(Weak<MountState>),
}

pub struct Entry<B> {
    pub id: usize,
    /// The mount namespace that shows the mount: the covered directory's.
    pub space: usize,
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
    /// Made by mount(2)'s MS_BIND.
    pub subtree: bool,
    /// The one file that it shows. It is on a file then, and otherwise on a directory.
    pub file: Option<Arc<dyn OneFile>>,
    /// It shows a part of a filesystem, and a rename may have taken a directory out of it.
    pub strays: bool,
    /// It shows the staged root volume of a filesystem that other mounts show too, which
    /// ends with the last mount of its own.
    pub staged: bool,
    /// What mount(2) was given, or the node of a boot mount's disk.
    pub source: Vec<u8>,
    /// The root volume of a boot that chose one, as /proc/mounts names it.
    pub generation: Vec<u8>,
    /// For a mount that came with the copy of a more privileged namespace, whose user
    /// namespace is another: the flags it had, which stay
    /// (mount_namespaces(7), "Restrictions on mount namespaces").
    pub kept: Option<MountFlags>,
    /// Such a mount below the root, which "may not be separated" from what it is on:
    /// it would show what it covers.
    pub tied: bool,
    pub propagation: Propagation,
    /// Namespace custody is released after removal, outside the table lock.
    pub custody: Option<Arc<dyn Send + Sync>>,
    state: Held,
    filesystem: Arc<Filesystem>,
    /// The filesystem ends now, with this mount (`MountTable::take`). A copy that was made
    /// meanwhile has the same number here, and goes or stays with it.
    ending: Option<usize>,
    /// How often a detached mount's filesystem has refused to end, and when it is asked
    /// again, in nanoseconds.
    refusals: u32,
    ask_at: u64,
    /// The mount whose MNT_DETACH took this one's name.
    detached_with: usize,
}

impl<B> Entry<B> {
    /// ENOMEM without the memory for it.
    pub fn new(
        id: usize,
        path: Vec<u8>,
        kind: &'static str,
        flags: MountFlags,
        backend: B,
        root: u64,
        cover: Option<InodeKey>,
        parent: Option<InodeKey>,
    ) -> Result<Self, Errno> {
        let state = MountState::new(id, flags, || {});
        let filesystem = Filesystem { number: id, uses: AtomicUsize::new(0), unused: || {}, told: AtomicBool::new(false) };
        Ok(Self {
            id,
            space: INITIAL,
            device_id: id as u64,
            path,
            kind,
            backend,
            root,
            cover,
            parent,
            bind: None,
            subtree: false,
            file: None,
            strays: false,
            staged: false,
            source: Vec::new(),
            generation: Vec::new(),
            kept: None,
            tied: false,
            propagation: Propagation::Private,
            custody: None,
            state: Held::Named(Arc::try_new(state).map_err(|_| Errno(ENOMEM))?),
            filesystem: Arc::try_new(filesystem).map_err(|_| Errno(ENOMEM))?,
            ending: None,
            refusals: 0,
            ask_at: 0,
            detached_with: 0,
        })
    }

    /// The mount's state, which a detached mount without users has no more.
    fn state(&self) -> Option<Arc<MountState>> {
        match &self.state {
            Held::Named(state) => Some(state.clone()),
            Held::Detached(state) => state.upgrade(),
        }
    }

    pub fn flags(&self) -> MountFlags {
        match &self.state {
            Held::Named(state) => state.flags(),
            Held::Detached(state) => state.upgrade().map_or(MountFlags::default(), |state| state.flags()),
        }
    }

    /// Whether nobody but the table itself has a reference.
    fn unused(&self) -> bool {
        match &self.state {
            Held::Named(state) => Arc::strong_count(state) == 1,
            Held::Detached(state) => state.strong_count() == 0,
        }
    }

    /// Whether the mount lost its name (umount2(2), MNT_DETACH).
    pub fn is_detached(&self) -> bool {
        match &self.state {
            Held::Named(state) => state.detached.load(Ordering::Acquire),
            Held::Detached(_) => true,
        }
    }

    /// Whether the mount's filesystem ends now.
    pub fn is_ending(&self) -> bool {
        self.ending.is_some()
    }

    /// A use of the mount for a user. ENOENT once an unmount has taken it.
    pub fn pin(&self) -> Result<MountPin, Errno> {
        let state = if self.is_ending() { None } else { self.state() };
        state.map(|state| MountPin(Used::Mount(state))).ok_or(Errno(ENOENT))
    }

    /// The kernel's use of the filesystem. ENOENT once an unmount has taken it.
    pub fn pin_filesystem(&self) -> Result<MountPin, Errno> {
        if self.is_ending() { Err(Errno(ENOENT)) } else { Ok(self.pin_ending()) }
    }

    /// A caller gets the error of the filesystem, which has stopped for good.
    pub fn tell(&self) {
        self.filesystem.told.store(true, Ordering::Release);
    }

    pub fn was_told(&self) -> bool {
        self.filesystem.told.load(Ordering::Acquire)
    }

    /// `pin_filesystem` for the shutdown, which waits for one that ends.
    pub fn pin_ending(&self) -> MountPin {
        MountPin::of(&self.filesystem)
    }

    /// Whether something can be mounted on it.
    pub fn takes_mounts(&self) -> bool {
        !self.is_detached() && !self.is_ending()
    }

    /// Have no name any more: the root of a namespace of its own, which no process is in and
    /// whose number no other has, since namespaces and mounts share one count.
    fn leave(&mut self) {
        (self.space, self.cover, self.parent) = (self.id, None, None);
        // `/`, with which each path starts.
        self.path.truncate(1);
        self.tied = false;
    }

    /// The mount whose filesystem this one shows: itself, or for a bind and
    /// for a copy in another namespace the mount that filesystem was made as.
    pub fn storage(&self) -> usize {
        self.bind.map_or(self.id, |(storage, _)| storage)
    }

    /// The filesystem it shows, by the first mount of that one. Two `storage`s can be one.
    pub fn filesystem(&self) -> usize {
        self.filesystem.number
    }

    /// Show the filesystem of `other`, which is in the table, by a `storage` of its own.
    pub fn join(&mut self, other: &Entry<B>) {
        self.filesystem = other.filesystem.clone();
    }

    /// Whether this is the root of a mount namespace.
    pub fn is_space_root(&self) -> bool {
        self.cover.is_none() && self.path == b"/"
    }

    /// Whether this is one of the boot's virtual filesystems, or its root, which are where
    /// their pathname says and cover no directory. A copy of one, in another namespace or
    /// by a bind, is on the mount that its parent is in.
    pub fn is_boots_own(&self) -> bool {
        self.cover.is_none() && self.space == INITIAL && !self.subtree
    }

    /// The same mount once more, as `id` in namespace `space`, with flags of its own.
    fn again(&self, id: usize, space: usize, backend: B) -> Result<Self, Errno> {
        let last = self.state().map_or((|| {}) as fn(), |state| state.last);
        let state = MountState::new(id, self.flags(), last);
        Ok(Entry {
            id,
            space,
            device_id: self.device_id,
            path: copy_bytes(&self.path)?,
            kind: self.kind,
            backend,
            root: self.root,
            cover: self.cover,
            parent: self.parent,
            bind: Some(self.bind.unwrap_or((self.id, self.root))),
            subtree: self.subtree,
            file: self.file.clone(),
            strays: self.strays,
            staged: self.staged,
            source: copy_bytes(&self.source)?,
            generation: copy_bytes(&self.generation)?,
            kept: self.kept,
            tied: self.tied,
            propagation: self.propagation,
            custody: self.custody.clone(),
            state: Held::Named(Arc::try_new(state).map_err(|_| Errno(ENOMEM))?),
            filesystem: self.filesystem.clone(),
            ending: self.ending,
            refusals: 0,
            ask_at: 0,
            detached_with: 0,
        })
    }

    /// The final component of the name it was mounted at. Empty for a root,
    /// and for a mount stacked on one.
    pub fn name(&self) -> &[u8] {
        self.path.rsplit(|byte| *byte == b'/').next().unwrap_or_default()
    }
}

/// Where pivot_root(2) puts the old root.
pub struct PutOld {
    pub path: Vec<u8>,
    pub cover: InodeKey,
    pub parent: InodeKey,
    pub custody: Option<Arc<dyn Send + Sync>>,
}

/// What a system call under way will do to a directory it has claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// Mount on it, or show it as a bind's root.
    Mount,
    Removal,
}

/// What `MountTable::take` left.
pub enum Taken<B> {
    /// The mount has left the table.
    Gone(Entry<B>),
    /// It was the last of its filesystem, which the caller ends now, with no lock held,
    /// and then says `finish` or `put_back`. The mount keeps its place, and gets no user: a
    /// walk that comes to it waits, since what it covers is not to be seen if it stays.
    Ending,
}

pub struct MountTable<B> {
    entries: Vec<Entry<B>>,
    /// Directories claimed now, each named by its storage. A directory can
    /// have several claims of one kind, but not one of each kind.
    claims: Vec<(InodeKey, Claimed)>,
    next_id: usize,
    /// The peer group made last.
    groups: u32,
    /// The machine stops (`stop`).
    stopping: bool,
    last: fn(),
    unused: fn(),
}

impl<B> MountTable<B> {
    pub const fn new() -> Self {
        Self::telling(|| {}, || {})
    }

    /// A table that calls `last` when the last user of a detached mount goes, and `unused`
    /// when the kernel's last use of a filesystem ends that somebody waits for.
    pub const fn telling(last: fn(), unused: fn()) -> Self {
        Self {
            entries: Vec::new(),
            claims: Vec::new(),
            next_id: 1,
            groups: 0,
            stopping: false,
            last,
            unused,
        }
    }

    /// The machine stops: from here on every filesystem belongs to the shutdown, which ends
    /// them itself. No unmount takes one (`would_end`), nor the thread that ends the detached
    /// ones (`idle_mounts`), and none is added. One that is ending already goes on with that.
    /// `false` is for the tests, which go on afterwards.
    pub fn stop(&mut self, stopping: bool) {
        self.stopping = stopping;
    }

    pub fn allocate_id(&mut self) -> Result<usize, Errno> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Errno(ENOSPC))?;
        Ok(id)
    }

    /// Add a mount, in the namespace of the directory it covers. ENOENT when
    /// that directory's mount was unmounted meanwhile, or is being unmounted.
    pub fn insert(&mut self, mut entry: Entry<B>) -> Result<(), Errno> {
        if self.stopping && entry.bind.is_none() {
            return Err(Errno(EBUSY));
        }
        if let Held::Named(state) = &mut entry.state {
            if let Some(state) = Arc::get_mut(state) {
                state.last = self.last;
            }
        }
        if let Some(filesystem) = Arc::get_mut(&mut entry.filesystem) {
            filesystem.unused = self.unused;
        }
        if let Some((on, _)) = entry.cover {
            entry.space = match self.get(on) {
                Some(covering) if !covering.takes_mounts() => return Err(Errno(ENOENT)),
                Some(covering) => covering.space,
                None if entry.space != INITIAL => return Err(Errno(ENOENT)),
                None => INITIAL,
            };
        }
        if self.entries.iter().any(|m| m.id == entry.id)
            || self.taken(entry.space, &entry.path, entry.cover, entry.parent)
        {
            return Err(Errno(EBUSY));
        }
        self.entries.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        self.next_id = self.next_id.max(entry.id.checked_add(1).ok_or(Errno(ENOSPC))?);
        // On a shared mount a new one is shared too.
        if self.on_shared(&entry) {
            entry.propagation = Propagation::Shared(0);
        }
        entry.propagation = self.grouped(entry.propagation);
        let storage = entry.storage();
        if let Some(other) = self.entries.iter().find(|m| m.storage() == storage) {
            entry.filesystem = other.filesystem.clone();
        }
        self.entries.push(entry);
        Ok(())
    }

    /// The mount on whose root directory `entry` is stacked.
    pub fn stacked_on(&self, entry: &Entry<B>) -> Option<&Entry<B>> {
        let (on, directory) = entry.cover?;
        self.get(on).filter(|on| on.root == directory)
    }

    /// Whether the mount that `entry` is on is shared.
    fn on_shared(&self, entry: &Entry<B>) -> bool {
        let on = entry.parent.or(entry.cover).and_then(|(on, _)| self.get(on));
        on.is_some_and(|on| matches!(on.propagation, Propagation::Shared(_)))
    }

    /// `propagation`, with a new peer group for a shared mount.
    fn grouped(&mut self, propagation: Propagation) -> Propagation {
        let Propagation::Shared(_) = propagation else { return propagation };
        self.groups = self.groups.wrapping_add(1).max(1);
        Propagation::Shared(self.groups)
    }

    /// Give mount `id`, and with `below` every mount under it, a propagation type
    /// (mount(2), MS_REC). MS_SLAVE (`None`) makes a shared mount that has no peer
    /// private, and leaves any other as it is.
    pub fn set_propagation(&mut self, id: usize, below: bool, to: Option<Propagation>) -> Result<(), Errno> {
        self.get(id).ok_or(Errno(ENOENT))?;
        for at in 0..self.entries.len() {
            let entry = &self.entries[at];
            if entry.id != id && !(below && self.above(entry.id).any(|on| on == id)) {
                continue;
            }
            let was = entry.propagation;
            self.entries[at].propagation = match to {
                Some(Propagation::Shared(_)) if matches!(was, Propagation::Shared(_)) => was,
                None if was == Propagation::Unbindable => was,
                to => self.grouped(to.unwrap_or_default()),
            };
        }
        Ok(())
    }

    /// `insert` for one more mount of a filesystem that is mounted. EBUSY if its
    /// last mount has gone since the caller found it, or is going.
    pub fn insert_beside(&mut self, entry: Entry<B>) -> Result<(), Errno> {
        self.goes_on(&entry)?;
        self.insert(entry)
    }

    fn goes_on(&self, entry: &Entry<B>) -> Result<(), Errno> {
        let shows = |m: &Entry<B>| !m.is_ending() && m.storage() == entry.storage() && (m.staged || !entry.staged);
        if self.entries.iter().any(shows) { Ok(()) } else { Err(Errno(EBUSY)) }
    }

    /// Whether something is mounted there already: on the directory `cover`,
    /// or at the same name of one namespace when either mount covers no
    /// directory. Two different parents make two names of one text.
    fn taken(&self, space: usize, path: &[u8], cover: Option<InodeKey>, parent: Option<InodeKey>) -> bool {
        self.entries.iter().any(|m| match (m.cover, cover) {
            (Some(theirs), Some(ours)) => theirs == ours,
            _ => {
                m.space == space && m.path == path
                    && (m.parent.is_none() || parent.is_none() || m.parent == parent)
            }
        })
    }

    /// The root mount of namespace `space`.
    pub fn root(&self, space: usize) -> Option<&Entry<B>> {
        self.entries.iter().find(|m| m.space == space && m.is_space_root())
    }

    /// The mount that `key`, a directory a walk reached, leads to through the
    /// mounts stacked on it.
    pub fn topmost(&self, key: InodeKey) -> usize {
        let mut at = key;
        // Each step enters another mount, so the table's length bounds them.
        for _ in 0..self.entries.len() {
            let Some(next) = self.enter(at) else { break };
            at = next;
        }
        at.0
    }

    /// Whether another mount shows the filesystem of mount `id`, or for a staged root
    /// volume that one.
    pub fn shared(&self, id: usize) -> bool {
        self.get(id).is_some_and(|entry| self.is_shared(entry))
    }

    fn is_shared(&self, entry: &Entry<B>) -> bool {
        self.entries.iter().any(|m| {
            m.id != entry.id && m.filesystem() == entry.filesystem() && (m.staged || !entry.staged)
        })
    }

    /// Whether another mount is on mount `id`.
    pub fn covered(&self, id: usize) -> bool {
        self.get(id).is_some_and(|entry| self.is_covered(entry))
    }

    /// Copy namespace `from` as a new one (mount_namespaces(7), CLONE_NEWNS):
    /// every mount again, with an id and flags of its own, on the copy of the
    /// mount it was on. With `less` the copies are kept as they are (`Entry::kept`).
    /// The copy of a mount whose filesystem ends now ends with it, so nobody waits here.
    /// `share` gives a copy its backend, or none for a mount
    /// the copy leaves out. Returns the new namespace, and each mount with
    /// its copy. An error leaves the table as it was.
    pub fn copy_space(
        &mut self,
        from: usize,
        less: bool,
        share: impl Fn(&Entry<B>) -> Option<B>,
    ) -> Result<(usize, Vec<(usize, usize)>), Errno> {
        let space = self.allocate_id()?;
        let count = self.entries.iter().filter(|m| m.space == from).count();
        let mut ids = Vec::new();
        ids.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        let mut copies = Vec::new();
        copies.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        self.entries.try_reserve(count).map_err(|_| Errno(ENOMEM))?;
        let mut next_id = self.next_id;
        for entry in self.entries.iter().filter(|m| m.space == from) {
            let Some(backend) = share(entry) else { continue };
            ids.push((entry.id, next_id));
            let mut copy = entry.again(next_id, space, backend)?;
            if less {
                copy.kept = Some(entry.flags());
                copy.tied |= !entry.is_space_root();
                // A slave on Linux, and here without a master.
                if copy.propagation != Propagation::Unbindable {
                    copy.propagation = Propagation::Private;
                }
            }
            copies.push(copy);
            next_id = next_id.checked_add(1).ok_or(Errno(ENOSPC))?;
        }
        let copied = |key: InodeKey| Some((ids.iter().find(|(old, _)| *old == key.0)?.1, key.1));
        // A mount on one that was left out, or has gone, is left out too.
        copies.retain_mut(|entry| {
            let on = |key: Option<InodeKey>| match key {
                None => Some(None),
                Some(key) => copied(key).map(Some),
            };
            let (Some(cover), Some(parent)) = (on(entry.cover), on(entry.parent)) else { return false };
            (entry.cover, entry.parent) = (cover, parent);
            true
        });
        self.next_id = next_id;
        copies.iter_mut().for_each(|copy| copy.propagation = self.grouped(copy.propagation));
        self.entries.append(&mut copies);
        Ok((space, ids))
    }

    /// Add the bind `top` of a directory of mount `from`, and on it a copy of the
    /// mounts `chosen`, which are below that directory, each with its name from there,
    /// and of every mount on those (mount(2), MS_REC). All of it or, with an error,
    /// nothing: a mount that is tied is never missing. `share` is `copy_space`'s.
    pub fn insert_tree(
        &mut self,
        top: Entry<B>,
        from: usize,
        chosen: &[(usize, Vec<u8>)],
        share: impl Fn(&Entry<B>) -> Option<B>,
    ) -> Result<(), Errno> {
        if top.bind.is_some() {
            self.goes_on(&top)?;
        }
        let count = self.entries.len();
        // Each mount looked at, and its copy.
        let mut ids: Vec<(usize, Option<usize>)> = Vec::new();
        ids.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        let mut copies: Vec<Entry<B>> = Vec::new();
        copies.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        let mut next_id = self.next_id.max(top.id.checked_add(1).ok_or(Errno(ENOSPC))?);
        loop {
            let before = ids.len();
            for entry in &self.entries {
                let Some((on, _)) = entry.cover.or(entry.parent) else { continue };
                if ids.iter().any(|(id, _)| *id == entry.id) {
                    continue;
                }
                let named = chosen.iter().find(|(id, _)| *id == entry.id);
                let (above, name) = match (named, ids.iter().find(|(id, _)| *id == on)) {
                    (Some((_, name)), _) if on == from => (&top, name.as_slice()),
                    (_, Some((_, Some(copy)))) => {
                        let was = self.get(on).ok_or(Errno(ENOENT))?;
                        let name = below(&entry.path, &was.path).filter(|name| *name != b"/");
                        let above = copies.iter().find(|m| m.id == *copy).ok_or(Errno(ENOENT))?;
                        (above, name.unwrap_or_default())
                    }
                    // On one that the copy leaves out.
                    (_, Some((_, None))) => {
                        ids.push((entry.id, None));
                        continue;
                    }
                    _ => continue,
                };
                let Some(backend) = share(entry).filter(|_| entry.propagation != Propagation::Unbindable) else {
                    // The bind would show what it covers.
                    if entry.tied {
                        return Err(Errno(EINVAL));
                    }
                    ids.push((entry.id, None));
                    continue;
                };
                let mut copy = entry.again(next_id, top.space, backend)?;
                copy.subtree = true;
                let stem = if above.path == b"/" { &[][..] } else { &above.path };
                copy.path.clear();
                copy.path.try_reserve_exact(stem.len() + name.len() + 1).map_err(|_| Errno(ENOMEM))?;
                copy.path.extend_from_slice(stem);
                copy.path.extend_from_slice(name);
                if copy.path.is_empty() {
                    copy.path.push(b'/');
                }
                for key in [&mut copy.cover, &mut copy.parent].into_iter().flatten() {
                    if key.0 != on {
                        return Err(Errno(EINVAL));
                    }
                    key.0 = above.id;
                }
                ids.push((entry.id, Some(next_id)));
                copies.push(copy);
                next_id = next_id.checked_add(1).ok_or(Errno(ENOSPC))?;
            }
            if ids.len() == before {
                break;
            }
        }
        self.entries.try_reserve(copies.len() + 1).map_err(|_| Errno(ENOMEM))?;
        let id = top.id;
        self.insert(top)?;
        let space = self.get(id).map_or(INITIAL, |entry| entry.space);
        let shared = self.get(id).is_some_and(|top| matches!(top.propagation, Propagation::Shared(_)));
        for copy in &mut copies {
            copy.space = space;
            copy.propagation = self.grouped(if shared { Propagation::Shared(0) } else { copy.propagation });
        }
        self.next_id = next_id;
        self.entries.append(&mut copies);
        Ok(())
    }

    /// Make mount `new` the root of its namespace, and put the root it had at
    /// `old` (pivot_root(2)). A refusal leaves the table as it was. Returns the
    /// custody of the directory `new` covered, for release outside the lock.
    pub fn pivot(&mut self, new: usize, old: PutOld) -> Result<Option<Arc<dyn Send + Sync>>, Errno> {
        let entering = self.get(new).ok_or(Errno(ENOENT))?;
        let was = self.root(entering.space).ok_or(Errno(EINVAL))?.id;
        // "new_root or put_old is on the current root mount."
        if new == was || old.cover.0 == was || entering.is_ending() {
            return Err(Errno(EBUSY));
        }
        if !self.get(old.cover.0).is_some_and(Entry::takes_mounts) {
            return Err(Errno(ENOENT));
        }
        // "put_old is not at or underneath new_root."
        if !self.above(old.cover.0).any(|at| at == new) {
            return Err(Errno(EINVAL));
        }
        if self.enter(old.cover).is_some() {
            return Err(Errno(EBUSY));
        }
        // "The propagation type of the parent mount of new_root ... must not be MS_SHARED;
        // similarly, if put_old is an existing mount point": it is on that mount.
        let shared = |id| self.get(id).is_some_and(|on| matches!(on.propagation, Propagation::Shared(_)));
        if self.on_shared(entering) || shared(old.cover.0) {
            return Err(Errno(EINVAL));
        }
        let entry = self.get_mut(new).ok_or(Errno(ENOENT))?;
        entry.path.clear();
        entry.path.push(b'/');
        (entry.cover, entry.parent) = (None, None);
        let released = entry.custody.take();
        let entry = self.get_mut(was).ok_or(Errno(EINVAL))?;
        entry.path = old.path;
        (entry.cover, entry.parent) = (Some(old.cover), Some(old.parent));
        entry.custody = old.custody;
        Ok(released)
    }

    /// Mount `id`, the one it is on, and so on up to its namespace's root.
    fn above(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        let mut at = Some(id);
        core::iter::from_fn(move || {
            let id = at?;
            let on = self.get(id).and_then(|m| m.parent.or(m.cover));
            at = on.map(|key| key.0).filter(|next| *next != id);
            Some(id)
        })
    }

    /// Take the names of mount `id` and of every mount below it away (umount2(2),
    /// MNT_DETACH). Each is alone from then on, for those who use it. The caller then
    /// drops what `let_go` gives.
    pub fn detach(&mut self, id: usize) -> Result<(), Errno> {
        self.get(id).filter(|entry| !entry.is_detached()).ok_or(Errno(ENOENT))?;
        for at in 0..self.entries.len() {
            if self.above(self.entries[at].id).any(|on| on == id) {
                self.entries[at].detached_with = id;
                self.lose(at);
            }
        }
        // Last, since it is above the others.
        for entry in self.entries.iter_mut().filter(|entry| entry.is_detached()) {
            entry.leave();
        }
        Ok(())
    }

    /// `detach` for every mount of namespace `space`.
    pub fn detach_space(&mut self, space: usize) {
        for at in 0..self.entries.len() {
            if self.entries[at].space == space {
                self.lose(at);
            }
        }
        for entry in self.entries.iter_mut().filter(|entry| entry.is_detached()) {
            entry.leave();
        }
    }

    fn lose(&mut self, at: usize) {
        if let Held::Named(state) = &self.entries[at].state {
            state.detached.store(true, Ordering::Release);
        }
    }

    /// The covered directory of a detached mount and the table's reference to it, for release
    /// with the table unlocked. None once they are all released.
    pub fn let_go(&mut self) -> Option<(Option<Arc<MountState>>, Option<Arc<dyn Send + Sync>>)> {
        let held = |m: &&mut Entry<B>| m.is_detached() && (m.custody.is_some() || matches!(m.state, Held::Named(_)));
        let entry = self.entries.iter_mut().find(held)?;
        let own = match &entry.state {
            Held::Named(state) => {
                let detached = Held::Detached(Arc::downgrade(state));
                match core::mem::replace(&mut entry.state, detached) {
                    Held::Named(state) => Some(state),
                    Held::Detached(_) => None,
                }
            }
            Held::Detached(_) => None,
        };
        Some((own, entry.custody.take()))
    }

    /// The detached mounts that nobody uses any more and whose filesystem does not end
    /// already. One that the kernel uses is not among them, and the end of that use calls
    /// `unused`. As the machine stops they are the shutdown's.
    fn idle_mounts(&self) -> impl Iterator<Item = &Entry<B>> {
        let idle = |m: &&Entry<B>| m.is_detached() && !m.is_ending() && m.unused() && !self.kernel_uses(m);
        self.entries.iter().filter(move |m| !self.stopping && idle(m))
    }

    /// The first of them after `after`, by number, that is to be asked at the time `now`.
    pub fn idle(&self, after: usize, now: u64) -> Option<usize> {
        self.idle_mounts().filter(|m| m.id > after && m.ask_at <= now).map(|m| m.id).min()
    }

    /// When the next of them is to be asked.
    pub fn next_idle(&self) -> Option<u64> {
        self.idle_mounts().map(|m| m.ask_at).min()
    }

    /// Whether one of the mounts that `detach(id)` detached, and that nobody uses, has yet to
    /// end or to refuse that once.
    pub fn is_clearing(&self, id: usize) -> bool {
        self.entries.iter().any(|m| m.detached_with == id && m.is_detached() && m.unused() && m.refusals == 0)
    }

    /// Whether another mount is on `entry`. In the initial namespace the
    /// virtual filesystems, which cover no directory, do not count.
    fn is_covered(&self, entry: &Entry<B>) -> bool {
        self.entries.iter().any(|m| {
            m.id != entry.id && (m.cover.is_some_and(|key| key.0 == entry.id)
                || !m.is_boots_own() && m.parent.is_some_and(|key| key.0 == entry.id))
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry<B>> {
        self.entries.iter()
    }
    /// Set `strays` of each mount that is `chosen`.
    pub fn let_stray(&mut self, chosen: impl Fn(&Entry<B>) -> bool) {
        for entry in &mut self.entries {
            entry.strays |= chosen(entry);
        }
    }
    pub fn get(&self, id: usize) -> Option<&Entry<B>> {
        self.entries.iter().find(|m| m.id == id)
    }
    /// statfs identity belongs to the filesystem, independently of backend type
    /// or device: the mount it was made as, for a bind and for a copy in another
    /// namespace too. An open file asks for that mount itself, which can have
    /// gone while another still shows the filesystem.
    pub fn fsid(&self, id: usize) -> Option<[i32; 2]> {
        let entry = self.entries.iter().find(|m| m.id == id || m.storage() == id)?;
        let made_as = entry.storage() as u64;
        Some([made_as as i32, (made_as >> 32) as i32])
    }
    pub fn device_id(&self, id: usize) -> Option<u64> {
        self.get(id).map(|entry| entry.device_id)
    }
    pub fn get_mut(&mut self, id: usize) -> Option<&mut Entry<B>> {
        self.entries.iter_mut().find(|m| m.id == id)
    }

    /// A use of mount `id` for a user (`Entry::pin`).
    pub fn pin(&self, id: usize) -> Result<MountPin, Errno> {
        self.get(id).ok_or(Errno(ENOENT))?.pin()
    }

    /// Whether the kernel uses the filesystem that ends with `entry`: then `unused` is called
    /// when it does no more.
    fn kernel_uses(&self, entry: &Entry<B>) -> bool {
        !entry.staged && !self.is_shared(entry) && entry.filesystem.in_use()
    }

    /// Whether an unmount of mount `id` waits for another one's end, or for the kernel's use.
    pub fn is_held_up(&self, id: usize) -> bool {
        self.get(id).is_some_and(|entry| entry.is_ending() || self.kernel_uses(entry))
    }

    /// The filesystem made next after the one made as `after`, or the first, of the mounts
    /// that are `wanted`: by the mount that it was made as, or by one of those that are left.
    pub fn next_filesystem(&self, after: Option<usize>, wanted: impl Fn(&Entry<B>) -> bool) -> Option<&Entry<B>> {
        let later = |m: &&Entry<B>| after.is_none_or(|after| m.filesystem() > after) && wanted(m);
        self.entries.iter().filter(later).min_by_key(|m| (m.filesystem(), m.bind.is_some()))
    }

    /// Hold mount `id` for an open file. One opened for writing counts as a
    /// writer unless the mount is read-only, when its caller refuses the open.
    pub fn hold(&self, id: usize, writes: bool) -> Result<MountHold, Errno> {
        Ok(self.hold_on(self.pin(id)?, writes))
    }

    /// `hold` for who has a use of the mount, which may have left the table.
    pub fn hold_on(&self, on: MountPin, writes: bool) -> MountHold {
        let writer = match on.mount() {
            Some(state) if writes && !state.flags().read_only => {
                state.writers.fetch_add(1, Ordering::AcqRel);
                true
            }
            _ => false,
        };
        MountHold { on, writer }
    }

    /// Replace the mount's flags (mount(2), MS_REMOUNT). "source cannot be
    /// remounted read-only, because it still holds files open for writing"
    /// is EBUSY.
    pub fn set_flags(&mut self, id: usize, flags: MountFlags) -> Result<(), Errno> {
        let entry = self.get(id).ok_or(Errno(ENOENT))?;
        // "Mount flags and atime flags become locked when propagated from a more
        // privileged to a less privileged mount namespace": EPERM to clear one.
        let bits = MountState::pack(flags);
        if entry.kept.is_some_and(|kept| MountState::pack(kept) & !bits != 0) {
            return Err(Errno(EPERM));
        }
        let state = entry.state().ok_or(Errno(ENOENT))?;
        if flags.read_only && state.writers.load(Ordering::Acquire) != 0 {
            return Err(Errno(EBUSY));
        }
        state.flags.store(bits, Ordering::Release);
        Ok(())
    }

    /// The backend that was mounted as `storage` can take no more writes: each mount that
    /// shows it becomes read-only whatever is open through it. Whether that changed their
    /// flags, and None if it has no mount.
    pub fn force_read_only(&mut self, storage: usize) -> Option<bool> {
        let shows = |m: &&Entry<B>| m.storage() == storage;
        self.entries.iter().filter(shows).fold(None, |changed, entry| {
            let changes = entry.state().is_some_and(|state| state.flags.fetch_or(1, Ordering::AcqRel) & 1 == 0);
            Some(changed.unwrap_or(false) || changes)
        })
    }

    /// Files open for writing through the mount.
    pub fn writers(&self, id: usize) -> usize {
        let state = self.get(id).and_then(Entry::state);
        state.map_or(0, |state| state.writers.load(Ordering::Acquire))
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
        if moving.cover.is_none() || moving.tied {
            return Err(Errno(EINVAL));
        }
        if moving.is_ending() {
            return Err(Errno(EBUSY));
        }
        // The target's mount can have been unmounted since the walk, or be ending.
        if !self.get(cover.0).is_some_and(|to| to.space == moving.space && to.takes_mounts()) {
            return Err(Errno(ENOENT));
        }
        // "The parent mount of source mount has propagation type MS_SHARED", or an
        // unbindable mount would come onto a shared one.
        let to_shared = self.get(cover.0).is_some_and(|to| matches!(to.propagation, Propagation::Shared(_)));
        let unbindable = |m: &Entry<B>| m.propagation == Propagation::Unbindable && self.above(m.id).any(|at| at == id);
        if self.on_shared(moving) || to_shared && self.entries.iter().any(unbindable) {
            return Err(Errno(EINVAL));
        }
        // "target is a descendant of source": follow the mounts that contain
        // the target up to the namespace root.
        if self.above(cover.0).any(|at| at == id) {
            return Err(Errno(ELOOP));
        }
        if self.taken(moving.space, &path, Some(cover), Some(parent)) {
            return Err(Errno(EBUSY));
        }
        let entry = self.get_mut(id).ok_or(Errno(ENOENT))?;
        entry.path = path;
        entry.cover = Some(cover);
        entry.parent = Some(parent);
        let was = core::mem::replace(&mut entry.custody, custody);
        if to_shared {
            self.set_propagation(id, true, Some(Propagation::Shared(0)))?;
        }
        Ok(was)
    }

    pub fn set_bind(&mut self, id: usize, target: InodeKey) -> Result<(), Errno> {
        if target.0 == id || self.get(target.0).is_none() {
            return Err(Errno(EINVAL));
        }
        let entry = self.get_mut(id).ok_or(Errno(ENOENT))?;
        entry.bind = Some(target);
        entry.root = target.1;
        let shared = self.get(target.0).map(|of| of.filesystem.clone());
        if let (Some(entry), Some(shared)) = (self.get_mut(id), shared) {
            entry.filesystem = shared;
        }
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
        (self.get(id).map_or(id, Entry::storage), ino)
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

    /// Take mount `id` out of the table and leave its filesystem as it is. EBUSY while
    /// another mount is on it, and unless `force` while it has a user.
    pub fn remove(&mut self, id: usize, force: bool) -> Result<Entry<B>, Errno> {
        let at = self.entries.iter().position(|m| m.id == id).ok_or(Errno(ENOENT))?;
        let entry = &self.entries[at];
        if self.is_covered(entry) || !force && (entry.is_ending() || !entry.unused()) {
            return Err(Errno(EBUSY));
        }
        Ok(self.taken_out(at))
    }

    #[cfg(test)]
    pub fn room(&self) -> usize {
        self.entries.capacity()
    }

    /// The mount at `at`, out of the table. The table gives back the room of the
    /// copies that ended namespaces had, when there is memory to move the others.
    fn taken_out(&mut self, at: usize) -> Entry<B> {
        let entry = self.entries.remove(at);
        let room = 2 * self.entries.len().max(8);
        if self.entries.capacity() > 2 * room {
            let mut smaller = Vec::new();
            if smaller.try_reserve_exact(room).is_ok() {
                smaller.append(&mut self.entries);
                self.entries = smaller;
            }
        }
        entry
    }

    /// Whether a filesystem would end with mount `id` if it were unmounted now: EBUSY while
    /// anybody uses it or the machine stops, and EAGAIN while another unmount of it is under
    /// way (`is_held_up`).
    /// `ends` says whether something of its backend must end with its last mount, or why that
    /// cannot be unmounted.
    pub fn would_end(&self, id: usize, ends: impl Fn(&Entry<B>) -> Result<bool, Errno>) -> Result<bool, Errno> {
        let entry = self.get(id).ok_or(Errno(ENOENT))?;
        if entry.is_ending() {
            return Err(Errno(EAGAIN));
        }
        let last = !self.is_shared(entry) && ends(entry)?;
        if self.stopping || self.is_covered(entry) || !entry.unused() {
            return Err(Errno(EBUSY));
        }
        Ok(last)
    }

    /// An ordinary unmount of mount `id`, or the end of a detached mount, as `would_end` says.
    /// EAGAIN too while the kernel uses what would end.
    pub fn take(&mut self, id: usize, ends: impl Fn(&Entry<B>) -> Result<bool, Errno>) -> Result<Taken<B>, Errno> {
        if !self.would_end(id, ends)? {
            return self.remove(id, false).map(Taken::Gone);
        }
        if self.is_held_up(id) {
            return Err(Errno(EAGAIN));
        }
        self.get_mut(id).ok_or(Errno(ENOENT))?.ending = Some(id);
        Ok(Taken::Ending)
    }

    /// The filesystem of mount `id`, which `take` left, has ended: that mount, and then each
    /// copy that was made of it meanwhile, until there is none. EBUSY if something is mounted
    /// on one, which `takes_mounts` refuses.
    pub fn finish(&mut self, id: usize) -> Result<Option<Entry<B>>, Errno> {
        let Some(at) = self.entries.iter().position(|m| m.ending == Some(id)) else { return Ok(None) };
        if self.is_covered(&self.entries[at]) {
            return Err(Errno(EBUSY));
        }
        Ok(Some(self.taken_out(at)))
    }

    /// The filesystem of mount `id`, which `take` left, goes on at the time `now`, and so do
    /// the mount and its copies. For a detached one, how often that was: it is asked again
    /// after a second, and later each time, up to a minute.
    pub fn put_back(&mut self, id: usize, now: u64) -> Option<u32> {
        let mut refusals = None;
        for entry in self.entries.iter_mut().filter(|m| m.ending == Some(id)) {
            entry.ending = None;
            if entry.is_detached() {
                entry.refusals = entry.refusals.saturating_add(1);
                let seconds = (1u64 << (entry.refusals - 1).min(6)).min(60);
                entry.ask_at = now.saturating_add(seconds * 1_000_000_000);
                refusals = refusals.max(Some(entry.refusals));
            }
        }
        refusals
    }

    /// Whether the filesystem of mount `id` ends now.
    pub fn is_ending(&self, id: usize) -> bool {
        self.get(id).is_some_and(Entry::is_ending)
    }

    /// The mount of the initial namespace that holds `path`.
    pub fn find_mount(&self, path: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .filter(|m| m.space == INITIAL && within(path, &m.path))
            .max_by_key(|m| m.path.len())
            .map(|m| m.id)
    }
}

pub fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| Errno(ENOMEM))?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

/// `path` as named from the directory `within`, if it is there.
pub fn below<'a>(path: &'a [u8], within: &[u8]) -> Option<&'a [u8]> {
    if within == b"/" {
        return Some(path);
    }
    match path.strip_prefix(within)? {
        [] => Some(b"/"),
        rest if rest[0] == b'/' => Some(rest),
        _ => None,
    }
}

fn within(path: &[u8], prefix: &[u8]) -> bool {
    prefix == b"/"
        || path.starts_with(prefix) && matches!(path.get(prefix.len()), None | Some(b'/'))
}

/// Render the backend's retained first cause in /proc/mounts options.
pub fn append_failure_options(options: &mut impl core::fmt::Write, failure: Option<(&'static str, i32)>) -> core::fmt::Result {
    match failure {
        Some((branch, errno)) => write!(options, ",failure={branch},failure_errno={errno}"),
        None => Ok(()),
    }
}
