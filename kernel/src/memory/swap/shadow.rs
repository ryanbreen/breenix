//! Where one address space's swapped pages are. Compiled unchanged by
//! `tools/swap-host-tests`.
//!
//! A swapped page has no hardware entry: to the page tables it is an absent
//! page like any other, and the walkers of both architectures need no rule for
//! it. This table, part of the page table (`ProcessPageTable::swapped`) and
//! under the same lock, says where the page is. An address space without
//! swapped pages has no table, and asking it costs one test.
//!
//! It has four levels of 512 places, as the hardware's has. A process chooses
//! where its pages are, so a page comes or goes here without moving another's
//! entry, however many there are and however far apart they lie.
//!
//! Each entry owns one reference to its slot. Whoever takes an entry out gives
//! that reference up.

use super::areas::Entry;
use alloc::{boxed::Box, vec::Vec};

/// Told each entry that is taken out and its page's address; false to stop.
type Out<'a> = dyn FnMut(u64, Entry) -> bool + 'a;

const PAGE_SHIFT: u32 = 12;
const PLACES: usize = 512;
const LEVELS: usize = 4;

/// One table's memory, of zeros until it is used.
type Chunk = [u64; PLACES];

#[derive(Debug, PartialEq, Eq)]
pub struct NoMemory;

fn chunk() -> Option<Box<Chunk>> {
    let chunk = Box::<Chunk>::try_new_zeroed().ok()?;
    // SAFETY: zeros are a valid array of integers.
    Some(unsafe { chunk.assume_init() })
}

/// Chunks for one `insert` to use when the frames have run out.
#[derive(Default)]
pub struct Spare([Option<Box<Chunk>>; LEVELS]);

