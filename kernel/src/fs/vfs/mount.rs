//! Kernel mount registry. Backends and covers share one identity space.
use super::{
    mount_table::{copy_bytes, Claimed, Entry, InodeKey, MountHold, MountPin, MountTable, Propagation},
    mountinfo::{out_of_memory, Text},
    FileSystem,
};
pub use super::mount_table::{PutOld, INITIAL};
pub use crate::fs::attrs::MountFlags;
use crate::fs::{errno::Errno, ufs};
use crate::process::pid_ns::PidNs;
use crate::syscall::errno::ENOMEM;
use crate::fs::vfs::path_cache;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};
use spin::Mutex;

pub enum Backend {
    Fs(Arc<dyn FileSystem>),
    /// A daemon's mount, by its bridge's number.
    User(u64),
    /// A virtual filesystem. A `/proc` shows the processes of one PID namespace, which
    /// is the first one's for any other.
    Virtual(PidNs),
    /// A namespace file (`/proc/<pid>/ns`) bound onto a file.
    Object(Arc<dyn Pinned>),
}

/// What a bind of a namespace file holds: the mount keeps the namespace.
pub trait Pinned: Send + Sync {
    /// The `type:[inode]` text proc_pid_mountinfo(5) shows as its root.
    fn label(&self) -> Result<Vec<u8>, u64>;
    /// The mount namespace it holds, for a file of that type.
    fn space(&self) -> Option<usize>;
    fn as_any(&self) -> &dyn core::any::Any;
}
pub type MountPoint = Entry<Backend>;
static MOUNT_TABLE: Mutex<MountTable<Backend>> = Mutex::new(MountTable::new());

/// The mount table, locked. The profiling instrument counts each acquisition
/// (`profile::TALLY_MOUNT_LOCK`).
#[inline(always)]
fn mount_table() -> spin::MutexGuard<'static, MountTable<Backend>> {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::tally(crate::profile::TALLY_MOUNT_LOCK);
    #[cfg(test)]
    acquisition_test::acquired();
    MOUNT_TABLE.lock()
}

/// Host checks count this thread's mount-table acquisitions, and can run a
/// table change just before a chosen one.
#[cfg(test)]
pub mod acquisition_test {
    use core::cell::{Cell, RefCell};
    use std::boxed::Box;

    type Change = Box<dyn FnOnce()>;

    std::thread_local! {
        static ACQUISITIONS: Cell<u64> = const { Cell::new(0) };
        static BEFORE: RefCell<Option<(u64, Change)>> = const { RefCell::new(None) };
    }

    pub(super) fn acquired() {
        ACQUISITIONS.with(|count| count.set(count.get() + 1));
        let due = BEFORE.with(|before| {
            let mut before = before.borrow_mut();
            match before.as_mut() {
                Some((1, _)) => before.take().map(|(_, change)| change),
                Some((remaining, _)) => {
                    *remaining -= 1;
                    None
                }
                None => None,
            }
        });
        // The change takes the table itself; acquisition `n` then sees it.
        if let Some(change) = due {
            change();
        }
    }

    /// Run `change` just before this thread's `n`th acquisition from now
    /// (1 is the next). Returns whether an earlier request was still pending.
    pub fn before(n: u64, change: Change) -> bool {
        assert!(n >= 1, "acquisitions are counted from 1");
        BEFORE.with(|before| before.borrow_mut().replace((n, change)).is_some())
    }

    /// Withdraw a pending request; whether it was still pending (not run).
    pub fn withdraw() -> bool {
        BEFORE.with(|before| before.borrow_mut().take().is_some())
    }

    std::thread_local! {
        static AFTER_VIEW: RefCell<Option<(u64, Box<dyn FnMut()>)>> = const { RefCell::new(None) };
    }

    /// A namespace or held-directory view has released the table.
    pub(super) fn viewed() {
        let due = AFTER_VIEW.with(|after| {
            let mut after = after.borrow_mut();
            match after.as_mut() {
                Some((0, _)) | None => None,
                Some((remaining, _)) => {
                    *remaining -= 1;
                    after.take()
                }
            }
        });
        // The change takes the table itself, so it runs outside the borrow.
        if let Some((remaining, mut change)) = due {
            change();
            AFTER_VIEW.with(|after| *after.borrow_mut() = Some((remaining, change)));
        }
    }

    /// Run `change` just after each of this thread's next `n` view copies,
    /// before the walk asks the view anything.
    pub fn after_views(n: u64, change: Box<dyn FnMut()>) {
        AFTER_VIEW.with(|after| *after.borrow_mut() = Some((n, change)));
    }

    /// Withdraw the request; how many of its copies were left (not run).
    pub fn views_left() -> u64 {
        AFTER_VIEW.with(|after| after.borrow_mut().take().map_or(0, |(left, _)| left))
    }

    /// Run `body` and return its result with the acquisitions it made.
    pub fn count<R>(body: impl FnOnce() -> R) -> (R, u64) {
        let before = ACQUISITIONS.with(Cell::get);
        let result = body();
        (result, ACQUISITIONS.with(Cell::get) - before)
    }
}

pub const HOME_FLAGS: MountFlags = MountFlags {
    read_only: false,
    nosuid: true,
    nodev: true,
    noexec: false,
};

/// st_dev of the files in devfs, /dev/shm and /dev/mqueue among them, in
/// devpts, and in procfs. That of sysfs is `procfs::sysfs::DEVICE`.
pub const DEVFS_DEVICE: u64 = 0xffff_0002;
pub const DEVPTS_DEVICE: u64 = 0xffff_0003;
pub const PROCFS_DEVICE: u64 = 0xffff_0004;

/// st_dev of the files that a daemon serves, by its bridge's number.
pub const fn user_device(bridge: u64) -> u64 {
    1 << 63 | bridge
}

pub fn allocate_id() -> Result<usize, Errno> {
    mount_table().allocate_id()
}
pub fn register(entry: MountPoint) -> Result<(), Errno> {
    let mut table = mount_table();
    table.insert(entry)?;
    attach_virtual_parents(&mut table);
    changed(&table);
    Ok(())
}

/// Batch registration from a mounting backend's already selected namespace.
/// The callback may only build entries; it must not lock or access storage.
pub fn register_with(register: impl FnOnce(&mut MountTable<Backend>) -> Result<(), Errno>) -> Result<(), Errno> {
    let mut table = mount_table();
    let result = register(&mut table);
    changed(&table);
    result?;
    attach_virtual_parents(&mut table);
    Ok(())
}

