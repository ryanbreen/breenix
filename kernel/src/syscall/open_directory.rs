//! The directory-open branch of openat, after snapshotting the dirfd.
use alloc::{sync::Arc, vec::Vec};
#[cfg(not(test))]
use crate::fs::namei;
#[cfg(test)]
use crate::fs::native_namei as namei;
use crate::fs::{
    attrs::{InodeAttrs, MountFlags},
    errno::Errno,
    permissions::Credentials,
    vfs::{file::OpenFile, mount, path_cache, VNode},
};
#[cfg(not(test))]
use crate::ipc::fd::DirectoryFile;
use crate::sync::SpinLock;
#[cfg(test)]
use crate::DirectoryFile;
use crate::syscall::errno::{EACCES, ENOMEM};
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
#[cfg(target_arch = "x86_64")]
pub const O_NOFOLLOW: u32 = 0x20000;
#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: u32 = 0x8000;

pub(crate) fn follows_final(flags: u32) -> bool {
    flags & O_NOFOLLOW == 0 && flags & (O_CREAT | O_EXCL) != (O_CREAT | O_EXCL)
}

pub(crate) enum DirectoryOpen {
    FromDescriptor { node: Arc<VNode>, mount: Mount, flags: MountFlags },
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
        _mount_pin: mount_pin,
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
    if flags & (3 | O_TRUNC) == O_RDONLY {
        let held = start.as_ref().and_then(|start| namei::lookup_held_directory(name, start, cred));
        if let Some((node, mount, attrs, mount_flags)) = held {
            if path_cache::topology() == topology {
                check_open_access(attrs.attrs, flags, cred)?;
                return Ok(DirectoryOpen::FromDescriptor { node, mount, flags: mount_flags });
            }
        }
    }
    namei::resolve_directory_open_from(name, follows_final(flags), start, cred).map(DirectoryOpen::Walked)
}

pub(crate) fn mount_flags(directory_mount: Option<usize>, path: &[u8]) -> MountFlags {
    match directory_mount {
        Some(id) => mount::flags_on(id).unwrap_or_default(),
        None => mount::flags_at(path),
    }
}

/// The caller needs read/write access as requested, including write for truncation.
pub(super) fn check_open_access(attrs: InodeAttrs, flags: u32, cred: &Credentials) -> Result<(), u64> {
    // O_PATH requires search on the prefix (checked by namei). Search on
    // the held directory itself is checked at fchdir or relative lookup.
    if flags & O_PATH != 0 || cred.euid == 0 {
        return Ok(());
    }
    if flags & O_NOATIME != 0 && cred.euid != attrs.uid {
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
    if cred.may(attrs, wanted) {
        Ok(())
    } else {
        Err(EACCES as u64)
    }
}
