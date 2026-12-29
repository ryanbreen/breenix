//! The access control lists (acl(5)) of a disk that another system wrote. They
//! are applied, and none is written.
//!
//! "The e_id field is only stored for named user and group ACLs", and the
//! version is 1 (Linux kernel documentation, "ext4 Data Structures and
//! Algorithms", "POSIX ACLs"); otherwise an entry is as in the value that
//! getxattr(2) gives.
use super::{errno::errno, Ext2Fs, Ext2Inode};
use crate::fs::{attrs::{posix_acl::{self, Acl}, InodeAttrs}, errno::Errno};
use crate::syscall::errno::{EINVAL, EIO, ENOMEM};
use alloc::vec::Vec;

const VERSION: u32 = 1;

/// The indexes of the two lists among the names of attributes.
const ACCESS: u8 = 2;
const DEFAULT: u8 = 3;

/// A list as the disk has it, or None if it is none.
fn decode(stored: &[u8]) -> Result<Option<Acl>, Errno> {
    let Some((version, mut rest)) = stored.split_first_chunk::<4>() else { return Ok(None) };
    if u32::from_le_bytes(*version) != VERSION {
        return Ok(None);
    }
    let mut value = Vec::new();
    // Every entry has four bytes at least, and eight here.
    value.try_reserve_exact(4 + 2 * rest.len()).map_err(|_| Errno(ENOMEM))?;
    value.extend_from_slice(&posix_acl::VERSION.to_le_bytes());
    while let Some((entry, behind)) = rest.split_first_chunk::<4>() {
        rest = behind;
        let mut id = posix_acl::UNDEFINED_ID.to_le_bytes();
        if matches!(u16::from_le_bytes([entry[0], entry[1]]), posix_acl::USER | posix_acl::GROUP) {
            let Some((stored, behind)) = rest.split_first_chunk::<4>() else { return Ok(None) };
            (id, rest) = (*stored, behind);
        }
        value.extend_from_slice(entry);
        value.extend_from_slice(&id);
    }
    match Acl::parse(&value) {
        Ok(acl) if rest.is_empty() => Ok(acl),
        Ok(_) | Err(EINVAL) => Ok(None),
        Err(error) => Err(Errno(error)),
    }
}

/// The permission bits of a file created with `mode` below the default list
/// `acl`. The file cannot keep a list here, so its group and others get only
/// what the inherited list would give to everyone in it.
pub(crate) fn without_list(acl: &Acl, mode: u32) -> u32 {
    let class = |tag: u16| acl.entries().iter().filter(move |entry| entry.tag == tag).map(|entry| u32::from(entry.perm));
    let all = |tag: u16| class(tag).fold(7, |all, perm| all & perm);
    let group = (mode >> 3) & all(posix_acl::MASK);
    let named = group & all(posix_acl::USER) & all(posix_acl::GROUP);
    // Without a named entry the mask says nothing about others.
    let has_named = class(posix_acl::USER).chain(class(posix_acl::GROUP)).next().is_some();
    let others = mode & all(posix_acl::OTHER) & if has_named { named } else { 7 };
    ((mode >> 6) & all(posix_acl::USER_OBJ)) << 6 | (named & all(posix_acl::GROUP_OBJ)) << 3 | others & 7
}

impl Ext2Fs {
    /// The attributes of inode `ino`, with the marks of the lists that it has.
    /// Where they cannot be read it is marked too, so that a check that needs
    /// one refuses.
    pub(crate) fn attrs_of(&self, ino: u32, inode: &Ext2Inode) -> InodeAttrs {
        let attrs = inode.attrs();
        if inode.i_file_acl == 0 && self.superblock.inode_size() == 128 {
            return attrs;
        }
        let mut lists = 0;
        let read = self.each_attribute(ino, &mut |entry, _| {
            lists |= match entry.index {
                ACCESS => posix_acl::ACCESS,
                DEFAULT if inode.is_dir() => posix_acl::DEFAULT,
                _ => 0,
            };
            Ok(true)
        });
        if read.is_err() {
            lists = posix_acl::ACCESS | if inode.is_dir() { posix_acl::DEFAULT } else { 0 };
        }
        attrs.with_acl(lists)
    }

