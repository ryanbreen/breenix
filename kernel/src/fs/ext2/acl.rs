//! The access control lists (acl(5)): those of the disk are applied, a new file
//! gets what the default list of its folder gives, and chmod(2) changes the
//! entries that are the permission bits.
//!
//! "The e_id field is only stored for named user and group ACLs", and the
//! version is 1 (Linux kernel documentation, "ext4 Data Structures and
//! Algorithms", "POSIX ACLs"); otherwise an entry is as in the value that
//! getxattr(2) gives.
use super::{directory_io::{copy, Write}, errno::errno, xattr, Ext2Fs, Ext2Inode};
use crate::block::write_behind::Role;
use crate::fs::{attrs::{posix_acl::{self, Acl}, InodeAttrs}, errno::Errno};
use crate::syscall::errno::{EINVAL, EIO, ENOMEM};
use alloc::vec::Vec;

const VERSION: u32 = 1;

/// The indexes of the two lists among the names of attributes.
const ACCESS: u8 = 2;
const DEFAULT: u8 = 3;

const NO_MEMORY: &str = "No memory for extended attributes";

/// `acl` as the disk has it.
pub(super) fn encode(acl: &Acl) -> Result<Vec<u8>, &'static str> {
    let mut stored = Vec::new();
    stored.try_reserve_exact(4 + 8 * acl.entries().len()).map_err(|_| NO_MEMORY)?;
    stored.extend_from_slice(&VERSION.to_le_bytes());
    for entry in acl.entries() {
        stored.extend_from_slice(&entry.tag.to_le_bytes());
        stored.extend_from_slice(&entry.perm.to_le_bytes());
        if matches!(entry.tag, posix_acl::USER | posix_acl::GROUP) {
            stored.extend_from_slice(&entry.id.to_le_bytes());
        }
    }
    Ok(stored)
}

