//! The device of a FAT filesystem by bytes, and the copy of its tables and
//! directories that changes are made in.
//!
//! A change to a table or a directory is made in a page here, and `flush` puts
//! the changed sectors on the disk: the tables first, so that a crash between
//! the two leaves clusters that no file has, and not a file whose clusters are
//! free. What a file holds is never here: it goes straight to the device.

use super::shape::Shape;
use crate::block::{BlockDevice, BlockError};
use crate::fs::errno::Errno;
use crate::syscall::errno::*;
use alloc::{boxed::Box, vec::Vec};

/// The unit of the changes, and the smallest sector of the format.
const SECTOR: usize = 512;
const PAGE: usize = 4096;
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
}

impl Disk {
    pub fn new(device: Box<dyn BlockDevice>) -> Result<Self, Errno> {
        let block = device.block_size();
        if !block.is_power_of_two() || block > PAGE {
            return Err(Errno(EINVAL));
        }
        let size = device.num_blocks().saturating_mul(block as u64);
        Ok(Self { device, block, size })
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

    pub fn flush(&self) -> Result<(), Errno> {
        self.device.flush().map_err(failed)
    }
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
}

impl Pages {
    pub const fn new() -> Self {
        Self { pages: Vec::new(), clock: 0, last: 0 }
    }


    fn page(&mut self, disk: &Disk, shape: &Shape, number: u64) -> Result<&mut Page, Errno> {
        self.clock += 1;
        let at = match self.pages.get(self.last) {
            Some(page) if page.number == number => self.last,
            _ => match self.pages.binary_search_by_key(&number, |page| page.number) {
                Ok(at) => at,
                Err(_) => {
                    if self.pages.len() >= KEEP {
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

    /// Give up the pages that were not used for the longest time.
    fn shed(&mut self, disk: &Disk, shape: &Shape) -> Result<(), Errno> {
        self.flush(disk, shape)?;
        let mut ages = Vec::new();
        ages.try_reserve_exact(self.pages.len()).map_err(no_memory)?;
        ages.extend(self.pages.iter().map(|page| page.used));
        ages.sort_unstable();
        let oldest = ages[SPARE.min(ages.len() - 1)];
        self.pages.retain(|page| page.used >= oldest);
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

    /// Put the changes on the disk. After an error they are still here.
    pub fn flush(&mut self, disk: &Disk, shape: &Shape) -> Result<(), Errno> {
        for tables in [true, false] {
            for page in self.pages.iter_mut().filter(|page| page.dirty != 0) {
                let start = page.number * PAGE as u64;
                let mut sector = 0;
                while sector < PAGE / SECTOR {
                    let first = sector;
                    let kind = |sector: usize| {
                        page.dirty & 1 << sector != 0 && shape.in_table(start + (sector * SECTOR) as u64) == tables
                    };
                    while sector < PAGE / SECTOR && kind(sector) {
                        sector += 1;
                    }
                    if first == sector {
                        sector += 1;
                        continue;
                    }
                    let at = start + (first * SECTOR) as u64;
                    let bytes = &page.bytes[first * SECTOR..sector * SECTOR];
                    disk.write(at, bytes)?;
                    if tables {
                        for copy in shape.copies() {
                            disk.write(at + copy, bytes)?;
                        }
                    }
                    for done in first..sector {
                        page.dirty &= !(1 << done);
                    }
                }
            }
        }
        Ok(())
    }
}
