//! A directory: 32-byte entries one behind the other (Microsoft FAT
//! Specification, sections 6 and 7). The list of what is in it stays in memory
//! while it is in use; the names are read again when one is asked for.

use super::disk::no_memory;
use super::entry::{Entry, DIRECTORY, LABEL, LONG, LONG_MASK};
use super::name::{self, Long, Shown};
use super::table::{Chain, Volume};
use crate::fs::errno::Errno;
use crate::syscall::errno::*;
use alloc::vec::Vec;

pub const SIZE: u64 = 32;
/// "The maximum valid directory size is 2^21 bytes."
pub const LONGEST: u64 = 1 << 21;

#[derive(Clone, Copy, Debug)]
pub struct Item {
    /// The first of its entries, and the last, which is the short one.
    pub first: u32,
    pub slot: u32,
    long_hash: u32,
    short_hash: u32,
    /// None for the volume's label, `.`, and `..`.
    pub directory: Option<bool>,
}

/// The entries of a directory.
pub struct Dir {
    pub items: Vec<Item>,
    /// The first entry behind which nothing was ever stored.
    end: u32,
    /// As many as it has room for.
    slots: u32,
    pub subdirectories: u32,
}

/// Where entry `slot` of a directory is on the disk.
fn place(volume: &Volume, chain: Option<&Chain>, slot: u32) -> Result<u64, Errno> {
    let at = slot as u64 * SIZE;
    match chain {
        Some(chain) => chain.place(&volume.shape, at).map(|(place, _)| place).ok_or(Errno(EIO)),
        None if slot < volume.shape.root_entries => Ok(volume.shape.root + at),
        None => Err(Errno(EIO)),
    }
}

/// A directory with its clusters: none for the root of FAT12 and FAT16.
pub struct Place<'a> {
    pub volume: &'a mut Volume,
    pub chain: Option<&'a mut Chain>,
}

