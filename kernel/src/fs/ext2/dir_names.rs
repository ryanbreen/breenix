//! Which block of a large directory holds a name, and which has room for one.
//!
//! A directory's records are in no order, so to find a name, or to learn that
//! there is none, is to read all of them, and a program that makes or removes
//! many files in one directory reads it whole for each. The mount therefore
//! remembers a few large directories: for each name a hash and the block that
//! the name is in, and for each block the room of its emptiest record.
//!
//! What is remembered only says where to look. A block is read before anything
//! is taken from it, so an entry whose name has gone costs a read and does no
//! harm. A name that is missing would do harm: whoever changes the records of a
//! directory either says what changed or has the directory forgotten.
use super::{dir, file, Ext2Fs, Ext2Inode};
use crate::block::BlockError;
use crate::sync::SpinLock;
use alloc::vec::Vec;

/// The directories remembered at a time.
const KEPT: usize = 8;
/// A smaller directory is read whole.
const LEAST: usize = 3;
/// The most entries of a table, 2 MB: a larger directory is read whole.
const MOST: usize = 1 << 18;
/// More blocks than this with names of one hash: the directory is read whole.
const PLACES: usize = 4;

/// Part of a directory: whole blocks, from byte `base` of it.
pub(super) struct Records {
    pub base: usize,
    pub data: Vec<u8>,
}

pub(super) struct DirNames(SpinLock<Vec<Names>>);

/// One directory, known by its first block, which no other can have. One that
/// ext4 maps by extents has no such number in its inode, and is read whole. A new
/// directory that gets the first block of one that is gone has it forgotten.
pub(super) struct Names {
    first: u32,
    /// A hash, and a block of the directory plus 1. 0 is a free place.
    table: Vec<(u32, u32)>,
    used: usize,
    room: Vec<u16>,
}

/// Where to look for a name, and the first block with room for it.
struct Places {
    blocks: [u32; PLACES],
    count: usize,
    room: Option<usize>,
}

fn hash(name: &[u8]) -> u32 {
    let hash = name.iter().fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193));
    (hash ^ (hash >> 15)).wrapping_mul(0x2c1b_3c6d)
}

impl Names {
    /// None when the records are damaged or memory is short.
    /// `lost` bytes of a block are no room once the directory is changed.
    fn read(first: u32, data: &[u8], block_size: usize, lost: u16) -> Option<Self> {
        let count = dir::raw_entries(data).try_fold(0usize, |count, entry| entry.ok().map(|_| count + 1))?;
        let size = (count * 2).next_power_of_two().max(256);
        if size > MOST {
            return None;
        }
        let (mut table, mut room) = (Vec::new(), Vec::new());
        table.try_reserve_exact(size).ok()?;
        table.resize(size, (0, 0));
        room.try_reserve_exact(data.len() / block_size + 1).ok()?;
        room.extend(data.chunks(block_size).map(|block| dir::most_room(block).saturating_sub(lost)));
        let mut names = Self { first, table, used: 0, room };
        for entry in dir::raw_entries(data) {
            let entry = entry.ok()?;
            names.insert(hash(entry.name), (entry.offset / block_size) as u32).then_some(())?;
        }
        Some(names)
    }

    /// The places of `hash`, and then the free one that ends them.
    fn places(&self, hash: u32) -> impl Iterator<Item = usize> + '_ {
        let mask = self.table.len() - 1;
        (0..self.table.len()).map(move |step| (hash as usize + step) & mask)
    }

    /// False when the table is too full: it then misses the name.
    fn insert(&mut self, hash: u32, block: u32) -> bool {
        if (self.used + 1) * 4 > self.table.len() * 3 {
            return false;
        }
        let place = self.places(hash).find(|at| self.table[*at] == (hash, block + 1) || self.table[*at].1 == 0);
        let Some(place) = place else { return false };
        self.used += usize::from(self.table[place].1 == 0);
        self.table[place] = (hash, block + 1);
        true
    }

    /// None when too many blocks may hold the name.
    fn look(&self, name: &[u8]) -> Option<Places> {
        let need = dir::required_entry_size(name.len());
        let mut found = Places { blocks: [0; PLACES], count: 0, room: None };
        let hash = hash(name);
        for at in self.places(hash) {
            let (held, block) = self.table[at];
            if block == 0 {
                break;
            }
            if held == hash {
                *found.blocks.get_mut(found.count)? = block - 1;
                found.count += 1;
            }
        }
        found.room = self.room.iter().position(|room| usize::from(*room) >= need);
        Some(found)
    }

    /// Block `block` now holds `data`, with `name` in it if there is a new one.
    /// False when the directory has to be forgotten.
    fn changed(&mut self, block: usize, data: &[u8], name: Option<&[u8]>) -> bool {
        let Some(room) = self.room.get_mut(block) else { return false };
        *room = dir::most_room(data);
        name.is_none_or(|name| self.insert(hash(name), block as u32))
    }
}

impl DirNames {
    pub(super) const fn new() -> Self {
        Self(SpinLock::new(Vec::new()))
    }

    /// Take the directory out, for a change that puts it back or that nobody
    /// describes.
    pub(super) fn take(&self, dir: &Ext2Inode) -> Option<Names> {
        let first = { dir.i_block }[0];
        let mut kept = self.0.lock();
        let at = kept.iter().position(|names| names.first == first)?;
        Some(kept.remove(at))
    }

