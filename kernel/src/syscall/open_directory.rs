//! The directory-open branch of openat, after snapshotting the dirfd.
use alloc::{sync::Arc, vec::Vec};
#[cfg(not(test))]
use crate::fs::namei;
#[cfg(test)]
use crate::fs::native_namei as namei;
use crate::fs::{
    attrs::InodeAttrs,
    errno::Errno,
    permissions::Credentials,
    vfs::{file::OpenFile, mount, path_cache, NodeKind, VNode},
};
#[cfg(not(test))]
use crate::ipc::fd::DirectoryFile;
use crate::sync::SpinLock;
#[cfg(test)]
use crate::DirectoryFile;
use crate::syscall::errno::{EACCES, EISDIR, ELOOP, ENOMEM, ENOTDIR};
use namei::{Mount, Resolved, WorkingDir};

#[cfg(not(test))]
pub use crate::ipc::fd_flags::O_PATH;
#[cfg(test)]
pub const O_PATH: u32 = 0x200000;
/// open(2), Rust libc Linux O_NOATIME on both architectures.
pub const O_NOATIME: u32 = 0x40000;
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0x40;
pub const O_EXCL: u32 = 0x80;
pub const O_TRUNC: u32 = 0x200;
/// Must be a directory (open(2)); each architecture's number is its own.
#[cfg(target_arch = "x86_64")]
pub const O_DIRECTORY: u32 = 0x10000;
#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: u32 = 0x4000;
#[cfg(target_arch = "x86_64")]
pub const O_NOFOLLOW: u32 = 0x20000;
#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: u32 = 0x8000;

/// Refuse an open whose flags do not fit the kind of the file it names
/// (open(2)). A symbolic link comes here only when O_NOFOLLOW kept it from
/// being followed, and it is not a directory: with O_DIRECTORY it is ENOTDIR
/// (#4238), and without it ELOOP.
pub(crate) fn check_kind(kind: NodeKind, flags: u32) -> Result<(), u64> {
    match kind {
        NodeKind::Directory if flags & 3 != O_RDONLY => Err(EISDIR as u64),
        NodeKind::Directory => Ok(()),
        _ if flags & O_DIRECTORY != 0 => Err(ENOTDIR as u64),
        NodeKind::Symlink => Err(ELOOP as u64),
        _ => Ok(()),
    }
}

pub(crate) fn follows_final(flags: u32) -> bool {
    flags & O_NOFOLLOW == 0 && flags & (O_CREAT | O_EXCL) != (O_CREAT | O_EXCL)
}

pub(crate) enum DirectoryOpen {
    FromDescriptor { node: Arc<VNode>, mount: Mount },
    Walked(Resolved<Vec<u8>>),
}

pub(crate) fn prepare(
    mut open: OpenFile,
    namespace_mount: usize,
) -> Result<Arc<SpinLock<DirectoryFile>>, Errno> {
    let mount_pin = mount::pin(namespace_mount)?;
    open.node = open.fs.hold_directory(open.node)?;
    Arc::try_new(SpinLock::new(DirectoryFile {
        inode_num: open.node.ino,
        open,
        namespace_mount,
        position: 0,
        ended: None,
        mount_pin,
    }))
    .map_err(|_| Errno(ENOMEM))
}

pub(crate) fn resolve(
    name: &[u8],
    flags: u32,
    start: Option<WorkingDir>,
    cred: &Credentials,
    topology: u64,
) -> Result<DirectoryOpen, u64> {
    if flags & (3 | O_TRUNC) == O_RDONLY && cred.resolve == 0 {
        let held = start.as_ref().and_then(|start| namei::lookup_held_directory(name, start, cred));
        if let Some((node, mount, attrs)) = held {
            if path_cache::topology() == topology {
                check_node_open_access(&*node.filesystem, node.ino, attrs.attrs, flags, cred)?;
                return Ok(DirectoryOpen::FromDescriptor { node, mount });
            }
        }
    }
    namei::resolve_directory_open_from(name, follows_final(flags), start, cred).map(DirectoryOpen::Walked)
}

/// The caller needs read/write access as requested, including write for
/// truncation. A file with an access ACL refuses everyone but root and its
/// owner here; `check_node_open_access` reads the ACL first.
pub(super) fn check_open_access(attrs: InodeAttrs, flags: u32, cred: &Credentials) -> Result<(), u64> {
    check_open_access_acl(attrs, None, flags, cred)
}

/// `check_open_access` for inode `ino` of `fs`, with its access ACL (acl(5)).
pub(super) fn check_node_open_access(
    fs: &dyn crate::fs::vfs::FileSystem,
    ino: u64,
    attrs: InodeAttrs,
    flags: u32,
    cred: &Credentials,
) -> Result<(), u64> {
    let acl = crate::fs::vfs::acl::access(fs, ino, attrs, cred);
    check_open_access_acl(attrs, acl.as_ref(), flags, cred)
}

/// `check_open_access` with the file's access ACL, when it has one.
pub(super) fn check_open_access_acl(
    attrs: InodeAttrs,
    acl: Option<&crate::fs::attrs::posix_acl::Acl>,
    flags: u32,
    cred: &Credentials,
) -> Result<(), u64> {
    // O_PATH requires search on the prefix (checked by namei). Search on
    // the held directory itself is checked at fchdir or relative lookup.
    if flags & O_PATH != 0 {
        return Ok(());
    }
    if flags & O_NOATIME != 0 && !cred.owns(attrs.uid) {
        return Err(crate::syscall::errno::EPERM as u64);
    }
    let mut wanted = match flags & 3 {
        O_RDONLY => 0o4,
        O_WRONLY => 0o2,
        _ => 0o6,
    };
    if flags & O_TRUNC != 0 {
        wanted |= 0o2;
    }
    if cred.may_acl(attrs, acl, wanted) {
        Ok(())
    } else {
        Err(EACCES as u64)
    }
}