impl Place<'_> {
    pub fn at(&self, slot: u32) -> Result<u64, Errno> {
        place(self.volume, self.chain.as_deref(), slot)
    }

    fn slots(&self) -> u32 {
        match &self.chain {
            Some(chain) => (chain.count() as u64 * self.volume.shape.cluster as u64 / SIZE).min(LONGEST / SIZE) as u32,
            None => self.volume.shape.root_entries,
        }
    }

    pub fn entry(&mut self, slot: u32) -> Result<Entry, Errno> {
        let at = self.at(slot)?;
        self.volume.entry(at)
    }

    fn set(&mut self, slot: u32, entry: &Entry) -> Result<(), Errno> {
        let at = self.at(slot)?;
        self.volume.set_entry(at, entry)
    }

    /// Read all of the directory.
    pub fn read(&mut self, shown: Shown) -> Result<Dir, Errno> {
        let slots = self.slots();
        let mut dir = Dir { items: Vec::new(), end: slots, slots, subdirectories: 0 };
        let mut long = Long::new();
        for slot in 0..slots {
            let entry = self.entry(slot)?;
            match entry.0[0] {
                0 => {
                    dir.end = slot;
                    break;
                }
                0xe5 => {
                    long.clear();
                    continue;
                }
                _ if entry.attributes() & LONG_MASK == LONG => {
                    long.add(&entry.0);
                    continue;
                }
                _ => {}
            }
            let named = long.name(&entry.0)?;
            let first = slot - if named.is_some() { long.parts as u32 } else { 0 };
            long.clear();
            let short = name::short(&entry.0, shown)?;
            // A name that no path can have is no name.
            let hidden = entry.attributes() & LABEL != 0 || matches!(&short[..], b"" | b"." | b"..");
            let item = Item {
                first,
                slot,
                long_hash: name::hash(named.as_deref().unwrap_or(&short)),
                short_hash: name::hash(&short),
                directory: (!hidden).then_some(entry.attributes() & DIRECTORY != 0),
            };
            dir.subdirectories += (item.directory == Some(true)) as u32;
            dir.items.try_reserve(1).map_err(no_memory)?;
            dir.items.push(item);
        }
        Ok(dir)
    }

    /// The name of an item, and its entry.
    pub fn name(&mut self, item: &Item, shown: Shown) -> Result<(Vec<u8>, Entry), Errno> {
        let mut long = Long::new();
        for slot in item.first..item.slot {
            long.add(&self.entry(slot)?.0);
        }
        let entry = self.entry(item.slot)?;
        match long.name(&entry.0)? {
            Some(name) => Ok((name, entry)),
            None => Ok((name::short(&entry.0, shown)?, entry)),
        }
    }

    /// The item called `name`, by its long name or its short one.
    pub fn find(&mut self, dir: &Dir, name: &[u8], shown: Shown) -> Result<Option<usize>, Errno> {
        if core::str::from_utf8(name).is_err() {
            return Ok(None);
        }
        let hash = name::hash(name);
        for (at, item) in dir.items.iter().enumerate() {
            if item.directory.is_none() || item.long_hash != hash && item.short_hash != hash {
                continue;
            }
            let (long, entry) = self.name(item, shown)?;
            if name::same(&long, name) || name::same(&name::short(&entry.0, shown)?, name) {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }

    /// Give the file or directory of `entry` the name `name`, which is absent,
    /// and return its item's index. The attributes, times, and place are those
    /// of `entry`.
    pub fn add(&mut self, dir: &mut Dir, name: &[u8], mut entry: Entry, shown: Shown) -> Result<usize, Errno> {
        let units = name::units(name)?;
        let mut failed = Ok(());
        let (short, needs_long) = name::shorten(name, |short| {
            let mut probe = [0; 32];
            probe[..11].copy_from_slice(short);
            let taken = name::short(&probe, shown).and_then(|short| self.find(dir, &short, shown));
            match taken {
                Ok(found) => found.is_some(),
                Err(error) => {
                    failed = Err(error);
                    false
                }
            }
        })?;
        failed?;
        entry.0[..11].copy_from_slice(&short);
        entry.0[12] = 0;
        let long = if needs_long { &units[..] } else { &[] };
        let count = long.len().div_ceil(name::PART) as u32 + 1;
        dir.items.try_reserve(1).map_err(no_memory)?;
        let (first, index) = self.room(dir, count)?;
        let slot = first + (count - 1);
        // What is behind the last entry ever stored is free only if a zero
        // says so. The zeros are on the disk before the entry is, which may
        // end where a sector does.
        if slot >= dir.end {
            for behind in dir.end + 1..(slot + 2).min(dir.slots) {
                if self.entry(behind)?.0[0] != 0 {
                    let at = self.at(behind)?;
                    self.volume.disk.write(at, &[0; 32])?;
                    self.set(behind, &Entry([0; 32]))?;
                }
            }
            dir.end = slot + 1;
        }
        for (part, at) in name::parts(long, name::sum(&short)).zip(first..) {
            self.set(at, &Entry(part))?;
        }
        self.set(slot, &entry)?;
        let short = name::short(&entry.0, shown)?;
        let item = Item {
            first,
            slot,
            long_hash: name::hash(if needs_long { name } else { &short }),
            short_hash: name::hash(&short),
            directory: Some(entry.is_directory()),
        };
        dir.subdirectories += entry.is_directory() as u32;
        dir.items.insert(index, item);
        Ok(index)
    }

    /// The first of `count` entries from `from` on, and before `end`, that
    /// nothing uses here and on the disk.
    fn unused(&self, from: u32, end: u32, count: u32) -> Result<Option<u32>, Errno> {
        let mut first = from;
        if self.volume.has_going() && end.saturating_sub(from) >= count {
            for slot in from..end {
                if slot - first == count {
                    break;
                }
                if self.volume.is_going(self.at(slot)?) {
                    first = slot + 1;
                }
            }
        }
        Ok((end.saturating_sub(first) >= count).then_some(first))
    }

    /// `count` entries that nothing uses, and where the item goes in the list.
    fn room(&mut self, dir: &mut Dir, count: u32) -> Result<(u32, usize), Errno> {
        let mut free = 0;
        for (index, item) in dir.items.iter().enumerate() {
            if let Some(first) = self.unused(free, item.first, count)? {
                return Ok((first, index));
            }
            free = item.slot + 1;
        }
        if let Some(first) = self.unused(free, dir.slots, count)? {
            return Ok((first, dir.items.len()));
        }
        if self.volume.has_going() {
            // Those that go make room.
            self.volume.commit()?;
            return self.room(dir, count);
        }
        if free + count > dir.slots {
            let need = (free + count) as u64 * SIZE;
            let Some(chain) = self.chain.as_deref_mut().filter(|_| need <= LONGEST) else {
                return Err(Errno(ENOSPC));
            };
            let volume = &mut *self.volume;
            let size = volume.shape.cluster as u64;
            let before = chain.count();
            let clusters = need.div_ceil(size) as u32;
            volume.grow(chain, clusters)?;
            // A new cluster is all zeros before anyone reads it.
            let zeroed = (before..chain.count()).try_for_each(|index| {
                let (at, _) = chain.place(&volume.shape, index as u64 * size).ok_or(Errno(EIO))?;
                volume.pages.forget(at, size);
                volume.disk.zero(at, size)
            });
            if zeroed.is_err() || chain.count() < clusters {
                volume.cut(chain, before)?;
                return zeroed.and(Err(Errno(ENOSPC)));
            }
            dir.slots = self.slots();
        }
        Ok((free, dir.items.len()))
    }

    /// Take an item out of the directory. With `last`, the disk keeps it until
    /// every other change of a directory is there: its file has another name, or
    /// what was in it has.
    pub fn remove(&mut self, dir: &mut Dir, index: usize, last: bool) -> Result<(), Errno> {
        let item = *dir.items.get(index).ok_or(Errno(EIO))?;
        // The short entry goes first: parts of a long name without one are
        // nothing.
        for slot in (item.first..=item.slot).rev() {
            let mut entry = self.entry(slot)?;
            if last {
                let at = self.at(slot)?;
                self.volume.goes_last(at, entry.0[0])?;
            }
            entry.0[0] = 0xe5;
            self.set(slot, &entry)?;
        }
        dir.subdirectories -= (item.directory == Some(true)) as u32;
        dir.items.remove(index);
        Ok(())
    }

    /// Let `..` lead to another directory.
    pub fn set_parent(&mut self, parent: u32) -> Result<(), Errno> {
        let mut entry = self.entry(1)?;
        if entry.0[..11] == *b"..         " {
            entry.set_cluster(parent);
            self.set(1, &entry)?;
        }
        Ok(())
    }
}

/// Make the cluster at `at` that of a new directory, on the disk, before an
/// entry names it: `.` and `..` (section 6.5), and zeros. `parent` is 0 for the
/// root.
pub fn begin(volume: &mut Volume, at: u64, own: &Entry, parent: u32) -> Result<(), Errno> {
    let length = volume.shape.cluster as u64;
    volume.pages.forget(at, length);
    volume.disk.zero(at, length)?;
    let mut dot = *own;
    dot.0[..12].copy_from_slice(b".          \x10");
    let mut dots = dot;
    dots.0[1] = b'.';
    dots.set_cluster(parent);
    for (at, entry) in [(at, dot), (at + SIZE, dots)] {
        volume.disk.write(at, &entry.0)?;
        // A page that has these bytes and others has them as zeros.
        volume.set_entry(at, &entry)?;
    }
    Ok(())
}

impl Dir {
    pub fn is_empty(&self) -> bool {
        self.items.iter().all(|item| item.directory.is_none())
    }
}
