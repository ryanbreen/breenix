//! Extended attributes as ext2 and ext4 keep them (Linux kernel documentation,
//! "ext4 Data Structures and Algorithms", "Extended Attributes"): behind an
//! inode of more than 128 bytes, and in a block of their own. `edit_xattr`
//! changes them.

use super::{ext4::{long, sum, word}, file::read_ext2_block, Ext2Fs, Ext2Inode, Ext2Superblock};
use crate::block::BlockDevice;
use crate::fs::attrs::posix_acl;
use alloc::vec::Vec;

pub(super) const MAGIC: u32 = 0xea02_0000;
/// The header of a block of attributes.
pub(super) const HEADER: usize = 32;
/// xattr(7): "The VFS-imposed limits on xattr attributes are … 64 kB".
const LONGEST: usize = 64 * 1024;

pub(super) const DAMAGED: &str = "Corrupt extended attributes";
pub(super) const NO_MEMORY: &str = "No memory for extended attributes";
pub(super) const NO_ROOM: &str = "No space for extended attributes";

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

/// The index of attribute `name`, and its name as the disk has it: without what
/// the index stands for.
pub(super) fn place(name: &[u8]) -> Option<(u8, &[u8])> {
    (1..=6).find_map(|index| {
        let rest = name.strip_prefix(prefix(index)?)?;
        (rest.is_empty() == matches!(index, 2 | 3)).then_some((index, rest))
    })
}

pub(super) struct Entry<'a> {
    /// Where the entry is among the bytes that hold it.
    pub at: usize,
    pub index: u8,
    pub name: &'a [u8],
    /// Where the value is among them.
    pub start: usize,
    pub size: usize,
    /// The inode that holds it instead, or 0.
    pub inode: u32,
}

impl Entry<'_> {
    fn end(&self) -> usize {
        self.at + (16 + self.name.len()).next_multiple_of(4)
    }

    /// Where the value is, if it is here and not empty.
    pub(super) fn value(&self) -> Option<core::ops::Range<usize>> {
        (self.inode == 0 && self.size != 0).then(|| self.start..self.start.saturating_add(self.size))
    }

    /// Whether the name can be one: it has no NUL, and it is empty where the
    /// index is all of the name, as those of the lists are and that of
    /// `system.richacl`.
    fn is_named(&self) -> bool {
        !self.name.contains(&0)
            && match self.index {
                2 | 3 => self.name.is_empty(),
                8 => true,
                _ => !self.name.is_empty(),
            }
    }
}

/// The entries from `at` on up to the four zeros that end them. None is one that
/// `bytes` has no room for.
fn walk(bytes: &[u8], mut at: usize) -> impl Iterator<Item = Option<Entry<'_>>> {
    core::iter::from_fn(move || {
        let rest = bytes.get(at..).unwrap_or(&[]);
        if rest.len() >= 4 && long(rest, 0) == 0 {
            return None;
        }
        let name = rest.first().and_then(|length| rest.get(16..16 + usize::from(*length)));
        let entry = name.map(|name| Entry {
            at,
            index: rest[1],
            name,
            start: word(rest, 2) as usize,
            size: long(rest, 8) as usize,
            inode: long(rest, 4),
        });
        at = entry.as_ref().map_or(bytes.len(), Entry::end);
        Some(entry)
    })
}

/// The entries that begin at `first` of `bytes`, from whose start their values
/// count. Only a filesystem with `ea_inode` has values in inodes (`inodes`).
///
/// All of them are checked first. One that is damaged can hide those behind it,
/// and a file whose access list is not seen would be open to those whom the list
/// shuts out: so that is an error, and not the end of the entries.
pub(super) fn entries(bytes: &[u8], first: usize, inodes: bool) -> Result<impl Iterator<Item = Entry<'_>>, &'static str> {
    let (mut end, mut values) = (first, bytes.len());
    for entry in walk(bytes, first) {
        let entry = entry.filter(|entry| entry.is_named() && (inodes || entry.inode == 0)).ok_or(DAMAGED)?;
        end = entry.end();
        let Some(value) = entry.value() else { continue };
        let mut before = walk(bytes, first).flatten().take_while(|other| other.at < entry.at).filter_map(|other| other.value());
        if value.end > bytes.len() || before.any(|other| other.start < value.end && value.start < other.end) {
            return Err(DAMAGED);
        }
        values = values.min(value.start);
    }
    // The zeros at the end are no value's.
    if end + 4 > values { Err(DAMAGED) } else { Ok(walk(bytes, first).flatten()) }
}

