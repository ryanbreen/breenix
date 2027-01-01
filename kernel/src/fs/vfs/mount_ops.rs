//! What mount(2) and umount(2) do beyond a filesystem's own mount: a new
//! tmpfs, a bind, a move, and a remount; pivot_root(2); which mount an unmount
//! takes; and the mounts as proc_pid_mountinfo(5) shows them. `call`,
//! `unmount_at`, `pivot_root`, and those that `syscall::mount_api` uses are the
//! system calls' entries; the operations themselves also build in
//! tools/vfs-host-tests.
//!
//! A call changes the caller's own mount namespace, and others only by what
//! spreads to them (`mount_table::spread`): a mount of another one, reached
//! through a descriptor or a `/proc/<pid>` link, is EINVAL.
#[cfg(not(test))]
use super::mount as registry;
#[cfg(test)]
use crate::statfs_support::mount as registry;
#[cfg(not(test))]
use crate::fs::namei;
#[cfg(test)]
use crate::fs::native_namei as namei;
use crate::fs::tmpfs::Tmpfs;
use crate::fs::vfs::{
    device_number,
    mount_request::tmpfs_options,
    held_names::HeldName,
    mount_table::{below, copy_bytes, InodeKey, MountPin, OneFile, PutOld},
    mountinfo::{device_numbers, out_of_memory, push_line, Line, Text},
    names, FileSystem, MountFlags, NodeKind, VNode,
};
#[cfg(not(test))]
use crate::fs::vfs::places;
#[cfg(test)]
use crate::statfs_support::places;
use crate::fs::errno::Errno;
use crate::fs::permissions::{Credentials, Kgid, Kuid};
use crate::process::{capability::SYS_ADMIN, pid_ns::PidNs, user_ns::Over};
use crate::syscall::errno::*;
use alloc::{sync::Arc, vec::Vec};

/// Claim the directory `point` resolved to, to mount on it. EBUSY if it is a
/// mount already, and ENOENT if it is not there, or if rmdir(2) removed it
/// since the walk.
pub fn claim_cover<P: AsRef<[u8]>>(point: &namei::Resolved<P>) -> Result<(InodeKey, registry::Claim), u64> {
    let namei::Target::Inode { mount, ino, .. } = point.target else {
        return Err(if point.is_absent() { ENOENT } else { EBUSY } as u64);
    };
    if point.is_mount_point() {
        return Err(EBUSY as u64);
    }
    // Only a directory can be a working directory.
    namei::working_dir(point)?;
    Ok(((mount.0, ino), registry::mounting(mount.0, ino)?))
}

/// A directory, or a file, that something is about to be mounted on, or none (`Place::none`).
pub struct Place {
    /// Its physical absolute pathname, or its name alone where that is too long
    /// (`namei::Resolved::mount_path`).
    pub path: Vec<u8>,
    pub cover: Option<InodeKey>,
    pub parent: Option<InodeKey>,
    /// Holds it for as long as it is covered.
    pub custody: Option<Arc<dyn Send + Sync>>,
    /// Keeps rmdir(2) away until the mount is registered. A mount stacked on
    /// a virtual filesystem needs none.
    pub claim: Option<registry::Claim>,
    /// The use of the mount that is covered, until something is mounted there. `claim` has
    /// one too.
    pub on: Option<MountPin>,
}

impl Place {
    /// For a mount that move_mount(2) puts somewhere later. The caller makes it loose
    /// (`mount::let_loose`).
    pub fn none() -> Result<Self, Errno> {
        Ok(Place { path: copy_bytes(b"/")?, cover: None, parent: None, custody: None, claim: None, on: None })
    }

    /// The mount namespace it is in. What has no place is the mount `id` and a namespace of its
    /// own.
    pub fn space(&self, id: usize) -> Result<usize, Errno> {
        self.cover.map_or(Some(id), |cover| registry::space_of(cover.0)).ok_or(Errno(ENOENT))
    }
}

/// Mount a new tmpfs (tmpfs(5)) at `place`. MS_RDONLY makes the filesystem
/// read-only as well as the mount.
/// Its options name users and groups of the caller's user namespace, EINVAL for one that
/// has none there; the root directory is the caller's otherwise.
pub fn new_tmpfs(place: Place, source: Vec<u8>, flags: MountFlags, data: &[u8], cred: &Credentials) -> Result<usize, Errno> {
    let mut options = tmpfs_options(data, crate::fs::tmpfs::ram_pages())?;
    let own = &cred.user_ns;
    options.uid = options.uid.map(|uid| own.user(uid).map(Kuid::number).ok_or(Errno(EINVAL))).transpose()?;
    options.gid = options.gid.map(|gid| own.group(gid).map(Kgid::number).ok_or(Errno(EINVAL))).transpose()?;
    let id = registry::allocate_id()?;
    let space = place.space(id)?;
    let fs = Tmpfs::new(id, options, (cred.euid, cred.egid), flags.read_only)?;
    let root = fs.root()?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        "tmpfs",
        flags,
        registry::Backend::Fs(fs),
        root,
        place.cover,
        place.parent,
    )?;
    entry.space = space;
    entry.owned_by(own.clone());
    entry.source = source;
    entry.custody = place.custody;
    registry::register(entry)?;
    drop((place.claim, place.on));
    Ok(id)
}

