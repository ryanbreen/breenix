//! Kernel mount registry. Backends and covers share one identity space.
use super::{
    mount_table::{self, copy_bytes, Claimed, Entry, InodeKey, Kind, MountHold, MountPin, MountTable, OneFile, Places, Propagation, Spot},
    mountinfo::{out_of_memory, Text},
    places, FileSystem,
};
pub use super::mount_table::{PutOld, INITIAL};
pub use super::unmount::wait_ended;
pub use crate::fs::attrs::MountFlags;
use crate::fs::{errno::Errno, ufs};
use crate::process::{pid_ns::PidNs, user_ns::UserNs};
use crate::syscall::errno::{EINVAL, EIO, ENOENT, ENOMEM};
use crate::fs::vfs::path_cache;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::cell::Cell;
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
static MOUNT_TABLE: Mutex<MountTable<Backend>> =
    Mutex::new(MountTable::telling(super::unmount::last_user_gone, super::unmount::unused));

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
    noatime: false,
    nodiratime: false,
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
    let (mut table, places) = in_place(&entry)?;
    table.insert_spreading(entry, &places, share)?;
    attach_virtual_parents(&mut table);
    changed(&table);
    Ok(())
}

/// The table, locked, and where each mount that gets what is mounted where `entry` is has that
/// place: nothing unless it is on a shared mount that has a peer or a slave with another root
/// directory.
fn in_place(entry: &MountPoint) -> Result<(spin::MutexGuard<'static, MountTable<Backend>>, Places), Errno> {
    in_place_of(entry.cover, entry.parent, entry.name())
}

fn in_place_of(
    cover: Option<InodeKey>, parent: Option<InodeKey>, name: &[u8],
) -> Result<(spin::MutexGuard<'static, MountTable<Backend>>, Places), Errno> {
    let mut places = Places::default();
    loop {
        let table = mount_table();
        let Some(cover) = cover else { return Ok((table, places)) };
        let Some(root) = table.unknown(cover.0, &places)? else { return Ok((table, places)) };
        drop(table);
        places.add(root, spot(cover, parent, name, root)?)?;
    }
}

/// Where a mount with the root directory `root` has what the mount of the same filesystem that
/// `cover` is in shows as `cover`, in the directory `parent` by the name `name`.
fn spot(cover: InodeKey, parent: Option<InodeKey>, name: &[u8], root: u64) -> Result<Option<Spot>, Errno> {
    if cover.1 == root {
        return Ok(Some(Spot { parent: root, name: Vec::new() }));
    }
    if let Some(kind) = mount_table().get(cover.0).filter(|on| matches!(on.backend, Backend::Virtual(_))).map(|on| on.kind) {
        let text = |number| if number == 0 { Some(virtual_name(kind)) } else { places::text(number) };
        let (Some(path), Some(top)) = (text(cover.1), text(root)) else { return Ok(None) };
        let name = path.strip_prefix(top).filter(|name| name.starts_with('/'));
        return name.map(|name| Ok(Spot { parent: cover.1, name: copy_bytes(name.as_bytes())? })).transpose();
    }
    let fs = filesystem(cover.0)?;
    let (directory, name) = match parent {
        Some(parent) if parent != cover => (parent.1, copy_bytes(name)?),
        // On the root of that mount, which is a directory or a file elsewhere.
        _ => match one_file(cover.0) {
            Some(file) => file.place()?,
            None => {
                let node = fs.open(cover.1)?;
                let (parent, name) = crate::fs::vfs::names::parent_name(&node)?;
                (parent.ino, name)
            }
        },
    };
    let mut path = match fs.open(directory).and_then(|node| crate::fs::vfs::names::path_from(root, &node)) {
        Ok((path, true)) => path,
        Ok((_, false)) | Err(Errno(ENOENT)) => return Ok(None),
        Err(error) => return Err(error),
    };
    path.try_reserve_exact(name.len() + 1).map_err(out_of_memory)?;
    path.push(b'/');
    path.extend_from_slice(&name);
    Ok(Some(Spot { parent: directory, name: path }))
}

/// `register` for one more mount of a filesystem that is mounted (`MountTable::insert_beside`).
pub fn register_beside(entry: MountPoint) -> Result<(), Errno> {
    let (mut table, places) = in_place(&entry)?;
    table.goes_on(&entry)?;
    table.insert_spreading(entry, &places, share)?;
    changed(&table);
    Ok(())
}

/// A use of mount `id`, which was just made without a place (`MountTable::let_loose`).
pub fn let_loose(id: usize, maker: &UserNs) -> Result<MountPin, Errno> {
    let mut table = mount_table();
    let pin = table.let_loose(id, maker)?;
    let_go(table);
    Ok(pin)
}

/// Whether mount `id` is the first one of a tree without a place.
pub fn is_loose(id: usize) -> bool {
    mount_table().get(id).is_some_and(|entry| entry.loose)
}

/// The user namespace that has rights over mount `id` (`Entry::realm`).
pub fn realm_of(id: usize) -> Option<UserNs> {
    Some(mount_table().get(id)?.realm().clone())
}

/// The user namespace that made the filesystem that mount `id` shows, and that its options
/// belong to.
pub fn owner_of(id: usize) -> Option<UserNs> {
    Some(mount_table().get(id)?.owner().clone())
}

/// The most mounts that a namespace can have (`/proc/sys/fs/mount-max`).
pub fn most() -> usize {
    mount_table().most
}

pub fn set_most(most: usize) {
    mount_table().most = most;
}

/// Whether mount `id` is the one that its filesystem was made as.
pub fn is_first(id: usize) -> bool {
    mount_table().get(id).is_some_and(|entry| !matches!(entry.backend, Backend::Virtual(_)) && entry.filesystem() == id)
}

/// The one file that mount `id` shows, if it does not show a directory.
pub fn one_file(id: usize) -> Option<Arc<dyn OneFile>> {
    mount_table().get(id)?.file.clone()
}

/// Put the tree of the loose mount `id` in its place (`MountTable::attach`).
pub fn attach(id: usize, to: PutOld) -> Result<(), Errno> {
    let (mut table, places) = in_place_of(Some(to.cover), Some(to.parent), to.name())?;
    table.attach(id, to, &places, share)?;
    changed(&table);
    Ok(())
}

