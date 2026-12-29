//! What mount(2) and umount(2) do beyond a filesystem's own mount: a new
//! tmpfs, a bind, a move, and a remount; pivot_root(2); the end of a mount
//! namespace; and the mounts as proc_pid_mountinfo(5) shows them. `call`,
//! `unmount_at`, and `pivot_root` are the system calls' entries; the
//! operations themselves also build in tools/vfs-host-tests.
//!
//! A call changes only the caller's own mount namespace: a mount of another
//! one, reached through a descriptor or a `/proc/<pid>` link, is EINVAL.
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
    device_number, held_names,
    mount_request::tmpfs_options,
    mount_table::{below, InodeKey},
    mountinfo::{device_numbers, out_of_memory, push_line, Line, Text},
    names, FileSystem, MountFlags, NodeKind, VNode,
};
use crate::fs::errno::Errno;
use crate::fs::permissions::{Credentials, Kgid, Kuid};
use crate::process::pid_ns::PidNs;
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

/// A directory that something is about to be mounted on.
pub struct Place {
    /// Its physical absolute pathname.
    pub path: Vec<u8>,
    pub cover: InodeKey,
    pub parent: InodeKey,
    /// Holds the directory for as long as it is covered.
    pub custody: Arc<dyn Send + Sync>,
    /// Keeps rmdir(2) away until the mount is registered. A mount stacked on
    /// a virtual filesystem needs none.
    pub claim: Option<registry::Claim>,
}

impl Place {
    /// The mount namespace it is in.
    fn space(&self) -> Result<usize, Errno> {
        registry::space_of(self.cover.0).ok_or(Errno(ENOENT))
    }
}

/// Mount a new tmpfs (tmpfs(5)) at `place`. MS_RDONLY makes the filesystem
/// read-only as well as the mount.
/// Its options name users and groups of the caller's user namespace, EINVAL for one that
/// has none there; the root directory is the caller's otherwise.
pub fn new_tmpfs(place: Place, source: Vec<u8>, flags: MountFlags, data: &[u8], cred: &Credentials) -> Result<(), Errno> {
    let mut options = tmpfs_options(data, crate::fs::tmpfs::ram_pages())?;
    let own = &cred.user_ns;
    options.uid = options.uid.map(|uid| own.user(uid).map(Kuid::number).ok_or(Errno(EINVAL))).transpose()?;
    options.gid = options.gid.map(|gid| own.group(gid).map(Kgid::number).ok_or(Errno(EINVAL))).transpose()?;
    let space = place.space()?;
    let id = registry::allocate_id()?;
    let fs = Tmpfs::new(id, options, (cred.euid, cred.egid), flags.read_only)?;
    let root = fs.root()?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        "tmpfs",
        flags,
        registry::Backend::Fs(fs),
        root,
        Some(place.cover),
        Some(place.parent),
    );
    entry.space = space;
    entry.source = source;
    entry.custody = Some(place.custody);
    registry::register(entry)?;
    drop(place.claim);
    Ok(())
}

/// The mounts below directory `node` of mount `from`, or below all of `from`, each with its
/// name from there, for a bind of that directory: none unless it asks for them
/// (`recursive`). EINVAL if one that is left out is tied, since the bind would show what it
/// covers (mount_namespaces(7)), and for a `ufs` mount, which has one mount only.
fn below_bind(from: usize, node: Option<&Arc<VNode>>, recursive: bool) -> Result<Vec<(usize, Vec<u8>)>, Errno> {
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
        if !recursive || registry::is_user(on.id) {
            return Err(Errno(EINVAL));
        }
        name.try_reserve_exact(on.name.len()).map_err(out_of_memory)?;
        name.extend_from_slice(&on.name);
        chosen.try_reserve(1).map_err(out_of_memory)?;
        chosen.push((on.id, name));
    }
    Ok(chosen)
}

