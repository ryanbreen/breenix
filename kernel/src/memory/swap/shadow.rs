//! Where one address space's swapped pages are. Compiled unchanged by
//! `tools/swap-host-tests`.
//!
//! A swapped page has no hardware entry: to the page tables it is an absent
//! page like any other, and the walkers of both architectures need no rule for
//! it. This table, part of the page table (`ProcessPageTable::swapped`) and
//! under the same lock, says where the page is. An address space without
//! swapped pages has no chunks, and asking it costs one test.
//!
//! Each entry owns one reference to its slot. Whoever takes an entry out gives
//! that reference up.

use super::areas::Entry;
use alloc::boxed::Box;
use alloc::vec::Vec;

const PAGE_SHIFT: u32 = 12;
/// A chunk covers what one last-level page table does: 512 pages, 2 MiB.
const CHUNK_SHIFT: u32 = 21;
const CHUNK_PAGES: usize = 1 << (CHUNK_SHIFT - PAGE_SHIFT);

pub type Chunk = [u64; CHUNK_PAGES];

struct Region {
    /// The address over `1 << CHUNK_SHIFT`.
    number: u64,
    held: u16,
    entries: Box<Chunk>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoMemory;

#[derive(Default)]
pub struct Shadow {
    /// In address order. A region is kept only while it holds an entry.
    regions: Vec<Region>,
    pages: u64,
}

fn place(address: u64) -> (u64, usize) {
    (address >> CHUNK_SHIFT, (address >> PAGE_SHIFT) as usize % CHUNK_PAGES)
}

/// An empty chunk, for `insert` to use when the frames have run out.
pub fn chunk() -> Option<Box<Chunk>> {
    let chunk = Box::<Chunk>::try_new_zeroed().ok()?;
    // SAFETY: zeros are a valid array of integers.
    Some(unsafe { chunk.assume_init() })
}

impl Shadow {
    pub const fn new() -> Self {
        Self { regions: Vec::new(), pages: 0 }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// The pages this space has in swap.
    pub fn pages(&self) -> u64 {
        self.pages
    }

    fn region(&self, number: u64) -> Result<usize, usize> {
        self.regions.binary_search_by_key(&number, |region| region.number)
    }

    pub fn get(&self, address: u64) -> Option<Entry> {
        if self.is_empty() {
            return None;
        }
        let (number, index) = place(address);
        Entry::from_word(self.regions[self.region(number).ok()?].entries[index])
    }

    /// Record that the page at `address` is at `entry`. A page has one entry.
    /// `spare` is used, and taken, only when a chunk is needed.
    pub fn insert(&mut self, address: u64, entry: Entry, spare: &mut Option<Box<Chunk>>) -> Result<(), NoMemory> {
        let (number, index) = place(address);
        let at = match self.region(number) {
            Ok(at) => at,
            Err(at) => {
                self.regions.try_reserve(1).map_err(|_| NoMemory)?;
                let entries = spare.take().or_else(chunk).ok_or(NoMemory)?;
                self.regions.insert(at, Region { number, held: 0, entries });
                at
            }
        };
        let region = &mut self.regions[at];
        assert!(region.entries[index] == 0, "a page was swapped out twice");
        region.entries[index] = entry.word();
        region.held += 1;
        self.pages += 1;
        Ok(())
    }

    pub fn remove(&mut self, address: u64) -> Option<Entry> {
        if self.is_empty() {
            return None;
        }
        let (number, index) = place(address);
        let at = self.region(number).ok()?;
        self.take_at(at, index)
    }

    fn take_at(&mut self, at: usize, index: usize) -> Option<Entry> {
        let region = &mut self.regions[at];
        let entry = Entry::from_word(core::mem::take(&mut region.entries[index]))?;
        region.held -= 1;
        self.pages -= 1;
        if region.held == 0 {
            self.regions.remove(at);
        }
        Some(entry)
    }

    /// The first swapped page at or after `from` and before `end`.
    pub fn next(&self, from: u64, end: u64) -> Option<(u64, Entry)> {
        let (first, mut index) = place(from);
        let at = self.region(first).unwrap_or_else(|at| at);
        for region in &self.regions[at..] {
            if region.number != first {
                index = 0;
            }
            if let Some(found) = region.entries[index..].iter().position(|&word| word != 0) {
                let index = index + found;
                let address = region.number << CHUNK_SHIFT | (index as u64) << PAGE_SHIFT;
                return Some((address, Entry::from_word(region.entries[index])?)).filter(|&(address, _)| address < end);
            }
        }
        None
    }

    /// The pages in `[start, end)` that are in swap.
    pub fn pages_in(&self, start: u64, end: u64) -> u64 {
        let mut from = start;
        let mut pages = 0;
        while let Some((address, _)) = self.next(from, end) {
            pages += 1;
            from = address + (1 << PAGE_SHIFT);
        }
        pages
    }

    /// Take out each entry in `[start, end)`.
    pub fn clear(&mut self, start: u64, end: u64, mut release: impl FnMut(Entry)) {
        let mut from = start;
        while let Some((address, _)) = self.next(from, end) {
            release(self.remove(address).expect("found just now"));
            from = address + (1 << PAGE_SHIFT);
        }
    }

    /// Take out the last region's entries, for a teardown that works in steps.
    /// It costs one of `budget`, and one for each entry whose `release` says
    /// that it freed a frame, and stops when `budget` is 0.
    pub fn clear_last(&mut self, budget: &mut u32, mut release: impl FnMut(Entry) -> bool) {
        let Some(region) = self.regions.last_mut() else { return };
        *budget = budget.saturating_sub(1);
        for word in region.entries.iter_mut() {
            let Some(entry) = Entry::from_word(core::mem::take(word)) else { continue };
            region.held -= 1;
            self.pages -= 1;
            *budget = budget.saturating_sub(u32::from(release(entry)));
            if *budget == 0 {
                break;
            }
        }
        if region.held == 0 {
            self.regions.pop();
        }
    }

    /// Give this space, which has no swapped pages, the entries `other` has
    /// outside the ranges `skip` takes. `hold` takes a reference for each. An
    /// error leaves the entries copied so far, which are this space's own.
    pub fn copy_from(
        &mut self,
        other: &Self,
        skip: impl Fn(u64) -> bool,
        mut hold: impl FnMut(Entry) -> bool,
    ) -> Result<(), NoMemory> {
        let mut from = 0;
        while let Some((address, entry)) = other.next(from, u64::MAX) {
            from = address + (1 << PAGE_SHIFT);
            if skip(address) {
                continue;
            }
            self.insert(address, entry, &mut None)?;
            if !hold(entry) {
                self.remove(address);
                return Err(NoMemory);
            }
        }
        Ok(())
    }
}
