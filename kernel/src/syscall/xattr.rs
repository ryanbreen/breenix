//! setxattr(2), getxattr(2), listxattr(2), and removexattr(2).
use super::{
    at_path::AT_FDCWD, errno::*, handlers::regular_read, metadata, userptr, xattr_nr::*,
    SyscallResult,
};
use crate::fs::{
    namei::Target,
    permissions::Credentials,
    vfs::{self, capability, mount_table::MountPin, VNode, Xattr, XattrSet},
};
use crate::process::capability::FileCapabilities;
use crate::fs::notify::{self, rules::IN_ATTRIB};
use crate::ipc::{fd::FileDescriptor, FdKind};
use alloc::sync::Arc;

pub(super) fn dispatch(number: u64, args: [u64; 6]) -> SyscallResult {
    match perform(number, args) {
        Ok(n) => SyscallResult::Ok(n as u64),
        Err(e) => SyscallResult::Err(e),
    }
}

/// What the attributes belong to.
enum Object {
    /// A file, whether its mount is read-only, and what tells of a change of it when
    /// that is watched. The last is the use of the mount, for a pathname.
    File(Arc<VNode>, bool, Option<Named>, #[allow(dead_code)] Option<MountPin>),
    /// A socket, with the name of its protocol.
    Socket(&'static [u8]),
    /// What has none, and whether its mount is read-only.
    Bare(bool),
}

enum Named {
    Path(notify::Place),
    Open(FileDescriptor),
}

/// The one attribute that each socket has, on Linux and here.
const PROTOCOL: &[u8] = b"system.sockprotoname";

fn socket(kind: &FdKind) -> Option<Object> {
    let FdKind::Socket(socket) = kind else { return None };
    Some(Object::Socket(socket.protocol_name()))
}

fn target(nr: u64, arg: u64, cred: &Credentials) -> Result<Object, u64> {
    if matches!(nr, FSETXATTR | FGETXATTR | FLISTXATTR | FREMOVEXATTR) {
        let entry = metadata::io_entry(arg as i32)?;
        if let Some(object) = socket(&entry.kind) {
            return Ok(object);
        }
        let read_only = entry.may_change().is_err();
        let node = match (&entry.namespace_node, &entry.kind) {
            (Some(node), _) => node.clone(),
            (_, FdKind::RegularFile(file)) => file.open.node.clone(),
            (_, FdKind::Directory(dir)) => dir.lock().open.node.clone(),
            _ => return Ok(Object::Bare(read_only)),
        };
        return Ok(Object::File(node, read_only, notify::wanted(IN_ATTRIB).then_some(Named::Open(entry)), None));
    }
    let path = userptr::copy_path_bytes_from_user(arg)?;
    if path.is_empty() {
        return Err(ENOENT as u64);
    }
    let follow = !matches!(nr, LSETXATTR | LGETXATTR | LLISTXATTR | LREMOVEXATTR);
    let mut resolved = metadata::resolve_at(AT_FDCWD, &path, follow, cred)?;
    // proc_pid_fd(5): the link leads to the open object itself.
    if let (Target::Virtual, Some(object)) = (resolved.target, resolved.held.as_ref().and_then(|held| socket(&held.kind))) {
        return Ok(object);
    }
    if resolved.is_absent() {
        return Err(ENOENT as u64);
    }
    let read_only = resolved.may_change().is_err();
    match resolved.target {
        Target::User { .. } | Target::Virtual | Target::Absent { .. } => Ok(Object::Bare(read_only)),
        Target::Inode { .. } => {
            let (_, node) = vfs::names::target(&resolved)?;
            let place = if notify::wanted(IN_ATTRIB) { notify::place(&resolved) } else { None };
            Ok(Object::File(node, read_only, place.map(Named::Path), resolved.take_use()))
        }
    }
}

/// The value is the name with its zero, and a buffer of no bytes asks for its length.
fn socket_attribute(protocol: &[u8], op: Xattr<'_>) -> Result<usize, u64> {
    let (from, to) = match op {
        Xattr::Get { name: PROTOCOL, value } => (protocol, value),
        Xattr::List { names } => (PROTOCOL, names),
        _ => return Err(EOPNOTSUPP as u64),
    };
    let length = from.len() + 1;
    if !to.is_empty() {
        let to = to.get_mut(..length).ok_or(ERANGE as u64)?;
        to[..from.len()].copy_from_slice(from);
        to[from.len()] = 0;
    }
    Ok(length)
}

/// The value of an ACL as a caller in a user namespace of its own passes it (`set`) or
/// reads it, whose entries name users and groups by their IDs there: EINVAL for one that
/// has none, and the overflow ID in what it reads. None where the value stays as it is.
fn acl_there(name: &[u8], value: &[u8], cred: &Credentials, set: bool) -> Result<Option<alloc::vec::Vec<u8>>, u64> {
    use crate::fs::permissions::{Kgid, Kuid};
    let own = &cred.user_ns;
    if own.is_first() || !vfs::xattr::is_acl(name) {
        return Ok(None);
    }
    let Some(acl) = crate::fs::attrs::posix_acl::Acl::parse(value).map_err(|errno| errno as u64)? else { return Ok(None) };
    let acl = if set {
        acl.with_ids(
            |id| own.user(id).map(Kuid::number).ok_or(EINVAL),
            |id| own.group(id).map(Kgid::number).ok_or(EINVAL),
        )
    } else {
        acl.with_ids(|id| Ok(own.uid(Kuid::stored(id))), |id| Ok(own.gid(Kgid::stored(id))))
    };
    acl.and_then(|acl| acl.encode()).map(Some).map_err(|errno| errno as u64)
}

fn perform(nr: u64, a: [u64; 6]) -> Result<usize, u64> {
    let cred = Credentials::current(false)?;
    // Before the path is looked at, as on Linux.
    if matches!(nr, SETXATTR | LSETXATTR | FSETXATTR) && a[3] > vfs::xattr::SIZE_MAX as u64 {
        return Err(E2BIG as u64);
    }
    let object = target(nr, a[0], &cred)?;
    let apply = |op: Xattr<'_>| -> Result<usize, u64> {
        let changes = matches!(op, Xattr::Set { .. } | Xattr::Remove { .. });
        let node = match &object {
            Object::File(_, true, ..) | Object::Bare(true) if changes => return Err(EROFS as u64),
            Object::File(node, ..) => node,
            Object::Socket(protocol) => return socket_attribute(protocol, op),
            Object::Bare(_) => return Err(EOPNOTSUPP as u64),
        };
        if changes {
            // setxattr(2) and removexattr(2): EPERM on an immutable or append-only file.
            let flags = node.filesystem.getattr(node.ino)?.flags;
            crate::fs::attrs::inode_flags::may_change(flags).map_err(|error| error as u64)?;
        }
        let capabilities = match op {
            Xattr::Set { name, .. } | Xattr::Remove { name } if name == capability::NAME => Some(&node.size.capabilities),
            _ => None,
        };
        let changed = || capabilities.map(capability::Known::changes);
        changed();
        let result = node.filesystem.xattr_as(node.ino, op, Some(&cred));
        changed();
        let result = result?;
        if changes {
            match &object {
                Object::File(_, _, Some(Named::Path(place)), _) => place.tell(IN_ATTRIB),
                Object::File(_, _, Some(Named::Open(entry)), _) => notify::descriptor(entry, IN_ATTRIB),
                _ => {}
            }
        }
        Ok(result)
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
        if let Some(value) = acl_there(&name, &bytes, &cred, true)? {
            bytes = value;
        }
        let mut file = [0; FileCapabilities::LONGEST];
        if name == capability::NAME {
            let length = capability::stored(&bytes, &cred, &mut file)?;
            return apply(Xattr::Set { name: &name, value: &file[..length], mode });
        }
        return apply(Xattr::Set {
            name: &name,
            value: &bytes,
            mode,
        });
    }
    if !list && name == capability::NAME {
        let (mut raw, mut file) = ([0; FileCapabilities::LONGEST], [0; FileCapabilities::LONGEST]);
        let length = apply(Xattr::Get { name: &name, value: &mut raw })?;
        let length = capability::read_as(&raw[..length], &cred, &mut file)?;
        if size != 0 {
            if (size as usize) < length {
                return Err(ERANGE as u64);
            }
            userptr::write_user_bytes(ptr, file.as_ptr(), length)?;
        }
        return Ok(length);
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
        let there = acl_there(&name, out, &cred, false)?;
        let out = there.as_deref().unwrap_or(out);
        userptr::write_user_bytes(ptr, out.as_ptr(), out.len())?;
    }
    Ok(n)
}
