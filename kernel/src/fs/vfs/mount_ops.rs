//! What mount(2) and umount(2) do beyond a filesystem's own mount: a new
//! tmpfs, a bind, a move, and a remount; and the mounts as
//! proc_pid_mountinfo(5) shows them. `call` and `detach` are the system
//! calls' entries; the operations themselves also build in
//! tools/vfs-host-tests.
#[cfg(not(test))]
use super::mount as registry;
#[cfg(test)]
use crate::statfs_support::mount as registry;
use crate::fs::tmpfs::Tmpfs;
use crate::fs::vfs::{
    held_names,
    mount_request::tmpfs_options,
    mount_table::InodeKey,
    mountinfo::{device_numbers, push_line, Line},
    names, FileSystem, MountFlags, NodeKind, VNode,
};
use crate::fs::errno::Errno;
use crate::syscall::errno::*;
use alloc::{sync::Arc, vec::Vec};

/// A directory that something is about to be mounted on.
pub struct Place {
    /// Its physical absolute pathname.
    pub path: Vec<u8>,
    pub cover: InodeKey,
    pub parent: InodeKey,
    /// Holds the directory for as long as it is covered.
    pub custody: Arc<dyn Send + Sync>,
}

fn out_of_memory<E>(_: E) -> Errno {
    Errno(ENOMEM)
}

/// Mount a new tmpfs (tmpfs(5)) at `place`. MS_RDONLY makes the filesystem
/// read-only as well as the mount.
pub fn new_tmpfs(place: Place, source: Vec<u8>, flags: MountFlags, data: &[u8]) -> Result<(), Errno> {
    let options = tmpfs_options(data, crate::fs::tmpfs::ram_pages())?;
    let id = registry::allocate_id()?;
    let fs = Tmpfs::new(id, options, flags.read_only)?;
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
    entry.source = source;
    entry.custody = Some(place.custody);
    registry::register(entry)
}

/// Mount the directory `node` of mount `from` at `place` as well (mount(2),
/// MS_BIND). Only a directory can be bound: a mount covers a directory here.
pub fn bind(from: usize, node: Arc<VNode>, place: Place) -> Result<(), Errno> {
    let source = registry::bind_source(from)?;
    if source.fs.getattr(node.ino)?.kind != NodeKind::Directory {
        return Err(Errno(ENOTDIR));
    }
    let root = node.ino;
    let held = source.fs.hold_directory(node)?;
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
    entry.device_id = source.device_id;
    entry.source = source.source;
    entry.bind = Some((source.storage, root));
    entry.subtree = true;
    entry.custody = Some(Arc::try_new((place.custody, held)).map_err(out_of_memory)?);
    registry::register(entry)
}

/// Move mount `id` to `place` (mount(2), MS_MOVE).
pub fn move_mount(id: usize, place: Place) -> Result<(), Errno> {
    let mut to = Vec::new();
    to.try_reserve_exact(place.path.len()).map_err(out_of_memory)?;
    to.extend_from_slice(&place.path);
    let from = registry::relocate(id, place.path, place.cover, place.parent, Some(place.custody))?;
    // The names proc_pid_fd(5) shows for files open below it.
    held_names::renamed(id, 0, true, &from, &to);
    Ok(())
}

/// Change mount `id` (mount(2), MS_REMOUNT): its flags alone, or with
/// `mount_only` false its filesystem's read-only state and options as well.
/// A refusal leaves the mount as it was.
pub fn remount(id: usize, mount_only: bool, flags: MountFlags, data: &[u8]) -> Result<(), Errno> {
    if mount_only {
        return registry::set_flags(id, flags);
    }
    let fs = registry::filesystem(id).map_err(|_| Errno(EINVAL))?;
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
    registry::unmounts_alone(id, ino).then(|| registry::unmount(id, force))
}