/// Publish a generation and its default-root binds as one namespace change.
pub(crate) fn register_cutover(mut entries: Vec<MountPoint>, writer: usize) -> Result<(), Errno> {
    let mut inserted = Vec::with_capacity(entries.len());
    let mut removed = Vec::with_capacity(entries.len());
    register_with(|table| {
        for mut entry in entries.drain(..) {
            let id = entry.id;
            entry.device_id = writer as u64;
            if let Err(error) = table.insert(entry) {
                for id in inserted.into_iter().rev() {
                    removed.push(table.remove(id, true).expect("unpublished cutover mount"));
                }
                return Err(error);
            }
            inserted.push(id);
        }
        Ok(())
    })
}

/// Install the volatile subtree mount and bind together. A rescue root may
/// already expose read-only binds for these same directories.
pub(crate) fn register_volatile_mounts(tmp: MountPoint, mut run: MountPoint) -> Result<(), Errno> {
    use crate::syscall::errno::EBUSY;

    let tmp_id = tmp.id;
    run.bind = Some((tmp_id, run.root));
    let mut replaced = [None, None];
    let mut rolled_back = None;
    let result = register_with(|table| {
        let publish = (|| {
            for (old, new) in replaced.iter_mut().zip([&tmp, &run]) {
                let Some(current) = table.iter().find(|entry| entry.path == new.path) else {
                    continue;
                };
                if !current.flags().read_only || current.bind != new.cover
                    || current.cover != new.cover || current.parent != new.parent
                {
                    return Err(Errno(EBUSY));
                }
                let id = current.id;
                *old = Some(table.remove(id, false)?);
            }
            table.insert(tmp)?;
            if let Err(error) = table.insert(run) {
                rolled_back = Some(table.remove(tmp_id, true).expect("unpublished volatile mount"));
                return Err(error);
            }
            Ok(())
        })();
        if publish.is_err() {
            for entry in replaced.iter_mut().filter_map(Option::take) {
                table.insert(entry).expect("restore the previous cover");
            }
        }
        publish
    });
    drop(rolled_back);
    drop(replaced);
    result
}

pub(crate) fn is_bind(id: usize) -> bool {
    mount_table().get(id).is_some_and(|entry| entry.bind.is_some())
}

/// Where a mount is in its namespace. One that is stacked on the root of another is where
/// that one is.
pub enum Attachment {
    /// It is the root of this namespace.
    Root(usize),
    /// It is on this name of this directory.
    On(InodeKey, Vec<u8>),
}

pub fn attachment(id: usize) -> Option<Attachment> {
    let table = mount_table();
    let mut entry = table.get(id)?;
    while let Some(below) = table.stacked_on(entry) {
        entry = below;
    }
    if entry.is_space_root() {
        return Some(Attachment::Root(entry.space));
    }
    Some(Attachment::On(entry.parent?, entry.name().to_vec()))
}

/// The root directory of mount namespace `space`.
pub fn root_of(space: usize) -> Option<InodeKey> {
    mount_table().root(space).map(|entry| (entry.id, entry.root))
}

/// The mount namespace that shows mount `id`.
pub fn space_of(id: usize) -> Option<usize> {
    Some(mount_table().get(id)?.space)
}

/// The mount umount2(2) takes at directory `ino` of mount `id`: the last one
/// stacked there.
pub fn topmost(id: usize, ino: u64) -> usize {
    mount_table().topmost((id, ino))
}

/// The mount whose filesystem mount `id` shows (`Entry::storage`).
pub fn storage_of(id: usize) -> Option<usize> {
    mount_table().get(id).map(Entry::storage)
}

/// Whether a mount shows the filesystem that was mounted as `storage`.
pub fn shown(storage: usize) -> bool {
    mount_table().iter().any(|entry| entry.storage() == storage)
}

/// The mount a daemon's directory held open is walked from: `entered`, which it
/// was opened through, or once that has gone the mount of namespace `space`, the
/// caller's, that shows the same filesystem, which was mounted as `storage`.
pub fn reached(entered: usize, storage: usize, space: usize) -> usize {
    let table = mount_table();
    if table.get(entered).is_some() {
        return entered;
    }
    let shows = |entry: &&MountPoint| entry.space == space && entry.storage() == storage;
    let own = table.iter().find(shows).map(|entry| entry.id);
    own.unwrap_or(entered)
}

/// The bridge behind a daemon's mount `id`, or behind a copy of it.
pub fn bridge(id: u64) -> Option<u64> {
    match mount_table().get(id as usize)?.backend {
        Backend::User(bridge) => Some(bridge),
        _ => None,
    }
}

/// The namespace file mounted as `id`.
pub fn object(id: usize) -> Option<Arc<dyn Pinned>> {
    match &mount_table().get(id)?.backend {
        Backend::Object(object) => Some(object.clone()),
        _ => None,
    }
}

/// Copy mount namespace `from` for a process that leaves it: the new
/// namespace, and each mount with its copy. A bind of a mount namespace's file
/// stays behind, so no namespace can hold itself. With `less` the copy is less
/// privileged than `from` (`Entry::kept`).
pub fn copy_space(from: usize, less: bool) -> Result<(usize, Vec<(usize, usize)>), Errno> {
    let mut table = mount_table();
    let copy = table.copy_space(from, less, share)?;
    changed(&table);
    Ok(copy)
}

/// What a copy of `entry` shows. A mount namespace's file is left out, as it could hold
/// the namespace it is in.
fn share(entry: &MountPoint) -> Option<Backend> {
    match &entry.backend {
        Backend::Fs(fs) => Some(Backend::Fs(fs.clone())),
        Backend::User(bridge) => Some(Backend::User(*bridge)),
        Backend::Virtual(pids) => Some(Backend::Virtual(pids.clone())),
        Backend::Object(object) => object.space().is_none().then(|| Backend::Object(object.clone())),
    }
}

/// Register the bind `entry` with a copy of the mounts below what it binds
/// (`MountTable::insert_tree`).
pub fn register_tree(entry: MountPoint, from: usize, chosen: &[(usize, Vec<u8>)]) -> Result<(), Errno> {
    let mut table = mount_table();
    table.insert_tree(entry, from, chosen, share)?;
    changed(&table);
    Ok(())
}

/// A mount that is on another.
pub struct OnMount {
    pub id: usize,
    /// The directory it covers, or for one that is found by its `name` the one that has it.
    pub directory: u64,
    /// `/` and the name, empty for one that covers a directory.
    pub name: Vec<u8>,
    pub tied: bool,
}

/// The mounts on mount `id`.
pub fn mounts_on(id: usize) -> Result<Vec<OnMount>, Errno> {
    let table = mount_table();
    let mut found = Vec::new();
    for entry in table.iter().filter(|entry| entry.id != id) {
        let by_name = matches!(entry.backend, Backend::Object(_)) || entry.cover.is_none();
        let Some((_, directory)) = (if by_name { entry.parent } else { entry.cover }).filter(|on| on.0 == id) else {
            continue;
        };
        let mut name = Vec::new();
        if by_name {
            name.try_reserve_exact(entry.name().len() + 1).map_err(out_of_memory)?;
            name.push(b'/');
            name.extend_from_slice(entry.name());
        }
        found.try_reserve(1).map_err(out_of_memory)?;
        found.push(OnMount { id: entry.id, directory, name, tied: entry.tied });
    }
    Ok(found)
}

