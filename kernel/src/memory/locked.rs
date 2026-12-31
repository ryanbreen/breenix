//! Page-aligned memory-lock reservations, owned by an address space under PM.
use super::vma::MmapFlags;
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;
use core::ops::Range;

/// The intervals that a page fault may add before the next system call: one, for
/// the stack, as each growth extends the one before it. A fault takes no memory for
/// it: every call that changes the locks leaves this much room, or fails itself.
const FOR_FAULTS: usize = 1;

#[derive(Default)]
pub struct MemoryLocks {
    // Sorted disjoint intervals; overlapping locks are counted only once. The
    // flag is MCL_ONFAULT's: true for pages that are locked when touched, false
    // for pages that are to be present. The latest call for a page decides.
    pub(crate) ranges: Vec<(u64, u64, bool)>,
    /// MCL_FUTURE, and whether MCL_ONFAULT came with it: for mappings to come.
    pub future: bool,
    pub onfault: bool,
}

/// The intervals from `first` up to `last` become the middle one, with what is
/// left of them, where they are locked in the other way, on its two sides.
struct Insertion {
    first: usize,
    last: usize,
    pieces: [Option<(u64, u64, bool)>; 3],
}

impl MemoryLocks {
    pub fn bytes(&self) -> u64 {
        self.ranges.iter().map(|(start, end, _)| end - start).sum()
    }

    pub fn overlaps(&self, start: u64, end: u64) -> bool {
        self.ranges.iter().any(|&(a, b, _)| a < end && start < b)
    }

    /// Where the locked range that holds `address` ends.
    pub fn end_of(&self, address: u64) -> Option<u64> {
        self.holding(address).map(|(_, end, _)| end)
    }

    fn holding(&self, address: u64) -> Option<(u64, u64, bool)> {
        self.ranges.iter().copied().find(|&(start, end, _)| start <= address && address < end)
    }

    /// How the pages are locked that a mapping gains after its page at `last`:
    /// as that one is, or else by MCL_FUTURE. True is on fault, false is to be
    /// present, and None is not at all.
    pub fn growth(&self, last: u64) -> Option<bool> {
        self.holding(last).map(|(_, _, on_fault)| on_fault).or(self.future.then_some(self.onfault))
    }

    /// The same for a mapping that is made with `flags`: MAP_LOCKED, or MCL_FUTURE.
    pub fn of_new(&self, flags: MmapFlags) -> Option<bool> {
        if flags.contains(MmapFlags::LOCKED) { Some(false) } else { self.future.then_some(self.onfault) }
    }

    pub fn additional(&self, start: u64, end: u64) -> u64 {
        end - start
            - self
                .ranges
                .iter()
                .map(|&(a, b, _)| end.min(b).saturating_sub(start.max(a)))
                .sum::<u64>()
    }

    /// Lock pages that are to be present.
    pub fn insert(&mut self, start: u64, end: u64) -> Result<(), u64> {
        self.insert_as(start, end, false)
    }

    pub fn insert_as(&mut self, start: u64, end: u64, on_fault: bool) -> Result<(), u64> {
        self.reserve_split()?;
        self.insert_reserved_as(start, end, on_fault)
    }

    /// Whether `insert_future` has room.
    pub fn can_insert(&self, start: u64, end: u64) -> bool {
        start == end || self.has_room(&self.insertion(start, end, self.onfault))
    }

    fn has_room(&self, insertion: &Insertion) -> bool {
        let pieces = insertion.pieces.iter().flatten().count();
        self.ranges.len() - (insertion.last - insertion.first) + pieces <= self.ranges.capacity()
    }

    fn insertion(&self, mut start: u64, mut end: u64, on_fault: bool) -> Insertion {
        // Neighbors locked in the same way join, too.
        let first = self.ranges.partition_point(|&(_, b, kind)| b < start || (b == start && kind != on_fault));
        let last = self.ranges.partition_point(|&(a, _, kind)| a < end || (a == end && kind == on_fault));
        let (mut left, mut right) = (None, None);
        if let [(a, _, kind), ..] = self.ranges[first..last] {
            if kind == on_fault {
                start = start.min(a);
            } else if a < start {
                left = Some((a, start, kind));
            }
        }
        if let [.., (_, b, kind)] = self.ranges[first..last] {
            if kind == on_fault {
                end = end.max(b);
            } else if end < b {
                right = Some((end, b, kind));
            }
        }
        Insertion { first, last, pieces: [left, Some((start, end, on_fault)), right] }
    }

