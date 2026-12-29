//! The device of a FAT filesystem by bytes, and the copy of its tables and
//! directories that changes are made in.
//!
//! A change to a table or a directory is made in a page here, and `flush` puts
//! the changed sectors of one of the two on the disk, in the order that
//! `Volume::commit` has. What a file holds is never here: it goes straight to
//! the device.

use super::shape::Shape;
use crate::block::{BlockDevice, BlockError};
use crate::fs::errno::Errno;
use crate::syscall::errno::*;
use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

/// The unit of the changes, and the smallest sector of the format.
const SECTOR: usize = 512;
const PAGE: usize = 4096;
const SECTORS: usize = PAGE / SECTOR;
/// Pages kept, and how many go when there are more.
const KEEP: usize = 512;
const SPARE: usize = 128;
/// Bytes of one transfer that needs a buffer here.
pub const PIECE: usize = 64 * 1024;

pub fn no_memory<E>(_: E) -> Errno {
    Errno(ENOMEM)
}

fn failed(error: BlockError) -> Errno {
    Errno(match error {
        BlockError::OutOfMemory => ENOMEM,
        BlockError::KillClaimed => EINTR,
        BlockError::NoSpace => ENOSPC,
        _ => EIO,
    })
}

/// `length` bytes of zero.
pub fn buffer(length: usize) -> Result<Vec<u8>, Errno> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(no_memory)?;
    bytes.resize(length, 0);
    Ok(bytes)
}

pub struct Disk {
    device: Box<dyn BlockDevice>,
    block: usize,
    size: u64,
    /// Something was written since the last flush.
    unsettled: AtomicBool,
}

impl Disk {
    pub fn new(device: Box<dyn BlockDevice>) -> Result<Self, Errno> {
        let block = device.block_size();
        if !block.is_power_of_two() || block > PAGE {
            return Err(Errno(EINVAL));
        }
        let size = device.num_blocks().saturating_mul(block as u64);
        Ok(Self { device, block, size, unsettled: AtomicBool::new(false) })
    }

    pub fn device(&self) -> &dyn BlockDevice {
        self.device.as_ref()
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The caller checked its numbers; this is the last look at them.
    fn within(&self, at: u64, length: usize) -> Result<(), Errno> {
        match at.checked_add(length as u64) {
            Some(end) if end <= self.size => Ok(()),
            _ => Err(Errno(EIO)),
        }
    }

    /// Run `whole` on the part of `length` bytes at `at` that is whole blocks,
    /// and `part` on what is left at either end: the block, where in it, and
    /// where in the bytes.
    fn pieces(
        &self,
        at: u64,
        length: usize,
        mut part: impl FnMut(u64, core::ops::Range<usize>, usize) -> Result<(), Errno>,
        mut whole: impl FnMut(u64, usize, usize) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.within(at, length)?;
        let size = self.block as u64;
        let mut done = 0;
        while done < length {
            let (block, within) = ((at + done as u64) / size, ((at + done as u64) % size) as usize);
            let left = length - done;
            if within == 0 && left >= self.block {
                let count = left / self.block;
                whole(block, count, done)?;
                done += count * self.block;
            } else {
                let count = left.min(self.block - within);
                part(block, within..within + count, done)?;
                done += count;
            }
        }
        Ok(())
    }

    pub fn read(&self, at: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let (length, block) = (bytes.len(), self.block);
        let bytes = core::cell::RefCell::new(bytes);
        self.pieces(
            at,
            length,
            |number, range, to| {
                let mut one = [0; PAGE];
                self.device.read_block(number, &mut one[..block]).map_err(failed)?;
                bytes.borrow_mut()[to..to + range.len()].copy_from_slice(&one[range]);
                Ok(())
            },
            |number, count, to| {
                self.device.read_blocks(number, count, &mut bytes.borrow_mut()[to..to + count * block]).map_err(failed)
            },
        )
    }

    pub fn write(&self, at: u64, bytes: &[u8]) -> Result<(), Errno> {
        let block = self.block;
        self.unsettled.store(true, Ordering::Release);
        self.pieces(
            at,
            bytes.len(),
            |number, range, from| {
                let mut one = [0; PAGE];
                self.device.read_block_for_update(number, &mut one[..block]).map_err(failed)?;
                let length = range.len();
                one[range].copy_from_slice(&bytes[from..from + length]);
                self.device.write_block(number, &one[..block]).map_err(failed)
            },
            |number, count, from| {
                self.device.write_blocks(number, count, &bytes[from..from + count * block]).map_err(failed)
            },
        )
    }

    pub fn zero(&self, at: u64, length: u64) -> Result<(), Errno> {
        let zeros = buffer(length.min(PIECE as u64) as usize)?;
        let mut done = 0;
        while done < length {
            let count = (length - done).min(PIECE as u64);
            self.write(at + done, &zeros[..count as usize])?;
            done += count;
        }
        Ok(())
    }

    /// Let everything that was written reach the disk before what comes next.
    pub fn settle(&self) -> Result<(), Errno> {
        if self.unsettled.swap(false, Ordering::AcqRel) {
            self.device.flush().map_err(failed).inspect_err(|_| self.unsettled.store(true, Ordering::Release))?;
        }
        Ok(())
    }

    pub fn is_unsettled(&self) -> bool {
        self.unsettled.load(Ordering::Acquire)
    }
}

/// An entry that is gone here, but that the disk keeps for now.
pub struct Gone {
    pub at: u64,
    /// Its first byte on the disk.
    pub before: u8,
}

struct Page {
    number: u64,
    /// `Pages::clock` at the last use.
    used: u64,
    /// The changed sectors, a bit for each.
    dirty: u8,
    bytes: Vec<u8>,
}

/// The pages of tables and directories, by their place on the disk.
pub struct Pages {
    pages: Vec<Page>,
    clock: u64,
    last: usize,
    /// Nothing more is written.
    pub stopped: bool,
}

impl Pages {
    pub const fn new() -> Self {
        Self { pages: Vec::new(), clock: 0, last: 0, stopped: false }
    }