/// The hash in a block's entry, by its name and its value: what e2fsck(8) asks
/// for. The published description of the format does not say how it is made; it is
/// measured from blocks that debugfs(8) wrote, one change of a name or a value at a
/// time.
pub(super) fn hash(name: &[u8], value: &[u8]) -> u32 {
    let hash = name.iter().fold(0u32, |hash, byte| hash.rotate_left(5) ^ u32::from(*byte));
    value.chunks(4).fold(hash, |hash, part| {
        let mut word = [0; 4];
        word[..part.len()].copy_from_slice(part);
        hash.rotate_left(16) ^ u32::from_le_bytes(word)
    })
}

/// One attribute that `fill` lays down.
#[derive(Clone, Copy)]
pub(super) struct Item<'a> {
    pub index: u8,
    pub name: &'a [u8],
    pub value: &'a [u8],
}

/// Lay `items` down in `bytes`: their entries from `first` on, and their values from
/// the end. Values count from the start of `bytes`. Returns whether there is room for
/// all of them.
pub(super) fn fill<'a>(bytes: &mut [u8], first: usize, items: impl Iterator<Item = Item<'a>>, hashed: bool) -> bool {
    bytes[first..].fill(0);
    let (mut at, mut end) = (first, bytes.len());
    for Item { index, name, value } in items {
        // Four zeros end the entries.
        let next = at + (16 + name.len()).next_multiple_of(4);
        let Some(start) = end.checked_sub(value.len().next_multiple_of(4)).filter(|start| *start >= next + 4) else { return false };
        bytes[at] = name.len() as u8;
        bytes[at + 1] = index;
        if !value.is_empty() {
            end = start;
            bytes[at + 2..at + 4].copy_from_slice(&(start as u16).to_le_bytes());
        }
        bytes[at + 8..at + 12].copy_from_slice(&(value.len() as u32).to_le_bytes());
        if hashed {
            bytes[at + 12..at + 16].copy_from_slice(&hash(name, value).to_le_bytes());
        }
        bytes[at + 16..at + 16 + name.len()].copy_from_slice(name);
        bytes[start..start + value.len()].copy_from_slice(value);
        at = next;
    }
    true
}

/// Make `block` one of `items`, which are in the order of `Item::order`.
pub(super) fn fill_block<'a>(block: &mut [u8], items: impl Iterator<Item = Item<'a>>) -> bool {
    block[..HEADER].fill(0);
    // One inode has it, and it is one block. Without a hash of the whole block
    // no other inode comes to share it.
    for (at, value) in [(0, MAGIC), (4, 1), (8, 1)] {
        block[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fill(block, HEADER, items, true)
}

impl Item<'_> {
    /// A block has its entries in this order (Linux kernel documentation, ext4,
    /// "Extended Attributes": "sorted by e_name_index, e_name_len, and finally e_name").
    pub(super) fn order(&self) -> (u8, usize, &[u8]) {
        (self.index, self.name.len(), self.name)
    }
}

/// Where the attributes behind an inode of `raw` bytes start: values count from
/// there too. Damage is an inode that claims to be longer than it is.
pub(super) fn behind(raw: &[u8]) -> Result<Option<usize>, &'static str> {
    if raw.len() <= 128 {
        return Ok(None);
    }
    let start = 128 + word(raw, 128) as usize;
    if start > raw.len() || start % 4 != 0 {
        return Err(DAMAGED);
    }
    Ok((start + 4 <= raw.len() && long(raw, start) == MAGIC).then_some(start + 4))
}

/// Where attributes behind an inode of `raw` bytes can be, from the word that says
/// that there are some. None where the inode has no fields behind its first 128
/// bytes, as then nobody says where they would end.
pub(super) fn area(raw: &[u8]) -> Option<usize> {
    let fields = word(raw.get(..130)?, 128) as usize;
    (fields != 0 && 128 + fields + 4 < raw.len()).then_some(128 + fields)
}

/// Say in the log that inode `ino` has damaged attributes, once for a volume:
/// inode 0, which there is not, is held from then on.
fn tell<B: BlockDevice + ?Sized>(device: &B, ino: u32) {
    if super::reclaim::hold_surely(device, true, 0) {
        log::warn!("ext2: the extended attributes of inode {} are damaged; run e2fsck on this disk", ino);
    }
}

