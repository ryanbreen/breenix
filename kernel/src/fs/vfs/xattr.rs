//! xattr(7) namespace policy. Backends check the inode in the same
//! view used to read or edit the attribute, including after admission waits.
use super::Xattr;
use crate::fs::{attrs::{posix_acl, InodeAttrs}, errno::Errno, permissions::Credentials};
use crate::process::{capability::{SETFCAP, SYS_ADMIN}, user_ns::Over};
use crate::syscall::errno::{E2BIG, EACCES, EINVAL, EOPNOTSUPP, EPERM, ERANGE};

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
        || is_acl(name)
        || (name.starts_with(b"trusted.") && cred.has(SYS_ADMIN, Over::First))
}

/// Give `bytes`, a value or the names, to who asked for them. An empty buffer
/// asks how many they are.
pub fn copy(op: Xattr<'_>, bytes: &[u8]) -> Result<usize, Errno> {
    if bytes.len() > SIZE_MAX { return Err(Errno(E2BIG)); }
    let out = match op {
        Xattr::Get { value, .. } => value,
        Xattr::List { names } => names,
        _ => return Err(Errno(EINVAL)),
    };
    if !out.is_empty() {
        out.get_mut(..bytes.len()).ok_or(Errno(ERANGE))?.copy_from_slice(bytes);
    }
    Ok(bytes.len())
}

/// The two `system` attributes Breenix implements: a file's POSIX ACLs
/// (acl(5)). Other `system.` names are EOPNOTSUPP.
pub fn is_acl(name: &[u8]) -> bool {
    name == posix_acl::ACCESS_NAME || name == posix_acl::DEFAULT_NAME
}

/// `acl` is the file's access ACL when `attrs` marks one (`Credentials::may_acl`).
pub fn check(
    op: &Xattr<'_>,
    attrs: InodeAttrs,
    acl: Option<&posix_acl::Acl>,
    cred: Option<&Credentials>,
) -> Result<(), Errno> {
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
        return Err(Errno(ERANGE));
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
                && !cred.owns(attrs)
            {
                return Err(Errno(EPERM));
            }
            if !cred.may_acl(attrs, acl, if write { 2 } else { 4 }) {
                return Err(Errno(EACCES));
            }
        }
        // acl_set_file(3) and acl_delete_def_file(3): the owner or a
        // privileged caller changes an ACL; anyone may read one, as stat(2).
        b"system" if is_acl(name) => {
            if write && !cred.owns(attrs) {
                return Err(Errno(EPERM));
            }
        }
        b"trusted" if !cred.has(SYS_ADMIN, Over::First) => return Err(Errno(if write { EPERM } else { ENODATA })),
        // capabilities(7), CAP_SETFCAP.
        b"security" if name == super::capability::NAME => {
            if write && !cred.has_over(SETFCAP, attrs) {
                return Err(Errno(EPERM));
            }
        }
        b"security" if write && !cred.has(SYS_ADMIN, Over::First) => return Err(Errno(EPERM)),
        b"trusted" | b"security" => {}
        _ => return Err(Errno(EOPNOTSUPP)),
    }
    Ok(())
}
