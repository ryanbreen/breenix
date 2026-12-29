//! Filesystem node creation through mknod/mknodat.
use super::{errno::*, SyscallResult};
use crate::fs::{
    attrs::InodeAttrs,
    namei::{FinalPart, Target},
    permissions::Credentials,
    vfs::{names, NewNode},
};
use crate::process::privilege::{allowed, Operation};

pub fn sys_mkfifo(pathname: u64, mode: u32) -> SyscallResult {
    sys_mkfifo_at(super::at_path::AT_FDCWD, pathname, mode)
}
pub(crate) fn sys_mkfifo_at(dirfd: i32, pathname: u64, mode: u32) -> SyscallResult {
    sys_mknodat(dirfd, pathname, 0o010000 | (mode & 0o7777), 0)
}
pub fn sys_mknod(pathname: u64, mode: u32, dev: u64) -> SyscallResult {
    sys_mknodat(super::at_path::AT_FDCWD, pathname, mode, dev)
}
pub(crate) fn sys_mknodat(dirfd: i32, pathname: u64, mode: u32, dev: u64) -> SyscallResult {
    if let Err(e) = super::fifo_policy::node_type(mode) {
        return SyscallResult::Err(e);
    }
    let raw = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(e) => return SyscallResult::Err(e),
    };
    mknodat_path(dirfd, &raw, mode, dev)
}
/// Whether `cred` may make a node of type `kind`. By mknod(2) a character or
/// block device takes privilege, and a regular file, FIFO, or socket none.
fn may_make(kind: u16, cred: &Credentials) -> Result<(), u64> {
    match kind {
        0o020000 | 0o060000 if !allowed(cred, Operation::DeviceNode) => Err(Operation::DeviceNode.errno()),
        _ => Ok(()),
    }
}

pub(crate) fn mknodat_path(dirfd: i32, raw: impl AsRef<[u8]>, mode: u32, dev: u64) -> SyscallResult {
    let raw = raw.as_ref();
    let kind = match super::fifo_policy::node_type(mode) {
        Ok(kind) => kind,
        Err(e) => return SyscallResult::Err(e),
    };
    let cred = match Credentials::current(false) {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let resolved = match super::metadata::resolve_create_at(dirfd, &raw, &cred) {
        Ok(r) => r,
        Err(e) => return SyscallResult::Err(e),
    };
    if matches!(resolved.target, Target::User { .. }) {
        return SyscallResult::Err(EPERM as u64);
    }
    if resolved.final_part != FinalPart::Name || matches!(resolved.target, Target::Inode { .. }) {
        return SyscallResult::Err(EEXIST as u64);
    }
    let Target::Absent { mount, .. } = resolved.target else {
        return SyscallResult::Err(EPERM as u64);
    };
    if resolved.trailing_slash {
        return SyscallResult::Err(ENOENT as u64);
    }
    if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) {
        return SyscallResult::Err(errno.into());
    }
    let (fs, parent, attrs) = match names::entry_dir(&resolved) {
        Ok(parent) => parent,
        Err(errno) => return SyscallResult::Err(errno.into()),
    };
    let acl = crate::fs::vfs::acl::access(&*fs, parent.ino, attrs.attrs, &cred);
    let gid = match super::fifo_policy::check_parent_edit(&attrs, &cred, None, acl.as_ref()) {
        Ok(gid) => gid,
        Err(e) => return SyscallResult::Err(e),
    };
    match fs.lookup(parent.ino, resolved.final_name()) {
        Ok(_) => return SyscallResult::Err(EEXIST as u64),
        Err(crate::fs::errno::Errno(ENOENT)) => {}
        Err(e) => return SyscallResult::Err(e.into()),
    }
    if let Err(errno) = may_make(kind, &cred) {
        return SyscallResult::Err(errno);
    }
    let (mode, inherit) = super::fifo_policy::creation_mode_in(attrs.attrs, mode, &cred, gid, false);
    let attrs = InodeAttrs::new(mode.into(), cred.euid, gid);
    // Keep the syscall's existing device-number truncation at its ABI boundary.
    let rdev = u64::from(dev as u32);
    let node = match kind {
        0o100000 => NewNode::Regular { attrs },
        0o010000 => NewNode::Fifo { attrs },
        0o020000 => NewNode::CharDevice { attrs, rdev },
        0o060000 => NewNode::BlockDevice { attrs, rdev },
        0o140000 => NewNode::Socket { attrs },
        _ => return SyscallResult::Err(EINVAL as u64),
    };
    let created = fs.create(parent.ino, resolved.final_name(), node).and_then(|ino| match inherit {
        Some(bits) => {
            use crate::fs::vfs::acl::{inherit, Created};
            let created = if kind == 0o100000 { Created::File } else { Created::Node };
            inherit(&*fs, parent.ino, resolved.final_name(), ino, cred.euid, created, bits).map(|()| ino)
        }
        None => Ok(ino),
    });
    let created = created.and_then(|ino| {
        super::fs::settle_names(&parent, (kind == 0o100000).then_some((ino, false)))
    });
    match created {
        Ok(()) => {
            super::fs::tell_created(&resolved, false);
            SyscallResult::Ok(0)
        }
        Err(error) => SyscallResult::Err(error.into()),
    }
}