/// Mount the directory `node` of mount `from` at `place` as well (mount(2),
/// MS_BIND), and with `recursive` what is mounted below it. Only a directory can be
/// bound: a mount covers a directory here.
pub fn bind(from: usize, node: Arc<VNode>, place: Place, recursive: bool) -> Result<(), Errno> {
    let source = registry::bind_source(from)?;
    if source.fs.getattr(node.ino)?.kind != NodeKind::Directory {
        return Err(Errno(ENOTDIR));
    }
    let root = node.ino;
    // By the mount it was found through: the one the filesystem was made as
    // can have gone from every namespace while a copy shows it.
    let shown = registry::mounting(from, root)?;
    let below = below_bind(from, Some(&node), recursive)?;
    let held = source.fs.hold_directory(node)?;
    let space = place.space()?;
    let id = registry::allocate_id()?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        source.kind,
        source.flags,
        registry::Backend::Fs(source.fs),
        root,
        Some(place.cover),
        Some(place.parent),
    );
    entry.space = space;
    entry.device_id = source.device_id;
    entry.kept = source.kept;
    entry.propagation = source.propagation;
    entry.source = source.source;
    entry.bind = Some((source.storage, root));
    entry.subtree = true;
    entry.custody = Some(Arc::try_new((place.custody, held)).map_err(out_of_memory)?);
    registry::register_tree(entry, from, &below)?;
    drop((place.claim, shown));
    Ok(())
}

/// `bind` of the virtual filesystem that is mounted as `from`.
pub fn bind_virtual(from: usize, place: Place, recursive: bool) -> Result<(), Errno> {
    let below = below_bind(from, None, recursive)?;
    let (kind, flags, kept, source, pids, propagation) = registry::virtual_source(from)?;
    let (mut entry, claim) = virtual_mount(place, kind, flags, source, pids)?;
    entry.kept = kept;
    entry.propagation = propagation;
    registry::register_tree(entry, from, &below)?;
    drop(claim);
    Ok(())
}

/// Mount the virtual filesystem `kind` at `place` as well. Its entries are the
/// ones the boot's mount of it shows, and a `/proc` shows the processes of `pids`.
pub fn new_virtual(
    place: Place, kind: &'static str, flags: MountFlags, source: Vec<u8>, pids: PidNs,
) -> Result<(), Errno> {
    let (entry, claim) = virtual_mount(place, kind, flags, source, pids)?;
    registry::register(entry)?;
    drop(claim);
    Ok(())
}

fn virtual_mount(
    place: Place, kind: &'static str, flags: MountFlags, source: Vec<u8>, pids: PidNs,
) -> Result<(registry::MountPoint, Option<registry::Claim>), Errno> {
    let space = place.space()?;
    let id = registry::allocate_id()?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        kind,
        flags,
        registry::Backend::Virtual(pids),
        0,
        Some(place.cover),
        Some(place.parent),
    );
    entry.space = space;
    if kind == "devfs" {
        entry.device_id = registry::DEVFS_DEVICE;
    }
    entry.source = source;
    entry.custody = Some(place.custody);
    Ok((entry, place.claim))
}

/// Bind a namespace file onto the file at `place` (namespaces(7)): the mount
/// keeps the namespace. EINVAL for a mount namespace no newer than the one the
/// mount would be in, which could then hold itself (mount_namespaces(7)).
pub fn bind_object(object: Arc<dyn registry::Pinned>, device: u64, place: Place) -> Result<(), Errno> {
    let space = place.space()?;
    if object.space().is_some_and(|held| held <= space) {
        return Err(Errno(EINVAL));
    }
    let id = registry::allocate_id()?;
    let mut entry = registry::MountPoint::new(
        id,
        place.path,
        "nsfs",
        MountFlags::default(),
        registry::Backend::Object(object),
        0,
        Some(place.cover),
        Some(place.parent),
    );
    entry.space = space;
    entry.device_id = device;
    entry.source.try_reserve_exact(4).map_err(out_of_memory)?;
    entry.source.extend_from_slice(b"nsfs");
    entry.custody = Some(place.custody);
    registry::register(entry)?;
    drop(place.claim);
    Ok(())
}

/// Move mount `id` to `place` (mount(2), MS_MOVE).
pub fn move_mount(id: usize, place: Place) -> Result<(), Errno> {
    let mut to = Vec::new();
    to.try_reserve_exact(place.path.len()).map_err(out_of_memory)?;
    to.extend_from_slice(&place.path);
    let from = registry::mount_point(id)?;
    registry::relocate(id, place.path, place.cover, place.parent, Some(place.custody))?;
    drop(place.claim);
    // The names proc_pid_fd(5) shows for files open below it. They are
    // pathnames of the initial namespace.
    if let (Some(from), Some(registry::INITIAL)) = (from, registry::space_of(id)) {
        held_names::renamed(id, 0, true, &from, &to, 0);
    }
    Ok(())
}