    pub(super) fn forget_block(&self, first: u32) {
        let mut kept = self.0.lock();
        let gone = kept.iter().position(|names| names.first == first).map(|at| kept.remove(at));
        drop(kept);
        drop(gone);
    }

    /// The last one put here is the last one to go.
    fn put(&self, names: Names) {
        let mut kept = self.0.lock();
        let gone = if kept.iter().any(|held| held.first == names.first) || kept.try_reserve(1).is_err() {
            Some(names)
        } else {
            let old = (kept.len() == KEPT).then(|| kept.remove(0));
            kept.push(names);
            old
        };
        drop(kept);
        drop(gone);
    }

    /// The change that `names` was taken out for was written: block `block`
    /// holds `data`.
    pub(super) fn put_changed(&self, names: Option<Names>, block: usize, data: &[u8], name: Option<&[u8]>) {
        if let Some(mut names) = names {
            if names.changed(block, data, name) {
                self.put(names);
            }
        }
    }

    /// A name was removed: `records` are now `image`.
    pub(super) fn put_removed(&self, names: Option<Names>, records: &Records, image: &[u8], size: usize) {
        let mut blocks = records.data.chunks(size).zip(image.chunks(size));
        if let Some(block) = blocks.position(|(old, new)| old != new) {
            self.put_changed(names, records.base / size + block, &image[block * size..][..size], None);
        }
    }

    /// The directory got one more block, `block`, which holds no name.
    pub(super) fn grew(&self, dir: &Ext2Inode, block: usize, data: &[u8]) {
        if let Some(mut names) = self.take(dir) {
            if names.room.len() == block && names.room.try_reserve(1).is_ok() {
                names.room.push(dir::most_room(data));
                self.put(names);
            }
        }
    }
}

impl Ext2Fs {
    /// None when the directory has to be read whole.
    fn places_of(&self, inode: &Ext2Inode, name: &[u8]) -> Option<Places> {
        let size = self.superblock.block_size();
        let blocks = usize::try_from(inode.size()).ok()? / size;
        let first = { inode.i_block }[0];
        if blocks < LEAST || !inode.is_dir() || first == 0 || inode.has_extents(&self.superblock) {
            return None;
        }
        let look = || {
            let kept = self.dir_names.0.lock();
            let names = kept.iter().find(|names| names.first == first)?;
            Some((names.room.len() == blocks).then(|| names.look(name)).flatten())
        };
        if let Some(found) = look() {
            return found;
        }
        // The smallest record of a name takes 12 bytes, and a table has two
        // places for each: most directories too large for one end here.
        if blocks * size > MOST * 128 {
            return None;
        }
        let data = self.read_directory(inode).ok()?;
        // A block without the place for a checksum gets it with the change (`drop_index`).
        let is_short = inode.i_flags & super::EXT2_INDEX_FL != 0 || !super::folders::have_ends(&data, 0, size);
        let lost = if self.superblock.seed().is_some() && is_short { 12 } else { 0 };
        self.dir_names.put(Names::read(first, &data, size, lost)?);
        look().flatten()
    }

    fn directory_block(&self, inode: &Ext2Inode, block: usize) -> Result<Vec<u8>, &'static str> {
        let size = self.superblock.block_size();
        let read = || {
            let index = u32::try_from(block).map_err(|_| BlockError::IoError)?;
            let at = file::get_block_num(self.device.as_ref(), inode, &self.superblock, index)?.ok_or(BlockError::IoError)?;
            let mut data = Vec::new();
            data.try_reserve_exact(size).map_err(|_| BlockError::OutOfMemory)?;
            data.resize(size, 0);
            file::read_ext2_block(self.device.as_ref(), at, size, &mut data)?;
            Ok(data)
        };
        read().map_err(|error| match error {
            BlockError::OutOfMemory => "No memory for directory data",
            _ => "Failed to read directory data",
        })
    }

    /// The inode that `name` names in the directory, and the records around it.
    pub(super) fn find_records(&self, inode: &Ext2Inode, name: &[u8]) -> Result<Option<(u32, Records)>, &'static str> {
        let Some(places) = self.places_of(inode, name) else {
            let data = self.read_directory(inode)?;
            return Ok(dir::find_inode_bytes(&data, name)?.map(|ino| (ino, Records { base: 0, data })));
        };
        for block in &places.blocks[..places.count] {
            let data = self.directory_block(inode, *block as usize)?;
            if let Some(ino) = dir::find_inode_bytes(&data, name)? {
                return Ok(Some((ino, Records { base: *block as usize * self.superblock.block_size(), data })));
            }
        }
        Ok(None)
    }

    /// Records of the directory with room for `name`, or its end when no record
    /// has room (`make_directory_room`). None when the name exists.
    pub(super) fn records_for(&self, inode: &Ext2Inode, name: &[u8]) -> Result<Option<Records>, &'static str> {
        let Some(places) = self.places_of(inode, name) else {
            let data = self.read_directory(inode)?;
            let found = dir::find_inode_bytes(&data, name)?;
            return Ok(found.is_none().then_some(Records { base: 0, data }));
        };
        for block in &places.blocks[..places.count] {
            if dir::find_inode_bytes(&self.directory_block(inode, *block as usize)?, name)?.is_some() {
                return Ok(None);
            }
        }
        Ok(Some(match places.room {
            Some(block) => Records { base: block * self.superblock.block_size(), data: self.directory_block(inode, block)? },
            None => Records { base: inode.size() as usize, data: Vec::new() },
        }))
    }
}