/// Make mount `new` the root of its namespace (pivot_root(2)).
pub fn pivot(new: usize, old: PutOld) -> Result<(), Errno> {
    let released = {
        let mut table = mount_table();
        let released = table.pivot(new, old)?;
        changed(&table);
        released
    };
    // The directory it covered is released outside the table lock.
    drop(released);
    Ok(())
}

/// Give mount `id` a propagation type (`MountTable::set_propagation`).
pub fn set_propagation(id: usize, below: bool, to: Option<Propagation>) -> Result<(), Errno> {
    mount_table().set_propagation(id, below, to)
}

/// Take mount `id` and those below it out of their namespace
/// (`MountTable::split`).
pub fn split(id: usize) -> Result<usize, Errno> {
    let mut table = mount_table();
    let space = table.split(id)?;
    changed(&table);
    Ok(space)
}

/// A mount of `space` that no other is on, and its root's inode.
pub fn leaf(space: usize) -> Option<(usize, u64)> {
    let table = mount_table();
    table.leaf(space).and_then(|id| table.get(id)).map(|entry| (entry.id, entry.root))
}

/// Virtual filesystems retain their boot registration order and ids.
pub fn mount(path: &str, kind: &'static str) -> usize {
    let mut table = mount_table();
    let id = table.allocate_id().expect("mount id exhausted");
    let parent = None;
    let mut entry = Entry::new(
        id,
        path.as_bytes().to_vec(),
        kind,
        MountFlags::default(),
        Backend::Virtual(PidNs::FIRST),
        0,
        None,
        parent,
    );
    if path == "/dev" && kind == "devfs" {
        entry.device_id = DEVFS_DEVICE;
    }
    table
        .insert(entry)
        .expect("virtual mount registration");
    attach_virtual_parents(&mut table);
    changed(&table);
    id
}

// x86 registers virtual filesystems before storage; ARM registers them after it.
// Fill their named covers from registered parent roots in either boot order.
fn attach_virtual_parents(table: &mut MountTable<Backend>) {
    let named = |m: &&MountPoint| m.is_boots_own() && at_name(m);
    let parents: Vec<_> = table.iter().filter(named)
        .filter_map(|m| {
            let slash = m.path.iter().rposition(|b| *b == b'/')?;
            let parent_path = if slash == 0 { b"/".as_slice() } else { &m.path[..slash] };
            let parent = table.iter().find(|p| p.space == INITIAL && p.path == parent_path)?;
            Some((m.id, (parent.id, parent.root)))
        }).collect();
    for (id, parent) in parents {
        table.get_mut(id).expect("registered virtual mount").parent = Some(parent);
    }
}

/// Retain a filesystem after releasing the table lock, before backend calls.
pub fn filesystem(id: usize) -> Result<Arc<dyn FileSystem>, Errno> {
    let table = mount_table();
    match &table.get(id).ok_or(Errno(crate::syscall::errno::ENOENT))?.backend {
        Backend::Fs(fs) => Ok(fs.clone()),
        _ => Err(Errno(crate::syscall::errno::EOPNOTSUPP)),
    }
}

pub fn root_inode(id: usize) -> Option<u64> {
    Some(mount_table().get(id)?.root)
}

#[derive(Clone, Copy)]
pub enum Entered {
    Fs(usize, u64),
    User(u64, u64),
    /// A virtual filesystem's mount, and the pathname its entries are looked
    /// up by wherever it is mounted.
    Virtual(usize, &'static str),
    /// A namespace file's mount.
    Object(usize),
}
fn entered(entry: &MountPoint) -> Entered {
    match entry.backend {
        Backend::Fs(_) => Entered::Fs(entry.id, entry.root),
        Backend::User(_) => Entered::User(entry.id as u64, entry.root),
        Backend::Virtual(_) => Entered::Virtual(entry.id, virtual_name(entry.kind)),
        Backend::Object(_) => Entered::Object(entry.id),
    }
}

/// The pathname that devfs, procfs, and sysfs look their own entries up by.
/// Empty for a kind that is only ever reached through one of them.
pub fn virtual_name(kind: &str) -> &'static str {
    match kind {
        "devfs" => "/dev",
        "proc" => "/proc",
        "sysfs" => "/sys",
        _ => "",
    }
}

/// Whether `entry` is a virtual filesystem found by its name, as the boot
/// mounts them. One that mount(2) made covers a directory.
fn at_name(entry: &MountPoint) -> bool {
    matches!(entry.backend, Backend::Virtual(_)) && entry.cover.is_none()
}

/// The mount on top where something covers `key`. Inode covers retain their identity
/// when an ancestor is renamed.
pub fn enter(key: InodeKey) -> Option<Entered> {
    let table = mount_table();
    let id = table.topmost(key);
    if id == key.0 { None } else { table.get(id).map(entered) }
}

/// What is on top where a walk enters `on`: a mount can be on the root of another
/// (`mount_ops::place`).
fn on_top(mut on: Entered, enter: impl Fn(InodeKey) -> Option<Entered>) -> Entered {
    loop {
        let root = match on {
            Entered::Fs(id, ino) => (id, ino),
            Entered::Virtual(id, _) => (id, 0),
            Entered::User(..) | Entered::Object(_) => return on,
        };
        let Some(next) = enter(root) else { return on };
        on = next;
    }
}

/// Virtual covers have no storage inode. Their parent identity and registered
/// final component select them without locking an unrelated storage backend.
pub fn virtual_cover(parent: InodeKey, name: &[u8]) -> Option<Entered> {
    let table = mount_table();
    let found = table.iter().find(|m| at_name(m) && m.parent == Some(parent) && m.name() == name)
        .map(entered);
    drop(table);
    found.map(|found| on_top(found, enter))
}

/// Whether a namespace file is bound onto a file in namespace `space`, so
/// that a walk there must look for a mount on what is not a directory too.
fn covers_files(space: usize) -> bool {
    any_object(&mount_table(), space)
}

fn any_object(table: &MountTable<Backend>, space: usize) -> bool {
    table.iter().any(|m| m.space == space && matches!(m.backend, Backend::Object(_)))
}

const VIEW_COVERS: usize = 16;
const VIEW_VIRTUALS: usize = 8;
const VIEW_NAME: usize = 16;