/// The mounts below directory `node` of mount `from`, or below all of `from`, each with its
/// name from there, for a bind of that directory: none unless it asks for them
/// (`recursive`). EINVAL if one that is left out is tied, since the bind would show what it
/// covers (mount_namespaces(7)), and for a `ufs` mount, which has one mount only.
///
/// `from` can be a virtual filesystem's, and `part` is the pathname of what is bound from its
/// root then, empty for all of it.
fn below_bind(from: usize, node: Option<&Arc<VNode>>, part: &str, recursive: bool) -> Result<Vec<(usize, Vec<u8>)>, Errno> {
    let mut chosen = Vec::new();
    for on in registry::mounts_on(from)? {
        if !recursive && !on.tied {
            continue;
        }
        let mut name = Vec::new();
        if let Some(node) = node {
            let directory = node.filesystem.open(on.directory)?;
            match names::path_from(node.ino, &directory)? {
                (path, true) => name = path,
                _ => continue,
            }
        }
        let own = match on.name.strip_prefix(part.as_bytes()) {
            Some(own) if part.is_empty() || own.first() == Some(&b'/') => own,
            _ => continue,
        };
        if !recursive || registry::is_user(on.id) {
            return Err(Errno(EINVAL));
        }
        name.try_reserve_exact(own.len()).map_err(out_of_memory)?;
        name.extend_from_slice(own);
        chosen.try_reserve(1).map_err(out_of_memory)?;
        chosen.push((on.id, name));
    }
    Ok(chosen)
}

/// Mount the directory `node` of mount `from` at `place` as well (mount(2),
/// MS_BIND), and with `recursive` what is mounted below it.
pub fn bind(from: usize, node: Arc<VNode>, place: Place, recursive: bool) -> Result<usize, Errno> {
    if node.filesystem.getattr(node.ino)?.kind != NodeKind::Directory {
        return Err(Errno(ENOTDIR));
    }
    bind_node(from, node, None, place, recursive)
}

/// `bind` of the file `node`, which is no directory and has `name`, at `place`, which is a file
/// too.
pub fn bind_file(from: usize, node: Arc<VNode>, name: Arc<HeldName>, place: Place) -> Result<usize, Errno> {
    bind_node(from, node, Some(name), place, false)
}

/// The file that a bind of one shows.
struct BoundFile {
    node: Arc<VNode>,
    name: Arc<HeldName>,
}

impl OneFile for BoundFile {
    fn path(&self) -> Result<Vec<u8>, Errno> {
        let fs = &self.node.filesystem;
        let (parent, name) = self.name.place()?;
        // A black-box run on Linux shows it of a removed file.
        let after: &[u8] = if fs.getattr(self.node.ino)?.nlink == 0 { b"//deleted" } else { b"" };
        let mut path = match fs.open(parent).and_then(|parent| names::path_from(fs.root()?, &parent)) {
            Ok((path, _)) if path.len() + name.len() + 1 < names::PATH_MAX => path,
            Ok(_) | Err(Errno(ENAMETOOLONG | ENOENT)) => {
                let mut path = names::unreachable(&name)?;
                path.try_reserve_exact(after.len()).map_err(out_of_memory)?;
                path.extend_from_slice(after);
                return Ok(path);
            }
            Err(error) => return Err(error),
        };
        path.try_reserve_exact(1 + name.len() + after.len()).map_err(out_of_memory)?;
        for part in [b"/", &name[..], after] {
            path.extend_from_slice(part);
        }
        Ok(path)
    }

    fn place(&self) -> Result<(u64, Vec<u8>), Errno> {
        let (parent, name) = self.name.place()?;
        Ok((parent, copy_bytes(&name)?))
    }
}

fn bind_node(from: usize, node: Arc<VNode>, name: Option<Arc<HeldName>>, place: Place, recursive: bool) -> Result<usize, Errno> {
    let mut source = registry::bind_source(from)?;
    // Nothing would keep the file of a root volume that nobody runs yet.
    if source.staged && name.is_some() {
        return Err(Errno(EINVAL));
    }
    let root = node.ino;
    // By the mount it was found through: the one the filesystem was made as
    // can have gone from every namespace while a copy shows it.
    let shown = registry::mounting(from, root)?;
    let (file, below) = match name {
        // A file that is mounted already has the name that it was bound by first.
        Some(name) => (match source.file.take() {
            Some(file) => Some(file),
            None => {
                let file = BoundFile { node: node.clone(), name };
                Some(Arc::try_new(file).map_err(out_of_memory)? as Arc<dyn OneFile>)
            }
        }, Vec::new()),
        None => (None, below_bind(from, Some(&node), "", recursive)?),
    };
    // A staged root volume ends when nobody has a node of it any more, so its bind keeps
    // none. The directory stays all the same: rmdir(2) of it is refused (`shown`).
    let held = if source.staged || file.is_some() { None } else { Some(source.fs.hold_directory(node)?) };
    let id = registry::allocate_id()?;
    let space = place.space(id)?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        source.kind,
        source.flags,
        registry::Backend::Fs((*source.fs).clone()),
        root,
        place.cover,
        place.parent,
    )?;
    entry.space = space;
    entry.device_id = source.device_id;
    (entry.kept, entry.realm) = (source.kept, Some(source.realm));
    entry.propagation = source.propagation;
    entry.source = source.source;
    entry.bind = Some((source.storage, root));
    entry.subtree = true;
    entry.file = file;
    entry.staged = source.staged;
    entry.custody = Some(Arc::try_new((place.custody, held)).map_err(out_of_memory)?);
    // A directory that a rename takes out of it from now on is told of (`leaves_part`).
    namei::between_renames(|| registry::register_tree(entry, from, &below))?;
    drop((place.claim, place.on, shown));
    Ok(id)
}

