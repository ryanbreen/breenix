//! POSIX access control lists (acl(5)): the stored value, its validity, how
//! an ACL and the permission bits correspond, inheritance at creation, and the
//! access check algorithm.
//!
//! A file's ACLs are extended attributes in the `system` namespace (xattr(7)):
//! `system.posix_acl_access` and, on a directory, `system.posix_acl_default`
//! (acl(5) "ACL TYPES"). The value layout is the published ABI header's
//! `posix_acl_xattr` structures, taken as an interface fact because the
//! rust-lang libc crate does not bind them (plan section 1): a little-endian
//! u32 version, 2, followed by entries of a u16 tag, a u16 permission set and
//! a u32 qualifier. Tag values are that header's: ACL_USER_OBJ 0x01, ACL_USER
//! 0x02, ACL_GROUP_OBJ 0x04, ACL_GROUP 0x08, ACL_MASK 0x10, ACL_OTHER 0x20; the
//! permissions are ACL_READ 4, ACL_WRITE 2 and ACL_EXECUTE 1, the mode bits'
//! own values, and an entry with no qualifier carries ACL_UNDEFINED_ID (-1).
//!
//! acl(5) "CORRESPONDENCE BETWEEN ACL ENTRIES AND FILE PERMISSION BITS": the
//! owner bits are ACL_USER_OBJ's permissions, the group bits ACL_MASK's (or
//! ACL_GROUP_OBJ's when there is no mask), and the other bits ACL_OTHER's, and
//! a change to either side changes the other. Breenix keeps those three in
//! the mode alone: a stored access ACL is not minimal, so it has a mask,
//! and its stored USER_OBJ, MASK and OTHER entries are replaced from the
//! mode when the ACL is read or checked. A chmod therefore edits no
//! attribute, and a crash cannot leave the mode and those entries
//! disagreeing, since the entries live in the mode.
use super::{Kgid, Kuid};
use alloc::vec::Vec;

/// The attribute names (acl(5), xattr(7)).
pub const ACCESS_NAME: &[u8] = b"system.posix_acl_access";
pub const DEFAULT_NAME: &[u8] = b"system.posix_acl_default";

/// `InodeAttrs::acl` bits: the inode has an access ACL, a default ACL.
pub const ACCESS: u8 = 1;
pub const DEFAULT: u8 = 2;

/// The value version and entry tags (the published `posix_acl_xattr` header).
pub const VERSION: u32 = 2;
pub const USER_OBJ: u16 = 0x01;
pub const USER: u16 = 0x02;
pub const GROUP_OBJ: u16 = 0x04;
pub const GROUP: u16 = 0x08;
pub const MASK: u16 = 0x10;
pub const OTHER: u16 = 0x20;
/// ACL_UNDEFINED_ID: the qualifier of an entry without one.
pub const UNDEFINED_ID: u32 = u32::MAX;

const HEADER: usize = 4;
const ENTRY: usize = 8;
// Rust libc Linux errno values.
const EINVAL: i32 = 22;
const ENOMEM: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub tag: u16,
    pub perm: u16,
    pub id: u32,
}

/// A valid ACL (acl(5) "VALID ACLs"), its entries sorted by tag and then
/// qualifier.
#[derive(Debug, PartialEq, Eq)]
pub struct Acl {
    entries: Vec<Entry>,
}