/// The mounts in proc_pid_mountinfo(5)'s format, as a process whose root
/// directory is `within` sees them: one outside that directory is left out.
pub fn info(within: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut out = Vec::new();
    for row in registry::info_rows()? {
        let Some(point) = below(&row.path, within) else { continue };
        let mut root = Vec::new();
        let mut read_only = row.flags.read_only;
        let mut device = row.device_id;
        let mut options = Text(Vec::new());
        match &row.fs {
            Some(fs) => {
                let node = fs.open(row.root)?;
                // stat(2)'s st_dev for a file here.
                device = node.mount as u64 + 1;
                root = path_in(fs.as_ref(), node)?;
                read_only = fs.failure().is_some() || fs.read_only()?;
                fs.super_options(&mut options).map_err(out_of_memory)?;
            }
            None if row.user => device = 0x8000_0000_0000_0000 | row.id as u64,
            None => {}
        }
        let mut super_options = Text(Vec::new());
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
                options: &row.flags.options(),
                kind: row.kind,
                source: &row.source,
                super_options: core::str::from_utf8(&super_options.0).map_err(|_| Errno(EIO))?,
            },
        )?;
    }
    Ok(out)
}

/// `path` as named from the directory `within`, if it is there.
fn below<'a>(path: &'a [u8], within: &[u8]) -> Option<&'a [u8]> {
    if within == b"/" {
        return Some(path);
    }
    match path.strip_prefix(within)? {
        [] => Some(b"/"),
        rest if rest[0] == b'/' => Some(rest),
        _ => None,
    }
}

/// The pathname of `node` inside its filesystem, empty for the root. A
/// rename during the climb can hide a name, so it starts again a few times.
fn path_in(fs: &dyn FileSystem, node: Arc<VNode>) -> Result<Vec<u8>, Errno> {
    let root = fs.root()?;
    let mut tries = 0;
    loop {
        match climb(fs, root, node.clone()) {
            Err(Errno(ENOENT)) if tries < 16 => tries += 1,
            result => return result,
        }
    }
}

fn climb(fs: &dyn FileSystem, root: u64, mut node: Arc<VNode>) -> Result<Vec<u8>, Errno> {
    let mut path: Vec<u8> = Vec::new();
    while node.ino != root && fs.parent(node.ino)? != node.ino {
        let (parent, name) = names::parent_name(&node)?;
        path.try_reserve(name.len() + 1).map_err(out_of_memory)?;
        // Built backwards, then turned around: each step is one append.
        path.extend(name.iter().rev());
        path.push(b'/');
        node = parent;
    }
    path.reverse();
    Ok(path)
}

/// Text that reports a failed allocation as an error.
struct Text(Vec<u8>);

impl core::fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0.try_reserve(text.len()).map_err(|_| core::fmt::Error)?;
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

#[cfg(not(test))]
pub use entry::{call, cover, detach, tmpfs};

/// The system calls' pathnames, credentials, and user memory.
#[cfg(not(test))]
mod entry {
    use super::*;
    use crate::fs::{
        namei::{self, Target},
        permissions::Credentials,
        vfs::mount_request::{Operation, Request},
    };
    use crate::syscall::{at_path::AT_FDCWD, metadata::resolve_at, userptr};

    /// Resolve a mount point that is a directory and not already a mount, and
    /// its parent. The walk is retained as the mount's custody.
    pub fn cover(
        raw: Vec<u8>,
        cred: &Credentials,
    ) -> Result<(namei::Resolved<Vec<u8>>, InodeKey, InodeKey), u64> {
        let point = resolve_at(AT_FDCWD, &raw, true, cred)?;
        let Target::Inode { mount: covered_mount, ino: covered_ino, .. } = point.target else {
            return Err(EBUSY as u64);
        };
        if point.is_mount_point() || registry::path_is_mount(&point.path) {
            return Err(EBUSY as u64);
        }
        // Verify a directory and retain the resolved walk until after publication.
        namei::working_dir(&point)?;
        let mut parent_path = raw;
        parent_path.try_reserve(3).map_err(|_| ENOMEM as u64)?;
        parent_path.extend_from_slice(b"/..");
        let parent = resolve_at(AT_FDCWD, &parent_path, true, cred)?;
        let Target::Inode { mount: parent_mount, ino: parent_ino, .. } = parent.target else {
            return Err(EBUSY as u64);
        };
        Ok((point, (covered_mount.0, covered_ino), (parent_mount.0, parent_ino)))
    }