    /// Lock pages of a new mapping under MCL_FUTURE.
    pub fn insert_future(&mut self, start: u64, end: u64) -> Result<(), u64> {
        self.insert_reserved_as(start, end, self.onfault)
    }

    pub fn insert_reserved(&mut self, start: u64, end: u64) -> Result<(), u64> {
        self.insert_reserved_as(start, end, false)
    }

    // Fault paths use capacity reserved by a syscall, without heap allocation.
    pub fn insert_reserved_as(&mut self, start: u64, end: u64, on_fault: bool) -> Result<(), u64> {
        if start == end {
            return Ok(());
        }
        let insertion = self.insertion(start, end, on_fault);
        if !self.has_room(&insertion) {
            return Err(ENOMEM as u64);
        }
        let Insertion { first, last, pieces } = insertion;
        self.ranges.drain(first..last);
        for piece in pieces.into_iter().rev().flatten() {
            self.ranges.insert(first, piece);
        }
        Ok(())
    }

    // Reserve before any unmap or insertion: either can split one interval, and
    // an insertion adds its own. One reservation is enough for a call that clears
    // a range and then locks it.
    pub fn reserve_split(&mut self) -> Result<(), u64> {
        self.ranges.try_reserve(2 + FOR_FAULTS).map_err(|_| ENOMEM as u64)
    }

    pub fn remove(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut i = 0;
        while i < self.ranges.len() {
            let (a, b, on_fault) = self.ranges[i];
            if b <= start || a >= end {
                i += 1;
                continue;
            }
            if a < start && end < b {
                self.ranges[i] = (a, start, on_fault);
                self.ranges.insert(i + 1, (end, b, on_fault));
                break;
            } else if a < start {
                self.ranges[i].1 = start;
                i += 1;
            } else if end < b {
                self.ranges[i].0 = end;
                break;
            } else {
                self.ranges.remove(i);
            }
        }
    }

    /// `remove`, with room made first for the one interval it can split
    /// (`remove` splits at most one). Room the caller reserved earlier is
    /// used without allocating; otherwise the heap's refusal is ENOMEM and
    /// the list is unchanged.
    pub fn try_remove(&mut self, start: u64, end: u64) -> Result<(), u64> {
        if self.ranges.iter().any(|&(a, b, _)| a < start && end < b) {
            self.ranges.try_reserve(1 + FOR_FAULTS).map_err(|_| ENOMEM as u64)?;
        }
        self.remove(start, end);
        Ok(())
    }

    /// Make room for `relocate` of `old`, and before it for one interval that
    /// covers all of where they go.
    pub fn reserve_relocation(&mut self, old: Range<u64>) -> Result<(), u64> {
        let locked = self.ranges.iter().filter(|&&(a, b, _)| a < old.end && old.start < b).count();
        // Cutting the old range out can split one interval, and unmapping a
        // fixed target another. Each that moves can split the covering one.
        self.ranges.try_reserve(2 * locked + 3 + FOR_FAULTS).map_err(|_| ENOMEM as u64)
    }

    /// The locks in `old` go to `new`, which does not overlap it, as far as they
    /// fit, and count there before any other. `reserve_relocation` made the room.
    pub fn relocate(&mut self, old: Range<u64>, new: Range<u64>) {
        let in_old = |&&(a, b, _): &&(u64, u64, bool)| !old.is_empty() && a < old.end && old.start < b;
        while let Some(&(a, b, on_fault)) = self.ranges.iter().find(in_old) {
            let (a, b) = (a.max(old.start), b.min(old.end));
            self.remove(a, b);
            let moved = |address: u64| (address - old.start + new.start).min(new.end);
            self.insert_reserved_as(moved(a), moved(b), on_fault).expect("reserved memory lock interval");
        }
    }

    pub fn clear(&mut self) {
        self.ranges.clear();
        self.future = false;
        self.onfault = false;
    }
}