/// The mount table's answers to one pathname walk, copied under one
/// acquisition (namei's full walk and its cache-only stat): the namespace
/// root, its filesystem, and the table's crossings in table order. The copy
/// is on the stack. A table with more crossings than it holds leaves the view
/// incomplete, and those questions go to the live table.
///
/// A question the view does not hold (another mount's filesystem, a daemon
/// mount's parent, anything an incomplete view is asked) reads the live table.
/// The view is `stale` once the topology has moved since the copy:
/// a change of the table's entries or flags ends in `changed`, which advances
/// it holding the table. A walk that finds its view not stale answered from the table as it still is, including any live read
/// it made, so the syscall acts on the mounts that table selects.
///
/// The `live` view (`NamespaceView::live`) copies no entry: it reads each
/// question, the namespace root included, from the table when it is asked,
/// as the walk did before views, and its `stale` is false.
pub struct NamespaceView {
    /// The mount namespace the view is of, the caller's.
    space: usize,
    /// The namespace root's mount and root inode, as `root_of` gives them
    /// (`usize::MAX` and 0 with no `/` entry).
    mount: usize,
    root: u64,
    /// The path cache's topology generation, read under the same acquisition.
    topology: u64,
    fs: Result<Arc<dyn FileSystem>, Errno>,
    covers: [(InodeKey, Entered); VIEW_COVERS],
    cover_count: usize,
    virtuals: [(InodeKey, u8, [u8; VIEW_NAME], Entered); VIEW_VIRTUALS],
    virtual_count: usize,
    /// As `covers_files`. False for the live view, which asks.
    files: bool,
    complete: bool,
    live: bool,
}

const NO_COVER: (InodeKey, Entered) = ((0, 0), Entered::Fs(0, 0));
const NO_VIRTUAL: (InodeKey, u8, [u8; VIEW_NAME], Entered) = ((0, 0), 0, [0; VIEW_NAME], Entered::Fs(0, 0));

impl NamespaceView {
    /// A view with no copied entry, whose `stale` is false: each question
    /// reads the live table, one acquisition per question, as main's walk
    /// did. A walk whose copied views keep going stale finishes on it.
    pub fn live(space: usize) -> Self {
        NamespaceView {
            space,
            mount: usize::MAX,
            root: 0,
            topology: 0,
            fs: Err(Errno(crate::syscall::errno::ENOENT)),
            covers: [NO_COVER; VIEW_COVERS],
            cover_count: 0,
            virtuals: [NO_VIRTUAL; VIEW_VIRTUALS],
            virtual_count: 0,
            files: false,
            complete: false,
            live: true,
        }
    }

    /// The mount namespace the view is of.
    pub fn space(&self) -> usize {
        self.space
    }

    /// The namespace root's mount and root inode (`usize::MAX` and 0 with no
    /// `/` entry): copied, or for the live view read as `root_of` reads them.
    pub fn root(&self) -> (usize, u64) {
        if self.live {
            return root_of(self.space).unwrap_or((usize::MAX, 0));
        }
        (self.mount, self.root)
    }

    /// Whether a namespace file is mounted on a file of the namespace.
    pub fn covers_files(&self) -> bool {
        if self.live { covers_files(self.space) } else { self.files }
    }

    pub(crate) fn snapshot_root(&self) -> Option<(usize, u64)> {
        (!self.live).then_some((self.mount, self.root))
    }

    /// The path cache's view of the namespace root's filesystem.
    pub(crate) fn root_cache_view(&self) -> Option<path_cache::View> {
        path_cache::filesystem_view(self.fs.as_deref().ok()?, self.root)
    }

    /// As `filesystem(id)`; only a copied view's namespace root is held.
    pub fn filesystem(&self, id: usize) -> Result<Arc<dyn FileSystem>, Errno> {
        if id == self.mount && !self.live {
            return self.fs.clone();
        }
        filesystem(id)
    }

    /// As `enter(key)` on the copied table.
    pub fn enter(&self, key: InodeKey) -> Option<Entered> {
        if !self.complete {
            return enter(key);
        }
        let covers = &self.covers[..self.cover_count];
        let on = |key| covers.iter().find(|(cover, _)| *cover == key).map(|(_, entered)| *entered);
        on(key).map(|entered| on_top(entered, on))
    }

    /// As `virtual_cover(parent, name)` on the copied table.
    pub fn virtual_cover(&self, parent: InodeKey, name: &[u8]) -> Option<Entered> {
        if !self.complete {
            return virtual_cover(parent, name);
        }
        self.virtuals[..self.virtual_count]
            .iter()
            .find(|(at, length, bytes, _)| *at == parent && &bytes[..usize::from(*length)] == name)
            .map(|(.., entered)| on_top(*entered, |key| self.enter(key)))
    }

    /// Whether a virtual filesystem may be mounted on a name in directory
    /// `ino` under any mount id: a copied virtual mount point in that
    /// directory, or any table this view did not copy whole.
    pub fn virtual_parent(&self, ino: u64) -> bool {
        !self.complete
            || self.virtuals[..self.virtual_count].iter().any(|((_, at), ..)| *at == ino)
    }

    /// As `covered_parent(id)`, from the live table.
    pub fn covered_parent(&self, id: usize) -> Option<InodeKey> {
        covered_parent(id)
    }

    /// The table has changed since the copy (a lock-free load). The live view
    /// copied no entry, so this is false for it.
    pub fn stale(&self) -> bool {
        !self.live && path_cache::topology() != self.topology
    }

    fn copy(&mut self, entry: &MountPoint) -> bool {
        if let Some(key) = entry.cover {
            let Some(slot) = self.covers.get_mut(self.cover_count) else { return false };
            *slot = (key, entered(entry));
            self.cover_count += 1;
        }
        if let (true, Some(parent)) = (at_name(entry), entry.parent) {
            let name = entry.name();
            let Some(slot) = self.virtuals.get_mut(self.virtual_count) else { return false };
            if name.len() > VIEW_NAME {
                return false;
            }
            slot.0 = parent;
            slot.1 = name.len() as u8;
            slot.2[..name.len()].copy_from_slice(name);
            slot.3 = entered(entry);
            self.virtual_count += 1;
        }
        true
    }
}

/// Where a walk asks about the directory it is in: its own namespace's view,
/// or, in another namespace's directory (a descriptor or a `/proc/<pid>` link
/// leads there), the live table, which names each mount once for them all.
#[derive(Clone, Copy)]
pub struct Here<'v> {
    view: &'v NamespaceView,
    elsewhere: Option<usize>,
}

impl<'v> Here<'v> {
    pub fn new(view: &'v NamespaceView, space: Option<usize>) -> Self {
        Here { view, elsewhere: space.filter(|space| *space != view.space) }
    }