/// `register` for a filesystem that was read from a disk just now. The caller may
/// have waited long for that disk, and one that was killed meanwhile mounts nothing:
/// init(8) starts the services after it has given up a slow disk.
#[cfg(not(test))]
pub fn register_disk(entry: MountPoint) -> Result<(), Errno> {
    if crate::syscall::fatal_signal_pending() {
        return Err(Errno(crate::syscall::errno::EINTR));
    }
    register(entry)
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

/// Publish a generation and its default-root binds as one namespace change. They are one
/// filesystem, which the first entry speaks for: `writer` keeps its `st_dev` and its caches.
pub(crate) fn register_cutover(mut entries: Vec<MountPoint>, writer: usize) -> Result<(), Errno> {
    let mut inserted = Vec::with_capacity(entries.len());
    let mut removed = Vec::with_capacity(entries.len());
    register_with(|table| {
        for mut entry in entries.drain(..) {
            let id = entry.id;
            entry.device_id = writer as u64;
            if let Some(view) = inserted.first().and_then(|id| table.get(*id)) {
                entry.join(view);
            }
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
    /// It is on an entry of a virtual filesystem.
    Inside(Inside),
}

/// An entry of a virtual filesystem, other than its root.
#[derive(Clone, Copy)]
pub struct Inside {
    /// The mount that shows it.
    pub on: usize,
    /// The pathname by which the filesystem looks up the root of that mount.
    pub top: &'static str,
    /// The entry's own.
    pub path: &'static str,
}

impl Inside {
    /// From the root of the mount, with the `/` before it.
    pub fn below_top(&self) -> &'static str {
        &self.path[self.top.len()..]
    }
}

/// The entry of a virtual filesystem that `entry` covers, if it does. The boot's devpts has
/// the name `pts` in its devfs.
fn inside(table: &MountTable<Backend>, entry: &MountPoint) -> Option<Inside> {
    if at_name(entry) {
        let on = table.get(entry.parent?.0).filter(|on| matches!(on.backend, Backend::Virtual(_)))?;
        return Some(Inside { on: on.id, top: top_name(on), path: virtual_name(entry.kind) });
    }
    let (on, number) = entry.cover?;
    let covered = table.get(on).filter(|covered| matches!(covered.backend, Backend::Virtual(_)) && covered.root != number)?;
    Some(Inside { on, top: top_name(covered), path: places::text(number)? })
}

/// The pathname by which the virtual filesystem of `entry` looks up what the mount has as its
/// root: the filesystem's own, or that of the one entry a bind shows.
fn top_name(entry: &MountPoint) -> &'static str {
    if entry.root == 0 { virtual_name(entry.kind) } else { places::text(entry.root).unwrap_or("") }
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
    if let Some(inside) = inside(&table, entry) {
        return Some(Attachment::Inside(inside));
    }
    Some(Attachment::On(entry.parent?, entry.name().to_vec()))
}

/// Whether mount `id`, or one that it is stacked on, covers the directory `on`.
pub fn covers(id: usize, on: InodeKey) -> bool {
    let table = mount_table();
    let mut entry = table.get(id);
    while let Some(at) = entry {
        if at.cover == Some(on) {
            return true;
        }
        entry = table.stacked_on(at);
    }
    false
}

/// The root directory of mount namespace `space`.
pub fn root_of(space: usize) -> Option<InodeKey> {
    mount_table().root(space).map(|entry| (entry.id, entry.root))
}

/// The mount namespace that shows mount `id`.
pub fn space_of(id: usize) -> Option<usize> {
    Some(mount_table().get(id)?.space)
}

/// Whether a process of namespace `space` can mount on mount `id`: ENOENT for one that an
/// unmount took its name, and EINVAL for one of another namespace.
pub fn takes_mounts(id: usize, space: usize) -> Result<(), Errno> {
    match mount_table().get(id) {
        Some(entry) if !entry.is_detached() && entry.space != space => Err(Errno(EINVAL)),
        Some(entry) if entry.takes_mounts() => Ok(()),
        _ => Err(Errno(ENOENT)),
    }
}

/// The mount umount2(2) takes at directory `ino` of mount `id`: the last one
/// stacked there.
pub fn topmost(id: usize, ino: u64) -> usize {
    mount_table().topmost((id, ino))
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
/// namespace, and each mount with its copy, held for the process's directories. A
/// bind of a mount namespace's file stays behind, so no namespace can hold itself.
/// The user namespace `owner` owns the copy.
pub fn copy_space(from: usize, owner: &UserNs) -> Result<(usize, Vec<(usize, MountPin)>), Errno> {
    let mut held = Vec::new();
    let mut table = mount_table();
    held.try_reserve_exact(table.iter().filter(|entry| entry.space == from).count()).map_err(out_of_memory)?;
    let (space, copies) = table.copy_space(from, owner, share)?;
    changed(&table);
    // One on a mount that was left out has no copy.
    held.extend(copies.into_iter().filter_map(|(id, copy)| Some((id, table.pin(copy).ok()?))));
    Ok((space, held))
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
    let (mut table, places) = in_place(&entry)?;
    table.insert_tree(entry, from, chosen, &places, share)?;
    changed(&table);
    Ok(())
}

/// A mount that is on another.
pub struct OnMount {
    pub id: usize,
    /// The directory it covers, or for one that is found by its `name` the one that has it.
    /// 0 on a virtual filesystem, where `name` is its pathname from the root of the mount.
    pub directory: u64,
    /// `/` and the name, empty for one that covers a directory.
    pub name: Vec<u8>,
    pub tied: bool,
}

/// Whether the mount shows a file or a namespace file, and so is on a file.
fn shows_file(entry: &MountPoint) -> bool {
    entry.file.is_some() || matches!(entry.backend, Backend::Object(_))
}

/// Whether it is on a file that is named from its directory, as the walk found it, and not on
/// the root of a mount.
fn on_a_name(entry: &MountPoint) -> bool {
    shows_file(entry) && entry.cover != entry.parent
}

/// Whether mount `id` is on a file, and so can move to one only.
#[cfg(not(test))]
pub fn is_on_file(id: usize) -> bool {
    mount_table().get(id).is_some_and(shows_file)
}

/// The mounts on mount `id`.
pub fn mounts_on(id: usize) -> Result<Vec<OnMount>, Errno> {
    let table = mount_table();
    let mut found = Vec::new();
    for entry in table.iter().filter(|entry| entry.id != id) {
        if let Some(inside) = inside(&table, entry).filter(|inside| inside.on == id) {
            let name = copy_bytes(inside.below_top().as_bytes())?;
            found.try_reserve(1).map_err(out_of_memory)?;
            found.push(OnMount { id: entry.id, directory: 0, name, tied: entry.tied });
            continue;
        }
        let by_name = on_a_name(entry) || entry.cover.is_none();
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
pub fn set_propagation(id: usize, below: bool, to: Kind) -> Result<(), Errno> {
    mount_table().set_propagation(id, below, to)
}

/// `MountTable::set_attributes`. EINVAL for a daemon's mount, which keeps its flags.
pub fn set_attributes(id: usize, below: bool, change: (MountFlags, MountFlags), to: Option<Kind>) -> Result<(), Errno> {
    let mut table = mount_table();
    if change != Default::default() && table.get(id).is_some_and(|entry| matches!(entry.backend, Backend::User(_))) {
        return Err(Errno(EINVAL));
    }
    table.set_attributes(id, below, change, to)?;
    changed(&table);
    Ok(())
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
    )
    .expect("virtual mount");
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
    // One at a time, since a mount(2) without memory comes here too.
    loop {
        let next = table.iter().filter(named).find_map(|m| {
            let slash = m.path.iter().rposition(|b| *b == b'/')?;
            let parent_path = if slash == 0 { b"/".as_slice() } else { &m.path[..slash] };
            let parent = table.iter().find(|p| p.space == INITIAL && p.path == parent_path)?;
            let parent = Some((parent.id, parent.root));
            (m.parent != parent).then_some((m.id, parent))
        });
        let Some((id, parent)) = next else { break };
        table.get_mut(id).expect("registered virtual mount").parent = parent;
    }
}

/// A filesystem and the kernel's counted use of it. While there is one the filesystem does not
/// end, so each caller that gets a filesystem from the table has one, until its last access.
#[derive(Clone)]
pub struct InUse {
    // Dropped first: who waits for the use finds the filesystem free.
    fs: Arc<dyn FileSystem>,
    _held: MountPin,
}

impl core::ops::Deref for InUse {
    type Target = Arc<dyn FileSystem>;
    fn deref(&self) -> &Self::Target {
        &self.fs
    }
}

/// Take a use of the filesystem that `entry` shows, with the table locked.
fn in_use(entry: &MountPoint) -> Result<InUse, Errno> {
    match &entry.backend {
        Backend::Fs(fs) => Ok(InUse { fs: fs.clone(), _held: entry.pin_filesystem()? }),
        _ => Err(Errno(crate::syscall::errno::EOPNOTSUPP)),
    }
}

/// The filesystem of mount `id`, in use, for backend calls with the table unlocked. ENOENT
/// once an unmount has taken it.
pub fn filesystem(id: usize) -> Result<InUse, Errno> {
    in_use(mount_table().get(id).ok_or(Errno(crate::syscall::errno::ENOENT))?)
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
    /// A mount whose filesystem ends now. Whether it goes or stays is not known yet, so what
    /// it covers is not to be used: `wait_ended`, and ask again.
    Ending(usize),
}
fn entered(entry: &MountPoint) -> Entered {
    if entry.is_ending() { Entered::Ending(entry.id) } else { root_directory(entry) }
}

/// The root directory of the mount.
fn root_directory(entry: &MountPoint) -> Entered {
    match entry.backend {
        Backend::Fs(_) => Entered::Fs(entry.id, entry.root),
        Backend::User(_) => Entered::User(entry.id as u64, entry.root),
        Backend::Virtual(_) => Entered::Virtual(entry.id, top_name(entry)),
        Backend::Object(_) => Entered::Object(entry.id),
    }
}

/// The pathname that a virtual filesystem looks its own entries up by. That of devpts is
/// below devfs's, which shows it as a directory of its own (`mount_ops`, a bind of it).
pub fn virtual_name(kind: &str) -> &'static str {
    match kind {
        "devfs" => "/dev",
        "devpts" => "/dev/pts",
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
            Entered::Virtual(id, "/dev" | "/dev/pts" | "/proc" | "/sys") => (id, 0),
            Entered::Virtual(id, part) => (id, places::number(part.as_bytes()).unwrap_or(0)),
            Entered::User(..) | Entered::Object(_) | Entered::Ending(_) => return on,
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

/// Whether something is mounted on a file in namespace `space`, so that a walk
/// there must look for a mount on what is not a directory too.
fn covers_files(space: usize) -> bool {
    any_on_file(&mount_table(), space)
}

fn any_on_file(table: &MountTable<Backend>, space: usize) -> bool {
    table.iter().any(|m| m.space == space && shows_file(m))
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
/// The view of a full walk comes with a use of the namespace root's mount, for the walk to
/// have while it is there (`pin`). The cache-only stat needs none: it asks the pathname cache
/// and no filesystem.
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
    /// A use of the namespace root's mount, for the first `pin`.
    pin: Cell<Option<MountPin>>,
    covers: [(InodeKey, Entered); VIEW_COVERS],
    cover_count: usize,
    virtuals: [(InodeKey, u8, [u8; VIEW_NAME], Entered); VIEW_VIRTUALS],
    virtual_count: usize,
    /// As `covers_files`. False for the live view, which asks.
    files: bool,
    complete: bool,
    live: bool,
}

/// A filesystem for a walk that stands on its mount.
pub enum Walked<'v> {
    /// The namespace root's.
    Copied(&'v Arc<dyn FileSystem>),
    Asked(InUse),
}

impl core::ops::Deref for Walked<'_> {
    type Target = Arc<dyn FileSystem>;
    fn deref(&self) -> &Self::Target {
        match self {
            Walked::Copied(fs) => fs,
            Walked::Asked(fs) => fs,
        }
    }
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
            pin: Cell::new(None),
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

    /// The mount namespace that shows mount `id`.
    pub fn space_of(&self, id: usize) -> Option<usize> {
        if !self.live && id == self.mount { Some(self.space) } else { space_of(id) }
    }

    /// The namespace root's mount and root inode (`usize::MAX` and 0 with no
    /// `/` entry): copied, or for the live view read as `root_of` reads them.
    pub fn root(&self) -> (usize, u64) {
        if self.live {
            return root_of(self.space).unwrap_or((usize::MAX, 0));
        }
        (self.mount, self.root)
    }

    /// Whether something is mounted on a file of the namespace.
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

    /// As `filesystem(id)`, for a caller that asks the pathname cache alone, or has a use of
    /// the mount. A copied view lends the namespace root's.
    pub fn filesystem(&self, id: usize) -> Result<Walked<'_>, Errno> {
        if !self.live && id == self.mount {
            return self.fs.as_ref().map(Walked::Copied).map_err(|error| *error);
        }
        filesystem(id).map(Walked::Asked)
    }

    /// As `pin(id)`, for a walk that steps onto the mount.
    pub fn pin(&self, id: usize) -> Result<MountPin, Errno> {
        let own = if id == self.mount { self.pin.take() } else { None };
        own.map_or_else(|| pin(id), Ok)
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

    /// The root of the namespace, which `..` does not leave. A detached mount is the root of
    /// a namespace of its own, and that can be a daemon's.
    pub fn root(&self) -> Entered {
        let found = match self.elsewhere {
            Some(space) => mount_table().root(space).map(root_directory),
            None => {
                let (mount, root) = self.view.root();
                Some(Entered::Fs(mount, root))
            }
        };
        found.unwrap_or(Entered::Fs(usize::MAX, 0))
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

    /// `enter` for the entry that a virtual filesystem mounted as `on` looks up by `path`.
    pub fn enter_inside(&self, on: usize, path: &[u8]) -> Option<Entered> {
        // A devfs without a devpts of its own looks the terminals up itself.
        if path == b"/dev/pts" {
            if let Some(devpts) = self.virtual_cover((on, 0), b"pts") {
                return Some(devpts);
            }
        }
        if INSIDE.load(Ordering::Acquire) == 0 {
            return None;
        }
        self.enter((on, places::number(path)?))
    }
}

/// Copy the root of namespace `space`, its filesystem, with `walks` a use of its mount, and
/// the namespace's crossings under one acquisition.
pub fn namespace_view(space: usize, walks: bool) -> NamespaceView {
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
        pin: Cell::new(entry.filter(|_| walks).and_then(|entry| entry.pin().ok())),
        covers: [NO_COVER; VIEW_COVERS],
        cover_count: 0,
        virtuals: [NO_VIRTUAL; VIEW_VIRTUALS],
        virtual_count: 0,
        files: any_on_file(&table, space),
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
    /// For a mount, the one that the directory is on: it is not unmounted before the new one
    /// is there.
    _on: Option<MountPin>,
}

impl Claim {
    fn new(key: InodeKey, claimed: Claimed) -> Result<Self, Errno> {
        let mut table = mount_table();
        let on = match claimed {
            Claimed::Mount => Some(table.pin(key.0)?),
            Claimed::Removal => None,
        };
        let claim = table.claim(key, claimed);
        // The last reference to a mount is not dropped with the table locked.
        drop(table);
        Ok(Claim { key: claim?, claimed, _on: on })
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
/// rmdir(2) is removing the directory, and ENOENT once it has, or once mount `id` is gone.
pub fn mounting(id: usize, ino: u64) -> Result<Claim, Errno> {
    let claim = Claim::new((id, ino), Claimed::Mount)?;
    if filesystem(id)?.getattr(ino)?.nlink == 0 {
        return Err(Errno(crate::syscall::errno::ENOENT));
    }
    Ok(claim)
}

pub fn path_is_mount(path: &[u8]) -> bool {
    mount_table().iter().any(|m| m.cover.is_none() && m.path == path)
}

/// A filesystem that is mounted.
#[derive(Clone)]
pub struct Mounted {
    /// `Entry::filesystem`: the mount that it was made as, which can have gone.
    pub number: usize,
    pub fs: InUse,
}

impl Mounted {
    /// `root`, `home`, or where it is mounted, and for one that has lost its name its device.
    pub fn name(&self) -> String {
        described(self.number)
    }
}

/// The filesystem made next after the one that was made as `after`, or the first. One that is
/// ending is passed over.
pub fn next_filesystem(after: Option<usize>) -> Option<Mounted> {
    let table = mount_table();
    let entry = table.next_filesystem(after, |entry| matches!(entry.backend, Backend::Fs(_)) && !entry.is_ending())?;
    Some(Mounted { number: entry.filesystem(), fs: in_use(entry).ok()? })
}

/// `f` for each filesystem, one after another until one fails. Only the one that `f` has is in
/// use, so that what one of them waits for keeps no other from ending.
pub fn each_filesystem<E>(mut f: impl FnMut(&Mounted) -> Result<(), E>) -> Result<(), E> {
    let mut after = None;
    while let Some(one) = next_filesystem(after) {
        after = Some(one.number);
        f(&one)?;
    }
    Ok(())
}

/// The machine stops (`MountTable::stop`): every filesystem, one that is ending too, for the
/// one caller that ends them from here on. ENOMEM leaves the table as it was.
pub fn stop() -> Result<Vec<Mounted>, Errno> {
    let mut table = mount_table();
    let mut all: Vec<Mounted> = Vec::new();
    all.try_reserve_exact(table.iter().count()).map_err(out_of_memory)?;
    while let Some(entry) = table.next_filesystem(all.last().map(|one| one.number), |entry| matches!(entry.backend, Backend::Fs(_))) {
        let Backend::Fs(fs) = &entry.backend else { break };
        all.push(Mounted { number: entry.filesystem(), fs: InUse { fs: fs.clone(), _held: entry.pin_ending() } });
    }
    table.stop(true);
    Ok(all)
}

/// The machine does not stop after all.
pub fn go_on() {
    mount_table().stop(false);
}

/// `Entry::filesystem` of the files whose `VNode::mount` is `storage`.
pub fn filesystem_of(storage: usize) -> Option<usize> {
    mount_table().iter().find(|entry| entry.storage() == storage).map(Entry::filesystem)
}

/// Whether the filesystem that was made as `number` ends now, or None if it has ended.
pub fn ends_now(number: usize) -> Option<bool> {
    let table = mount_table();
    let mut shown = table.iter().filter(|entry| entry.filesystem() == number).peekable();
    shown.peek()?;
    Some(shown.any(Entry::is_ending))
}

/// What a call on `fs`, whose files have the `VNode::mount` `storage`, said, for a caller that
/// gives it to a program. After the EIO of a filesystem that has stopped for good
/// (`FileSystem::failure`) somebody knows of it, and its unmount need not say it again
/// (`unmount`).
pub fn heard<T>(storage: usize, fs: &dyn FileSystem, said: Result<T, Errno>) -> Result<T, Errno> {
    if matches!(said, Err(Errno(EIO))) && fs.failure().is_some() {
        mount_table().iter().find(|entry| entry.storage() == storage).inspect(|entry| entry.tell());
    }
    said
}

/// Whether somebody `heard` that the filesystem of mount `id` has stopped for good.
pub fn was_told(id: usize) -> bool {
    mount_table().get(id).is_some_and(Entry::was_told)
}

fn name_of(entry: &MountPoint) -> Result<String, Errno> {
    let name: &[u8] = match entry.path.as_slice() {
        _ if entry.is_detached() => &entry.source,
        b"/" => b"root",
        b"/home" => b"home",
        path => path,
    };
    let name = String::from_utf8(copy_bytes(name)?);
    Ok(name.unwrap_or_else(|other| String::from_utf8_lossy(other.as_bytes()).into_owned()))
}

/// `Mounted::name` of the filesystem of mount `id`, or made as it, for the kernel's log.
pub fn described(id: usize) -> String {
    let table = mount_table();
    let entry = table.get(id).or_else(|| table.iter().find(|entry| entry.filesystem() == id));
    entry.and_then(|entry| name_of(entry).ok()).unwrap_or_default()
}

/// A mount of the filesystem on these sectors, which can be one that ends now.
#[cfg(not(test))]
pub fn on_disk(extent: crate::block::claims::Extent) -> Option<usize> {
    let same = |of: crate::block::claims::Extent| of == extent || extent.is_grown(&of);
    let there = |entry: &&MountPoint| matches!(&entry.backend, Backend::Fs(fs) if fs.extent().is_some_and(same));
    mount_table().iter().find(there).map(|entry| entry.id)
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
    )
    .expect("home bind");
    entry.custody = Some(pin);
    // A bind is of the same device (`bind_source`).
    entry.source = source;
    table.insert(entry).expect("home bind registration");
    table
        .set_bind(id, (native, home))
        .expect("home bind target");
    changed(&table);
}

/// The type of the filesystem that mount `id` shows.
pub fn kind_of(id: usize) -> Option<&'static str> {
    Some(mount_table().get(id)?.kind)
}

pub(crate) fn flags_on(mount: usize) -> Option<MountFlags> {
    Some(mount_table().get(mount)?.flags())
}

pub(crate) struct HeldDirectoryMount {
    /// The use of the mount, for the look at the name.
    _on: MountPin,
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
    let covered = |entry: &MountPoint| at_name(entry) && entry.parent == Some(parent) && entry.name() == name;
    if table.iter().any(covered) {
        return None;
    }
    let mut view = HeldDirectoryMount { _on: held.pin().ok()?, covers: [0; VIEW_COVERS], count: 0, complete: true };
    for entry in table.iter() {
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
    mount_table().iter().find(|entry| entry.space == space && !entry.is_ending() && has_device(entry, device)).map(entered)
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

/// `hold` for who has a use of the mount already.
pub fn hold_on(on: MountPin, writes: bool) -> MountHold {
    if writes { mount_table().hold_on(on, writes) } else { MountHold::reading(on) }
}

/// A use of mount `id`, and the inode of its root directory.
pub fn pin_root(id: usize) -> Result<(MountPin, u64), Errno> {
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(ENOENT))?;
    Ok((entry.pin()?, entry.root))
}

/// The root directory of a mount, as a step up from a directory on it asks.
pub struct Top {
    pub ino: u64,
    /// A rename may have taken a directory out of what the mount shows (`leaves_part`).
    pub strays: bool,
    _on: MountPin,
}

pub fn top_of(id: usize) -> Result<Top, Errno> {
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(ENOENT))?;
    Ok(Top { ino: entry.root, strays: entry.strays, _on: entry.pin()? })
}

/// Whether a mount shows a part only of the filesystem whose files have the `VNode::mount`
/// `storage` and whose root directory is `top`. No directory is in one that shows a file.
fn part_of(storage: usize, top: u64) -> impl Fn(&MountPoint) -> bool {
    move |entry| {
        entry.storage() == storage && entry.root != top && entry.file.is_none() && matches!(entry.backend, Backend::Fs(_))
    }
}

/// Whether a mount shows a part only of the filesystem of `node`.
pub fn shows_part(node: &crate::fs::vfs::VNode) -> bool {
    node.filesystem.root().is_ok_and(|top| mount_table().iter().any(part_of(node.mount, top)))
}

/// A rename is about to take a directory of `fs`, whose files have the `VNode::mount` `storage`,
/// from the first of `between` to the second, or back. Note the mounts that show one of them
/// alone: a process can still be in a directory that has left what the mount shows, and `..`
/// must not lead it on from there. No rename and no such mount is made meanwhile.
pub fn leaves_part(fs: &dyn FileSystem, storage: usize, between: [u64; 2]) {
    let Ok(top) = fs.root() else { return };
    let part = part_of(storage, top);
    let mut parts = Vec::new();
    let listed = {
        let table = mount_table();
        let shown = || table.iter().filter(|entry| part(entry) && !entry.strays);
        parts.try_reserve_exact(shown().count()).is_ok_and(|()| {
            parts.extend(shown().map(|entry| (entry.root, [false; 2])));
            true
        })
    };
    let climbed = listed && between.iter().enumerate().all(|(side, directory)| {
        crate::fs::vfs::names::each_above(fs, *directory, |above| {
            for (_, within) in parts.iter_mut().filter(|(root, _)| *root == above) {
                within[side] = true;
            }
            true
        }).is_ok()
    });
    // What cannot be told apart is taken for a part that the directory leaves.
    let leaves = |root: u64| {
        !climbed || parts.iter().any(|(part, [from, to])| *part == root && from != to)
    };
    mount_table().let_stray(|entry| part(entry) && leaves(entry.root));
}

/// How many entries are read-only. The mutation paths take the table's lock
/// only when there is one.
static READ_ONLY: AtomicUsize = AtomicUsize::new(0);

/// How many entries are on an entry of a virtual filesystem. A walk there asks for a mount only
/// when there is one.
static INSIDE: AtomicUsize = AtomicUsize::new(0);

/// After each change of the table's entries or flags, under its lock.
fn changed(table: &MountTable<Backend>) {
    let read_only = table.iter().filter(|entry| entry.flags().read_only).count();
    READ_ONLY.store(read_only, Ordering::Release);
    INSIDE.store(table.iter().filter(|entry| !at_name(entry) && inside(table, entry).is_some()).count(), Ordering::Release);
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
/// gone, or that a rename put out of reach of a pathname, and ENAMETOOLONG for
/// a pathname longer than PATH_MAX.
pub fn mount_point(id: usize) -> Result<Option<Vec<u8>>, Errno> {
    use crate::syscall::errno::{ENAMETOOLONG, ENOENT, ENOMEM};
    let mut path: Vec<u8> = Vec::new();
    let mut at = id;
    loop {
        // The filesystem that names the directory is asked outside the lock.
        let (mut above, next) = {
            let table = mount_table();
            let Some(entry) = table.get(at) else { return Ok(None) };
            let within = inside(&table, entry);
            // From the root of the mount that it is on.
            let below = [within.map_or(&[][..], |inside| inside.below_top().as_bytes())];
            let root = within.and_then(|inside| table.get(inside.on)).map(|on| (on.id, on.root));
            let (text, next): (&[&[u8]], _) = match (entry.cover, entry.parent) {
                _ if root.is_some() => (&below, root),
                (Some(_), Some(parent)) if on_a_name(entry) => (&[b"/", entry.name()], Some(parent)),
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
        if above.len() + path.len() >= crate::fs::vfs::names::PATH_MAX {
            return Err(Errno(ENAMETOOLONG));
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
        let name = path.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
        let (mut table, places) = in_place_of(Some(cover), Some(parent), name)?;
        let released = table.relocate(id, path, cover, parent, custody, &places, share)?;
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
    pub fs: InUse,
    pub kind: &'static str,
    pub flags: MountFlags,
    pub kept: Option<MountFlags>,
    pub realm: UserNs,
    pub propagation: Propagation,
    pub source: Vec<u8>,
    pub device_id: u64,
    pub staged: bool,
    /// The one file that it shows.
    pub file: Option<Arc<dyn OneFile>>,
}

pub fn bind_source(id: usize) -> Result<BindSource, Errno> {
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(ENOENT))?;
    if !matches!(entry.backend, Backend::Fs(_)) {
        return Err(Errno(EINVAL));
    }
    if entry.propagation.unbindable {
        return Err(Errno(EINVAL));
    }
    let mut source = Vec::new();
    source.try_reserve_exact(entry.source.len()).map_err(|_| Errno(ENOMEM))?;
    source.extend_from_slice(&entry.source);
    Ok(BindSource {
        storage: entry.storage(),
        fs: in_use(entry)?,
        kind: entry.kind,
        flags: entry.flags(),
        kept: entry.kept,
        realm: entry.realm().clone(),
        propagation: entry.propagation,
        source,
        device_id: entry.device_id,
        staged: entry.staged,
        file: entry.file.clone(),
    })
}

/// One mount as `/proc/<pid>/mountinfo` needs it, copied out of the table.
/// It has no use of the filesystem: `each_mount` has one at a time.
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
    /// `Entry::storage`, by which its files have their `st_dev`.
    pub storage: usize,
    /// `root` is the filesystem's own root directory.
    pub whole: bool,
    /// The one file that it shows.
    pub file: Option<Arc<dyn OneFile>>,
    pub device_id: u64,
    /// It shows a filesystem of the kernel's.
    native: bool,
    pub user: bool,
    pub propagation: Propagation,
    /// What the mount of a namespace file, or of an entry of a virtual filesystem, shows as its
    /// root.
    pub label: Vec<u8>,
}

/// `f` for each mount of namespace `space`, one after another until one fails, with what
/// `mount_point` says of it, or its last name for a pathname that is too long
/// (`names::unreachable`), and its filesystem. A mount that is being unmounted, or that goes
/// meanwhile, is passed over. As with `each_filesystem`, only the filesystem that `f` has is in
/// use, and none while a name is looked up: what one of them waits for keeps no other from
/// ending.
pub fn each_mount(
    space: usize,
    mut f: impl FnMut(InfoRow, Result<Option<Vec<u8>>, Errno>, Option<&InUse>) -> Result<(), Errno>,
) -> Result<(), Errno> {
    for row in info_rows(space)? {
        let point = match mount_point(row.id) {
            Err(Errno(crate::syscall::errno::ENAMETOOLONG)) => {
                let name = row.path.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
                crate::fs::vfs::names::unreachable(name).map(Some)
            }
            point => point,
        };
        let fs = if row.native { filesystem(row.id).ok() } else { None };
        if row.native && fs.is_none() {
            continue;
        }
        f(row, point, fs.as_ref())?;
    }
    Ok(())
}

fn info_rows(space: usize) -> Result<Vec<InfoRow>, Errno> {
    let table = mount_table();
    let mut rows = Vec::new();
    rows.try_reserve_exact(table.iter().count()).map_err(out_of_memory)?;
    for entry in table.iter().filter(|entry| entry.space == space && !entry.is_ending()) {
        rows.push(InfoRow {
            id: entry.id,
            parent: entry.parent.map_or(entry.id, |(parent, _)| parent),
            kind: entry.kind,
            flags: entry.flags(),
            path: copy_bytes(&entry.path)?,
            source: copy_bytes(&entry.source)?,
            generation: copy_bytes(&entry.generation)?,
            root: entry.root,
            storage: entry.storage(),
            whole: entry.bind.is_none_or(|(on, root)| {
                table.get(on).is_some_and(|made_as| made_as.bind.is_none() && made_as.root == root)
            }),
            file: entry.file.clone(),
            device_id: entry.device_id,
            native: matches!(entry.backend, Backend::Fs(_)),
            user: matches!(entry.backend, Backend::User(_)),
            propagation: entry.propagation,
            label: match &entry.backend {
                Backend::Object(object) => object.label().map_err(|errno| Errno(errno as i32))?,
                Backend::Virtual(_) if entry.root != 0 => {
                    copy_bytes(&top_name(entry).as_bytes()[virtual_name(entry.kind).len()..])?
                }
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

/// What is left to do for a mount that `take` took.
pub enum Taken {
    Nothing,
    /// The daemon's filesystem with this number has no mount any more.
    Served(u64),
    /// This filesystem, or with `staged` its staged root volume, is to end
    /// (`mount_table::Taken::Ending`).
    Ending { fs: Arc<dyn FileSystem>, staged: bool },
}

/// Whether something must end with the last mount of what an entry shows: what
/// `MountTable::take` asks, with the table locked. `FileSystem::unmountable` takes no lock.
fn ends(entry: &MountPoint) -> Result<bool, Errno> {
    match &entry.backend {
        Backend::Fs(_) if entry.kind == "tmpfs" => Ok(false),
        Backend::Fs(fs) if entry.kind == "breenfs" || fs.unmountable() || entry.is_detached() => Ok(true),
        Backend::Fs(_) => Err(Errno(crate::syscall::errno::EINVAL)),
        _ => Ok(false),
    }
}

/// The filesystem that would end with mount `id` if it were unmounted now, in use, or the
/// errors of `take`. None too for a staged root volume, which its filesystem writes with its
/// own.
pub fn would_end(id: usize) -> Result<Option<InUse>, Errno> {
    let table = mount_table();
    leaves(&table, id)?;
    if !table.would_end(id, ends)? {
        return Ok(None);
    }
    Ok(table.get(id).filter(|entry| !entry.staged).and_then(|entry| in_use(entry).ok()))
}

/// Take mount `id` away unless somebody uses it (`MountTable::take`). EINVAL for a mount that
/// the boot made and that stays, and for one that is not mounted any more.
pub fn take(id: usize) -> Result<Taken, Errno> {
    let table = mount_table();
    leaves(&table, id)?;
    taken(table, id)
}

/// `take` of mount `id`, which is detached and has no user.
pub fn take_idle(id: usize) -> Result<Taken, Errno> {
    taken(mount_table(), id)
}

fn taken(mut table: spin::MutexGuard<'static, MountTable<Backend>>, id: usize) -> Result<Taken, Errno> {
    let (taken, copies) = table.take(id, ends)?;
    let left = match taken {
        mount_table::Taken::Gone(entry) => gone(table, entry),
        mount_table::Taken::Ending => {
            changed(&table);
            let left = match table.get(id).map(|entry| (&entry.backend, entry.staged)) {
                Some((Backend::Fs(fs), staged)) => Taken::Ending { fs: fs.clone(), staged },
                _ => Taken::Nothing,
            };
            drop(table);
            left
        }
    };
    for copy in copies {
        let shown = mount_table().iter().any(|entry| entry.storage() == copy.storage());
        released(copy, shown);
    }
    release_detached();
    Ok(left)
}

/// Take daemon's mount `id` away whoever uses it (umount2(2), MNT_FORCE), unless another mount
/// shows its filesystem: None then.
pub fn force(id: usize) -> Result<Option<Taken>, Errno> {
    let mut table = mount_table();
    if table.shared(id) {
        return Ok(None);
    }
    let entry = table.remove(id, true)?;
    Ok(Some(gone(table, entry)))
}

/// What is left to do for `entry`, which has just left the table.
fn gone(table: spin::MutexGuard<'static, MountTable<Backend>>, entry: MountPoint) -> Taken {
    let bridge = match entry.backend {
        Backend::User(bridge) => Some(bridge),
        _ => None,
    };
    let last = removed(table, entry);
    bridge.filter(|_| last).map_or(Taken::Nothing, Taken::Served)
}

/// EINVAL for what umount2(2) has nothing to take away from: a mount that has gone, or has
/// lost its name, and one of the boot's own.
fn leaves(table: &MountTable<Backend>, id: usize) -> Result<(), Errno> {
    let stays = table.get(id).is_none_or(|entry| entry.is_boots_own() || entry.is_detached());
    if stays { Err(Errno(crate::syscall::errno::EINVAL)) } else { Ok(()) }
}

/// The filesystem that ended with mount `id` is gone (`MountTable::finish`).
pub fn finish(id: usize) -> Result<(), Errno> {
    loop {
        let mut table = mount_table();
        let Some(entry) = table.finish(id)? else { return Ok(()) };
        removed(table, entry);
    }
}

/// `MountTable::put_back`.
pub fn put_back(id: usize, now: u64) -> Option<u32> {
    let mut table = mount_table();
    let refusals = table.put_back(id, now);
    changed(&table);
    refusals
}

/// `MountTable::is_ending`.
pub fn is_ending(id: usize) -> bool {
    mount_table().is_ending(id)
}

/// `MountTable::is_held_up`.
pub fn is_held_up(id: usize) -> bool {
    mount_table().is_held_up(id)
}

/// `MountTable::detach`.
pub fn detach(id: usize) -> Result<(), Errno> {
    let mut table = mount_table();
    leaves(&table, id)?;
    table.detach(id)?;
    let_go(table);
    Ok(())
}

/// `MountTable::detach_space`.
pub fn detach_space(space: usize) {
    let mut table = mount_table();
    table.detach_space(space);
    let_go(table);
}

fn let_go(table: spin::MutexGuard<'static, MountTable<Backend>>) {
    changed(&table);
    drop(table);
    release_detached();
}

fn release_detached() {
    loop {
        let held = mount_table().let_go();
        if held.is_none() {
            break;
        }
        // Released here, with the table unlocked.
        drop(held);
    }
}

/// `MountTable::put_off`.
pub fn put_off(id: usize, now: u64) {
    mount_table().put_off(id, now);
}

/// `MountTable::idle`.
pub fn idle(after: usize, now: u64) -> Option<usize> {
    let mut table = mount_table();
    if table.dissolve() {
        let_go(table);
        table = mount_table();
    }
    table.idle(after, now)
}

/// `MountTable::next_idle`.
pub fn next_idle() -> Option<u64> {
    mount_table().next_idle()
}

/// `MountTable::is_clearing`.
#[cfg(not(test))]
pub fn is_clearing(id: usize) -> bool {
    mount_table().is_clearing(id)
}

/// What a bind of a virtual filesystem's mount copies.
pub struct VirtualSource {
    pub kind: &'static str,
    pub flags: MountFlags,
    pub kept: Option<MountFlags>,
    pub realm: UserNs,
    pub owner: UserNs,
    pub source: Vec<u8>,
    pub pids: PidNs,
    pub propagation: Propagation,
}

pub fn virtual_source(id: usize) -> Result<VirtualSource, Errno> {
    let table = mount_table();
    let entry = table.get(id).ok_or(Errno(crate::syscall::errno::ENOENT))?;
    let Backend::Virtual(pids) = &entry.backend else { return Err(Errno(crate::syscall::errno::EINVAL)) };
    if entry.propagation.unbindable {
        return Err(Errno(crate::syscall::errno::EINVAL));
    }
    let mut source = Vec::new();
    source.try_reserve_exact(entry.source.len()).map_err(out_of_memory)?;
    source.extend_from_slice(&entry.source);
    Ok(VirtualSource {
        kind: entry.kind,
        flags: entry.flags(),
        kept: entry.kept,
        realm: entry.realm().clone(),
        owner: entry.owner().clone(),
        source,
        pids: pids.clone(),
        propagation: entry.propagation,
    })
}

/// The pathname by which the virtual filesystem mounted as `id` looks up the root of the mount.
pub fn virtual_top(id: usize) -> Option<&'static str> {
    let table = mount_table();
    let entry = table.get(id)?;
    matches!(entry.backend, Backend::Virtual(_)).then(|| top_name(entry))
}

/// The PID namespace whose processes the `/proc` mounted as `id` shows.
pub fn pids_of(id: usize) -> Option<PidNs> {
    match &mount_table().get(id)?.backend {
        Backend::Virtual(pids) => Some(pids.clone()),
        _ => None,
    }
}

/// Whether a `/proc` is to be seen in mount namespace `space` that whoever made it left whole,
/// and if so whether each of them was left read-only, which another one has to be then.
pub fn shows_proc(space: usize) -> Option<bool> {
    let table = mount_table();
    let own = table.iter().filter(|entry| entry.space == space && entry.kind == "proc" && entry.root == 0);
    own.filter(|entry| !table.covered(entry.id)).map(|entry| entry.kept.is_some_and(|kept| kept.read_only)).min()
}

/// Give the mount `id` of a `/proc`, which is new, the flags `kept`, which stay.
#[cfg(not(test))]
pub fn keep(id: usize, kept: MountFlags) {
    if let Some(entry) = mount_table().get_mut(id) {
        entry.kept = Some(kept);
    }
}

/// Whether mount `id` has to stay on the one that it came with (`Entry::tied`).
pub fn is_tied(id: usize) -> bool {
    mount_table().get(id).is_some_and(|entry| entry.tied)
}

/// Whether mount `id` is a daemon's.
pub fn is_user(id: usize) -> bool {
    matches!(mount_table().get(id).map(|entry| &entry.backend), Some(Backend::User(_)))
}

/// Take mount `id` out of the table, and leave what it shows as it is (`MountTable::remove`).
pub fn unmount(id: usize, force: bool) -> Result<(), Errno> {
    let mut table = mount_table();
    let entry = table.remove(id, force)?;
    removed(table, entry);
    Ok(())
}

/// Release what `removed`, which has just left the table, held. Whether it was the last
/// mount of its filesystem.
fn removed(table: spin::MutexGuard<'static, MountTable<Backend>>, removed: MountPoint) -> bool {
    changed(&table);
    let storage = removed.storage();
    let shown = table.iter().any(|entry| entry.storage() == storage);
    drop(table);
    released(removed, shown);
    !shown
}

/// `removed` is out of the table, which is not locked. Whether another mount is `shown` of what
/// it showed.
fn released(removed: MountPoint, shown: bool) {
    forget(&removed, shown);
    // inotify(7): its last mount went, and the watches in it with it.
    if !shown {
        let (user, storage) = (matches!(removed.backend, Backend::User(_)), removed.storage());
        crate::fs::notify::unmounted((!user).then_some(storage), user.then_some(storage as u64));
    }
    // The covered directory's custody goes here, outside the table lock.
}

/// The pathname cache has nothing of mount `removed`, or when no other is `shown` of its
/// filesystem.
fn forget(removed: &MountPoint, shown: bool) {
    let Backend::Fs(fs) = &removed.backend else { return };
    let Some(cache) = fs.pathname_cache(removed.root) else { return };
    if shown { cache.forget_anchor(removed.root) } else { cache.detach(removed.storage()) }
}

pub fn covered_directory(id: usize) -> Option<InodeKey> {
    mount_table().get(id)?.cover
}
#[cfg(test)]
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
    let mut out = Text::default();
    // They stand after all others.
    let mut daemons = Vec::new();
    each_mount(space, |row, point, fs| {
        // A mount point that cannot be named now keeps the name it was given.
        let named = match point {
            Err(Errno(ENOMEM)) => return Err(Errno(ENOMEM)),
            named => named.ok().flatten(),
        };
        let given = named.as_deref().unwrap_or(&row.path);
        let Some(path) = super::mount_table::below(given, within) else { return Ok(()) };
        if row.user {
            return ufs::mounts_line::push_mount_line(&mut daemons, &row.source, path, row.flags.options()).map_err(out_of_memory);
        }
        let failure = fs.and_then(|fs| fs.failure());
        let flags = MountFlags { read_only: row.flags.read_only || failure.is_some(), ..row.flags };
        let source = if row.generation.is_empty() { &row.source } else { &row.generation };
        super::mountinfo::push_source(&mut out.0, source, row.kind)?;
        out.write_str(" ").map_err(out_of_memory)?;
        super::mountinfo::escaped(&mut out.0, path)?;
        // Those of the filesystem stand after "rw" or "ro", and those of the mount follow.
        let sync = fs.map_or("", |fs| crate::fs::attrs::inode_flags::mount_options(fs.sync_flags()));
        let (access, others) = flags.options().split_at(2);
        write!(out, " {} {access}{sync}{others}{}", row.kind, flags.time_options())
            .and_then(|()| super::mount_table::append_failure_options(&mut out, failure))
            .and_then(|()| out.write_str(" 0 0\n"))
            .map_err(out_of_memory)
    })?;
    out.0.try_reserve_exact(daemons.len()).map_err(out_of_memory)?;
    out.0.extend_from_slice(&daemons);
    Ok(out.0)
}

/// `MountTable::force_read_only`.
pub fn remount_read_only(storage: usize) -> Result<(), &'static str> {
    let mut table = mount_table();
    if table.force_read_only(storage).ok_or("Mount disappeared")? {
        changed(&table);
    }
    Ok(())
}