/// An entry of a virtual filesystem that is no directory, as a mount shows it.
struct VirtualFile(&'static str);

impl OneFile for VirtualFile {
    fn path(&self) -> Result<Vec<u8>, Errno> {
        // Without the name that the filesystem has in the kernel.
        let from = self.0.bytes().skip(1).position(|byte| byte == b'/').map_or(0, |at| at + 1);
        copy_bytes(&self.0.as_bytes()[from..])
    }
}

/// `bind` of the entry `path` of the virtual filesystem that is mounted as `from`, or of all
/// that `from` shows. A `file` is no directory, and `place` is none either then.
pub fn bind_virtual(from: usize, path: &str, file: bool, place: Place, recursive: bool) -> Result<usize, Errno> {
    let top = registry::virtual_top(from).ok_or(Errno(ENOENT))?;
    let below = below_bind(from, None, path.strip_prefix(top).ok_or(Errno(EINVAL))?, recursive)?;
    let from_there = registry::virtual_source(from)?;
    let (mut entry, claim) = virtual_mount(place, from_there.kind, from_there.flags, from_there.source, from_there.pids)?;
    if path != registry::virtual_name(from_there.kind) {
        let (number, text) = places::keep(path)?;
        entry.root = number;
        if file {
            entry.file = Some(Arc::try_new(VirtualFile(text)).map_err(out_of_memory)?);
        }
    }
    (entry.kept, entry.realm) = (from_there.kept, Some(from_there.realm));
    entry.owned_by(from_there.owner);
    entry.propagation = from_there.propagation;
    let id = entry.id;
    registry::register_tree(entry, from, &below)?;
    drop(claim);
    Ok(id)
}

/// Mount devpts at `place` as the directory `pts` of the devfs that is mounted as `from`, which
/// has no mount of it there, with the flags of that devfs.
pub fn bind_devpts(from: usize, place: Place) -> Result<usize, Errno> {
    let from_there = registry::virtual_source(from)?;
    let mut source = Vec::new();
    source.try_reserve_exact(6).map_err(out_of_memory)?;
    source.extend_from_slice(b"devpts");
    let (mut entry, claim) = virtual_mount(place, "devpts", from_there.flags, source, from_there.pids)?;
    (entry.kept, entry.realm) = (from_there.kept, Some(from_there.realm));
    entry.owned_by(from_there.owner);
    let id = entry.id;
    registry::register(entry)?;
    drop(claim);
    Ok(id)
}

/// Mount the virtual filesystem `kind` at `place` as well. Its entries are the
/// ones the boot's mount of it shows, and a `/proc` shows the processes of `pids`, and is
/// their namespace's owner's. The flags `kept` stay.
pub fn new_virtual(
    place: Place, kind: &'static str, flags: MountFlags, kept: Option<MountFlags>, source: Vec<u8>, pids: PidNs,
) -> Result<usize, Errno> {
    let owner = pids.owner();
    let (mut entry, claim) = virtual_mount(place, kind, flags, source, pids)?;
    entry.owned_by(owner);
    entry.kept = kept;
    let id = entry.id;
    registry::register(entry)?;
    drop(claim);
    Ok(id)
}

fn virtual_mount(
    place: Place, kind: &'static str, flags: MountFlags, source: Vec<u8>, pids: PidNs,
) -> Result<(registry::MountPoint, (Option<registry::Claim>, Option<MountPin>)), Errno> {
    let id = registry::allocate_id()?;
    let space = place.space(id)?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        kind,
        flags,
        registry::Backend::Virtual(pids),
        0,
        place.cover,
        place.parent,
    )?;
    entry.space = space;
    if kind == "devfs" {
        entry.device_id = registry::DEVFS_DEVICE;
    }
    entry.source = source;
    entry.custody = place.custody;
    Ok((entry, (place.claim, place.on)))
}

/// Bind a namespace file onto the file at `place` (namespaces(7)): the mount
/// keeps the namespace. EINVAL for a mount namespace no newer than the one the
/// mount would be in, which could then hold itself (mount_namespaces(7)).
pub fn bind_object(object: Arc<dyn registry::Pinned>, device: u64, place: Place) -> Result<usize, Errno> {
    let id = registry::allocate_id()?;
    let space = place.space(id)?;
    // What has no place yet is asked when it gets one.
    if place.cover.is_some() && object.space().is_some_and(|held| held <= space) {
        return Err(Errno(EINVAL));
    }
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        "nsfs",
        MountFlags::default(),
        registry::Backend::Object(object),
        0,
        place.cover,
        place.parent,
    )?;
    entry.space = space;
    entry.device_id = device;
    entry.source.try_reserve_exact(4).map_err(out_of_memory)?;
    entry.source.extend_from_slice(b"nsfs");
    entry.custody = place.custody;
    registry::register(entry)?;
    drop((place.claim, place.on));
    Ok(id)
}

/// Move mount `id` to `place` (mount(2), MS_MOVE), or put a tree there that has no place yet.
pub fn move_mount(id: usize, place: Place) -> Result<(), Errno> {
    let Place { path, cover: Some(cover), parent: Some(parent), custody, claim, on } = place else {
        return Err(Errno(EINVAL));
    };
    if registry::is_loose(id) {
        // As `bind_object` has it.
        let held = registry::object(id).and_then(|object| object.space());
        if held.is_some_and(|held| registry::space_of(cover.0).is_none_or(|space| held <= space)) {
            return Err(Errno(EINVAL));
        }
        registry::attach(id, PutOld { path, cover, parent, custody })?;
    } else {
        registry::relocate(id, path, cover, parent, custody)?;
    }
    drop((claim, on));
    Ok(())
}