impl Spare {
    /// Replace those that were used, as far as there is memory.
    pub fn fill(&mut self) {
        for spare in self.0.iter_mut().filter(|spare| spare.is_none()) {
            *spare = chunk();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    fn table<T: Part>(&mut self) -> Result<Box<T>, NoMemory> {
        const {
            assert!(size_of::<T>() == size_of::<Chunk>() && align_of::<T>() == align_of::<Chunk>());
        }
        let chunk = self.0.iter_mut().find_map(Option::take).or_else(chunk).ok_or(NoMemory)?;
        // SAFETY: a `T` has a chunk's size and alignment (above), and is empty
        // when it is of zeros (`Part`), as an unused chunk is.
        Ok(unsafe { Box::from_raw(Box::into_raw(chunk).cast()) })
    }
}

/// Chunks for one `Shadow::shift` to use, taken before it.
#[derive(Default)]
pub struct Room(Vec<Box<Chunk>>);

/// A table of one level.
///
/// # Safety
/// One of zeros is valid, and empty.
unsafe trait Part {
    /// A place of the table covers `1 << SHIFT` bytes.
    const SHIFT: u32;

    fn place(address: u64) -> usize {
        (address >> Self::SHIFT) as usize % PLACES
    }

    /// The address the next place covers from.
    fn after(address: u64) -> u64 {
        (address | ((1 << Self::SHIFT) - 1)) + 1
    }

    fn is_empty(&self) -> bool;
    fn get(&self, address: u64) -> Option<Entry>;
    fn insert(&mut self, address: u64, entry: Entry, spare: &mut Spare) -> Result<(), NoMemory>;
    /// The first page at or after `from`.
    fn next(&self, from: u64) -> Option<(u64, Entry)>;
    /// Hand the entries in `[from, end)` to `out` until it says to stop, and
    /// free the tables that are then empty. False if it said so.
    fn clear(&mut self, from: u64, end: u64, out: &mut Out) -> bool;
}

/// The entries of 2 MiB, as words.
#[repr(transparent)]
struct Pages(Chunk);

// SAFETY: a word of 0 is no entry.
unsafe impl Part for Pages {
    const SHIFT: u32 = PAGE_SHIFT;

    fn is_empty(&self) -> bool {
        self.0.iter().all(|&word| word == 0)
    }

    fn get(&self, address: u64) -> Option<Entry> {
        Entry::from_word(self.0[Self::place(address)])
    }

    fn insert(&mut self, address: u64, entry: Entry, _: &mut Spare) -> Result<(), NoMemory> {
        let word = &mut self.0[Self::place(address)];
        assert!(*word == 0, "a page was swapped out twice");
        *word = entry.word();
        Ok(())
    }

    fn next(&self, from: u64) -> Option<(u64, Entry)> {
        let place = Self::place(from);
        let found = place + self.0[place..].iter().position(|&word| word != 0)?;
        let first = from >> PAGE_SHIFT & !(PLACES as u64 - 1);
        Some(((first | found as u64) << PAGE_SHIFT, Entry::from_word(self.0[found])?))
    }

    fn clear(&mut self, mut from: u64, end: u64, out: &mut Out) -> bool {
        for word in &mut self.0[Self::place(from)..] {
            if from >= end {
                break;
            }
            if Entry::from_word(core::mem::take(word)).is_some_and(|entry| !out(from, entry)) {
                return false;
            }
            from = Self::after(from);
        }
        true
    }
}

#[repr(transparent)]
struct Table<T>([Option<Box<T>>; PLACES]);

// SAFETY: an empty place is of zeros (std::option, "Representation").
unsafe impl<T: Part> Part for Table<T> {
    const SHIFT: u32 = T::SHIFT + PLACES.trailing_zeros();

    fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    fn get(&self, address: u64) -> Option<Entry> {
        self.0[Self::place(address)].as_ref()?.get(address)
    }

    fn insert(&mut self, address: u64, entry: Entry, spare: &mut Spare) -> Result<(), NoMemory> {
        let place = &mut self.0[Self::place(address)];
        let part = match place {
            Some(part) => part,
            None => place.insert(spare.table()?),
        };
        part.insert(address, entry, spare)
    }

    fn next(&self, mut from: u64) -> Option<(u64, Entry)> {
        for part in &self.0[Self::place(from)..] {
            let found = part.as_ref().and_then(|part| part.next(from));
            if found.is_some() {
                return found;
            }
            from = Self::after(from);
        }
        None
    }

    fn clear(&mut self, mut from: u64, end: u64, out: &mut Out) -> bool {
        for place in &mut self.0[Self::place(from)..] {
            if from >= end {
                break;
            }
            if let Some(part) = place {
                let go_on = part.clear(from, end, out);
                if part.is_empty() {
                    *place = None;
                }
                if !go_on {
                    return false;
                }
            }
            from = Self::after(from);
        }
        true
    }
}

type Root = Table<Table<Table<Pages>>>;
/// User addresses are lower than this on both architectures.
const END: u64 = 1 << (Root::SHIFT + PLACES.trailing_zeros());

#[derive(Default)]
pub struct Shadow {
    root: Option<Box<Root>>,
    pages: u64,
}

impl Shadow {
    pub const fn new() -> Self {
        Self { root: None, pages: 0 }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// The pages this space has in swap.
    pub fn pages(&self) -> u64 {
        self.pages
    }

    pub fn get(&self, address: u64) -> Option<Entry> {
        self.root.as_ref().filter(|_| address < END)?.get(address)
    }

    /// Record that the page at `address` is at `entry`. A page has one entry.
    /// `spare` is used before other memory is asked for.
    pub fn insert(&mut self, address: u64, entry: Entry, spare: &mut Spare) -> Result<(), NoMemory> {
        assert!(address < END, "no page of a process is there");
        let root = match &mut self.root {
            Some(root) => root,
            None => self.root.insert(spare.table()?),
        };
        root.insert(address, entry, spare)?;
        self.pages += 1;
        Ok(())
    }

    pub fn remove(&mut self, address: u64) -> Option<Entry> {
        let page = address >> PAGE_SHIFT << PAGE_SHIFT;
        let mut found = None;
        self.clear(page, page.saturating_add(1), |entry| found = Some(entry));
        found
    }

    /// The memory that `shift` of the same range needs.
    pub fn room_to_shift(&self, start: u64, end: u64, to: u64) -> Result<Room, NoMemory> {
        let mut room = Room::default();
        let mut last = None;
        let mut from = start;
        while let Some((address, _)) = self.next(from, end) {
            let new = address - start + to;
            // A table of each level that the entry before this one is not in.
            // The root is there, as this space has entries.
            for shift in [Pages::SHIFT, Table::<Pages>::SHIFT, Table::<Table<Pages>>::SHIFT] {
                let table = |address: u64| address >> shift >> PLACES.trailing_zeros();
                if last.is_none_or(|last| table(last) != table(new)) {
                    room.0.try_reserve(1).map_err(|_| NoMemory)?;
                    room.0.push(chunk().ok_or(NoMemory)?);
                }
            }
            last = Some(new);
            // The next entry that is in another table of entries at `to`.
            from = address + (Table::<Pages>::after(new) - new);
        }
        Ok(room)
    }

    /// Move the entries of `[start, end)` to `to`, where there are none. The
    /// ranges do not overlap. `room` is `room_to_shift`'s for them.
    pub fn shift(&mut self, start: u64, end: u64, to: u64, mut room: Room) {
        let mut spare = Spare::default();
        let mut from = start;
        while let Some((address, entry)) = self.next(from, end) {
            from = address + (1 << PAGE_SHIFT);
            for empty in spare.0.iter_mut().filter(|spare| spare.is_none()) {
                *empty = room.0.pop();
            }
            self.insert(address - start + to, entry, &mut spare).expect("the room was taken before");
            // The entry keeps its reference to the slot.
            self.remove(address);
        }
    }

    /// The first swapped page at or after `from` and before `end`.
    pub fn next(&self, from: u64, end: u64) -> Option<(u64, Entry)> {
        let root = self.root.as_ref().filter(|_| from < END)?;
        root.next(from).filter(|&(address, _)| address < end)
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

    fn take(&mut self, start: u64, end: u64, out: &mut Out) {
        let Some(root) = self.root.as_mut().filter(|_| start < END) else { return };
        let pages = &mut self.pages;
        root.clear(start, end, &mut |address, entry| {
            *pages -= 1;
            out(address, entry)
        });
        if *pages == 0 {
            self.root = None;
        }
    }

    /// Take out each entry in `[start, end)`.
    pub fn clear(&mut self, start: u64, end: u64, mut release: impl FnMut(Entry)) {
        self.take(start, end, &mut |_, entry| {
            release(entry);
            true
        });
    }

    /// Take out entries for a teardown that works in steps, until `budget` is
    /// 0. A step costs one, and so does each table of entries and each entry
    /// whose `release` says that it freed a frame.
    pub fn clear_some(&mut self, budget: &mut u32, mut release: impl FnMut(Entry) -> bool) {
        *budget = budget.saturating_sub(1);
        let mut table = None;
        self.take(0, END, &mut |address, entry| {
            let this = Some(address >> Table::<Pages>::SHIFT);
            let cost = u32::from(this != table) + u32::from(release(entry));
            table = this;
            *budget = budget.saturating_sub(cost);
            *budget != 0
        });
    }

    /// Give this space, which has no swapped pages, the entries `other` has
    /// outside the ranges `skip` takes. `hold` takes a reference for each. An
    /// error leaves the entries copied so far, which are this space's own.
    pub fn copy_from(
        &mut self,
        other: &Self,
        skip: impl Fn(u64) -> bool,
        mut hold: impl FnMut(Entry) -> Result<(), NoMemory>,
    ) -> Result<(), NoMemory> {
        let mut from = 0;
        while let Some((address, entry)) = other.next(from, u64::MAX) {
            from = address + (1 << PAGE_SHIFT);
            if skip(address) {
                continue;
            }
            self.insert(address, entry, &mut Spare::default())?;
            if let Err(error) = hold(entry) {
                self.remove(address);
                return Err(error);
            }
        }
        Ok(())
    }
}

/// Look for the page at `address`, and take a reference to its slot with
/// `hold` before `tables`, the guard of the lock the table is under, goes. Once
/// it has gone another thread can bring the page back and give up the slot's
/// last reference.
pub fn hold_page<G, T>(
    tables: G,
    shadow: impl FnOnce(&G) -> Option<&Shadow>,
    address: u64,
    hold: impl FnOnce(Entry) -> T,
) -> Option<T> {
    let held = shadow(&tables)?.get(address).map(hold);
    drop(tables);
    held
}
