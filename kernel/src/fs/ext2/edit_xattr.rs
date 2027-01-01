//! Setting and removing an extended attribute.
//!
//! An inode has its attributes in two places (`xattr`): behind it, where there is
//! room for a few small ones and a change is one write with the inode's, and in a
//! block. Both are made anew from what they have, with the one attribute changed, and
//! then planned like a change of names (`directory_io`). The write of the inode is
//! the one that counts: a new block is on the disk before it, and the old one goes
//! back after it. So a loss of power leaves all of the attributes that were there or
//! all of those that were to be there.
use super::{acl, block_group, directory_io::{copy, Write}, reclaim, xattr::{self, Item, HEADER, NO_MEMORY, NO_ROOM}, Ext2Fs, Ext2Inode};
use crate::block::write_behind::Role;
use crate::fs::attrs::posix_acl::{self, Acl};
use alloc::vec::Vec;

/// The largest block of a filesystem.
const LARGEST: usize = 4096;

/// What changes: the attribute by its index and name, and its value from now on, in the
/// form of the disk. None removes it.
struct Edit<'a> {
    index: u8,
    name: &'a [u8],
    value: Option<&'a [u8]>,
}

impl<'a> Edit<'a> {
    fn item(&self) -> Option<Item<'a>> {
        Some(Item { index: self.index, name: self.name, value: self.value? })
    }

    /// The attributes of `bytes` from `first` on but the one that changes, and whether
    /// that is among them.
    fn others<'b>(&self, bytes: &'b [u8], first: usize) -> Result<(Vec<Item<'b>>, bool), &'static str> {
        let (mut items, mut is_there) = (Vec::new(), false);
        for entry in xattr::entries(bytes, first, false)? {
            if entry.index == self.index && entry.name == self.name {
                is_there = true;
                continue;
            }
            // Of an index that this driver does not know too.
            items.try_reserve(1).map_err(|_| NO_MEMORY)?;
            items.push(Item { index: entry.index, name: entry.name, value: entry.value().map_or(&[], |value| &bytes[value]) });
        }
        // And room for the new one.
        items.try_reserve(1).map_err(|_| NO_MEMORY)?;
        Ok((items, is_there))
    }
}

/// What becomes of the block of attributes that an inode has.
#[derive(Clone, Copy, PartialEq)]
enum Fate {
    Stays,
    /// It is written where it is.
    Changes,
    /// The inode has another one.
    Moves,
    Goes,
}

impl Ext2Fs {
    /// Whether the filesystem can have attributes ("ext_attr", mke2fs(8)).
    pub(crate) fn has_attributes(&self) -> bool {
        self.superblock.has_attributes()
    }