    /// The access list of inode `ino`, or its default one, with the attributes
    /// that belong to it. EIO for one that is damaged, or that does not go with
    /// the permission bits (acl(5), "CORRESPONDENCE BETWEEN ACL ENTRIES AND FILE
    /// PERMISSION BITS").
    pub(crate) fn acl(&self, ino: u32, default: bool) -> Result<Option<(InodeAttrs, Acl)>, Errno> {
        let attrs = self.attrs_of(ino, &self.read_inode(ino).map_err(errno)?);
        let (mark, name) = if default {
            (posix_acl::DEFAULT, posix_acl::DEFAULT_NAME)
        } else {
            (posix_acl::ACCESS, posix_acl::ACCESS_NAME)
        };
        if attrs.acl & mark == 0 {
            return Ok(None);
        }
        let stored = self.attribute(ino, name).map_err(errno)?.ok_or(Errno(EIO))?;
        let acl = decode(&stored)?.ok_or(Errno(EIO))?;
        if !default && (acl.mode_bits() ^ attrs.mode) & 0o777 != 0 {
            return Err(Errno(EIO));
        }
        Ok(Some((attrs, acl)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_without_a_list_gives_no_one_more_than_the_list_would() {
        let list = |entries: &[(u16, u16, u32)]| {
            let mut value = posix_acl::VERSION.to_le_bytes().to_vec();
            for (tag, perm, id) in entries {
                value.extend([tag.to_le_bytes(), perm.to_le_bytes()].concat());
                value.extend(id.to_le_bytes());
            }
            Acl::parse(&value).unwrap().unwrap()
        };
        const NONE: u32 = posix_acl::UNDEFINED_ID;
        let perms = [0, 4, 5, 6, 7];
        for user in perms {
            for group in perms {
                for (named, other) in [(0, 5), (4, 7), (7, 0), (6, 4)] {
                    for mask in perms {
                        for mode in [0o666, 0o777, 0o640, 0o604] {
                            let entries = [(posix_acl::USER_OBJ, 7, NONE), (posix_acl::USER, user, 20), (posix_acl::GROUP_OBJ, group, NONE),
                                (posix_acl::GROUP, named, 40), (posix_acl::MASK, mask, NONE), (posix_acl::OTHER, other, NONE)];
                            let default = list(&entries);
                            let (bits, kept) = default.inherited(mode).unwrap();
                            let (kept, without) = (kept.unwrap(), without_list(&default, mode));
                            for (euid, groups) in [(20, vec![]), (20, vec![30]), (20, vec![40]), (50, vec![30]), (50, vec![40]), (50, vec![30, 40]), (50, vec![])] {
                                let plain = if groups.contains(&30) { without >> 3 } else { without } & 7;
                                for wanted in [1, 2, 4] {
                                    assert!(plain & wanted == 0 || kept.grants(bits, 10, 30, euid, |group| groups.contains(&group), wanted),
                                        "{entries:?} with {mode:o}: {without:o} gives {wanted} to {euid} in {groups:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
        // With no named entries it is what the list says.
        let plain = list(&[(posix_acl::USER_OBJ, 7, NONE), (posix_acl::GROUP_OBJ, 5, NONE), (posix_acl::OTHER, 1, NONE)]);
        assert_eq!(without_list(&plain, 0o777), 0o751);
    }

    #[test]
    fn a_damaged_list_is_none() {
        let good = [1, 0, 0, 0, 1, 0, 6, 0, 2, 0, 4, 0, 20, 0, 0, 0, 4, 0, 4, 0, 0x10, 0, 4, 0, 0x20, 0, 0, 0];
        assert_eq!(decode(&good).unwrap().unwrap().mode_bits(), 0o640);
        for length in 0..good.len() {
            assert!(decode(&good[..length]).unwrap().is_none(), "{length} bytes");
        }
        for at in [0, 4, 9] {
            let mut bad = good;
            bad[at] ^= 0x40;
            assert!(decode(&bad).unwrap().is_none(), "byte {at}");
        }
    }
}
