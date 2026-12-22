//! setxattr(2), getxattr(2), listxattr(2), and removexattr(2).
use super::{
    at_path::AT_FDCWD, errno::*, handlers::regular_read, metadata, userptr, xattr_nr::*,
    SyscallResult,
};
use crate::fs::{
    namei::Target,
    permissions::Credentials,
    vfs::{self, VNode, Xattr, XattrSet},
};
use crate::ipc::FdKind;
use alloc::sync::Arc;

pub(super) fn dispatch(number: u64, args: [u64; 6]) -> SyscallResult {
    match perform(number, args) {
        Ok(n) => SyscallResult::Ok(n as u64),
        Err(e) => SyscallResult::Err(e),
    }
}

fn target(nr: u64, arg: u64, cred: &Credentials) -> Result<(Arc<VNode>, bool), u64> {
    if matches!(nr, FSETXATTR | FGETXATTR | FLISTXATTR | FREMOVEXATTR) {
        let entry = metadata::io_entry(arg as i32)?;
        let node = match (&entry.namespace_node, &entry.kind) {
            (Some(node), _) => node.clone(),
            (_, FdKind::RegularFile(file)) => file.open.node.clone(),
            (_, FdKind::Directory(dir)) => dir.lock().open.node.clone(),
            _ => return Err(EOPNOTSUPP as u64),
        };
        return Ok((node, entry.mount_flags().read_only));
    }
    let path = userptr::copy_path_bytes_from_user(arg)?;
    if path.is_empty() {
        return Err(ENOENT as u64);
    }
    let follow = !matches!(nr, LSETXATTR | LGETXATTR | LLISTXATTR | LREMOVEXATTR);
    let resolved = metadata::resolve_at(AT_FDCWD, &path, follow, cred)?;
    match resolved.target {
        Target::Absent { .. } | Target::User { node: 0, .. } => Err(ENOENT as u64),
        Target::User { .. } | Target::Virtual => Err(EOPNOTSUPP as u64),
        Target::Inode { .. } => {
            let (_, node) = vfs::names::target(&resolved)?;
            let flags = resolved.mount_flags().ok_or(ENOENT as u64)?;
            Ok((node, flags.read_only))
        }
    }
}

fn perform(nr: u64, a: [u64; 6]) -> Result<usize, u64> {
    let cred = Credentials::current(false)?;
    let (node, read_only) = target(nr, a[0], &cred)?;
    let apply = |op: Xattr<'_>| -> Result<usize, u64> {
        if matches!(op, Xattr::Set { .. } | Xattr::Remove { .. }) {
            if read_only {
                return Err(EROFS as u64);
            }
            // setxattr(2) and removexattr(2): EPERM on an immutable or append-only file.
            let flags = node.filesystem.getattr(node.ino)?.flags;
            crate::fs::attrs::inode_flags::may_change(flags).map_err(|error| error as u64)?;
        }
        Ok(node.filesystem.xattr_as(node.ino, op, Some(&cred))?)
    };
    let list = matches!(nr, LISTXATTR | LLISTXATTR | FLISTXATTR);
    let name = if list {
        alloc::vec::Vec::new()
    } else {
        userptr::copy_xattr_name(a[1])?
    };
    if matches!(nr, REMOVEXATTR | LREMOVEXATTR | FREMOVEXATTR) {
        return apply(Xattr::Remove { name: &name });
    }
    let (ptr, size) = if list { (a[1], a[2]) } else { (a[2], a[3]) };
    if size > vfs::xattr::SIZE_MAX as u64 {
        return Err(E2BIG as u64);
    }
    let mut bytes = regular_read::zeroed(size as usize).map_err(|_| ENOMEM as u64)?;
    if matches!(nr, SETXATTR | LSETXATTR | FSETXATTR) {
        // setxattr(2), Rust libc Linux XATTR_CREATE and XATTR_REPLACE.
        let mode = match a[4] as u32 {
            0 => XattrSet::Upsert,
            1 => XattrSet::Create,
            2 => XattrSet::Replace,
            _ => return Err(EINVAL as u64),
        };
        userptr::read_user_bytes(bytes.as_mut_ptr(), ptr, bytes.len())?;
        return apply(Xattr::Set {
            name: &name,
            value: &bytes,
            mode,
        });
    }
    let n = if list {
        apply(Xattr::List { names: &mut bytes })?
    } else if matches!(nr, GETXATTR | LGETXATTR | FGETXATTR) {
        apply(Xattr::Get {
            name: &name,
            value: &mut bytes,
        })?
    } else {
        return Err(ENOSYS as u64);
    };
    if size != 0 {
        let out = bytes.get(..n).ok_or(ERANGE as u64)?;
        userptr::write_user_bytes(ptr, out.as_ptr(), out.len())?;
    }
    Ok(n)
}