    /// The root of the namespace, which `..` does not leave.
    pub fn root(&self) -> (usize, u64) {
        match self.elsewhere {
            Some(space) => root_of(space).unwrap_or((usize::MAX, 0)),
            None => self.view.root(),
        }
    }

    pub fn filesystem(&self, id: usize) -> Result<Arc<dyn FileSystem>, Errno> {
        self.view.filesystem(id)
    }

    pub fn enter(&self, key: InodeKey) -> Option<Entered> {
        if self.elsewhere.is_some() { enter(key) } else { self.view.enter(key) }
    }

    pub fn virtual_cover(&self, parent: InodeKey, name: &[u8]) -> Option<Entered> {
        if self.elsewhere.is_some() { virtual_cover(parent, name) } else { self.view.virtual_cover(parent, name) }
    }

    pub fn covers_files(&self) -> bool {
        self.elsewhere.map_or_else(|| self.view.covers_files(), covers_files)
    }
}

/// Copy the root of namespace `space`, its filesystem, and the namespace's
/// crossings under one acquisition.
pub fn namespace_view(space: usize) -> NamespaceView {
    use crate::syscall::errno::{ENOENT, EOPNOTSUPP};
    let table = mount_table();
    let entry = table.root(space);
    let mut view = NamespaceView {
        space,
        mount: entry.map_or(usize::MAX, |entry| entry.id),
        root: entry.map_or(0, |entry| entry.root),
        topology: path_cache::topology(),
        fs: match entry.map(|entry| &entry.backend) {
            Some(Backend::Fs(fs)) => Ok(fs.clone()),
            Some(_) => Err(Errno(EOPNOTSUPP)),
            None => Err(Errno(ENOENT)),
        },
        covers: [NO_COVER; VIEW_COVERS],
        cover_count: 0,
        virtuals: [NO_VIRTUAL; VIEW_VIRTUALS],
        virtual_count: 0,
        files: any_object(&table, space),
        complete: true,
        live: false,
    };
    view.complete = table.iter().filter(|entry| entry.space == space).all(|entry| view.copy(entry));
    drop(table);
    #[cfg(test)]
    acquisition_test::viewed();
    view
}

pub fn is_mount_root(id: usize, ino: u64) -> bool {
    let table = mount_table();
    table.get(id).is_some_and(|m| m.root == ino) || table.enter((id, ino)).is_some()
}

/// A claim on a directory (`MountTable::claim`), held outside the table lock.
pub struct Claim {
    key: InodeKey,
    claimed: Claimed,
}

impl Claim {
    fn new(key: InodeKey, claimed: Claimed) -> Result<Self, Errno> {
        Ok(Claim { key: mount_table().claim(key, claimed)?, claimed })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        mount_table().release(self.key, self.claimed);
    }
}

/// Run `remove`, which removes directory `ino` of mount `id`. EBUSY if a mount
/// covers the directory or is a bind of it (rmdir(2)). `remove` can wait, for a
/// frozen filesystem's thaw among others, and no mount is made there meanwhile.
pub fn removing(id: usize, ino: u64, remove: impl FnOnce() -> Result<(), Errno>) -> Result<(), Errno> {
    let _claim = Claim::new((id, ino), Claimed::Removal)?;
    remove()
}

/// Claim directory `ino` of mount `id` for a mount on it, or for a bind of it.
/// The caller holds the claim until the mount is registered. EBUSY while
/// rmdir(2) is removing the directory, and ENOENT once it has.
pub fn mounting(id: usize, ino: u64) -> Result<Claim, Errno> {
    let claim = Claim::new((id, ino), Claimed::Mount)?;
    if filesystem(id)?.getattr(ino)?.nlink == 0 {
        return Err(Errno(crate::syscall::errno::ENOENT));
    }
    Ok(claim)
}

pub fn path_is_mount(path: &[u8]) -> bool {
    mount_table().iter().any(|m| m.path == path)
}

/// One mount of each filesystem: the one it was made as, or once that is
/// unmounted a copy of it in another namespace.
pub fn storage_mounts() -> Result<Vec<usize>, Errno> {
    let table = mount_table();
    let stands_for = |m: &&MountPoint| {
        matches!(m.backend, Backend::Fs(_)) && match m.bind {
            None => true,
            Some((storage, _)) => {
                table.get(storage).is_none()
                    && table.iter().find(|other| other.storage() == storage).is_some_and(|first| first.id == m.id)
            }
        }
    };
    let mut ids = Vec::new();
    ids.try_reserve_exact(table.iter().count()).map_err(out_of_memory)?;
    ids.extend(table.iter().filter(stands_for).map(|m| m.id));
    Ok(ids)
}

pub fn bind_home_if_unmounted() {
    if find_mount("/home").is_some_and(|id| get_mount_info(id).is_some_and(|m| m.0 == "/home")) {
        return;
    }
    // Resolve and retain the root filesystem's directory before taking the
    // table lock. No backend operation is called while that lock is held.
    let Some((native, backend, source)) = ({
        let table = mount_table();
        table
            .find_mount(b"/")
            .and_then(|id| table.get(id))
            .and_then(|m| match &m.backend {
                Backend::Fs(fs) => Some((m.id, fs.clone(), copy_bytes(&m.source).unwrap_or_default())),
                _ => None,
            })
    }) else {
        return;
    };
    let Ok(root) = backend.root() else { return };
    let Ok(home) = backend.lookup(root, b"home") else {
        return;
    };
    let Ok(pin) = backend.open(home) else { return };
    let Ok(kind) = backend.kind() else { return };
    let mut table = mount_table();
    if table.iter().any(|m| m.path == b"/home") {
        return;
    }
    let id = table.allocate_id().expect("mount id exhausted");
    let mut entry = Entry::new(
        id,
        b"/home".to_vec(),
        kind,
        HOME_FLAGS,
        Backend::Fs(backend),
        home,
        Some((native, home)),
        Some((native, root)),
    );
    entry.custody = Some(pin);
    // A bind is of the same device (`bind_source`).
    entry.source = source;
    table.insert(entry).expect("home bind registration");
    table
        .set_bind(id, (native, home))
        .expect("home bind target");
    changed(&table);
}

pub(crate) fn flags_on(mount: usize) -> Option<MountFlags> {
    Some(mount_table().get(mount)?.flags())
}

pub(crate) struct HeldDirectoryMount {
    /// The first `count` hold a covered directory each.
    covers: [u64; VIEW_COVERS],
    count: usize,
    complete: bool,
}

impl HeldDirectoryMount {
    pub fn covers_child(&self, child: InodeKey) -> bool {
        if self.complete {
            self.covers[..self.count].contains(&child.1)
        } else {
            mount_table().enter(child).is_some()
        }
    }
}