/// The checksum of a block of attributes, on a disk where it has one.
fn block_sum(superblock: &Ext2Superblock, number: u32, block: &[u8]) -> Option<u32> {
    Some(sum(superblock.seed()?, &[&u64::from(number).to_le_bytes(), &block[..16], &[0; 4], &block[20..]]))
}

/// Put it into the block, which is to be written at `number`.
pub(super) fn finish(superblock: &Ext2Superblock, number: u32, block: &mut [u8]) {
    if let Some(sum) = block_sum(superblock, number, block) {
        block[16..20].copy_from_slice(&sum.to_le_bytes());
    }
}

/// Whether `block` with number `number` has attributes, as they were written.
pub(super) fn is_whole(superblock: &Ext2Superblock, number: u32, block: &[u8]) -> bool {
    long(block, 0) == MAGIC
        && block_sum(superblock, number, block).is_none_or(|sum| {
            sum == long(block, 16)
        })
}

impl Ext2Fs {
    /// `each` gets the entries of inode `ino` and the bytes that have their
    /// values.
    pub(super) fn each_attribute(&self, ino: u32, each: &mut dyn FnMut(&Entry<'_>, &[u8]) -> Result<(), &'static str>) -> Result<(), &'static str> {
        self.told(ino, self.visit_attributes(ino, each))
    }

    /// `result`, with a line in the log if it is the first damage.
    pub(super) fn told<T>(&self, ino: u32, result: Result<T, &'static str>) -> Result<T, &'static str> {
        if result.as_ref().is_err_and(|error| *error == DAMAGED) {
            tell(self.device.as_ref(), ino);
        }
        result
    }

    fn visit_attributes(&self, ino: u32, each: &mut dyn FnMut(&Entry<'_>, &[u8]) -> Result<(), &'static str>) -> Result<(), &'static str> {
        let error = super::block_group::device_error("Failed to read extended attributes");
        let inodes = self.superblock.has_attribute_inodes();
        let inode = self.read_inode(ino)?;
        let mut block = [0; 4096];
        let raw = Ext2Inode::raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, &mut block).map_err(&error)?;
        if let Some(start) = behind(raw)? {
            let area = &raw[start..];
            for entry in entries(area, 0, inodes)? {
                each(&entry, area)?;
            }
        }
        if inode.i_file_acl == 0 {
            return Ok(());
        }
        let block = &mut block[..self.superblock.block_size()];
        self.attributes_block(&inode, block)?;
        for entry in entries(block, HEADER, inodes)? {
            each(&entry, block)?;
        }
        Ok(())
    }

    /// The block of attributes that `inode` has.
    pub(super) fn attributes_block(&self, inode: &Ext2Inode, block: &mut [u8]) -> Result<(), &'static str> {
        read_ext2_block(self.device.as_ref(), inode.i_file_acl, block.len(), block)
            .map_err(super::block_group::device_error("Failed to read extended attributes"))?;
        if is_whole(&self.superblock, inode.i_file_acl, block) { Ok(()) } else { Err(DAMAGED) }
    }

    /// The value of attribute `name`, or None if inode `ino` has no such one.
    /// That of a list is in the form of the disk (`Ext2Fs::acl`).
    pub fn attribute(&self, ino: u32, name: &[u8]) -> Result<Option<Vec<u8>>, &'static str> {
        let mut found = None;
        self.each_attribute(ino, &mut |entry, bytes| {
            if found.is_some() || prefix(entry.index).and_then(|prefix| name.strip_prefix(prefix)) != Some(entry.name) {
                return Ok(());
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
            Ok(())
        })?;
        Ok(found)
    }

    /// The names of the attributes that `shows` lets through, each with a NUL.
    pub fn attributes(&self, ino: u32, shows: &dyn Fn(&[u8]) -> bool) -> Result<Vec<u8>, &'static str> {
        let mut names = Vec::new();
        self.each_attribute(ino, &mut |entry, _| {
            let Some(prefix) = prefix(entry.index) else { return Ok(()) };
            names.try_reserve(prefix.len() + entry.name.len() + 1).map_err(|_| NO_MEMORY)?;
            let start = names.len();
            names.extend_from_slice(prefix);
            names.extend_from_slice(entry.name);
            if shows(&names[start..]) {
                names.push(0);
            } else {
                names.truncate(start);
            }
            Ok(())
        })?;
        Ok(names)
    }
}