    pub fn is_dirty(&self) -> bool {
        self.pages.iter().any(|page| page.dirty != 0)
    }

    /// Whether the sector with byte `at` was changed and waits.
    pub fn owes_at(&self, at: u64) -> bool {
        let page = self.pages.binary_search_by_key(&(at / PAGE as u64), |page| page.number);
        page.is_ok_and(|page| self.pages[page].dirty & 1 << (at as usize % PAGE / SECTOR) != 0)
    }

    /// Whether a changed sector waits that is not a table's.
    pub fn owes_entries(&self, shape: &Shape) -> bool {
        self.owing(shape).next().is_some()
    }

    fn owing<'a>(&'a self, shape: &'a Shape) -> impl Iterator<Item = &'a Page> {
        self.pages.iter().filter(|page| (0..SECTORS).any(|sector| page.owes(sector, shape, false)))
    }

    /// Whether so many pages wait for a commit that it should come soon.
    pub fn is_full(&self, shape: &Shape) -> bool {
        self.pages.len() >= KEEP && self.owing(shape).count() > SPARE
    }

    fn page(&mut self, disk: &Disk, shape: &Shape, number: u64) -> Result<&mut Page, Errno> {
        self.clock += 1;
        let at = match self.pages.get(self.last) {
            Some(page) if page.number == number => self.last,
            _ => match self.pages.binary_search_by_key(&number, |page| page.number) {
                Ok(at) => at,
                Err(_) => {
                    if self.pages.len() >= KEEP && self.pages.len() % SPARE == 0 {
                        self.shed(disk, shape)?;
                    }
                    let start = number.checked_mul(PAGE as u64).filter(|start| *start < disk.size()).ok_or(Errno(EIO))?;
                    let mut bytes = buffer(PAGE)?;
                    let inside = (disk.size() - start).min(PAGE as u64) as usize;
                    disk.read(start, &mut bytes[..inside])?;
                    self.pages.try_reserve(1).map_err(no_memory)?;
                    let at = self.pages.partition_point(|page| page.number < number);
                    self.pages.insert(at, Page { number, used: 0, dirty: 0, bytes });
                    at
                }
            },
        };
        self.last = at;
        let page = &mut self.pages[at];
        page.used = self.clock;
        Ok(page)
    }

    /// Give up the pages that were not used for the longest time. The tables'
    /// may be written at any time; others that were changed stay.
    fn shed(&mut self, disk: &Disk, shape: &Shape) -> Result<(), Errno> {
        if !self.stopped {
            self.flush(disk, shape, true, &[])?;
        }
        let mut ages = Vec::new();
        ages.try_reserve_exact(self.pages.len()).map_err(no_memory)?;
        ages.extend(self.pages.iter().map(|page| page.used));
        ages.sort_unstable();
        let oldest = ages[SPARE.min(ages.len() - 1)];
        self.pages.retain(|page| page.used >= oldest || page.dirty != 0);
        Ok(())
    }