/// Change mount `id` (mount(2), MS_REMOUNT): its flags alone, or with
/// `mount_only` false its filesystem's read-only state and options as well.
/// A refusal leaves the mount as it was.
pub fn remount(id: usize, mount_only: bool, flags: MountFlags, data: &[u8], cred: &Credentials) -> Result<(), Errno> {
    if mount_only {
        // A `ufs` mount keeps its flags: its daemon would go on changing files.
        if registry::virtual_top(id).is_none() {
            registry::filesystem(id).map_err(|_| Errno(EINVAL))?;
        }
        return registry::set_flags(id, flags);
    }
    change_filesystem(id, flags.read_only, data, cred, || registry::set_flags(id, flags))
}

/// Change the read-only state and the options of the filesystem that mount `id` shows, and then
/// do `also`: without an error from that, or not at all. A virtual filesystem has neither: each
/// of its mounts is read-only or not for itself.
///
/// EPERM without CAP_SYS_ADMIN over the user namespace that made the filesystem. Which mount
/// shows it, and how that came to the caller, says nothing about it.
pub fn change_filesystem(
    id: usize, read_only: bool, data: &[u8], cred: &Credentials, also: impl FnOnce() -> Result<(), Errno>,
) -> Result<(), Errno> {
    let is_virtual = registry::virtual_top(id).is_some();
    if is_virtual && !data.is_empty() {
        return Err(Errno(EINVAL));
    }
    let fs = if is_virtual { None } else { Some(registry::filesystem(id).map_err(|_| Errno(EINVAL))?) };
    if !cred.has(SYS_ADMIN, Over::Owner(&registry::owner_of(id).ok_or(Errno(EINVAL))?)) {
        return Err(Errno(EPERM));
    }
    let Some(fs) = fs else { return also() };
    let busy = || read_only && registry::filesystem_writers(id) != 0;
    if busy() {
        return Err(Errno(EBUSY));
    }
    let was = fs.read_only()?;
    fs.remount(read_only, data)?;
    // A file may have been opened for writing before the filesystem changed.
    let changed = if busy() { Err(Errno(EBUSY)) } else { also() };
    if changed.is_err() {
        fs.remount(was, b"")?;
    }
    changed
}

/// What the filesystem that mount `id` shows is, whether it is read-only, and its options that a
/// remount with no word of them would end, each after a comma.
pub fn filesystem_as_is(id: usize) -> Result<(&'static str, bool, Vec<u8>), Errno> {
    let kind = registry::kind_of(id).ok_or(Errno(EINVAL))?;
    if registry::virtual_top(id).is_some() {
        return Ok((kind, false, Vec::new()));
    }
    let fs = registry::filesystem(id).map_err(|_| Errno(EINVAL))?;
    let (mut text, sync) = (Text::default(), fs.sync_flags());
    let kept = crate::fs::attrs::inode_flags::mount_options(sync);
    core::fmt::Write::write_str(&mut text, kept).map_err(out_of_memory)?;
    let mut shown = Text::default();
    fs.super_options(&mut shown).map_err(out_of_memory)?;
    if shown.0.split(|byte| *byte == b',').any(|word| word == b"noatime") {
        core::fmt::Write::write_str(&mut text, ",noatime").map_err(out_of_memory)?;
    }
    Ok((kind, fs.read_only()?, text.0))
}

/// Make mount `new` the root of its namespace, and put the old root at
/// `place` (pivot_root(2)). `/` is the namespace's root for every process
/// that has not changed its own, so those processes move with it.
pub fn pivot(new: usize, place: Place) -> Result<(), Errno> {
    let Place { path, cover: Some(cover), parent: Some(parent), custody, claim, on } = place else {
        return Err(Errno(EINVAL));
    };
    registry::pivot(new, PutOld { path, cover, parent, custody })?;
    drop((claim, on));
    Ok(())
}

/// The mounts of namespace `space` in proc_pid_mountinfo(5)'s format, as a
/// process whose root directory is `within` sees them: one outside that
/// directory is left out.
pub fn info(space: usize, within: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut out = Vec::new();
    registry::each_mount(space, |row, named, fs| {
        let Some(path) = named? else { return Ok(()) };
        let Some(point) = below(&path, within) else { return Ok(()) };
        let mut root = row.label;
        let mut read_only = row.flags.read_only;
        let mut device = row.device_id;
        let mut options = Text::default();
        if let Some(file) = &row.file {
            root = file.path()?;
        }
        match fs {
            Some(fs) => {
                // stat(2)'s st_dev for a file here.
                device = device_number(row.storage, row.root);
                // Only the name of another directory is on the disk.
                if row.file.is_none() && !row.whole {
                    let node = fs.open(row.root)?;
                    root = match names::path_from(fs.root()?, &node) {
                        Ok((path, _)) => path,
                        Err(Errno(ENAMETOOLONG)) => names::unreachable(&names::parent_name(&node)?.1)?,
                        Err(error) => return Err(error),
                    };
                }
                read_only = fs.failure().is_some() || fs.shows_read_only()?;
                core::fmt::Write::write_str(&mut options, crate::fs::attrs::inode_flags::mount_options(fs.sync_flags()))
                    .and_then(|()| fs.super_options(&mut options))
                    .map_err(out_of_memory)?;
            }
            None if row.user => device = registry::user_device(row.device_id),
            // A virtual filesystem itself is never read-only.
            None => read_only = false,
        }
        let mut super_options = Text::default();
        core::fmt::Write::write_str(&mut super_options, if read_only { "ro" } else { "rw" })
            .map_err(out_of_memory)?;
        let options = core::str::from_utf8(&options.0).map_err(|_| Errno(EIO))?;
        core::fmt::Write::write_str(&mut super_options, options).map_err(out_of_memory)?;
        push_line(
            &mut out,
            &Line {
                id: row.id,
                parent: row.parent,
                device: device_numbers(device),
                root: if root.is_empty() { b"/" } else { &root },
                point,
                flags: row.flags,
                propagation: row.propagation,
                kind: row.kind,
                source: &row.source,
                super_options: core::str::from_utf8(&super_options.0).map_err(|_| Errno(EIO))?,
            },
        )
    })?;
    Ok(out)
}

