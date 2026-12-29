//! Credential policy for mode, ownership and timestamp changes.
use super::{SetAttr, Timestamp};
use crate::fs::{attrs::{InodeAttrs, Kgid, Kuid}, errno::Errno, permissions::Credentials};
use crate::process::capability as cap;
use crate::syscall::errno::{EACCES, EOPNOTSUPP, EPERM};

#[derive(Clone, Copy)]
pub enum AttributeChange {
    Mode(u32),
    /// None leaves the one that the file has.
    Owner(Option<Kuid>, Option<Kgid>),
}

/// The owner, group, and permission bits of an object that no filesystem keeps: a
/// pipe, a terminal, or a piece of shared memory.
pub type Metadata = (Kuid, Kgid, u32);

/// `attribute_change` of such an object, a file of type `kind`.
pub fn change_metadata(
    metadata: &mut Metadata, kind: u32, change: AttributeChange, cred: &Credentials,
) -> Result<(), Errno> {
    let (uid, gid, mode) = *metadata;
    let set = attribute_change(InodeAttrs::of(kind | mode, uid, gid), change, cred)?;
    *metadata = (set.uid.unwrap_or(uid), set.gid.unwrap_or(gid), set.mode.map_or(mode, u32::from));
    Ok(())
}

/// Decide a metadata change without accessing storage. The backend compares
/// the permission snapshot under mutation exclusion before applying it.
pub fn attribute_change(
    attrs: InodeAttrs,
    change: AttributeChange,
    cred: &Credentials,
) -> Result<SetAttr, Errno> {
    let may = match change {
        // As Linux has it, a change that names no ID asks for no more than a new mode does.
        AttributeChange::Mode(_) | AttributeChange::Owner(None, None) if cred.owns(attrs) => true,
        AttributeChange::Mode(_) => false,
        AttributeChange::Owner(..) => cred.euid == attrs.uid || cred.has_over(cap::CHOWN, attrs),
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
            if !cred.keeps_set_group(attrs) {
                bits &= !0o2000;
            }
            request.mode = Some(bits);
        }
        AttributeChange::Owner(uid, gid) => {
            if !cred.has_over(cap::CHOWN, attrs)
                && (uid.is_some_and(|uid| uid != attrs.uid)
                    || gid.is_some_and(|gid| gid != attrs.gid && !cred.in_group(gid)))
            {
                return Err(Errno(EPERM));
            }
            (request.uid, request.gid) = (uid, gid);
            // Regular files lose execution privileges even for root.
            // Directories retain SGID for group inheritance.
            if !attrs.is_dir() && (attrs.is_regular() || !cred.has_over(cap::CHOWN, attrs)) {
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
    if !cred.owns(attrs) {
        match access {
            TimesAccess::Owner => return Err(Errno(EPERM)),
            TimesAccess::OwnerOrWrite if !cred.may_acl(attrs, acl, 2) => return Err(Errno(EACCES)),
            TimesAccess::OwnerOrWrite => {}
        }
    }
    Ok(SetAttr { expected: Some(attrs), atime, mtime, ..SetAttr::default() })
}