/// Snapshot the held namespace mount's possible child covers.
/// A native cover follows its inode, including a rename through a bind alias.
/// The caller rechecks topology after looking up the child.
pub(crate) fn held_directory_mount(
    parent: InodeKey,
    name: &[u8],
) -> Option<HeldDirectoryMount> {
    let table = mount_table();
    let held = table.get(parent.0)?;
    if !matches!(held.backend, Backend::Fs(_)) {
        return None;
    }
    let mut view = HeldDirectoryMount { covers: [0; VIEW_COVERS], count: 0, complete: true };
    for entry in table.iter() {
        if at_name(entry) && entry.parent == Some(parent) && entry.name() == name {
            return None;
        }
        if let Some((mount, ino)) = entry.cover {
            if mount == parent.0 {
                if let Some(slot) = view.covers.get_mut(view.count) {
                    *slot = ino;
                    view.count += 1;
                } else {
                    view.complete = false;
                }
            }
        }
    }
    drop(table);
    #[cfg(test)]
    acquisition_test::viewed();
    Some(view)
}

pub fn find_mount(path: &str) -> Option<usize> {
    mount_table().find_mount(path.as_bytes())
}
pub fn fsid(id: usize) -> Option<[i32; 2]> {
    mount_table().fsid(id)
}
/// A mount in namespace `space` of the filesystem whose files have this
/// `st_dev` (ustat(2)).
#[cfg(any(test, target_arch = "x86_64"))]
pub(crate) fn of_device(space: usize, device: u64) -> Option<Entered> {
    mount_table().iter().find(|entry| entry.space == space && has_device(entry, device)).map(entered)
}

/// Whether stat(2) gives `device` as the `st_dev` of files on this mount.
#[cfg(any(test, target_arch = "x86_64"))]
fn has_device(entry: &MountPoint, device: u64) -> bool {
    match &entry.backend {
        // In any tree of the storage.
        Backend::Fs(_) => (0..4u64).any(|tree| crate::fs::vfs::device_number(entry.storage(), tree << 62) == device),
        Backend::User(bridge) => user_device(*bridge) == device,
        Backend::Virtual(_) => device == match entry.kind {
            "proc" => PROCFS_DEVICE,
            "sysfs" => crate::fs::procfs::sysfs::DEVICE,
            "devpts" => DEVPTS_DEVICE,
            _ => DEVFS_DEVICE,
        },
        Backend::Object(_) => entry.device_id == device,
    }
}
pub fn device_id(id: usize) -> Option<u64> {
    mount_table().device_id(id)
}
pub fn get_mount_info(id: usize) -> Option<(String, &'static str)> {
    mount_table()
        .get(id)
        .map(|m| (String::from_utf8_lossy(&m.path).into_owned(), m.kind))
}
pub fn list_mounts() -> Vec<(usize, String, &'static str, MountFlags)> {
    mount_table()
        .iter()
        .map(|m| {
            (
                m.id,
                String::from_utf8_lossy(&m.path).into_owned(),
                m.kind,
                m.flags(),
            )
        })
        .collect()
}
pub fn pin(id: usize) -> Result<MountPin, Errno> {
    mount_table().pin(id)
}

/// Hold mount `id` for an open file (`MountTable::hold`).
pub fn hold(id: usize, writes: bool) -> Result<MountHold, Errno> {
    mount_table().hold(id, writes)
}

/// `hold` for another open of the file that `held` was opened for.
pub fn hold_again(held: &MountHold, writes: bool) -> MountHold {
    mount_table().hold_again(held, writes)
}

/// How many entries are read-only. The mutation paths take the table's lock
/// only when there is one.
static READ_ONLY: AtomicUsize = AtomicUsize::new(0);

/// After each change of the table's entries or flags, under its lock.
fn changed(table: &MountTable<Backend>) {
    let read_only = table.iter().filter(|entry| entry.flags().read_only).count();
    READ_ONLY.store(read_only, Ordering::Release);
    path_cache::topology_changed();
}

/// EROFS for a change of the filesystem through read-only mount `id`
/// (mount(2), MS_RDONLY). The caller asks after the errors POSIX puts first,
/// such as EEXIST.
pub fn may_write(id: usize) -> Result<(), Errno> {
    if READ_ONLY.load(Ordering::Acquire) != 0 && flags_on(id).is_some_and(|flags| flags.read_only) {
        return Err(Errno(crate::syscall::errno::EROFS));
    }
    Ok(())
}

/// Replace mount `id`'s per-mount flags (mount(2), MS_REMOUNT).
pub fn set_flags(id: usize, flags: MountFlags) -> Result<(), Errno> {
    let mut table = mount_table();
    table.set_flags(id, flags)?;
    changed(&table);
    Ok(())
}

/// The files open for writing on the mounts of the filesystem that mount `id`
/// shows. It can become read-only at 0 (mount(2), EBUSY).
pub fn filesystem_writers(id: usize) -> usize {
    let table = mount_table();
    let Some(of) = table.get(id).map(Entry::storage) else { return 0 };
    table.iter().filter(|entry| entry.storage() == of).map(|entry| table.writers(entry.id)).sum()
}

/// Where mount `id` is mounted now, named from the directory it covers: a
/// rename above a mount point, or a move of a mount above it, changes the
/// name and not the mount. `/` and the boot's virtual filesystems cover no
/// directory and keep the name they were registered with; in a copy of the
/// namespace, where pivot_root(2) can move the root below them, that is a name
/// in the directory that holds it. The answer is empty for a mount that has
/// gone, or that a rename put out of reach of a pathname.
pub fn mount_point(id: usize) -> Result<Option<Vec<u8>>, Errno> {
    use crate::syscall::errno::{ENOENT, ENOMEM};
    let mut path: Vec<u8> = Vec::new();
    let mut at = id;
    loop {
        // The filesystem that names the directory is asked outside the lock.
        let (mut above, next) = {
            let table = mount_table();
            let Some(entry) = table.get(at) else { return Ok(None) };
            let (text, next): (&[&[u8]], _) = match (entry.cover, entry.parent) {
                // A file is named from its directory, as the walk found it.
                (Some(_), Some(parent)) if matches!(entry.backend, Backend::Object(_)) => {
                    (&[b"/", entry.name()], Some(parent))
                }
                (Some(cover), _) => (&[], Some(cover)),
                (None, Some(parent)) if !entry.is_boots_own() => (&[b"/", entry.name()], Some(parent)),
                _ => (&[&entry.path], None),
            };
            let mut name = Vec::new();
            name.try_reserve_exact(text.iter().map(|part| part.len()).sum()).map_err(|_| Errno(ENOMEM))?;
            text.iter().for_each(|part| name.extend_from_slice(part));
            (name, next)
        };
        if let Some((on, ino)) = next {
            let Some(root) = root_inode(on) else { return Ok(None) };
            // A mount stacked on another is at that one's own name.
            if ino != root {
                let Ok(fs) = filesystem(on) else { return Ok(None) };
                let mut name = match fs.open(ino).and_then(|node| crate::fs::vfs::names::path_from(root, &node)) {
                    Ok((name, true)) => name,
                    Ok((_, false)) | Err(Errno(ENOENT)) => return Ok(None),
                    Err(error) => return Err(error),
                };
                name.try_reserve(above.len()).map_err(|_| Errno(ENOMEM))?;
                name.extend_from_slice(&above);
                above = name;
            }
        } else if above == b"/" && !path.is_empty() {
            above.clear();
        }
        above.try_reserve(path.len()).map_err(|_| Errno(ENOMEM))?;
        above.extend_from_slice(&path);
        path = above;
        let Some((on, _)) = next else { return Ok(Some(path)) };
        at = on;
    }
}