#[cfg(not(test))]
pub use entry::{call, clone_tree, cover, cover_on, in_reach, keep_proc, may_change, move_to, pivot_root, procfs, unmount_at, At, Onto};

/// The system calls' pathnames, credentials, and user memory.
#[cfg(not(test))]
mod entry {
    use super::*;
    use crate::fs::{
        namei::Target,
        vfs::mount_request::{Operation, Request},
    };
    use crate::syscall::{
        at_path::AT_FDCWD,
        fs::{regular_file, shows_root},
        metadata::{descriptor_entry, resolve_at},
        namespace::NamespaceFile,
        userptr,
    };

    /// A pathname argument: the directory it is relative to, and whether a symbolic link at its end
    /// is followed.
    pub struct At {
        fd: i32,
        pub path: Vec<u8>,
        follow: bool,
        /// It is what `fd` is open on, by an empty pathname (AT_EMPTY_PATH).
        pub open: bool,
    }

    impl At {
        /// As mount(2) has it, at the user's `address`.
        pub fn of(address: u64) -> Result<Self, u64> {
            Self::named(AT_FDCWD, address, true, false)
        }

        /// The pathname at the user's `address`, which with `empty` can be empty.
        pub fn named(fd: i32, address: u64, follow: bool, empty: bool) -> Result<Self, u64> {
            let mut path = userptr::copy_path_bytes_from_user(address)?;
            let open = empty && path.is_empty();
            if open && fd == AT_FDCWD {
                path.try_reserve(1).map_err(|_| ENOMEM as u64)?;
                path.push(b'.');
            }
            Ok(At { fd, open: open && fd != AT_FDCWD, path, follow })
        }

        pub fn resolve(&self, cred: &Credentials) -> Result<namei::Resolved<Vec<u8>>, u64> {
            if !self.open {
                return resolve_at(self.fd, &self.path, self.follow, cred);
            }
            let entry = descriptor_entry(self.fd)?;
            if matches!(entry.kind, crate::ipc::FdKind::Directory(_)) || entry.kind.virtual_directory().is_some() {
                return resolve_at(self.fd, b".", true, cred);
            }
            let named = regular_file(&entry).and_then(|(_, name)| name).map(|name| name.place()).transpose()?;
            let mut found = namei::resolve_descriptor(entry, cred)?;
            if let Some((parent, name)) = named {
                (found.parent, found.name) = (parent, name);
            }
            Ok(found)
        }

        /// The mount whose root it is, of any namespace.
        pub fn mount(&self, cred: &Credentials) -> Result<usize, u64> {
            if self.open {
                return shows_root(&descriptor_entry(self.fd)?).ok_or(EINVAL as u64);
            }
            mounted_on(&self.resolve(cred)?)
        }
    }

    /// Where a new mount goes.
    pub enum Onto<'a> {
        At(&'a At),
        /// Nowhere yet (`Place::none`).
        Nowhere,
    }

