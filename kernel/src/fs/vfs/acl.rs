//! Access checks on filesystem inodes that may carry a POSIX ACL (acl(5)).
//!
//! `Credentials::may` decides on the attributes alone and refuses a caller
//! whose answer needs an ACL entry it was not given. A check on a
//! filesystem inode reads the entries here first. The read happens only for
//! a file whose attributes mark an access ACL and a caller who is neither
//! root nor the owner. A failed read refuses, as a missing ACL does.
//!
//! The mode holds the entries its permission bits stand for (ACL_USER_OBJ,
//! ACL_MASK and ACL_OTHER), so entries read under other attributes than the
//! check's would combine two ACLs the file had at different times. A read
//! comes with the attributes it was made under, and a check uses its
//! entries only when those match the attributes it decides on; otherwise it
//! has no ACL and refuses (or, under `with_acls`, reads again).
use super::{FileSystem, NodeAttrs, Remove, XattrSet};
use crate::fs::attrs::{posix_acl::Acl, InodeAttrs, Kuid};
use crate::fs::errno::Errno;
use crate::fs::permissions::Credentials;
use crate::syscall::errno::{EACCES, EEXIST, EINVAL, EOPNOTSUPP};
use core::cell::Cell;

/// Whether a check by `cred` of a file with `attrs` needs its access ACL.
pub fn needed(attrs: InodeAttrs, cred: &Credentials) -> bool {
    attrs.has_access_acl() && cred.needs_acl(attrs)
}

/// The access ACL of `ino` read under exactly `attrs`, if any.
fn read_under(fs: &dyn FileSystem, ino: u64, attrs: InodeAttrs) -> Option<Acl> {
    match fs.posix_acl(ino, false) {
        Ok(Some((read, acl))) if read == attrs => Some(acl),
        _ => None,
    }
}

/// The access ACL a check by `cred` of inode `ino` with `attrs` needs, if any.
pub fn access(fs: &dyn FileSystem, ino: u64, attrs: InodeAttrs, cred: &Credentials) -> Option<Acl> {
    if !needed(attrs, cred) {
        return None;
    }
    read_under(fs, ino, attrs)
}

/// `access` for the inode `node` names.
pub fn of_vnode(node: &super::VNode, attrs: InodeAttrs, cred: &Credentials) -> Option<Acl> {
    access(node.filesystem.as_ref(), node.ino, attrs, cred)
}

/// `Credentials::may` for inode `ino` of `fs`, with its access ACL.
pub fn may(cred: &Credentials, fs: &dyn FileSystem, ino: u64, attrs: InodeAttrs, wanted: u32) -> bool {
    cred.may_acl(attrs, access(fs, ino, attrs, cred).as_ref(), wanted)
}

/// The most inodes one operation checks: rename's two parents, the moved
/// directory and the directory it replaces or exchanges with.
const SLOTS: usize = 4;

/// ACLs for checks a filesystem makes in a policy callback under its own
/// lock, where reading an ACL would take that lock again. A check that
/// needs an ACL not yet read, or read under other attributes, records the
/// inode and refuses (EACCES); `with_acls` then reads it outside the lock
/// and runs the operation again.
pub struct Acls<'a> {
    fs: &'a dyn FileSystem,
    cred: &'a Credentials,
    read: [Option<(u64, Option<(InodeAttrs, Acl)>)>; SLOTS],
    missed: [Cell<Option<u64>>; SLOTS],
}

impl Acls<'_> {
    /// The access ACL a check by the caller of `node` needs, if any.
    pub fn of(&self, node: &NodeAttrs) -> Result<Option<&Acl>, Errno> {
        if !needed(node.attrs, self.cred) {
            return Ok(None);
        }
        let read = self.read.iter().flatten().find(|(ino, _)| *ino == node.ino);
        if let Some((_, Some((attrs, acl)))) = read {
            if *attrs == node.attrs {
                return Ok(Some(acl));
            }
        }
        if let Some(slot) = self.missed.iter().find(|slot| slot.get().is_none_or(|ino| ino == node.ino)) {
            slot.set(Some(node.ino));
        }
        Err(Errno(EACCES))
    }

    /// `Credentials::may` for `node`, with its access ACL.
    pub fn may(&self, node: &NodeAttrs, wanted: u32) -> Result<bool, Errno> {
        Ok(self.cred.may_acl(node.attrs, self.of(node)?, wanted))
    }
}