/// Change mount `id` (mount(2), MS_REMOUNT): its flags alone, or with
/// `mount_only` false its filesystem's read-only state and options as well.
/// A refusal leaves the mount as it was.
pub fn remount(id: usize, mount_only: bool, flags: MountFlags, data: &[u8]) -> Result<(), Errno> {
    // A `ufs` mount keeps its flags: its daemon would go on changing files.
    let fs = registry::filesystem(id).map_err(|_| Errno(EINVAL))?;
    if mount_only {
        return registry::set_flags(id, flags);
    }
    if registry::inherited(id).0 {
        return Err(Errno(EPERM));
    }
    let busy = || flags.read_only && registry::filesystem_writers(id) != 0;
    if busy() {
        return Err(Errno(EBUSY));
    }
    let was = fs.read_only()?;
    fs.remount(flags.read_only, data)?;
    // A file may have been opened for writing before the filesystem changed.
    let changed = if busy() { Err(Errno(EBUSY)) } else { registry::set_flags(id, flags) };
    if changed.is_err() {
        fs.remount(was, b"")?;
    }
    changed
}

/// Unmount the tmpfs or the bind whose root directory is `ino` of mount
/// `id`. Leaves another target to the path that unmounts it.
pub fn unmount(id: usize, ino: u64, force: bool) -> Option<Result<(), Errno>> {
    registry::unmount_alone(id, ino, force)
}

/// Make mount `new` the root of its namespace, and put the old root at
/// `place` (pivot_root(2)). `/` is the namespace's root for every process
/// that has not changed its own, so those processes move with it.
pub fn pivot(new: usize, place: Place) -> Result<(), Errno> {
    let Place { path, cover, parent, custody, claim } = place;
    registry::pivot(new, registry::PutOld { path, cover, parent, custody: Some(custody) })?;
    drop(claim);
    Ok(())
}

/// The mounts of namespace `space` in proc_pid_mountinfo(5)'s format, as a
/// process whose root directory is `within` sees them: one outside that
/// directory is left out.
pub fn info(space: usize, within: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut out = Vec::new();
    for row in registry::info_rows(space)? {
        let Some(path) = registry::mount_point(row.id)? else { continue };
        let Some(point) = below(&path, within) else { continue };
        let mut root = row.label;
        let mut read_only = row.flags.read_only;
        let mut device = row.device_id;
        let mut options = Text::default();
        match &row.fs {
            Some(fs) => {
                let node = fs.open(row.root)?;
                // stat(2)'s st_dev for a file here.
                device = device_number(node.mount, node.ino);
                (root, _) = names::path_from(fs.root()?, &node)?;
                read_only = fs.failure().is_some() || fs.read_only()?;
                core::fmt::Write::write_str(&mut options, crate::fs::attrs::inode_flags::mount_options(fs.sync_flags()))
                    .and_then(|()| fs.super_options(&mut options))
                    .map_err(out_of_memory)?;
            }
            None if row.user => device = registry::user_device(row.device_id),
            None => {}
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
                options: row.flags.options(),
                propagation: row.propagation,
                kind: row.kind,
                source: &row.source,
                super_options: core::str::from_utf8(&super_options.0).map_err(|_| Errno(EIO))?,
            },
        )?;
    }
    Ok(out)
}

#[cfg(not(test))]
pub use entry::{call, cover, pivot_root, procfs, teardown, tmpfs, unmount_at};

/// The system calls' pathnames, credentials, and user memory.
#[cfg(not(test))]
mod entry {
    use super::*;
    use crate::fs::{
        namei::Target,
        vfs::mount_request::{Operation, Request},
    };
    use crate::process::user_ns::Over;
    use crate::syscall::{at_path::AT_FDCWD, metadata::resolve_at, namespace::NamespaceFile, userptr};

    /// umount2(2): take the mount out of the tree whatever is on it or open.
    const MNT_FORCE: u64 = 1;
    const MNT_DETACH: u64 = 2;

    /// EINVAL unless mount `id` is in the caller's mount namespace.
    fn own(id: usize, cred: &Credentials) -> Result<(), u64> {
        if registry::space_of(id) == Some(cred.space) { Ok(()) } else { Err(EINVAL as u64) }
    }