    impl Onto<'_> {
        /// Where to mount a directory, or with `file` a file.
        pub fn place(&self, file: bool, cred: &Credentials) -> Result<Place, u64> {
            match self {
                Onto::At(at) => place(at, file, cred),
                Onto::Nowhere => Ok(Place::none()?),
            }
        }
    }

    /// EINVAL unless mount `id` is in the caller's mount namespace.
    fn own(id: usize, cred: &Credentials) -> Result<(), u64> {
        if registry::space_of(id) == Some(cred.space) { Ok(()) } else { Err(EINVAL as u64) }
    }

    /// EINVAL unless mount `id` is in the caller's mount namespace, or of a tree without a place,
    /// of which the caller has a descriptor.
    pub fn in_reach(id: usize, cred: &Credentials) -> Result<(), u64> {
        match registry::space_of(id) {
            Some(space) if space == cred.space || registry::is_loose(space) => Ok(()),
            _ => Err(EINVAL as u64),
        }
    }

    /// `in_reach`, and EPERM unless the mount is the caller's to change: a descriptor of a tree
    /// gives nobody rights over it.
    pub fn may_change(id: usize, cred: &Credentials) -> Result<(), u64> {
        in_reach(id, cred)?;
        let realm = registry::realm_of(id).ok_or(EINVAL as u64)?;
        if cred.has(SYS_ADMIN, Over::Owner(&realm)) { Ok(()) } else { Err(EPERM as u64) }
    }

    /// `may_change` for a copy of the mount, which is EINVAL either way.
    fn may_copy(id: usize, cred: &Credentials) -> Result<(), u64> {
        may_change(id, cred).map_err(|_| EINVAL as u64)
    }

    /// `own`, for a place to mount on: ENOENT if an unmount took the mount `id` its name.
    fn onto(id: usize, cred: &Credentials) -> Result<(), u64> {
        if registry::space_of(id).is_some_and(registry::is_loose) {
            return Err(EINVAL as u64);
        }
        Ok(registry::takes_mounts(id, cred.space)?)
    }

    /// Resolve a mount point that is a directory and not already a mount, and
    /// its parent. The walk is retained as the mount's custody, and the claim
    /// until the mount is registered. The claim is what uses the mount that is covered.
    pub fn cover(
        raw: Vec<u8>,
        cred: &Credentials,
    ) -> Result<(namei::Resolved<Vec<u8>>, InodeKey, InodeKey, registry::Claim), u64> {
        cover_at(&At { fd: AT_FDCWD, path: raw, follow: true, open: false }, cred)
    }

    fn cover_at(
        at: &At,
        cred: &Credentials,
    ) -> Result<(namei::Resolved<Vec<u8>>, InodeKey, InodeKey, registry::Claim), u64> {
        let mut point = at.resolve(cred)?;
        let (cover, claim) = claim_cover(&point)?;
        drop(point.take_use());
        onto(cover.0, cred)?;
        let parent = above(&point, cred)?.ok_or(EBUSY as u64)?;
        Ok((point, cover, parent, claim))
    }

    /// `cover` as a place.
    pub fn cover_on(onto: &Onto<'_>, cred: &Credentials) -> Result<Place, u64> {
        let Onto::At(at) = onto else { return Ok(Place::none()?) };
        let (point, cover, parent, claim) = cover_at(at, cred)?;
        placed(point, cover, parent, Some(claim))
    }

    /// The directory above the directory `point`, if it is the kernel's.
    fn above(point: &namei::Resolved<Vec<u8>>, cred: &Credentials) -> Result<Option<InodeKey>, u64> {
        match namei::resolve_from(b"..", true, Some(namei::working_dir(point)?), cred)?.target {
            Target::Inode { mount, ino, .. } => Ok(Some((mount.0, ino))),
            _ => Ok(None),
        }
    }

    /// Where to mount a directory, or with `file` a file. mount(2): ENOTDIR for one of them on
    /// the other.
    fn place(at: &At, file: bool, cred: &Credentials) -> Result<Place, u64> {
        loop {
            let point = at.resolve(cred)?;
            // On the root of a mount the new one is on top of it, and has that name too.
            let Some(root) = root_of_mount(&point) else {
                if point.target == Target::Virtual && !point.is_absent() && point.entered.is_none() {
                    return inside(point, file, cred);
                }
                if file {
                    return on_file(point, cred);
                }
                break;
            };
            if registry::is_on_file(root.0) != file {
                return Err(ENOTDIR as u64);
            }
            onto(root.0, cred)?;
            match placed(point, root, root, None) {
                // One that was on top has gone since the walk.
                Err(errno) if errno == ENOENT as u64 => registry::wait_ended(root.0)?,
                placed => return placed,
            };
        }
        let (point, cover, parent, claim) = cover_at(at, cred)?;
        placed(point, cover, parent, Some(claim))
    }

    /// `place` of the entry `point` of a virtual filesystem, which is not mounted.
    fn inside(point: namei::Resolved<Vec<u8>>, file: bool, cred: &Credentials) -> Result<Place, u64> {
        let (Some(on), Some(path)) = (point.virtual_mount, point.virtual_path()) else { return Err(EINVAL as u64) };
        onto(on, cred)?;
        if point.is_virtual_file() != file {
            return Err(ENOTDIR as u64);
        }
        let key = (on, places::keep(path)?.0);
        // Where it is, and not by what name the filesystem knows it.
        let below = path.strip_prefix(registry::virtual_top(on).ok_or(ENOENT as u64)?).ok_or(EINVAL as u64)?;
        let named = match registry::mount_point(on) {
            Ok(Some(mut named)) => {
                named.try_reserve_exact(below.len()).map_err(|_| ENOMEM as u64)?;
                named.extend_from_slice(below.as_bytes());
                named
            }
            _ => names::unreachable(point.final_name())?,
        };
        let mut place = placed(point, key, key, None)?;
        place.path = named;
        Ok(place)
    }

    /// The mount on top where `point` is the root of one, with that root. None
    /// for the tree of a daemon and for a namespace file, on which nothing is mounted.
    fn root_of_mount(point: &namei::Resolved<Vec<u8>>) -> Option<InodeKey> {
        let id = match (point.target, point.entered) {
            (Target::Inode { mount, ino, .. }, _) if registry::root_inode(mount.0) == Some(ino) => mount.0,
            (Target::User { .. }, _) => return None,
            (_, id) => id?,
        };
        let id = registry::topmost(id, registry::root_inode(id)?);
        (!registry::is_user(id) && registry::object(id).is_none()).then_some((id, registry::root_inode(id)?))
    }

    /// The place `point`. ENOENT if an unmount has taken the mount `cover` is in.
    fn placed(
        mut point: namei::Resolved<Vec<u8>>,
        cover: InodeKey,
        parent: InodeKey,
        claim: Option<registry::Claim>,
    ) -> Result<Place, u64> {
        let path = point.mount_path()?;
        let on = if claim.is_none() { Some(registry::pin(cover.0)?) } else { None };
        // Which this place has now, and the new mount does not keep.
        drop(point.take_use());
        let custody: Arc<dyn Send + Sync> = Arc::try_new(point).map_err(|_| ENOMEM as u64)?;
        Ok(Place { path, cover: Some(cover), parent: Some(parent), custody: Some(custody), claim, on })
    }

    /// `place` of the file `point`, which is not mounted.
    fn on_file(point: namei::Resolved<Vec<u8>>, cred: &Credentials) -> Result<Place, u64> {
        let (mount, ino) = match point.target {
            Target::Inode { file_type: NodeKind::Directory, .. } => return Err(ENOTDIR as u64),
            Target::Inode { mount, ino, .. } => (mount.0, ino),
            _ if point.is_absent() => return Err(ENOENT as u64),
            _ if point.entered.is_some() => return Err(EBUSY as u64),
            _ => return Err(EINVAL as u64),
        };
        onto(mount, cred)?;
        // The directory that the walk found the file in.
        if point.parent == 0 {
            return Err(EINVAL as u64);
        }
        let parent = (mount, point.parent);
        let claim = registry::mounting(mount, ino)?;
        placed(point, (mount, ino), parent, Some(claim))
    }

    /// The mount whose root `point` is, of the caller's namespace: ENOENT if
    /// nothing is there, and EINVAL otherwise, as mount(2) says of a remount and
    /// of a move. The boot's virtual filesystems stay where the boot put them.
    fn mounted_at(point: &namei::Resolved<Vec<u8>>, cred: &Credentials) -> Result<usize, u64> {
        let id = mounted_on(point)?;
        own(id, cred)?;
        Ok(id)
    }

    /// `mounted_at` for a mount of any namespace.
    fn mounted_on(point: &namei::Resolved<Vec<u8>>) -> Result<usize, u64> {
        match (point.target, point.entered) {
            (Target::Inode { mount, ino, .. }, _) if registry::root_inode(mount.0) == Some(ino) => Ok(mount.0),
            (Target::User { mount, node: ufs_abi::payload::ROOT, .. }, _) => Ok(mount as usize),
            (_, Some(id)) => Ok(id),
            _ => Err(if point.is_absent() { ENOENT } else { EINVAL } as u64),
        }
    }

    /// mount(2)'s `data`, which a null pointer leaves empty.
    fn options(data: u64) -> Result<Vec<u8>, u64> {
        if data == 0 { Ok(Vec::new()) } else { userptr::copy_path_bytes_from_user(data) }
    }

    /// A new `proc` filesystem, which shows the processes of `pids`: EPERM without CAP_SYS_ADMIN
    /// over that PID namespace (user_namespaces(7)), and where `kept_proc` has it. One that has no
    /// place yet is asked that when it gets a descriptor (`keep_proc`). An option (hidepid=, gid=,
    /// subset=) would ask for what procfs does not do: EINVAL.
    pub fn procfs(
        onto: &Onto<'_>, source: Vec<u8>, flags: MountFlags, data: &[u8], cred: &Credentials, pids: PidNs,
    ) -> Result<usize, u64> {
        if !data.is_empty() {
            return Err(EINVAL as u64);
        }
        if !cred.has(SYS_ADMIN, Over::Owner(&pids.owner())) {
            return Err(EPERM as u64);
        }
        let kept = match onto {
            Onto::At(_) => kept_proc(flags, cred)?,
            Onto::Nowhere => None,
        };
        Ok(new_virtual(onto.place(false, cred)?, "proc", flags, kept, source, pids)?)
    }

    /// The flags that stay on a new `/proc` with `flags`. In a mount namespace that is not the
    /// first user namespace's it is EPERM where no `/proc` is seen that whoever made it left
    /// there, and for a writable one where that was left read-only, which the new one stays too.
    fn kept_proc(flags: MountFlags, cred: &Credentials) -> Result<Option<MountFlags>, u64> {
        if crate::process::namespaces::space_owner().is_first() {
            return Ok(None);
        }
        match registry::shows_proc(cred.space) {
            Some(false) => Ok(None),
            Some(true) if flags.read_only => Ok(Some(MountFlags { read_only: true, ..MountFlags::default() }.with_times_of(flags))),
            _ => Err(EPERM as u64),
        }
    }

    /// `kept_proc` for the mount `id`, which has no place, and which the caller gives `flags`.
    /// Nothing for another filesystem.
    pub fn keep_proc(id: usize, flags: MountFlags, cred: &Credentials) -> Result<(), u64> {
        if registry::kind_of(id) == Some("proc") {
            if let Some(kept) = kept_proc(flags, cred)? {
                registry::keep(id, kept);
            }
        }
        Ok(())
    }

    /// Mount what `from` is at `onto` as well, with the mounts `below` it (mount(2), MS_BIND; and
    /// open_tree(2), OPEN_TREE_CLONE). The caller has checked that it may.
    pub fn clone_tree(from: &namei::Resolved<Vec<u8>>, onto: &Onto<'_>, below: bool, cred: &Credentials) -> Result<usize, u64> {
        if let Some(object) = from.held.as_ref().and_then(|held| NamespaceFile::pinned(&held.kind)) {
            return Ok(bind_object(object?, NamespaceFile::DEVICE, onto.place(true, cred)?)?);
        }
        if let (Some(path), Some(shown)) = (from.virtual_path(), from.virtual_mount.filter(|_| !from.is_absent())) {
            may_copy(shown, cred)?;
            let file = from.is_virtual_file();
            let place = onto.place(file, cred)?;
            if path == "/dev/pts" && from.entered.is_none() {
                return Ok(bind_devpts(shown, place)?);
            }
            return Ok(bind_virtual(shown, path, file, place, below)?);
        }
        let Target::Inode { mount, file_type, .. } = from.target else {
            return Err(if from.is_absent() { ENOENT } else { EINVAL } as u64);
        };
        may_copy(mount.0, cred)?;
        let (_, node) = names::target(from)?;
        if file_type == NodeKind::Directory {
            return Ok(bind(mount.0, node, onto.place(false, cred)?, below)?);
        }
        let name = match from.held.as_ref().and_then(|held| regular_file(held)?.1) {
            Some(name) => name.clone(),
            None => HeldName::new(mount.0, node.mount, node.ino, from.parent, from.final_name())?,
        };
        Ok(bind_file(mount.0, node, name, onto.place(true, cred)?)?)
    }

    /// A call that makes no new filesystem. The caller has CAP_SYS_ADMIN over its mount namespace.
    /// `words` are options that mount(2) has flags for (`disk_words`).
    pub fn call(request: Request, words: &[u8], source: u64, target: u64, data: u64, cred: &Credentials) -> Result<(), u64> {
        let named = |at: u64| At::of(at)?.resolve(cred);
        match request.operation {
            Operation::New => Err(EINVAL as u64),
            Operation::Propagation { to, below } => {
                let point = named(target)?;
                Ok(registry::set_propagation(mounted_at(&point, cred)?, below, to)?)
            }
            Operation::Remount { mount_only, times } => {
                let point = named(target)?;
                let id = mounted_at(&point, cred)?;
                if mount_only && !words.is_empty() {
                    return Err(EINVAL as u64);
                }
                let mut data = if mount_only { Vec::new() } else { options(data)? };
                data.try_reserve(words.len()).map_err(|_| ENOMEM as u64)?;
                data.extend_from_slice(words);
                // "the existing values of these flags are preserved" for a word without an
                // access-time flag (mount(2), MS_REMOUNT).
                let has = registry::flags_on(id).ok_or(EINVAL as u64)?;
                let flags = if times { request.flags } else { request.flags.with_times_of(has) };
                Ok(remount(id, mount_only, flags, &data, cred)?)
            }
            Operation::Bind { below } => {
                let from = named(source)?;
                clone_tree(&from, &Onto::At(&At::of(target)?), below, cred).map(|_| ())
            }
            Operation::Move => move_to(&At::of(source)?, &At::of(target)?, cred),
        }
    }

    /// Put the mount `from` at `to`: one of the caller's namespace, or a tree that has no place.
    /// The caller has CAP_SYS_ADMIN over its mount namespace.
    pub fn move_to(from: &At, to: &At, cred: &Credentials) -> Result<(), u64> {
        // The walk's pin goes before the move.
        let id = from.mount(cred)?;
        if !registry::is_loose(id) {
            own(id, cred)?;
        }
        // A folder on a file, or a file on a folder, is EINVAL for a move and ENOTDIR for a bind.
        let place = place(to, registry::is_on_file(id), cred).map_err(|errno| {
            if errno == ENOTDIR as u64 && to.resolve(cred).is_ok() { EINVAL as u64 } else { errno }
        })?;
        Ok(move_mount(id, place)?)
    }

    /// pivot_root(2). The caller is privileged. The initial namespace's root
    /// is EINVAL to pivot, as the page says of the initial ramfs: the kernel
    /// itself, and every process outside a namespace of its own, uses it.
    pub fn pivot_root(new_root: u64, put_old: u64, cred: &Credentials) -> Result<(), u64> {
        let directory = |at: u64| {
            let point = At::of(at)?.resolve(cred)?;
            match point.target {
                Target::Inode { file_type: NodeKind::Directory, mount, .. } => own(mount.0, cred).map(|()| point),
                _ if point.is_absent() => Err(ENOENT as u64),
                Target::Inode { .. } => Err(ENOTDIR as u64),
                _ => Err(EINVAL as u64),
            }
        };
        let new = directory(new_root)?;
        let old = directory(put_old)?;
        if cred.space == registry::INITIAL || !namei::at_namespace_root()? {
            return Err(EINVAL as u64);
        }
        let new_id = mounted_at(&new, cred)?;
        let Target::Inode { mount, ino, .. } = old.target else { return Err(EINVAL as u64) };
        let (cover, parent, claim) = if registry::root_inode(mount.0) == Some(ino) {
            // On the root of the new root, as `pivot_root . .` asks, the old
            // one is stacked there; on another mount's root it would hide it.
            if mount.0 != new_id {
                return Err(EBUSY as u64);
            }
            ((mount.0, ino), (mount.0, ino), None)
        } else {
            let (cover, claim) = claim_cover(&old)?;
            (cover, above(&old, cred)?.ok_or(EINVAL as u64)?, Some(claim))
        };
        let mut place = placed(old, cover, parent, claim)?;
        if cover == parent {
            // It has no name of its own there.
            place.path.clear();
            place.path.push(b'/');
        }
        drop(new);
        Ok(pivot(new_id, place)?)
    }

    /// umount2(2) at the resolved target `point`. The caller is privileged.
    pub fn unmount_at(point: namei::Resolved<Vec<u8>>, flags: u64, cred: &Credentials) -> Result<(), u64> {
        let id = mounted_at(&point, cred)?;
        // Only the mount is needed, and the walk that found it uses it.
        drop(point);
        let id = registry::topmost(id, registry::root_inode(id).ok_or(EINVAL as u64)?);
        // It came with the mount that it is on, and covers what that one has there.
        if registry::is_tied(id) {
            return Err(EINVAL as u64);
        }
        // The root of a namespace has nothing to leave.
        if registry::root_of(cred.space).is_some_and(|(root, _)| root == id) {
            return Err(EINVAL as u64);
        }
        Ok(crate::fs::vfs::unmount::unmount(id, flags)?)
    }
}