/// Move mount `id` to `path` (mount(2), MS_MOVE).
pub fn relocate(
    id: usize,
    path: Vec<u8>,
    cover: InodeKey,
    parent: InodeKey,
    custody: Option<Arc<dyn Send + Sync>>,
) -> Result<(), Errno> {
    let released = {
        let mut table = mount_table();
        let released = table.relocate(id, path, cover, parent, custody)?;
        changed(&table);
        released
    };
    // The directory it covered before is released outside the table lock.
    drop(released);
    Ok(())
}

/// The mount a bind of mount `id` copies: its storage identity, its
/// filesystem, kind, flags, and source.
pub struct BindSource {
    pub storage: usize,
    pub fs: Arc<dyn FileSystem>,
    pub kind: &'static str,
    pub flags: MountFlags,
    pub kept: Option<MountFlags>,
    pub propagation: Propagation,
    pub source: Vec<u8>,
    pub device_id: u64,
}

pub fn bind_source(id: usize) -> Result<BindSource, Errno> {
    use crate::syscall::errno::{EINVAL, ENOENT, ENOMEM};
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(ENOENT))?;
    let Backend::Fs(fs) = &entry.backend else { return Err(Errno(EINVAL)) };
    if entry.propagation == Propagation::Unbindable {
        return Err(Errno(EINVAL));
    }
    let mut source = Vec::new();
    source.try_reserve_exact(entry.source.len()).map_err(|_| Errno(ENOMEM))?;
    source.extend_from_slice(&entry.source);
    Ok(BindSource {
        storage: entry.storage(),
        fs: fs.clone(),
        kind: entry.kind,
        flags: entry.flags(),
        kept: entry.kept,
        propagation: entry.propagation,
        source,
        device_id: entry.device_id,
    })
}

/// One mount as `/proc/<pid>/mountinfo` needs it, copied out of the table.
pub struct InfoRow {
    pub id: usize,
    pub parent: usize,
    pub kind: &'static str,
    pub flags: MountFlags,
    /// The mount point's name as it was given.
    pub path: Vec<u8>,
    pub source: Vec<u8>,
    pub generation: Vec<u8>,
    pub root: u64,
    pub device_id: u64,
    pub fs: Option<Arc<dyn FileSystem>>,
    pub user: bool,
    pub propagation: Propagation,
    /// What a namespace file's mount shows as its root.
    pub label: Vec<u8>,
}

pub fn info_rows(space: usize) -> Result<Vec<InfoRow>, Errno> {
    let table = mount_table();
    let mut rows = Vec::new();
    rows.try_reserve_exact(table.iter().count()).map_err(out_of_memory)?;
    for entry in table.iter().filter(|entry| entry.space == space) {
        rows.push(InfoRow {
            id: entry.id,
            parent: entry.parent.map_or(entry.id, |(parent, _)| parent),
            kind: entry.kind,
            flags: entry.flags(),
            path: copy_bytes(&entry.path)?,
            source: copy_bytes(&entry.source)?,
            generation: copy_bytes(&entry.generation)?,
            root: entry.root,
            device_id: entry.device_id,
            fs: match &entry.backend {
                Backend::Fs(fs) => Some(fs.clone()),
                Backend::User(_) | Backend::Virtual(_) | Backend::Object(_) => None,
            },
            user: matches!(entry.backend, Backend::User(_)),
            propagation: entry.propagation,
            label: match &entry.backend {
                Backend::Object(object) => object.label().map_err(|errno| Errno(errno as i32))?,
                _ => Vec::new(),
            },
        });
    }
    Ok(rows)
}

/// Name the source of a mount that the boot made of `fs`.
pub fn set_source(fs: &Arc<dyn FileSystem>, source: Vec<u8>) {
    let mut table = mount_table();
    let id = table.iter().find_map(|entry| match &entry.backend {
        Backend::Fs(shown) if Arc::ptr_eq(shown, fs) => Some(entry.id),
        _ => None,
    });
    if let Some(entry) = id.and_then(|id| table.get_mut(id)) {
        entry.source = source;
    }
}

/// Whether `ino` is the root directory of mount `id`, and its unmount needs
/// only the table's entry removed: a tmpfs, whose contents go with it, or a
/// bind or a copy while another mount shows what it does.
pub fn unmounts_alone(id: usize, ino: u64) -> bool {
    alone(&mount_table(), id, ino)
}

fn alone(table: &MountTable<Backend>, id: usize, ino: u64) -> bool {
    table.get(id).is_some_and(|entry| {
        entry.root == ino && (entry.cover.is_some() || entry.space != INITIAL)
            && (entry.kind == "tmpfs"
                || entry.subtree && table.shared(id, false)
                || entry.space != INITIAL && table.shared(id, true))
    })
}

/// Unmount what `unmounts_alone`, asked and done as one step. None for
/// another mount.
pub fn unmount_alone(id: usize, ino: u64, force: bool) -> Option<Result<(), Errno>> {
    let table = mount_table();
    alone(&table, id, ino).then_some(())?;
    Some(remove(table, id, force))
}

/// Whether no other mount shows the filesystem of mount `id`.
pub fn is_last(id: usize) -> bool {
    !mount_table().shared(id, false)
}

/// Whether mount `id` is the root of the initial namespace, which stays.
pub fn stays(id: usize) -> bool {
    mount_table().get(id).is_none_or(MountPoint::is_boots_own)
}

/// Whether another mount is on mount `id`.
pub fn covered(id: usize) -> bool {
    mount_table().covered(id)
}