    fn place(target: u64, cred: &Credentials) -> Result<Place, u64> {
        let (point, cover, parent) = cover(userptr::copy_path_bytes_from_user(target)?, cred)?;
        let mut path = Vec::new();
        path.try_reserve_exact(point.path.len()).map_err(|_| ENOMEM as u64)?;
        path.extend_from_slice(&point.path);
        let custody = Arc::try_new(point).map_err(|_| ENOMEM as u64)?;
        Ok(Place { path, cover, parent, custody })
    }

    /// The mount whose root directory `target` is: EINVAL otherwise, as
    /// mount(2) says of a remount and of a move. A virtual filesystem stays
    /// where, and as, the boot put it.
    fn mounted_at(target: &Target) -> Result<usize, u64> {
        match target {
            Target::Inode { mount, ino, .. } if registry::root_inode(mount.0) == Some(*ino) => Ok(mount.0),
            Target::User { mount, node: ufs_abi::payload::ROOT, .. } => Ok(*mount as usize),
            _ => Err(EINVAL as u64),
        }
    }

    /// mount(2)'s `data`, which a null pointer leaves empty.
    fn options(data: u64) -> Result<Vec<u8>, u64> {
        if data == 0 { Ok(Vec::new()) } else { userptr::copy_path_bytes_from_user(data) }
    }

    pub fn tmpfs(source: u64, target: u64, flags: MountFlags, data: u64, cred: &Credentials) -> Result<(), u64> {
        let data = options(data)?;
        let source = options(source)?;
        Ok(new_tmpfs(place(target, cred)?, source, flags, &data)?)
    }

    /// A call that makes no new filesystem. The caller is privileged.
    pub fn call(request: Request, source: u64, target: u64, data: u64, cred: &Credentials) -> Result<(), u64> {
        let named = |at: u64| resolve_at(AT_FDCWD, &userptr::copy_path_bytes_from_user(at)?, true, cred);
        match request.operation {
            Operation::New => Err(EINVAL as u64),
            Operation::Remount { mount_only } => {
                let id = mounted_at(&named(target)?.target)?;
                let data = if mount_only { Vec::new() } else { options(data)? };
                Ok(remount(id, mount_only, request.flags, &data)?)
            }
            Operation::Bind => {
                let from = named(source)?;
                let Target::Inode { mount, .. } = from.target else {
                    return Err(match from.target {
                        Target::Absent { .. } => ENOENT,
                        _ => EINVAL,
                    } as u64);
                };
                let (_, node) = names::target(&from)?;
                Ok(bind(mount.0, node, place(target, cred)?)?)
            }
            Operation::Move => {
                // Only the target is needed: the walk's pin goes with the rest.
                let from = named(source)?.target;
                let id = mounted_at(&from)?;
                Ok(move_mount(id, place(target, cred)?)?)
            }
        }
    }

    /// Whether any process has its working or root directory on mount `id`.
    fn is_working_dir_on(id: usize) -> bool {
        let guard = crate::process::manager();
        let Some(manager) = guard.as_ref() else { return false };
        let mut processes = manager.iter_processes();
        processes.any(|(_, process)| process.cwd.on_mount(id))
    }

    /// umount2(2) for a tmpfs or a bind. Leaves another target to its own path.
    pub fn detach(target: &Target, flags: u64) -> Option<Result<(), u64>> {
        let Target::Inode { mount, ino, .. } = target else { return None };
        // "EBUSY target could not be unmounted because it is busy": an open
        // file or directory holds the mount, and so does a working directory.
        if flags == 0 && registry::unmounts_alone(mount.0, *ino) && is_working_dir_on(mount.0) {
            return Some(Err(EBUSY as u64));
        }
        unmount(mount.0, *ino, flags != 0).map(|done| done.map_err(u64::from))
    }
}
