//! Access checks on filesystem inodes that may carry a POSIX ACL (acl(5)).
//!
//! `Credentials::may` decides on the attributes alone and refuses a caller
//! whose answer needs an ACL entry it was not given. A check on a
//! filesystem inode reads the entries here first. The read happens only for
//! a file whose attributes mark an access ACL and a caller who is neither
//! root nor the owner. A failed read refuses, as a missing ACL does.
use super::{FileSystem, NodeAttrs};
use crate::fs::attrs::{posix_acl::Acl, InodeAttrs};
use crate::fs::errno::Errno;
use crate::fs::permissions::Credentials;
use crate::syscall::errno::EACCES;
use core::cell::Cell;

/// Whether a check by `cred` of a file with `attrs` needs its access ACL.
pub fn needed(attrs: InodeAttrs, cred: &Credentials) -> bool {
    attrs.has_access_acl() && !cred.privileged() && cred.euid != attrs.uid
}

/// The access ACL a check by `cred` of inode `ino` with `attrs` needs, if any.
pub fn access(fs: &dyn FileSystem, ino: u64, attrs: InodeAttrs, cred: &Credentials) -> Option<Acl> {
    if !needed(attrs, cred) {
        return None;
    }
    fs.posix_acl(ino, false).ok().flatten()
}

/// `access` for the inode `node` names.
pub fn of_vnode(node: &super::VNode, attrs: InodeAttrs, cred: &Credentials) -> Option<Acl> {
    access(node.filesystem.as_ref(), node.ino, attrs, cred)
}

/// `Credentials::may` for inode `ino` of `fs`, with its access ACL.
pub fn may(cred: &Credentials, fs: &dyn FileSystem, ino: u64, attrs: InodeAttrs, wanted: u32) -> bool {
    cred.may_acl(attrs, access(fs, ino, attrs, cred).as_ref(), wanted)
}

/// ACLs for checks a filesystem makes in a policy callback under its own
/// lock, where reading an ACL would take that lock again. A check that
/// needs an ACL not yet read records the inode and refuses (EACCES);
/// `with_acls` then reads it outside the lock and runs the operation again.
pub struct Acls<'a> {
    fs: &'a dyn FileSystem,
    cred: &'a Credentials,
    read: [Option<(u64, Option<Acl>)>; 2],
    missed: [Cell<Option<u64>>; 2],
}

impl Acls<'_> {
    /// The access ACL a check by the caller of `node` needs, if any.
    pub fn of(&self, node: &NodeAttrs) -> Result<Option<&Acl>, Errno> {
        if !needed(node.attrs, self.cred) {
            return Ok(None);
        }
        if let Some((_, acl)) = self.read.iter().flatten().find(|(ino, _)| *ino == node.ino) {
            return Ok(acl.as_ref());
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
/// the ACL a check missed and running it again; the callbacks refuse before
/// the filesystem changes the tree, so a refused run leaves it as it was.
/// A run that misses again after both reads refuses with EACCES, as a check
/// without its ACL does.
pub fn with_acls<T>(
    fs: &dyn FileSystem,
    cred: &Credentials,
    mut op: impl FnMut(&Acls<'_>) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let mut acls = Acls { fs, cred, read: [None, None], missed: [Cell::new(None), Cell::new(None)] };
    for _ in 0..3 {
        let result = op(&acls);
        let missed = [acls.missed[0].take(), acls.missed[1].take()];
        if missed == [None, None] {
            return result;
        }
        for ino in missed.into_iter().flatten() {
            let acl = acls.fs.posix_acl(ino, false).ok().flatten();
            let slot = acls.read.iter().position(Option::is_none).unwrap_or(1);
            acls.read[slot] = Some((ino, acl));
        }
    }
    Err(Errno(EACCES))
}
