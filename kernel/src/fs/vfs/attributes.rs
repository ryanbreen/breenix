//! Credential policy for mode, ownership and timestamp changes.
use super::{SetAttr, Timestamp};
use crate::fs::{attrs::InodeAttrs, errno::Errno, permissions::Credentials};
use crate::process::capability as cap;
use crate::syscall::errno::{EACCES, EOPNOTSUPP, EPERM};

#[derive(Clone, Copy)]
pub enum AttributeChange {
    Mode(u32),
    Owner(u32, u32),
}

/// Decide a metadata change without accessing storage. The backend compares
/// the permission snapshot under mutation exclusion before applying it.
pub fn attribute_change(
    attrs: InodeAttrs,
    change: AttributeChange,
    cred: &Credentials,
) -> Result<SetAttr, Errno> {
    let may = match change {
        AttributeChange::Mode(_) => cred.owns(attrs.uid),
        AttributeChange::Owner(..) => cred.euid == attrs.uid || cred.has(cap::CHOWN),
    };
    if !may {
        return Err(Errno(EPERM));
    }
    let mut request = SetAttr { expected: Some(attrs), ..SetAttr::default() };
    match change {
        // fchmodat(2): a symbolic link has no mode of its own to change.
        AttributeChange::Mode(_) if attrs.is_symlink() => return Err(Errno(EOPNOTSUPP)),
        AttributeChange::Mode(mode) => {
            let mut bits = (mode & 0o7777) as u16;
            if !cred.has(cap::FSETID) && !cred.in_group(attrs.gid) {
                bits &= !0o2000;
            }
            request.mode = Some(bits);
        }
        AttributeChange::Owner(uid, gid) => {
            if !cred.has(cap::CHOWN)
                && ((uid != u32::MAX && uid != attrs.uid)
                    || (gid != u32::MAX && gid != attrs.gid && !cred.in_group(gid)))
            {
                return Err(Errno(EPERM));
            }
            request.uid = (uid != u32::MAX).then_some(uid);
            request.gid = (gid != u32::MAX).then_some(gid);
            // Regular files lose execution privileges even for root.
            // Directories retain SGID for group inheritance.
            if !attrs.is_dir() && (attrs.is_regular() || !cred.has(cap::CHOWN)) {
                request.mode = Some((attrs.permissions() & !0o6000) as u16);
            }
        }
    }
    Ok(request)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TimesAccess {
    OwnerOrWrite,
    Owner,
}

pub fn timestamp_change(
    attrs: InodeAttrs,
    atime: Option<Timestamp>,
    mtime: Option<Timestamp>,
    cred: &Credentials,
    access: TimesAccess,
) -> Result<SetAttr, Errno> {
    timestamp_change_acl(attrs, None, atime, mtime, cred, access)
}

/// `timestamp_change` with the file's access ACL (acl(5)), when it has one.
pub fn timestamp_change_acl(
    attrs: InodeAttrs,
    acl: Option<&crate::fs::attrs::posix_acl::Acl>,
    atime: Option<Timestamp>,
    mtime: Option<Timestamp>,
    cred: &Credentials,
    access: TimesAccess,
) -> Result<SetAttr, Errno> {
    if !cred.owns(attrs.uid) {
        match access {
            TimesAccess::Owner => return Err(Errno(EPERM)),
            TimesAccess::OwnerOrWrite if !cred.may_acl(attrs, acl, 2) => return Err(Errno(EACCES)),
            TimesAccess::OwnerOrWrite => {}
        }
    }
    Ok(SetAttr { expected: Some(attrs), atime, mtime, ..SetAttr::default() })
}