    /// Resolve a mount point that is a directory and not already a mount, and
    /// its parent. The walk is retained as the mount's custody, and the claim
    /// until the mount is registered.
    pub fn cover(
        raw: Vec<u8>,
        cred: &Credentials,
    ) -> Result<(namei::Resolved<Vec<u8>>, InodeKey, InodeKey, registry::Claim), u64> {
        let point = resolve_at(AT_FDCWD, &raw, true, cred)?;
        let (cover, claim) = claim_cover(&point)?;
        own(cover.0, cred)?;
        let mut parent_path = raw;
        parent_path.try_reserve(3).map_err(|_| ENOMEM as u64)?;
        parent_path.extend_from_slice(b"/..");
        let parent = resolve_at(AT_FDCWD, &parent_path, true, cred)?;
        let Target::Inode { mount: parent_mount, ino: parent_ino, .. } = parent.target else {
            return Err(EBUSY as u64);
        };
        Ok((point, cover, (parent_mount.0, parent_ino), claim))
    }

    fn place(target: u64, cred: &Credentials) -> Result<Place, u64> {
        let raw = userptr::copy_path_bytes_from_user(target)?;
        let point = resolve_at(AT_FDCWD, &raw, true, cred)?;
        // On the root of a mount the new one is on top of it, and has that name too.
        if let Some(at) = root_of_mount(&point) {
            own(at.0, cred)?;
            return placed(point, at, at, None);
        }
        drop(point);
        let (point, cover, parent, claim) = cover(raw, cred)?;
        placed(point, cover, parent, Some(claim))
    }

    /// The mount on top where `point` is the root directory of one, with its root. None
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

    fn placed(
        point: namei::Resolved<Vec<u8>>,
        cover: InodeKey,
        parent: InodeKey,
        claim: Option<registry::Claim>,
    ) -> Result<Place, u64> {
        let mut path = Vec::new();
        path.try_reserve_exact(point.path.len()).map_err(|_| ENOMEM as u64)?;
        path.extend_from_slice(&point.path);
        let custody = Arc::try_new(point).map_err(|_| ENOMEM as u64)?;
        Ok(Place { path, cover, parent, custody, claim })
    }

    /// The file `target`, to bind a namespace file onto. mount(2): ENOTDIR for
    /// a file mounted on a directory.
    fn file_place(target: u64, cred: &Credentials) -> Result<Place, u64> {
        let raw = userptr::copy_path_bytes_from_user(target)?;
        let point = resolve_at(AT_FDCWD, &raw, true, cred)?;
        let (mount, ino) = match point.target {
            Target::Inode { file_type: NodeKind::Directory, .. } => return Err(ENOTDIR as u64),
            Target::Inode { mount, ino, .. } => (mount.0, ino),
            _ if point.is_absent() => return Err(ENOENT as u64),
            _ if point.entered.is_some() => return Err(EBUSY as u64),
            _ => return Err(EINVAL as u64),
        };
        own(mount, cred)?;
        // The directory that holds the file, by the pathname given, or by the
        // file's own when that one is a link to it.
        let named = |path: &[u8]| {
            let entry = namei::resolve_rename_from(path, None, cred)?;
            let same = matches!(entry.target, Target::Inode { mount: at, ino: found, .. } if (at.0, found) == (mount, ino));
            Ok::<_, u64>(entry.entry_dir().filter(|_| same).map(|dir| (mount, dir.ino)))
        };
        let parent = match named(&raw)? {
            Some(parent) => parent,
            None => named(&point.path)?.ok_or(EINVAL as u64)?,
        };
        let claim = registry::mounting(mount, ino)?;
        placed(point, (mount, ino), parent, Some(claim))
    }

    /// The mount whose root `point` is, of the caller's namespace: ENOENT if
    /// nothing is there, and EINVAL otherwise, as mount(2) says of a remount and
    /// of a move. The boot's virtual filesystems stay where, and as, the boot
    /// put them.
    fn mounted_at(point: &namei::Resolved<Vec<u8>>, cred: &Credentials) -> Result<usize, u64> {
        let id = match (point.target, point.entered) {
            (Target::Inode { mount, ino, .. }, _) if registry::root_inode(mount.0) == Some(ino) => mount.0,
            (Target::User { mount, node: ufs_abi::payload::ROOT, .. }, _) => mount as usize,
            (_, Some(id)) => id,
            _ => return Err(if point.is_absent() { ENOENT } else { EINVAL } as u64),
        };
        own(id, cred)?;
        Ok(id)
    }

    /// mount(2)'s `data`, which a null pointer leaves empty.
    fn options(data: u64) -> Result<Vec<u8>, u64> {
        if data == 0 { Ok(Vec::new()) } else { userptr::copy_path_bytes_from_user(data) }
    }