/// Give the access list among the attributes that begin at `first` of `bytes`
/// the permission bits of `mode`. Values count from the start of `bytes`.
/// Returns whether that changed it.
fn change(bytes: &mut [u8], first: usize, hashed: bool, mode: u32) -> Result<bool, &'static str> {
    let Some(entry) = xattr::entries(bytes, first, false)?.find(|entry| entry.index == ACCESS) else { return Ok(false) };
    let (at, value) = (entry.at, entry.start..entry.start + entry.size);
    let stored = bytes.get_mut(value).ok_or(xattr::DAMAGED)?;
    let mut acl = decode(stored).map_err(|_| NO_MEMORY)?.ok_or(xattr::DAMAGED)?;
    acl.set_mode(mode);
    let now = encode(&acl)?;
    let mut same = *stored == *now;
    stored.copy_from_slice(&now);
    let hash = if hashed { xattr::hash(b"", &now) } else { 0 }.to_le_bytes();
    let hash_was = &mut bytes[at + 12..at + 16];
    same &= *hash_was == hash;
    hash_was.copy_from_slice(&hash);
    Ok(!same)
}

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
            Ok(())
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
        let acl = decode(&stored)?.ok_or(xattr::DAMAGED);
        let acl = self.told(ino, acl).map_err(errno)?;
        if !default && (acl.mode_bits() ^ attrs.mode) & 0o777 != 0 {
            return Err(Errno(EIO));
        }
        Ok(Some((attrs, acl)))
    }

    /// acl(5), "OBJECT CREATION AND DEFAULT ACLs", for inode `ino`, which was
    /// just made with the mode `bits` in a folder with the default list
    /// `default`. The lists go into a block of their own.
    pub(crate) fn inherit(&mut self, ino: u32, default: &Acl, bits: u32) -> Result<(), Errno> {
        let old = self.read_inode(ino).map_err(errno)?;
        // Someone else may have changed the mode since the file was made.
        if old.is_symlink() || old.i_file_acl != 0 || u32::from(old.i_mode) & 0o7777 != bits & 0o7700 {
            return Ok(());
        }
        let (permissions, access) = default.inherited(bits & 0o777).map_err(Errno)?;
        let mut new = old;
        new.i_mode = old.i_mode & 0o170000 | (bits & 0o7000 | permissions) as u16;
        new.update_timestamps(false, false, true);
        let access = access.map(|list| encode(&list)).transpose().map_err(errno)?;
        let default = if old.is_dir() { Some(encode(default).map_err(errno)?) } else { None };
        if access.is_none() && default.is_none() {
            return self.write_inode(ino, &new).map_err(errno);
        }
        let mut block = [0; 4096];
        let block = &mut block[..self.superblock.block_size()];
        let lists = [(ACCESS, access.as_deref()), (DEFAULT, default.as_deref())];
        let lists = lists.into_iter().filter_map(|(index, list)| Some(xattr::Item { index, name: b"", value: list? }));
        if !xattr::fill_block(block, lists) {
            return Err(errno(xattr::NO_ROOM));
        }
        new.add_blocks(&self.superblock, 1);
        self.attach(ino, old, new, block, None).map_err(errno)
    }

    /// Give the access list of inode `ino`, if it has one, the permission bits
    /// of `mode` instead of those of `was`. The inode's own are the caller's.
    pub(crate) fn change_access(&mut self, ino: u32, mode: u32, was: u32) -> Result<(), &'static str> {
        let mut begun = false;
        let result = self.write_access(ino, mode, &mut begun);
        if result.is_err() && begun {
            self.take_back_access(ino, was);
        }
        self.told(ino, result)
    }

    /// After a change that failed, the list has the bits of `mode` again.
    fn take_back_access(&mut self, ino: u32, mode: u32) {
        if self.write_access(ino, mode, &mut false).is_err() {
            self.fail_writes();
        }
    }

    /// After a write of inode `ino` that failed and followed `change_access`,
    /// both have what they had: the inode was `was`, and its bytes were `held`.
    /// Without them it was not written.
    pub(crate) fn take_back_mode(&mut self, ino: u32, was: &Ext2Inode, held: &[u8]) {
        let (device, sb, groups) = (self.device.as_ref(), &self.superblock, &self.block_groups);
        if !held.is_empty() && Ext2Inode::restore(device, ino, sb, groups, held, was).is_err() {
            return self.fail_writes();
        }
        self.take_back_access(ino, was.i_mode.into());
    }

    /// `begun` says whether something was written.
    fn write_access(&mut self, ino: u32, mode: u32, begun: &mut bool) -> Result<(), &'static str> {
        let failed = |error| super::block_group::device_error("Failed to write inode")(error);
        let old = self.read_inode(ino)?;
        // What the block becomes comes first, so that damage in it is found before
        // anything is written.
        let size = self.superblock.block_size();
        let (mut was, mut now, mut other) = ([0; 4096], [0; 4096], false);
        if old.i_file_acl != 0 {
            self.attributes_block(&old, &mut was[..size])?;
            now[..size].copy_from_slice(&was[..size]);
            other = change(&mut now[..size], xattr::HEADER, true, mode)?;
        }
        let mut result = Ok(false);
        Ext2Inode::change_raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, |bytes| {
            result = match xattr::behind(bytes) {
                Ok(Some(start)) => change(&mut bytes[start..], 0, false, mode),
                Ok(None) => Ok(false),
                Err(error) => Err(error),
            };
            *begun = result == Ok(true);
            *begun
        })
        .map_err(failed)?;
        if result? || !other {
            return Ok(());
        }
        // The hash of all of them, by which another system finds a block that
        // it can share: 0 is for none.
        now[12..16].fill(0);
        xattr::finish(&self.superblock, old.i_file_acl, &mut now[..size]);
        let sharers = u32::from_le_bytes([was[4], was[5], was[6], was[7]]);
        if sharers <= 1 {
            *begun = true;
            return super::file::write_ext2_block(self.device.as_ref(), old.i_file_acl, size, &now[..size]).map_err(failed);
        }
        now[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut left = was;
        left[4..8].copy_from_slice(&(sharers - 1).to_le_bytes());
        xattr::finish(&self.superblock, old.i_file_acl, &mut left[..size]);
        self.attach(ino, old, old, &mut now[..size], Some((&was[..size], &left[..size])))
    }

    /// Make inode `ino`, which was `old`, `new` with the attributes `contents`
    /// in a new block. `left` is what the block that it had was and becomes.
    fn attach(
        &mut self,
        ino: u32,
        old: Ext2Inode,
        mut new: Ext2Inode,
        contents: &mut [u8],
        left: Option<(&[u8], &[u8])>,
    ) -> Result<(), &'static str> {
        let mut groups = copy(&self.block_groups)?;
        let mut superblock = self.superblock;
        let claim = super::block_group::claim(self.device.as_ref(), &superblock, &mut groups, false)?;
        superblock.decrement_free_blocks();
        new.i_file_acl = claim.number;
        xattr::finish(&superblock, claim.number, contents);
        let mut writes = Vec::new();
        writes.try_reserve_exact(5).map_err(|_| NO_MEMORY)?;
        writes.push(Write::Block { role: Role::Taken, block: claim.bitmap, old: &claim.old, new: &claim.new, seed: None });
        writes.push(Write::Counts { superblock: &superblock, groups: &groups });
        writes.push(Write::Fresh { block: claim.number, new: contents });
        writes.push(Write::Inode { ino, old, new });
        if let Some((was, now)) = left {
            writes.push(Write::Block { role: Role::Alone, block: old.i_file_acl, old: was, new: now, seed: None });
        }
        self.commit_writes(&writes, "Failed to write inode")?;
        self.superblock = superblock;
        self.block_groups = groups;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