/// What a bind of the virtual filesystem mounted as `id` copies: its kind, its flags,
/// those of them that stay, its source, and its processes.
pub fn virtual_source(id: usize) -> Result<(&'static str, MountFlags, Option<MountFlags>, Vec<u8>, PidNs, Propagation), Errno> {
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(crate::syscall::errno::ENOENT))?;
    let Backend::Virtual(pids) = &entry.backend else { return Err(Errno(crate::syscall::errno::EINVAL)) };
    if entry.propagation == Propagation::Unbindable {
        return Err(Errno(crate::syscall::errno::EINVAL));
    }
    let mut source = Vec::new();
    source.try_reserve_exact(entry.source.len()).map_err(out_of_memory)?;
    source.extend_from_slice(&entry.source);
    Ok((entry.kind, entry.flags(), entry.kept, source, pids.clone(), entry.propagation))
}

/// The virtual filesystem mounted as `id`: the kind's name.
pub fn virtual_kind(id: usize) -> Option<&'static str> {
    let table = mount_table();
    let entry = table.get(id)?;
    matches!(entry.backend, Backend::Virtual(_)).then_some(entry.kind)
}

/// The PID namespace whose processes the `/proc` mounted as `id` shows.
pub fn pids_of(id: usize) -> Option<PidNs> {
    match &mount_table().get(id)?.backend {
        Backend::Virtual(pids) => Some(pids.clone()),
        _ => None,
    }
}

/// Whether a `/proc` is to be seen in mount namespace `space`.
pub fn shows_proc(space: usize) -> bool {
    let table = mount_table();
    let mut own = table.iter().filter(|entry| entry.space == space && entry.kind == "proc");
    own.any(|entry| !table.covered(entry.id))
}

/// Whether mount `id` came with the copy of a more privileged mount namespace: the
/// filesystem is not the copy's to change, and with the second it stays where it is.
pub fn inherited(id: usize) -> (bool, bool) {
    mount_table().get(id).map_or((false, false), |entry| (entry.kept.is_some(), entry.tied))
}

/// Whether mount `id` is a daemon's.
pub fn is_user(id: usize) -> bool {
    matches!(mount_table().get(id).map(|entry| &entry.backend), Some(Backend::User(_)))
}

pub fn unmount(id: usize, force: bool) -> Result<(), Errno> {
    let table = mount_table();
    remove(table, id, force)
}

/// `unmount` for a mount whose filesystem another one shows too, asked and
/// done as one step. None for the only one: its filesystem is stopped first,
/// and then `unmount_last` removes it. `tree` as in `MountTable::shared`.
pub fn unmount_shared(id: usize, tree: bool, force: bool) -> Option<Result<(), Errno>> {
    let table = mount_table();
    table.shared(id, tree).then_some(())?;
    Some(remove(table, id, force))
}

/// `unmount` for a mount whose filesystem the caller has stopped. EBUSY if a
/// new namespace has copied the mount since: the caller starts it again.
pub fn unmount_last(id: usize, force: bool) -> Result<(), Errno> {
    let table = mount_table();
    if table.shared(id, false) {
        return Err(Errno(crate::syscall::errno::EBUSY));
    }
    remove(table, id, force)
}

/// The refusal that an unmount of mount `id` would end with now, for a caller
/// that has not stopped its filesystem yet.
pub fn removable(id: usize, force: bool) -> Result<(), Errno> {
    mount_table().removable(id, force)
}

fn remove(
    mut table: spin::MutexGuard<'static, MountTable<Backend>>,
    id: usize,
    force: bool,
) -> Result<(), Errno> {
    let removed = table.remove(id, force)?;
    changed(&table);
    let storage = removed.storage();
    let shown = table.iter().any(|entry| entry.storage() == storage);
    drop(table);
    if let Backend::Fs(fs) = &removed.backend {
        if let Some(cache) = fs.pathname_cache(removed.root) {
            if shown { cache.forget_anchor(removed.root) } else { cache.detach(storage) }
        }
    }
    // inotify(7): its last mount went, and the watches in it with it.
    if !shown {
        let user = matches!(removed.backend, Backend::User(_));
        crate::fs::notify::unmounted((!user).then_some(storage), user.then_some(storage as u64));
    }
    // The covered directory's custody goes outside the table lock.
    drop(removed);
    Ok(())
}
pub fn covered_directory(id: usize) -> Option<InodeKey> {
    mount_table().get(id)?.cover
}
pub fn covered_parent(id: usize) -> Option<InodeKey> {
    mount_table().get(id)?.parent
}
pub fn register_user(mut entry: MountPoint) -> Result<(), Errno> {
    // The bridge id is the table id, assigned before publication.
    entry.backend = Backend::User(entry.id as u64);
    register(entry)
}

/// The mounts of namespace `space`, for a process whose root directory is
/// `within` (`mount_ops::below`), as proc_pid_mounts(5) has them. A root volume
/// that the boot chose stands for its disk, which mountinfo names: the installer
/// and the upgrades read there which one runs.
/// A program may read them when memory is short, so a refused allocation is ENOMEM.
pub fn mounts_text(space: usize, within: &[u8]) -> Result<Vec<u8>, Errno> {
    use core::fmt::Write;
    let rows = info_rows(space)?;
    let mut out = Text::default();
    for user in [false, true] {
        for row in rows.iter().filter(|row| row.user == user) {
            // A mount point that cannot be named now keeps the name it was given.
            let named = match mount_point(row.id) {
                Err(Errno(ENOMEM)) => return Err(Errno(ENOMEM)),
                named => named.ok().flatten(),
            };
            let given = named.as_deref().unwrap_or(&row.path);
            let Some(path) = super::mount_table::below(given, within) else { continue };
            if user {
                ufs::mounts_line::push_mount_line(&mut out.0, &row.source, path, row.flags.options()).map_err(out_of_memory)?;
                continue;
            }
            let failure = row.fs.as_ref().and_then(|fs| fs.failure());
            let flags = MountFlags { read_only: row.flags.read_only || failure.is_some(), ..row.flags };
            let source = if row.generation.is_empty() { &row.source } else { &row.generation };
            super::mountinfo::push_source(&mut out.0, source, row.kind)?;
            out.write_str(" ").map_err(out_of_memory)?;
            super::mountinfo::escaped(&mut out.0, path)?;
            // Those of the filesystem stand after "rw" or "ro", and those of the mount follow.
            let sync = row.fs.as_ref().map_or("", |fs| crate::fs::attrs::inode_flags::mount_options(fs.sync_flags()));
            let (access, others) = flags.options().split_at(2);
            write!(out, " {} {access}{sync}{others}", row.kind)
                .and_then(|()| super::mount_table::append_failure_options(&mut out, failure))
                .and_then(|()| out.write_str(" 0 0\n"))
                .map_err(out_of_memory)?;
        }
    }
    Ok(out.0)
}

pub fn remount_read_only(id: usize) -> Result<(), &'static str> {
    let mut table = mount_table();
    if table.force_read_only(id).ok_or("Mount disappeared")? {
        changed(&table);
    }
    Ok(())
}
