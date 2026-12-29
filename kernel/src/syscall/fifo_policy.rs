//! Mknod types and parent-directory policy, without namespace or PM locks.
use crate::fs::{
    attrs::{posix_acl::Acl, InodeAttrs, Kgid},
    permissions::Credentials,
};

pub(crate) fn node_type(mode: u32) -> Result<u16, u64> {
    match mode & 0o170000 {
        0 | 0o100000 => Ok(0o100000),
        0o010000 | 0o020000 | 0o060000 | 0o140000 => Ok((mode & 0o170000) as u16),
        0o040000 => Err(1),
        _ => Err(22),
    }
}

pub(crate) fn check_parent_access(
    parent: InodeAttrs,
    nlink: u64,
    cred: &Credentials,
    victim: Option<InodeAttrs>,
    acl: Option<&Acl>,
) -> Result<Kgid, u64> {
    if !parent.is_dir() {
        return Err(20);
    }
    if nlink == 0 {
        return Err(2);
    }
    if !cred.may_acl(parent, acl, 3) {
        return Err(13);
    }
    if let Some(victim) = victim {
        if parent.permissions() & 0o1000 != 0
            && cred.euid != parent.uid
            && !cred.owns(victim)
        {
            return Err(1); // Linux sticky-directory unlink: EPERM.
        }
    }
    Ok(if parent.permissions() & 0o2000 != 0 {
        parent.gid
    } else {
        cred.egid
    })
}
/// `check_parent_access` for an entry added to or, with `victim`, removed
/// from `parent`, then the directory's inode flags: an immutable directory
/// refuses adding and removing an entry, and an append-only one refuses removing one
/// (ioctl_iflags(2); unlink(2), rename(2) and mkdir(2), EPERM). `acl` is
/// the parent's access ACL when its attributes mark one (`vfs::acl::access`).
pub(crate) fn check_parent_edit(
    parent: &crate::fs::vfs::NodeAttrs,
    cred: &Credentials,
    victim: Option<InodeAttrs>,
    acl: Option<&Acl>,
) -> Result<Kgid, u64> {
    let gid = check_parent_access(parent.attrs, parent.nlink, cred, victim, acl)?;
    crate::fs::attrs::inode_flags::may_edit_entries(parent.flags, victim.is_some()).map_err(|e| e as u64)?;
    Ok(gid)
}
pub(crate) fn creation_mode(mode: u32, cred: &Credentials, gid: Kgid, inherit_setgid: bool) -> u16 {
    let mut bits = (mode & 0o7777 & !cred.umask) as u16;
    if !cred.keeps_set_group(InodeAttrs::of(mode, cred.euid, gid)) {
        bits &= !0o2000;
    }
    if inherit_setgid {
        bits |= 0o2000;
    }
    bits
}
/// The mode a new object in `parent` is created with, and the bits its
/// filesystem's `inherit_acls` is then given. acl(5), "OBJECT CREATION AND
/// DEFAULT ACLs": under a directory with a default ACL the umask is not
/// applied and the permission bits come from the requested mode and the
/// inherited ACL. The object is created owner-only (special bits and the
/// owner's bits), so it grants at most what the inherited ACL will grant
/// before `inherit_acls` stores that ACL; without a default ACL this is
/// `creation_mode`, with no bits to inherit.
pub(crate) fn creation_mode_in(
    parent: InodeAttrs,
    mode: u32,
    cred: &Credentials,
    gid: Kgid,
    inherit_setgid: bool,
) -> (u16, Option<u32>) {
    if !parent.has_default_acl() {
        return (creation_mode(mode, cred, gid, inherit_setgid), None);
    }
    let mut unmasked = cred.clone();
    unmasked.umask = 0;
    let bits = creation_mode(mode, &unmasked, gid, inherit_setgid);
    (bits & 0o7700, Some(bits.into()))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn owned(uid: u32) -> Option<InodeAttrs> {
        Some(InodeAttrs::new(0o100644, uid, 20))
    }
    fn g(id: u32) -> Kgid {
        Kgid::stored(id)
    }
    fn cred(uid: u32, gid: u32) -> Credentials {
        Credentials::user(uid, gid)
    }
    #[test]
    fn creation_requires_write_and_search_in_the_selected_class() {
        let mut parent = InodeAttrs::new(0o040777, 10, 20);
        for mode in [0o444, 0o666, 0o555, 0o711] {
            parent.mode = 0o040000 | mode;
            assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None, None), Err(13));
        }
        parent.mode = 0o040733;
        assert_eq!(check_parent_access(parent, 2, &cred(11, 20), None, None), Ok(g(20)));
        assert_eq!(check_parent_access(parent, 0, &Credentials::kernel(), None, None), Err(2));
    }
    #[test]
    fn sticky_unlink_allows_root_parent_owner_and_target_owner() {
        let parent = InodeAttrs::new(0o041777, 10, 20);
        assert_eq!(
            check_parent_access(parent, 2, &cred(11, 21), owned(12), None),
            Err(1)
        );
        for cred in [Credentials::kernel(), cred(10, 21), cred(12, 21)] {
            assert!(check_parent_access(parent, 2, &cred, owned(12), None).is_ok());
        }
        // The user ID alone is not CAP_FOWNER.
        assert_eq!(check_parent_access(parent, 2, &cred(0, 21), owned(12), None), Err(1));
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None, None), Ok(g(21)));
    }
    #[test]
    fn setgid_parent_supplies_its_group_for_fifo_creation() {
        let mut parent = InodeAttrs::new(0o040777, 10, 20);
        parent.mode = 0o042777;
        parent.gid = g(30000);
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None, None), Ok(g(30000)));
        parent.mode = 0o040777;
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None, None), Ok(g(21)));
    }
    #[test]
    fn flagged_parents_refuse_entry_edits_even_to_root() {
        use crate::fs::attrs::inode_flags::{APPEND, IMMUTABLE};
        let parent = |flags| crate::fs::vfs::NodeAttrs { attrs: InodeAttrs::new(0o040777, 10, 20), nlink: 2, flags };
        let root = Credentials::kernel();
        assert_eq!(check_parent_edit(&parent(0), &root, owned(12), None), Ok(g(0)));
        // ioctl_iflags(2): an immutable directory refuses adding and removing
        // an entry; an append-only one adds entries and refuses removing one.
        assert_eq!(check_parent_edit(&parent(IMMUTABLE), &root, None, None), Err(1));
        assert_eq!(check_parent_edit(&parent(APPEND), &root, None, None), Ok(g(0)));
        assert_eq!(check_parent_edit(&parent(APPEND), &root, owned(12), None), Err(1));
    }
    #[test]
    fn unprivileged_creation_clears_unowned_setgid_but_directories_inherit_it() {
        let cred = cred(11, 21);
        assert_eq!(creation_mode(0o2666, &cred, g(30000), false) & 0o2000, 0);
        assert_eq!(creation_mode(0o2666, &cred, g(21), false) & 0o2000, 0o2000);
        assert_eq!(creation_mode(0o777, &cred, g(30000), true) & 0o2000, 0o2000);
    }
    #[test]
    fn a_default_acl_replaces_the_umask_with_an_owner_only_interim_mode() {
        let mut cred = cred(11, 21);
        cred.umask = 0o077;
        let plain = InodeAttrs::new(0o040777, 10, 21);
        assert_eq!(creation_mode_in(plain, 0o666, &cred, g(21), false), (0o600, None));
        let inherits = plain.with_acl(crate::fs::attrs::posix_acl::DEFAULT);
        assert_eq!(creation_mode_in(inherits, 0o2775, &cred, g(21), true), (0o2700, Some(0o2775)));
    }
    #[test]
    fn mknod_types_match_linux_errors() {
        for mode in [0, 0o100000, 0o010000, 0o020000, 0o060000, 0o140000] {
            assert!(node_type(mode).is_ok());
        }
        assert_eq!(node_type(0o040000), Err(1));
        for mode in [0o030000, 0o050000, 0o070000, 0o120000, 0o170000] {
            assert_eq!(node_type(mode), Err(22));
        }
    }
}
