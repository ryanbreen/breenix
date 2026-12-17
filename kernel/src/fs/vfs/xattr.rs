//! xattr(7) namespace policy. Backends check the inode in the same
//! view used to read or edit the attribute, including after admission waits.
use super::Xattr;
use crate::fs::{attrs::InodeAttrs, errno::Errno, permissions::Credentials};
use crate::syscall::errno::{E2BIG, EACCES, EINVAL, EOPNOTSUPP, EPERM};

// xattr(7) VFS limits, excluding the terminating NUL of an individual name.
pub const NAME_MAX: usize = 255;
pub const SIZE_MAX: usize = 64 * 1024;
// Rust libc Linux ENODATA, getxattr(2), and removexattr(2).
pub const ENODATA: i32 = 61;

pub fn visible(name: &[u8], cred: Option<&Credentials>) -> bool {
    let Some(cred) = cred else {
        return true;
    };
    name.starts_with(b"user.")
        || name.starts_with(b"security.")
        || (name.starts_with(b"trusted.") && cred.privileged())
}

pub fn check(op: &Xattr<'_>, attrs: InodeAttrs, cred: Option<&Credentials>) -> Result<(), Errno> {
    let Some(cred) = cred else {
        return Ok(());
    };
    let (name, write) = match *op {
        Xattr::List { .. } => return Ok(()),
        Xattr::Get { name, .. } => (name, false),
        Xattr::Set { value, .. } if value.len() > SIZE_MAX => return Err(Errno(E2BIG)),
        Xattr::Set { name, .. } | Xattr::Remove { name } => (name, true),
    };
    if name.len() > NAME_MAX {
        return Err(Errno(E2BIG));
    }
    if name.is_empty() || name.contains(&0) {
        return Err(Errno(EINVAL));
    }
    let Some(dot) = name.iter().position(|&b| b == b'.') else {
        return Err(Errno(EOPNOTSUPP));
    };
    if dot + 1 == name.len() {
        return Err(Errno(EINVAL));
    }
    match &name[..dot] {
        b"user" => {
            if !attrs.is_regular() && !attrs.is_dir() {
                return Err(Errno(if write { EPERM } else { ENODATA }));
            }
            if write
                && attrs.is_dir()
                && attrs.mode & 0o1000 != 0
                && !cred.privileged()
                && cred.euid != attrs.uid
            {
                return Err(Errno(EPERM));
            }
            if !cred.may(attrs, if write { 2 } else { 4 }) {
                return Err(Errno(EACCES));
            }
        }
        b"trusted" if !cred.privileged() => return Err(Errno(if write { EPERM } else { ENODATA })),
        b"security" if write && !cred.privileged() => return Err(Errno(EPERM)),
        b"trusted" | b"security" => {}
        _ => return Err(Errno(EOPNOTSUPP)),
    }
    Ok(())
}