/// Runs `op`, whose callbacks check permissions through `Acls`, reading
/// the ACLs a run missed and running it again; the callbacks refuse before
/// the filesystem changes the tree, so a refused run leaves it as it was.
/// After five runs (an ACL changing under each), it refuses with EACCES,
/// as a check without its ACL does.
pub fn with_acls<T>(
    fs: &dyn FileSystem,
    cred: &Credentials,
    mut op: impl FnMut(&Acls<'_>) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let mut acls = Acls {
        fs,
        cred,
        read: [const { None }; SLOTS],
        missed: [const { Cell::new(None) }; SLOTS],
    };
    for _ in 0..5 {
        let result = op(&acls);
        let missed = acls.missed.each_ref().map(Cell::take);
        if missed.iter().all(Option::is_none) {
            return result;
        }
        for ino in missed.into_iter().flatten() {
            let read = acls.fs.posix_acl(ino, false).ok().flatten();
            let slot = acls.read.iter().position(|slot| slot.as_ref().is_none_or(|(at, _)| *at == ino));
            acls.read[slot.unwrap_or(SLOTS - 1)] = Some((ino, read));
        }
    }
    Err(Errno(EACCES))
}

/// What setxattr(2) or removexattr(2) of an ACL makes of a file: its mode, and the
/// list that is stored from then on.
pub struct Change<'a> {
    pub mode: u32,
    pub stored: Stored<'a>,
}

pub enum Stored<'a> {
    Keep,
    Store(&'a Acl),
    Delete,
}

/// The change of the access ACL, or of the `default` one, of a file with `attrs` to
/// `value`, which is parsed and can have no entries; None removes it. `cred` may change it
/// already, and `group_obj` reads the rights of ACL_GROUP_OBJ in the stored access ACL.
/// acl_set_file(3) and acl_delete_def_file(3) give the errors: EINVAL for a default ACL
/// on what is not a directory, and EOPNOTSUPP for a symbolic link. Removing one that is
/// not there changes nothing, as on Linux (a probe of Linux 6.12).
pub fn change<'a>(
    default: bool,
    value: Option<&'a Option<Acl>>,
    set: XattrSet,
    attrs: InodeAttrs,
    cred: Option<&Credentials>,
    group_obj: impl FnOnce() -> Result<u32, Errno>,
) -> Result<Change<'a>, Errno> {
    if attrs.mode & 0o170000 == 0o120000 {
        return Err(Errno(EOPNOTSUPP));
    }
    if default && !attrs.is_dir() {
        return Err(Errno(EINVAL));
    }
    let present = if default { attrs.has_default_acl() } else { attrs.has_access_acl() };
    match set {
        XattrSet::Create if value.is_some() && present => return Err(Errno(EEXIST)),
        XattrSet::Replace if value.is_some() && !present => return Err(Errno(super::xattr::ENODATA)),
        _ => {}
    }
    let removal = if present { Stored::Delete } else { Stored::Keep };
    let (mut mode, stored) = match (value, default) {
        // acl(5): an empty default ACL removes the default ACL.
        (Some(None) | None, true) => (attrs.mode, removal),
        (Some(Some(acl)), true) => (attrs.mode, Stored::Store(acl)),
        // An access ACL must have its three base entries.
        (Some(None), false) => return Err(Errno(EINVAL)),
        (Some(Some(acl)), false) => {
            (attrs.mode & !0o777 | acl.mode_bits() & 0o777, if acl.is_minimal() { removal } else { Stored::Store(acl) })
        }
        // Removing the access ACL leaves the base entries. The group keeps what it had,
        // ACL_GROUP_OBJ within the mask (now the group bits), as after Linux's
        // setfacl(1) -b. A user or group that a named entry refused more falls to the
        // base entries, as there: the owner removed that entry.
        (None, false) if present => (attrs.mode & (!0o070 | group_obj()? << 3), Stored::Delete),
        (None, false) => (attrs.mode, Stored::Keep),
    };
    // As chmod(2) does: a caller without CAP_FSETID and not in the file's group cannot
    // leave it set-group-ID.
    if mode != attrs.mode && cred.is_some_and(|cred| !cred.keeps_set_group(attrs)) {
        mode &= !0o2000;
    }
    Ok(Change { mode, stored })
}

/// What `inherit` made, which decides what a failure does with it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Created {
    /// A regular file, which another opener may already have written: it
    /// stays, owner-only.
    File,
    /// A directory: removed while still empty.
    Directory,
    /// A FIFO, socket or device node, which holds no data: removed.
    Node,
}

/// `FileSystem::inherit_acls` for `ino`, just created as `name` in `dir`
/// with `owner`. If it fails, the call fails, and a directory or a node
/// that holds no data is removed when `name` still names it in a directory
/// unchanged since (`Remove`). A regular file stays, as does a name that
/// changed since: either keeps the owner-only mode it was created with.
pub fn inherit(
    fs: &dyn FileSystem,
    dir: u64,
    name: &[u8],
    ino: u64,
    owner: Kuid,
    created: Created,
    bits: u32,
) -> Result<(), Errno> {
    let Err(error) = fs.inherit_acls(dir, ino, bits) else {
        return Ok(());
    };
    if created != Created::File {
        if let Ok(parent) = fs.getattr(dir) {
            // The undo's own failure leaves the object as created; the call
            // reports the first error.
            let remove = Remove { directory: created == Created::Directory, expected: ino, owner, parent: parent.attrs };
            let _ = fs.remove(dir, name, remove);
        }
    }
    Err(error)
}
