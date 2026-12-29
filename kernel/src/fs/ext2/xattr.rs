//! Extended attributes as ext2 and ext4 keep them, for reading (Linux kernel
//! documentation, "ext4 Data Structures and Algorithms", "Extended Attributes"):
//! behind an inode of more than 128 bytes, and in a block of their own.

use super::{ext4::{long, sum, word}, file::read_ext2_block, Ext2Fs, Ext2Inode, Ext2Superblock};
use crate::fs::attrs::posix_acl;
use alloc::vec::Vec;

const MAGIC: u32 = 0xea02_0000;
/// The header of a block of attributes.
const HEADER: usize = 32;
/// xattr(7): "The VFS-imposed limits on xattr attributes are … 64 kB".
const LONGEST: usize = 64 * 1024;

const DAMAGED: &str = "Corrupt extended attributes";
const NO_MEMORY: &str = "No memory for extended attributes";

/// What the names of an index begin with, which for the access control lists
/// is all of the name.
fn prefix(index: u8) -> Option<&'static [u8]> {
    match index {
        1 => Some(b"user."),
        2 => Some(posix_acl::ACCESS_NAME),
        3 => Some(posix_acl::DEFAULT_NAME),
        4 => Some(b"trusted."),
        6 => Some(b"security."),
        _ => None,
    }
}

pub(super) struct Entry<'a> {
    pub index: u8,
    pub name: &'a [u8],
    /// Where the value is among the bytes that hold it.
    pub start: usize,
    pub size: usize,
    /// The inode that holds it instead, or 0.
    pub inode: u32,
}

/// The entries from `area`'s start on.
pub(super) fn entries(area: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let entry = area.get(at..)?;
        if entry.len() < 16 || long(entry, 0) == 0 {
            return None;
        }
        let name = entry.get(16..16 + entry[0] as usize)?;
        at += (16 + name.len()).next_multiple_of(4);
        Some(Entry { index: entry[1], name, start: word(entry, 2) as usize, size: long(entry, 8) as usize, inode: long(entry, 4) })
    })
}

/// The attributes behind an inode of `raw` bytes: values count from there too.
pub(super) fn behind(raw: &[u8]) -> Option<&[u8]> {
    let extra = raw.get(128..)?;
    let area = extra.get(word(extra.get(..2)?, 0) as usize..)?;
    (area.len() >= 4 && long(area, 0) == MAGIC).then(|| &area[4..])
}

/// Whether `block` with number `number` has attributes, as they were written.
fn is_whole(superblock: &Ext2Superblock, number: u32, block: &[u8]) -> bool {
    long(block, 0) == MAGIC
        && superblock.seed().is_none_or(|seed| {
            sum(seed, &[&u64::from(number).to_le_bytes(), &block[..16], &[0; 4], &block[20..]]) == long(block, 16)
        })
}

impl Ext2Fs {
    /// `each` gets the entries of inode `ino` and the bytes that have their
    /// values, until it says false.
    pub(super) fn each_attribute(&self, ino: u32, each: &mut dyn FnMut(&Entry<'_>, &[u8]) -> Result<bool, &'static str>) -> Result<(), &'static str> {
        let error = super::block_group::device_error("Failed to read extended attributes");
        let inode = self.read_inode(ino)?;
        let mut block = [0; 4096];
        let raw = Ext2Inode::raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, &mut block).map_err(&error)?;
        if let Some(area) = behind(raw) {
            for entry in entries(area) {
                if !each(&entry, area)? {
                    return Ok(());
                }
            }
        }
        if inode.i_file_acl == 0 {
            return Ok(());
        }
        let block = &mut block[..self.superblock.block_size()];
        read_ext2_block(self.device.as_ref(), inode.i_file_acl, block.len(), block).map_err(&error)?;
        if !is_whole(&self.superblock, inode.i_file_acl, block) {
            return Err(DAMAGED);
        }
        for entry in entries(&block[HEADER..]) {
            if !each(&entry, block)? {
                break;
            }
        }
        Ok(())
    }

    /// The value of attribute `name`, or None if inode `ino` has no such one.
    /// That of a list is in the form of the disk (`Ext2Fs::acl`).
    pub fn attribute(&self, ino: u32, name: &[u8]) -> Result<Option<Vec<u8>>, &'static str> {
        let mut found = None;
        self.each_attribute(ino, &mut |entry, bytes| {
            if prefix(entry.index).and_then(|prefix| name.strip_prefix(prefix)) != Some(entry.name) {
                return Ok(true);
            }
            if entry.size > LONGEST {
                return Err(DAMAGED);
            }
            let value = if entry.inode == 0 {
                let end = entry.start.checked_add(entry.size).ok_or(DAMAGED)?;
                let value = bytes.get(entry.start..end).ok_or(DAMAGED)?;
                let mut copy = Vec::new();
                copy.try_reserve_exact(value.len()).map_err(|_| NO_MEMORY)?;
                copy.extend_from_slice(value);
                copy
            } else {
                let value = self.read_file_range(&self.read_inode(entry.inode)?, 0, entry.size)?;
                if value.len() != entry.size {
                    return Err(DAMAGED);
                }
                value
            };
            found = Some(value);
            Ok(false)
        })?;
        Ok(found)
    }

    /// The names of the attributes that `shows` lets through, each with a NUL.
    pub fn attributes(&self, ino: u32, shows: &dyn Fn(&[u8]) -> bool) -> Result<Vec<u8>, &'static str> {
        let mut names = Vec::new();
        self.each_attribute(ino, &mut |entry, _| {
            let Some(prefix) = prefix(entry.index) else { return Ok(true) };
            names.try_reserve(prefix.len() + entry.name.len() + 1).map_err(|_| NO_MEMORY)?;
            let start = names.len();
            names.extend_from_slice(prefix);
            names.extend_from_slice(entry.name);
            if shows(&names[start..]) {
                names.push(0);
            } else {
                names.truncate(start);
            }
            Ok(true)
        })?;
        Ok(names)
    }
}