    pub fn tmpfs(source: u64, target: u64, flags: MountFlags, data: u64, cred: &Credentials) -> Result<(), u64> {
        let data = options(data)?;
        let source = options(source)?;
        Ok(new_tmpfs(place(target, cred)?, source, flags, &data, cred)?)
    }

    /// mount(2) of a `proc` filesystem, which shows the processes of the caller's PID
    /// namespace: EPERM without CAP_SYS_ADMIN over it (user_namespaces(7)), and, in a
    /// mount namespace that is not the first user namespace's, where no `/proc` is
    /// seen that whoever made it left there. A read-only one, and an option (hidepid=, gid=, subset=), would
    /// ask for what procfs does not do: EINVAL.
    pub fn procfs(source: u64, target: u64, flags: MountFlags, data: u64, cred: &Credentials) -> Result<(), u64> {
        if flags.read_only || !options(data)?.is_empty() {
            return Err(EINVAL as u64);
        }
        let pids = crate::task::thread::current_pid_ns();
        if !cred.has(crate::process::capability::SYS_ADMIN, Over::Owner(&pids.owner()))
            || !crate::process::namespaces::space_owner().is_first() && !registry::shows_proc(cred.space)
        {
            return Err(EPERM as u64);
        }
        let source = options(source)?;
        Ok(new_virtual(place(target, cred)?, "proc", flags, source, pids)?)
    }

    /// A call that makes no new filesystem. The caller has CAP_SYS_ADMIN over its mount namespace.
    /// `words` are options that mount(2) has flags for (`disk_words`).
    pub fn call(request: Request, words: &[u8], source: u64, target: u64, data: u64, cred: &Credentials) -> Result<(), u64> {
        let named = |at: u64| resolve_at(AT_FDCWD, &userptr::copy_path_bytes_from_user(at)?, true, cred);
        match request.operation {
            Operation::New => Err(EINVAL as u64),
            Operation::Propagation { to, below } => {
                Ok(registry::set_propagation(mounted_at(&named(target)?, cred)?, below, to)?)
            }
            Operation::Remount { mount_only } => {
                let id = mounted_at(&named(target)?, cred)?;
                if mount_only && !words.is_empty() {
                    return Err(EINVAL as u64);
                }
                let mut data = if mount_only { Vec::new() } else { options(data)? };
                data.try_reserve(words.len()).map_err(|_| ENOMEM as u64)?;
                data.extend_from_slice(words);
                Ok(remount(id, mount_only, request.flags, &data)?)
            }
            Operation::Bind { below } => {
                let from = named(source)?;
                if let Some(object) = from.held.as_ref().and_then(|held| NamespaceFile::pinned(&held.kind)) {
                    return Ok(bind_object(object?, NamespaceFile::DEVICE, file_place(target, cred)?)?);
                }
                if let Some(id) = from.entered {
                    own(id, cred)?;
                    if registry::virtual_kind(id).is_none_or(|kind| registry::virtual_name(kind).is_empty()) {
                        return Err(EINVAL as u64);
                    }
                    return Ok(bind_virtual(id, place(target, cred)?, below)?);
                }
                let Target::Inode { mount, .. } = from.target else {
                    return Err(if from.is_absent() { ENOENT } else { EINVAL } as u64);
                };
                own(mount.0, cred)?;
                let (_, node) = names::target(&from)?;
                Ok(bind(mount.0, node, place(target, cred)?, below)?)
            }
            Operation::Move => {
                // The walk's pin goes before the move.
                let id = mounted_at(&named(source)?, cred)?;
                // A namespace file's mount goes on a file, as its bind did.
                let to = if registry::object(id).is_some() { file_place(target, cred)? } else { place(target, cred)? };
                Ok(move_mount(id, to)?)
            }
        }
    }