impl Acl {
    /// Decode and check a value. A value without entries decodes empty,
    /// which a default ACL accepts (acl(5): it removes the default ACL) and an
    /// access ACL refuses.
    /// EINVAL for a value that is not a valid ACL (acl_set_file(3)).
    pub fn parse(value: &[u8]) -> Result<Option<Self>, i32> {
        if value.len() < HEADER || (value.len() - HEADER) % ENTRY != 0 {
            return Err(EINVAL);
        }
        if u32::from_le_bytes([value[0], value[1], value[2], value[3]]) != VERSION {
            return Err(EINVAL);
        }
        let count = (value.len() - HEADER) / ENTRY;
        if count == 0 {
            return Ok(None);
        }
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        for raw in value[HEADER..].chunks_exact(ENTRY) {
            let tag = u16::from_le_bytes([raw[0], raw[1]]);
            let perm = u16::from_le_bytes([raw[2], raw[3]]);
            let id = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
            if perm & !7 != 0 {
                return Err(EINVAL);
            }
            let id = match tag {
                USER | GROUP if id == UNDEFINED_ID => return Err(EINVAL),
                USER | GROUP => id,
                USER_OBJ | GROUP_OBJ | MASK | OTHER => UNDEFINED_ID,
                _ => return Err(EINVAL),
            };
            entries.push(Entry { tag, perm, id });
        }
        entries.sort_unstable_by_key(|entry| (entry.tag, entry.id));
        // Exactly one each of USER_OBJ, GROUP_OBJ and OTHER; qualifiers unique
        // within USER and within GROUP; exactly one MASK when a named entry
        // exists, at most one otherwise.
        if entries.windows(2).any(|pair| pair[0].tag == pair[1].tag && pair[0].id == pair[1].id) {
            return Err(EINVAL);
        }
        let count = |tag: u16| entries.iter().filter(|entry| entry.tag == tag).count();
        let named = count(USER) + count(GROUP) != 0;
        if count(USER_OBJ) != 1 || count(GROUP_OBJ) != 1 || count(OTHER) != 1 || (named && count(MASK) != 1) {
            return Err(EINVAL);
        }
        Ok(Some(Self { entries }))
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// With each named user's and group's ID as `user` and `group` give it; the
    /// error of the first that has none (`syscall::xattr`).
    pub fn with_ids(
        mut self, user: impl Fn(u32) -> Result<u32, i32>, group: impl Fn(u32) -> Result<u32, i32>,
    ) -> Result<Self, i32> {
        for entry in &mut self.entries {
            entry.id = match entry.tag {
                USER => user(entry.id)?,
                GROUP => group(entry.id)?,
                _ => entry.id,
            };
        }
        self.entries.sort_unstable_by_key(|entry| (entry.tag, entry.id));
        Ok(self)
    }

    /// The value as stored and returned by getxattr(2).
    pub fn encode(&self) -> Result<Vec<u8>, i32> {
        let mut out = Vec::new();
        out.try_reserve_exact(HEADER + ENTRY * self.entries.len()).map_err(|_| ENOMEM)?;
        out.extend_from_slice(&VERSION.to_le_bytes());
        for entry in &self.entries {
            out.extend_from_slice(&entry.tag.to_le_bytes());
            out.extend_from_slice(&entry.perm.to_le_bytes());
            out.extend_from_slice(&entry.id.to_le_bytes());
        }
        Ok(out)
    }

    pub fn try_clone(&self) -> Result<Self, i32> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(self.entries.len()).map_err(|_| ENOMEM)?;
        entries.extend_from_slice(&self.entries);
        Ok(Self { entries })
    }

    pub fn has_mask(&self) -> bool {
        self.entries.iter().any(|entry| entry.tag == MASK)
    }

    /// acl(5): only ACL_USER_OBJ, ACL_GROUP_OBJ and ACL_OTHER entries. Such an
    /// ACL says no more than the permission bits, and is not stored.
    pub fn is_minimal(&self) -> bool {
        self.entries.len() == 3
    }

    fn perm(&self, tag: u16) -> u32 {
        self.entries.iter().find(|entry| entry.tag == tag).map_or(0, |entry| u32::from(entry.perm))
    }