    /// Give inode `ino` the attribute `name` with `value`, which a list has as
    /// `acl::encode` makes it, or take the attribute away; and the permission and set-ID
    /// bits `mode`, which are to change together with a list. The caller has written the
    /// inode's pending times.
    pub(crate) fn edit_attribute(&mut self, ino: u32, name: &[u8], value: Option<&[u8]>, mode: Option<u32>) -> Result<(), &'static str> {
        let (index, name) = xattr::place(name).ok_or("No such kind of extended attribute")?;
        let result = self.change_attribute(ino, &Edit { index, name, value }, mode);
        self.told(ino, result)
    }

    /// `edit_attribute` for the access list of inode `ino` or its default one.
    pub(crate) fn edit_list(&mut self, ino: u32, default: bool, list: Option<&Acl>, mode: Option<u32>) -> Result<(), &'static str> {
        let name = if default { posix_acl::DEFAULT_NAME } else { posix_acl::ACCESS_NAME };
        let stored = list.map(acl::encode).transpose()?;
        self.edit_attribute(ino, name, stored.as_deref(), mode)
    }

    fn change_attribute(&mut self, ino: u32, edit: &Edit<'_>, mode: Option<u32>) -> Result<(), &'static str> {
        let size = self.superblock.block_size();
        let old = self.read_inode(ino)?;
        let mut new = old;
        if let Some(mode) = mode {
            new.i_mode = old.i_mode & 0o170000 | (mode & 0o7777) as u16;
        }
        new.update_timestamps(false, false, true);

        // What is behind the inode and what the block has, each before and after.
        let mut room = Vec::new();
        room.try_reserve_exact(4 * LARGEST).map_err(|_| NO_MEMORY)?;
        room.resize(4 * LARGEST, 0u8);
        let (before, after) = room.split_at_mut(2 * LARGEST);
        let (raw, block) = before.split_at_mut(LARGEST);
        let (area, block_after) = after.split_at_mut(LARGEST);
        let (block, block_after) = (&mut block[..size], &mut block_after[..size]);
        let raw: &mut [u8; LARGEST] = raw.try_into().map_err(|_| NO_MEMORY)?;
        let raw = Ext2Inode::raw(self.device.as_ref(), ino, &self.superblock, &self.block_groups, raw)
            .map_err(block_group::device_error("Failed to read extended attributes"))?;

        // Attributes that are behind the inode, and the place for them.
        let (mut inner, mut was_inner) = (Vec::new(), false);
        let behind = xattr::behind(raw)?;
        if let Some(start) = behind {
            (inner, was_inner) = edit.others(&raw[start..], 0)?;
        }
        let place = behind.map(|start| start - 4).or_else(|| xattr::area(raw)).map_or(&[][..], |start| &raw[start..]);
        let area = &mut area[..place.len()];
        let (mut outer, mut was_outer) = (Vec::new(), false);
        if old.i_file_acl != 0 {
            self.attributes_block(&old, block)?;
            (outer, was_outer) = edit.others(block, HEADER)?;
        }

        // The new one goes behind the inode if it can, and otherwise into the block.
        let mut item = edit.item();
        if let Some(item) = item.take_if(|_| !area.is_empty()) {
            inner.try_reserve(1).map_err(|_| NO_MEMORY)?;
            inner.push(item);
        }
        if !area.is_empty() && !fill_area(area, &inner) {
            // Only what is new has no room.
            item = inner.pop();
            if !fill_area(area, &inner) {
                return Err(xattr::DAMAGED);
            }
        }
        let is_outer = item.is_some();
        if !was_inner && (is_outer || edit.value.is_none()) {
            area.copy_from_slice(place);
        }
        if let Some(item) = item {
            outer.try_reserve(1).map_err(|_| NO_MEMORY)?;
            outer.push(item);
        }
        outer.sort_unstable_by(|one, other| one.order().cmp(&other.order()));
        if !outer.is_empty() && !xattr::fill_block(block_after, outer.iter().copied()) {
            return Err(NO_ROOM);
        }

        let sharers = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        // Whether the block's own write is all that there is to change, or is one step
        // with the inode's.
        let is_one = self.device.is_journaled() || (place == &*area && old.i_mode == new.i_mode);
        let fate = match (outer.is_empty(), old.i_file_acl) {
            (true, 0) => Fate::Stays,
            _ if !was_outer && !is_outer => Fate::Stays,
            (true, _) => Fate::Goes,
            (false, 0) => Fate::Moves,
            _ if sharers <= 1 && is_one => Fate::Changes,
            _ => Fate::Moves,
        };
        let plan = Plan { ino, old, new, area: (!area.is_empty()).then_some(&*area), block, sharers };
        let result = self.write_attributes(&plan, fate, block_after);
        // A full disk has no block for a moment, which is no reason to keep what is to go.
        if fate == Fate::Moves && edit.value.is_none() && sharers <= 1 && result == Err("No free blocks available") {
            return self.write_attributes(&plan, Fate::Changes, block_after);
        }
        result
    }

    fn write_attributes(&mut self, plan: &Plan<'_>, fate: Fate, contents: &mut [u8]) -> Result<(), &'static str> {
        let (old, mut new, was) = (plan.old, plan.new, plan.old.i_file_acl);
        let (mut groups, mut superblock) = (Vec::new(), self.superblock);
        let mut claim = None;
        match fate {
            Fate::Stays => {}
            Fate::Changes => xattr::finish(&superblock, was, contents),
            Fate::Moves => {
                groups = copy(&self.block_groups)?;
                let claimed = block_group::claim(self.device.as_ref(), &superblock, &mut groups, false)?;
                superblock.decrement_free_blocks();
                new.i_file_acl = claimed.number;
                new.add_blocks(&superblock, i64::from(was == 0));
                xattr::finish(&superblock, claimed.number, contents);
                claim = Some(claimed);
            }
            Fate::Goes => {
                new.i_file_acl = 0;
                new.add_blocks(&superblock, -1);
            }
        }
        let leaves = was != 0 && matches!(fate, Fate::Moves | Fate::Goes);
        let mut left = Vec::new();
        if leaves && plan.sharers > 1 {
            left = copy(plan.block)?;
            left[4..8].copy_from_slice(&(plan.sharers - 1).to_le_bytes());
            xattr::finish(&superblock, was, &mut left);
        } else if leaves && self.device.is_journaled() {
            // What could still be refused comes before the first change.
            block_group::read_maps(self.device.as_ref(), &[was], &superblock, &self.block_groups)?;
        }

        let mut writes = Vec::new();
        writes.try_reserve_exact(5).map_err(|_| NO_MEMORY)?;
        if let Some(claim) = &claim {
            writes.push(Write::Block { role: Role::Taken, block: claim.bitmap, old: &claim.old, new: &claim.new, seed: None });
            writes.push(Write::Counts { superblock: &superblock, groups: &groups });
            writes.push(Write::Fresh { block: claim.number, new: contents });
        } else if fate == Fate::Changes {
            writes.push(Write::Block { role: Role::Alone, block: was, old: plan.block, new: contents, seed: None });
        }
        writes.push(match plan.area {
            Some(area) => Write::Attributes { ino: plan.ino, old, new, area },
            None => Write::Inode { ino: plan.ino, old, new },
        });
        if !left.is_empty() {
            writes.push(Write::Block { role: Role::Alone, block: was, old: plan.block, new: &left, seed: None });
        }
        self.commit_writes(&writes, "Failed to write inode")?;
        if claim.is_some() {
            self.superblock = superblock;
            self.block_groups = groups;
        }
        if leaves && left.is_empty() {
            // Nobody gets the block before the disk has an inode without it. With a
            // journal the two are one step.
            if !self.device.is_journaled() {
                if let Err(error) = self.sync() {
                    reclaim::hold_surely(self.device.as_ref(), false, was);
                    return Err(error);
                }
            }
            self.release_attributes(was);
        }
        Ok(())
    }
}

/// An inode before and after, with what is to be behind it if it has a place for
/// attributes, and its block before with the number of inodes that have that.
struct Plan<'a> {
    ino: u32,
    old: Ext2Inode,
    new: Ext2Inode,
    area: Option<&'a [u8]>,
    block: &'a [u8],
    sharers: u32,
}

/// All of the place behind an inode, which is empty without any attribute.
fn fill_area(area: &mut [u8], items: &[Item<'_>]) -> bool {
    let (magic, rest) = area.split_at_mut(4);
    magic.copy_from_slice(&if items.is_empty() { 0 } else { xattr::MAGIC }.to_le_bytes());
    xattr::fill(rest, 0, items.iter().copied(), false)
}
