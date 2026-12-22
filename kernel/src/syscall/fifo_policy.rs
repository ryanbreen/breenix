//! Mknod types and parent-directory policy, without namespace or PM locks.
use crate::fs::{attrs::InodeAttrs, permissions::Credentials};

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
    owner: Option<u32>,
) -> Result<u32, u64> {
    if !parent.is_dir() {
        return Err(20);
    }
    if nlink == 0 {
        return Err(2);
    }
    if !cred.may(parent, 3) {
        return Err(13);
    }
    if let Some(owner) = owner {
        if parent.permissions() & 0o1000 != 0
            && cred.euid != 0
            && cred.euid != parent.uid
            && cred.euid != owner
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
/// `check_parent_access` for an entry added to or, with `owner`, removed
/// from `parent`, then the directory's inode flags: an immutable directory
/// refuses adding and removing an entry, and an append-only one refuses removing one
/// (ioctl_iflags(2); unlink(2), rename(2) and mkdir(2), EPERM).
pub(crate) fn check_parent_edit(
    parent: &crate::fs::vfs::NodeAttrs,
    cred: &Credentials,
    owner: Option<u32>,
) -> Result<u32, u64> {
    let gid = check_parent_access(parent.attrs, parent.nlink, cred, owner)?;
    crate::fs::attrs::inode_flags::may_edit_entries(parent.flags, owner.is_some()).map_err(|e| e as u64)?;
    Ok(gid)
}
pub(crate) fn creation_mode(mode: u32, cred: &Credentials, gid: u32, inherit_setgid: bool) -> u16 {
    let mut bits = (mode & 0o7777 & !cred.umask) as u16;
    if cred.euid != 0 && !cred.in_group(gid) {
        bits &= !0o2000;
    }
    if inherit_setgid {
        bits |= 0o2000;
    }
    bits
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cred(uid: u32, gid: u32) -> Credentials {
        let mut cred = Credentials::kernel();
        cred.euid = uid;
        cred.egid = gid;
        cred
    }
    #[test]
    fn creation_requires_write_and_search_in_the_selected_class() {
        let mut parent = InodeAttrs::new(0o040777, 10, 20);
        for mode in [0o444, 0o666, 0o555, 0o711] {
            parent.mode = 0o040000 | mode;
            assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None), Err(13));
        }
        parent.mode = 0o040733;
        assert_eq!(check_parent_access(parent, 2, &cred(11, 20), None), Ok(20));
        assert_eq!(check_parent_access(parent, 0, &cred(0, 0), None), Err(2));
    }
    #[test]
    fn sticky_unlink_allows_root_parent_owner_and_target_owner() {
        let parent = InodeAttrs::new(0o041777, 10, 20);
        assert_eq!(
            check_parent_access(parent, 2, &cred(11, 21), Some(12)),
            Err(1)
        );
        for uid in [0, 10, 12] {
            assert!(check_parent_access(parent, 2, &cred(uid, 21), Some(12)).is_ok());
        }
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None), Ok(21));
    }
    #[test]
    fn setgid_parent_supplies_its_group_for_fifo_creation() {
        let mut parent = InodeAttrs::new(0o040777, 10, 20);
        parent.mode = 0o042777;
        parent.gid = 30000;
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None), Ok(30000));
        parent.mode = 0o040777;
        assert_eq!(check_parent_access(parent, 2, &cred(11, 21), None), Ok(21));
    }
    #[test]
    fn flagged_parents_refuse_entry_edits_even_to_root() {
        use crate::fs::attrs::inode_flags::{APPEND, IMMUTABLE};
        let parent = |flags| crate::fs::vfs::NodeAttrs { attrs: InodeAttrs::new(0o040777, 10, 20), nlink: 2, flags };
        let root = cred(0, 0);
        assert_eq!(check_parent_edit(&parent(0), &root, Some(12)), Ok(0));
        // ioctl_iflags(2): an immutable directory refuses adding and removing
        // an entry; an append-only one adds entries and refuses removing one.
        assert_eq!(check_parent_edit(&parent(IMMUTABLE), &root, None), Err(1));
        assert_eq!(check_parent_edit(&parent(APPEND), &root, None), Ok(0));
        assert_eq!(check_parent_edit(&parent(APPEND), &root, Some(12)), Err(1));
    }
    #[test]
    fn unprivileged_creation_clears_unowned_setgid_but_directories_inherit_it() {
        let cred = cred(11, 21);
        assert_eq!(creation_mode(0o2666, &cred, 30000, false) & 0o2000, 0);
        assert_eq!(creation_mode(0o2666, &cred, 21, false) & 0o2000, 0o2000);
        assert_eq!(creation_mode(0o777, &cred, 30000, true) & 0o2000, 0o2000);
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