    fn set_perm(&mut self, tag: u16, perm: u32) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.tag == tag) {
            entry.perm = (perm & 7) as u16;
        }
    }

    /// The tag whose permissions are the group bits: the mask, if any.
    fn group_class(&self) -> u16 {
        if self.has_mask() { MASK } else { GROUP_OBJ }
    }

    /// The owning group's own entry, ACL_GROUP_OBJ.
    pub fn group_obj(&self) -> u32 {
        self.perm(GROUP_OBJ)
    }

    /// The permission bits (0o777 at most) this ACL corresponds to.
    pub fn mode_bits(&self) -> u32 {
        self.perm(USER_OBJ) << 6 | self.perm(self.group_class()) << 3 | self.perm(OTHER)
    }

    /// Take the entries that correspond to the permission bits from `mode`.
    pub fn set_mode(&mut self, mode: u32) {
        self.set_perm(USER_OBJ, mode >> 6);
        self.set_perm(self.group_class(), mode >> 3);
        self.set_perm(OTHER, mode);
    }

    /// acl(5) "OBJECT CREATION AND DEFAULT ACLs", for an object created with
    /// `mode` in a directory whose default ACL is `self`: the default ACL,
    /// with the entries that correspond to the permission bits holding no
    /// permission `mode` does not. Returns the new permission bits and the
    /// access ACL to store unless that ACL is minimal.
    pub fn inherited(&self, mode: u32) -> Result<(u32, Option<Self>), i32> {
        let mut acl = self.try_clone()?;
        let class = acl.group_class();
        acl.set_perm(USER_OBJ, acl.perm(USER_OBJ) & (mode >> 6));
        acl.set_perm(class, acl.perm(class) & (mode >> 3));
        acl.set_perm(OTHER, acl.perm(OTHER) & mode);
        let bits = acl.mode_bits();
        Ok((bits, if acl.is_minimal() { None } else { Some(acl) }))
    }

    /// acl(5) "ACCESS CHECK ALGORITHM" for a caller with effective user
    /// `euid` whose effective and supplementary groups `in_group` tests,
    /// asking for `wanted` (read 4, write 2, execute 1, or a sum) on a file
    /// with `mode`, owner `uid` and group `gid`. The owner, mask (or owning
    /// group, without a mask) and other permissions come from `mode`. Root's
    /// override is the caller's (`Credentials::may_acl`).
    pub fn grants(&self, mode: u32, uid: Kuid, gid: Kgid, euid: Kuid, in_group: impl Fn(Kgid) -> bool, wanted: u32) -> bool {
        let wanted = wanted & 7;
        let has = |perm: u32| perm & wanted == wanted;
        // 1. The owner: ACL_USER_OBJ.
        if euid == uid {
            return has((mode >> 6) & 7);
        }
        let masked = self.has_mask();
        let mask = if masked { (mode >> 3) & 7 } else { 7 };
        // 2. A named user: that entry and the mask.
        if let Some(entry) = self.entries.iter().find(|entry| entry.tag == USER && Kuid::stored(entry.id) == euid) {
            return has(u32::from(entry.perm) & mask);
        }
        // 3. The owning group or a named group: a matching entry whose
        // masked permissions include `wanted` grants; otherwise a match denies.
        let mut matched = false;
        for entry in &self.entries {
            let perm = match entry.tag {
                GROUP_OBJ if in_group(gid) => if masked { u32::from(entry.perm) } else { (mode >> 3) & 7 },
                GROUP if in_group(Kgid::stored(entry.id)) => u32::from(entry.perm),
                _ => continue,
            };
            matched = true;
            if has(perm & mask) {
                return true;
            }
        }
        if matched {
            return false;
        }
        // 4 and 5. ACL_OTHER.
        has(mode & 7)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut out = VERSION.to_le_bytes().to_vec();
        for &(tag, perm, id) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&perm.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }

    fn acl(entries: &[(u16, u16, u32)]) -> Acl {
        Acl::parse(&value(entries)).unwrap().unwrap()
    }

    const U: u32 = UNDEFINED_ID;
    const OWNER: Kuid = Kuid::stored(10);
    const GROUP_30: Kgid = Kgid::stored(30);

    #[test]
    fn validity_follows_acl5() {
        let base = [(USER_OBJ, 7, U), (GROUP_OBJ, 5, U), (OTHER, 0, U)];
        assert!(Acl::parse(&value(&base)).unwrap().unwrap().is_minimal());
        assert_eq!(Acl::parse(&value(&[])), Ok(None));
        // A named entry needs a mask; a second OTHER, an unknown tag, a bad
        // permission, a duplicate qualifier and a wrong version are refused.
        assert_eq!(Acl::parse(&value(&[base[0], base[1], base[2], (USER, 7, 10)])), Err(EINVAL));
        assert_eq!(Acl::parse(&value(&[base[0], base[1], base[2], (OTHER, 1, U)])), Err(EINVAL));
        assert_eq!(Acl::parse(&value(&[base[0], base[1], base[2], (0x40, 1, U)])), Err(EINVAL));
        assert_eq!(Acl::parse(&value(&[(USER_OBJ, 8, U), base[1], base[2]])), Err(EINVAL));
        let twice = [base[0], base[1], base[2], (MASK, 7, U), (USER, 7, 10), (USER, 5, 10)];
        assert_eq!(Acl::parse(&value(&twice)), Err(EINVAL));
        assert_eq!(Acl::parse(&value(&[base[0], base[1], base[2], (MASK, 7, U), (USER, 7, U)])), Err(EINVAL));
        let mut old = value(&base);
        old[0] = 1;
        assert_eq!(Acl::parse(&old), Err(EINVAL));
        assert_eq!(Acl::parse(&old[..7]), Err(EINVAL));
        // Entries come back sorted, with unqualified ids normalised.
        let shuffled = acl(&[(OTHER, 4, 0), (GROUP, 4, 30), (MASK, 6, U), (USER_OBJ, 6, 5), (GROUP_OBJ, 4, U)]);
        assert_eq!(shuffled.encode().unwrap(),
            value(&[(USER_OBJ, 6, U), (GROUP_OBJ, 4, U), (GROUP, 4, 30), (MASK, 6, U), (OTHER, 4, U)]));
    }

    #[test]
    fn access_check_follows_the_algorithm() {
        // owner 10 rw-, alice 20 rwx, bob 21 ---, group 30 r--, group 40 -w-,
        // mask rw-, other r--: mode 0o664.
        let list = acl(&[(USER_OBJ, 6, U), (USER, 7, 20), (USER, 0, 21), (GROUP_OBJ, 4, U),
            (GROUP, 2, 40), (MASK, 6, U), (OTHER, 4, U)]);
        let mode = 0o100664;
        let none = |_: Kgid| false;
        let check = |euid: u32, groups: &[u32], wanted: u32| {
            list.grants(mode, OWNER, GROUP_30, Kuid::stored(euid), |g| groups.contains(&g.number()), wanted)
        };
        assert!(check(10, &[], 6) && !check(10, &[], 1));
        // A named user's entry is limited by the mask, and decides alone.
        assert!(check(20, &[], 6) && !check(20, &[], 1));
        assert!(!check(21, &[], 4), "bob's empty entry denies though other grants read");
        assert!(!check(21, &[30], 4), "a named user is not then checked as a group member");
        // A matching group entry with the permission grants; otherwise a match denies.
        assert!(check(50, &[30], 4) && check(50, &[40], 2) && !check(50, &[30], 2));
        assert!(check(50, &[30, 40], 2), "group 40's entry grants write to a member of both");
        assert!(!check(50, &[40], 4), "a matched group does not fall through to other");
        assert!(check(50, &[], 4) && !check(50, &[], 2));
        // The mode owns the mask: chmod g-w takes write from the named and group entries.
        let alice = |wanted| list.grants(0o100644, OWNER, GROUP_30, Kuid::stored(20), none, wanted);
        assert!(!alice(2) && alice(4));
    }

    #[test]
    fn mode_and_inheritance_correspond() {
        let mut list = acl(&[(USER_OBJ, 7, U), (USER, 7, 20), (GROUP_OBJ, 5, U), (MASK, 7, U), (OTHER, 5, U)]);
        assert_eq!(list.mode_bits(), 0o775);
        list.set_mode(0o640);
        assert_eq!(list.mode_bits(), 0o640);
        assert_eq!(list.group_obj(), 5, "GROUP_OBJ keeps its own permissions under a mask");
        // Created with mode 0o666 under that default ACL: the mask and owner
        // lose execute, the named entry stays.
        let default = acl(&[(USER_OBJ, 7, U), (USER, 7, 20), (GROUP_OBJ, 5, U), (MASK, 7, U), (OTHER, 5, U)]);
        let (bits, access) = default.inherited(0o666).unwrap();
        assert_eq!(bits, 0o664);
        let access = access.unwrap();
        assert_eq!(access.entries().iter().find(|e| e.tag == USER).map(|e| e.perm), Some(7));
        // A minimal default ACL gives only bits.
        let minimal = acl(&[(USER_OBJ, 7, U), (GROUP_OBJ, 7, U), (OTHER, 0, U)]);
        assert_eq!(minimal.inherited(0o755).unwrap(), (0o750, None));
    }
}
