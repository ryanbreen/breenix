//! Mount identity and traversal, independent of the kernel's locking and backends.
use crate::fs::{attrs::MountFlags, errno::Errno};
use crate::syscall::errno::{EBUSY, EINVAL, ELOOP, ENOENT, ENOMEM, ENOSPC, EPERM};
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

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
    /// The mount held, which may have left the table.
    pub fn id(&self) -> usize {
        self.state.id
    }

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
    /// Made by mount(2)'s MS_BIND, so unmounting it only removes this entry.
    pub subtree: bool,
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
            source: Vec::new(),
            generation: Vec::new(),
            kept: None,
            tied: false,
            propagation: Propagation::Private,
            custody: None,
            state: Arc::new(MountState {
                id,
                flags: AtomicU8::new(MountState::pack(flags)),
                writers: AtomicUsize::new(0),
            }),
        }
    }

    pub fn flags(&self) -> MountFlags {
        self.state.flags()
    }

    /// The mount whose filesystem this one shows: itself, or for a bind and
    /// for a copy in another namespace the mount that filesystem was made as.
    pub fn storage(&self) -> usize {
        self.bind.map_or(self.id, |(storage, _)| storage)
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
        let state = MountState {
            id,
            flags: AtomicU8::new(MountState::pack(self.flags())),
            writers: AtomicUsize::new(0),
        };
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
            source: copy_bytes(&self.source)?,
            generation: copy_bytes(&self.generation)?,
            kept: self.kept,
            tied: self.tied,
            propagation: self.propagation,
            custody: self.custody.clone(),
            state: Arc::try_new(state).map_err(|_| Errno(ENOMEM))?,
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

pub struct MountTable<B> {
    entries: Vec<Entry<B>>,
    /// Directories claimed now, each named by its storage. A directory can
    /// have several claims of one kind, but not one of each kind.
    claims: Vec<(InodeKey, Claimed)>,
    next_id: usize,
    /// The peer group made last.
    groups: u32,
}

impl<B> MountTable<B> {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            claims: Vec::new(),
            next_id: 1,
            groups: 0,
        }
    }

    pub fn allocate_id(&mut self) -> Result<usize, Errno> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Errno(ENOSPC))?;
        Ok(id)
    }

    /// Add a mount, in the namespace of the directory it covers. ENOENT when
    /// that directory's mount left a created namespace meanwhile.
    pub fn insert(&mut self, mut entry: Entry<B>) -> Result<(), Errno> {
        if let Some((on, _)) = entry.cover {
            entry.space = match self.get(on) {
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
    /// last mount has gone since the caller found it, and it was stopped.
    pub fn insert_beside(&mut self, entry: Entry<B>) -> Result<(), Errno> {
        if !self.entries.iter().any(|m| m.storage() == entry.storage()) {
            return Err(Errno(EBUSY));
        }
        self.insert(entry)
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

    /// Whether a mount other than `id` shows the same filesystem. For a mount
    /// that shows a `tree` of its own in a filesystem others show as well,
    /// only one of that tree counts.
    pub fn shared(&self, id: usize, tree: bool) -> bool {
        let Some(entry) = self.get(id) else { return false };
        let shows = |m: &Entry<B>| m.bind.unwrap_or((m.id, m.root));
        self.entries.iter().any(|m| {
            m.id != id && if tree { shows(m) == shows(entry) } else { m.storage() == entry.storage() }
        })
    }

    /// Whether another mount is on mount `id`.
    pub fn covered(&self, id: usize) -> bool {
        self.get(id).is_some_and(|entry| self.is_covered(entry))
    }

    /// Copy namespace `from` as a new one (mount_namespaces(7), CLONE_NEWNS):
    /// every mount again, with an id and flags of its own, on the copy of the
    /// mount it was on. With `less` the copies are kept as they are (`Entry::kept`).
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
        if new == was || old.cover.0 == was {
            return Err(Errno(EBUSY));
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
            let on = self.get(id).and_then(|entry| entry.parent.or(entry.cover));
            at = on.map(|key| key.0).filter(|next| *next != id);
            Some(id)
        })
    }

    /// Take mount `id` and every mount below it out of their namespace, into a
    /// new one that no process is in (umount2(2), MNT_DETACH).
    pub fn split(&mut self, id: usize) -> Result<usize, Errno> {
        let from = self.get(id).ok_or(Errno(ENOENT))?.space;
        let space = self.allocate_id()?;
        let mut below = Vec::new();
        below.try_reserve_exact(self.entries.len()).map_err(|_| Errno(ENOMEM))?;
        for entry in self.entries.iter().filter(|m| m.space == from) {
            if self.above(entry.id).any(|at| at == id) {
                below.push(entry.id);
            }
        }
        for entry in self.entries.iter_mut().filter(|m| below.contains(&m.id)) {
            entry.space = space;
        }
        Ok(space)
    }

    /// A mount of namespace `space` that no other mount there is on.
    pub fn leaf(&self, space: usize) -> Option<usize> {
        let mut mounts = self.entries.iter().filter(|m| m.space == space);
        mounts.find(|m| !self.is_covered(m)).map(|m| m.id)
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
        let entry = self.get(id).ok_or(Errno(ENOENT))?;
        // "Mount flags and atime flags become locked when propagated from a more
        // privileged to a less privileged mount namespace": EPERM to clear one.
        let bits = MountState::pack(flags);
        if entry.kept.is_some_and(|kept| MountState::pack(kept) & !bits != 0) {
            return Err(Errno(EPERM));
        }
        let state = &entry.state;
        if flags.read_only && state.writers.load(Ordering::Acquire) != 0 {
            return Err(Errno(EBUSY));
        }
        state.flags.store(bits, Ordering::Release);
        Ok(())
    }

    /// The backend can take no more writes: the mount, and each copy of it in
    /// another namespace, becomes read-only whatever is open through it.
    /// Whether that changed their flags.
    pub fn force_read_only(&mut self, id: usize) -> Option<bool> {
        let shows = |m: &&Entry<B>| m.id == id || m.space != INITIAL && m.storage() == id;
        self.entries.iter().filter(shows).fold(None, |changed, entry| {
            let changes = entry.state.flags.fetch_or(1, Ordering::AcqRel) & 1 == 0;
            Some(changed.unwrap_or(false) || changes)
        })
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
        if moving.cover.is_none() || moving.tied {
            return Err(Errno(EINVAL));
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

    pub fn remove(&mut self, id: usize, force: bool) -> Result<Entry<B>, Errno> {
        self.removable(id, force)?;
        let at = self
            .entries
            .iter()
            .position(|m| m.id == id)
            .ok_or(Errno(ENOENT))?;
        Ok(self.entries.remove(at))
    }

    /// The refusal `remove` would give now.
    pub fn removable(&self, id: usize, force: bool) -> Result<(), Errno> {
        // In the initial namespace a bind keeps the mount it shows. A copy in
        // another namespace holds the filesystem, not this mount of it.
        let entry = self.get(id).ok_or(Errno(ENOENT))?;
        let children = self.is_covered(entry)
            || entry.space == INITIAL && self.entries.iter().any(|m| {
                m.id != id && m.space == INITIAL && m.bind.is_some_and(|key| key.0 == id)
            });
        if children || !force && Arc::strong_count(&entry.state) != 1 {
            return Err(Errno(EBUSY));
        }
        Ok(())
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