    /// `N` bytes at `at`, which lie in one sector.
    pub fn get<const N: usize>(&mut self, disk: &Disk, shape: &Shape, at: u64) -> Result<[u8; N], Errno> {
        let page = self.page(disk, shape, at / PAGE as u64)?;
        let from = (at % PAGE as u64) as usize;
        let bytes = page.bytes.get(from..from + N).ok_or(Errno(EIO))?;
        Ok(bytes.try_into().unwrap_or([0; N]))
    }

    /// Change bytes that lie in one sector.
    pub fn put(&mut self, disk: &Disk, shape: &Shape, at: u64, bytes: &[u8]) -> Result<(), Errno> {
        if at.checked_add(bytes.len() as u64).is_none_or(|end| end > disk.size()) {
            return Err(Errno(EIO));
        }
        let page = self.page(disk, shape, at / PAGE as u64)?;
        let from = (at % PAGE as u64) as usize;
        let place = page.bytes.get_mut(from..from + bytes.len()).ok_or(Errno(EIO))?;
        if place != bytes {
            place.copy_from_slice(bytes);
            page.dirty |= 1 << (from / SECTOR);
        }
        Ok(())
    }

    /// Forget what these bytes held: they are zero on the disk now, or a file's.
    pub fn forget(&mut self, at: u64, length: u64) {
        let end = at.saturating_add(length);
        let mut place = self.pages.partition_point(|page| (page.number + 1) * PAGE as u64 <= at);
        while let Some(page) = self.pages.get_mut(place).filter(|page| page.number * (PAGE as u64) < end) {
            let start = page.number * PAGE as u64;
            for sector in 0..PAGE / SECTOR {
                let place = start + (sector * SECTOR) as u64;
                if place >= at && place < end {
                    page.dirty &= !(1 << sector);
                    page.bytes[sector * SECTOR..(sector + 1) * SECTOR].fill(0);
                }
            }
            // A page that also has changes elsewhere stays. If these bytes are
            // a file's, nobody asks for them here until they are zero again.
            if page.dirty == 0 {
                self.pages.remove(place);
            } else {
                place += 1;
            }
        }
    }

    /// Put the changed sectors of the tables, or the others, on the disk. After an
    /// error they are still here, and so are the sectors of `gone`, whose
    /// entries stay on the disk as they were.
    pub fn flush(&mut self, disk: &Disk, shape: &Shape, tables: bool, gone: &[Gone]) -> Result<(), Errno> {
        let place = |pages: &[Page], at: usize| pages[at / SECTORS].number * PAGE as u64 + (at % SECTORS * SECTOR) as u64;
        let sectors = self.pages.len() * SECTORS;
        let mut run = Vec::new();
        let mut at = 0;
        while at < sectors {
            let page = &self.pages[at / SECTORS];
            if page.dirty == 0 {
                at = (at / SECTORS + 1) * SECTORS;
                continue;
            }
            if !page.owes(at % SECTORS, shape, tables) {
                at += 1;
                continue;
            }
            let (first, start) = (at, place(&self.pages, at));
            run.clear();
            while at < sectors
                && run.len() < PIECE
                && place(&self.pages, at) == start + run.len() as u64
                && self.pages[at / SECTORS].owes(at % SECTORS, shape, tables)
            {
                let from = at % SECTORS * SECTOR;
                run.try_reserve(SECTOR).map_err(no_memory)?;
                run.extend_from_slice(&self.pages[at / SECTORS].bytes[from..from + SECTOR]);
                at += 1;
            }
            let end = start + run.len() as u64;
            let kept = &gone[gone.partition_point(|gone| gone.at < start)..gone.partition_point(|gone| gone.at < end)];
            for gone in kept {
                run[(gone.at - start) as usize] = gone.before;
            }
            disk.write(start, &run)?;
            if tables {
                for copy in shape.copies() {
                    disk.write(start + copy, &run)?;
                }
            }
            let mut kept = kept.iter().map(|gone| (gone.at - start) as usize / SECTOR).peekable();
            for sector in first..at {
                if kept.next_if_eq(&(sector - first)).is_some() {
                    while kept.next_if_eq(&(sector - first)).is_some() {}
                } else {
                    self.pages[sector / SECTORS].dirty &= !(1 << (sector % SECTORS));
                }
            }
        }
        Ok(())
    }
}

impl Page {
    /// Whether a sector was changed, and is of a table or not, as asked.
    fn owes(&self, sector: usize, shape: &Shape, table: bool) -> bool {
        self.dirty & 1 << sector != 0 && shape.in_table(self.number * PAGE as u64 + (sector * SECTOR) as u64) == table
    }
}