    /// pivot_root(2). The caller is privileged. The initial namespace's root
    /// is EINVAL to pivot, as the page says of the initial ramfs: the kernel
    /// itself, and every process outside a namespace of its own, uses it.
    pub fn pivot_root(new_root: u64, put_old: u64, cred: &Credentials) -> Result<(), u64> {
        let directory = |at: u64| {
            let point = resolve_at(AT_FDCWD, &userptr::copy_path_bytes_from_user(at)?, true, cred)?;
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
            let mut above = userptr::copy_path_bytes_from_user(put_old)?;
            above.try_reserve(3).map_err(|_| ENOMEM as u64)?;
            above.extend_from_slice(b"/..");
            let Target::Inode { mount, ino, .. } = resolve_at(AT_FDCWD, &above, true, cred)?.target else {
                return Err(EINVAL as u64);
            };
            (cover, (mount.0, ino), Some(claim))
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

    /// Whether any process has its working or root directory on mount `id`.
    fn is_working_dir_on(id: usize) -> bool {
        let guard = crate::process::manager();
        let Some(manager) = guard.as_ref() else { return false };
        let mut processes = manager.iter_processes();
        processes.any(|(_, process)| process.cwd.on_mount(id))
    }

    /// umount2(2) for a tmpfs, a bind, or a copy. Leaves another mount to its
    /// own path.
    fn detach(id: usize, ino: u64, flags: u64) -> Option<Result<(), u64>> {
        // "EBUSY target could not be unmounted because it is busy": an open
        // file or directory holds the mount, and so does a working directory.
        let alone = registry::unmounts_alone(id, ino) || !registry::is_last(id);
        if flags == 0 && alone && is_working_dir_on(id) {
            return Some(Err(EBUSY as u64));
        }
        let stop = || unmount(id, ino, flags != 0).map(|done| done.map_err(u64::from));
        if !registry::unmounts_alone(id, ino) || !registry::is_last(id) {
            return stop();
        }
        // A file here that a loop device has is not given up, forced or not.
        let storage = registry::storage_of(id)?;
        crate::block::loops::without_files(storage, stop).unwrap_or_else(|errno| Some(Err(errno as u64)))
    }

    /// umount2(2) at the resolved target `point`. The caller is privileged.
    pub fn unmount_at(point: namei::Resolved<Vec<u8>>, flags: u64, cred: &Credentials) -> Result<(), u64> {
        let id = mounted_at(&point, cred)?;
        // Only the mount is needed. The walk's pin on a staging root would
        // count as a staged node in use, which refuses the unmount.
        drop(point);
        let id = registry::topmost(id, registry::root_inode(id).ok_or(EINVAL as u64)?);
        // It came with the mount that it is on, and covers what that one has there.
        if registry::inherited(id).1 {
            return Err(EINVAL as u64);
        }
        // The root of a namespace has nothing to leave.
        if registry::root_of(cred.space).is_some_and(|(root, _)| root == id) {
            return Err(EINVAL as u64);
        }
        if cred.space != registry::INITIAL && flags & MNT_DETACH != 0 && registry::covered(id) {
            // The mounts below go with it.
            teardown(registry::split(id)?);
            return Ok(());
        }
        unmount_one(id, flags)
    }

    fn unmount_one(id: usize, flags: u64) -> Result<(), u64> {
        let ino = registry::root_inode(id).ok_or(EINVAL as u64)?;
        if registry::is_user(id) {
            let mount = id as u64;
            return crate::fs::ufs::detach(Target::User { mount, node: ufs_abi::payload::ROOT, parent: None }, flags);
        }
        if registry::filesystem(id).is_err() {
            // A virtual filesystem, or a namespace file. The boot's own stay.
            if registry::stays(id) {
                return Err(EINVAL as u64);
            }
            if flags == 0 && is_working_dir_on(id) {
                return Err(EBUSY as u64);
            }
            return Ok(registry::unmount(id, flags != 0)?);
        }
        if let Some(done) = detach(id, ino, flags) {
            return done;
        }
        if flags == 0 && is_working_dir_on(id) {
            return Err(EBUSY as u64);
        }
        let target = Target::Inode { mount: namei::Mount(id), ino, file_type: NodeKind::Directory };
        match crate::fs::breenfs::mount::unmount(&target, flags) {
            Some(done) => done?.map_or(Ok(()), |staging| staging.finish()),
            None => Err(EINVAL as u64),
        }
    }

    /// Unmount all of namespace `space`, which no process, file, or mount
    /// holds any more: each mount after those on it, and with the last mount
    /// of a filesystem the filesystem.
    pub fn teardown(space: usize) {
        while let Some((id, _)) = registry::leaf(space) {
            // A filesystem that cannot stop, such as one a loop device's file
            // is on, goes on for whoever uses it. Its mount goes regardless.
            if unmount_one(id, MNT_FORCE).is_err() && registry::unmount(id, true).is_err() {
                break;
            }
        }
    }
}
