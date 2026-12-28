//! Page-aligned memory-lock reservations, owned by an address space under PM.
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;
use core::ops::Range;

#[derive(Default)]
pub struct MemoryLocks {
    // Sorted disjoint intervals; overlapping locks are counted only once.
    pub(crate) ranges: Vec<(u64, u64)>,
    pub future: bool,
    pub onfault: bool,
}

impl MemoryLocks {
    pub fn bytes(&self) -> u64 {
        self.ranges.iter().map(|(start, end)| end - start).sum()
    }

    pub fn overlaps(&self, start: u64, end: u64) -> bool {
        self.ranges.iter().any(|&(a, b)| a < end && start < b)
    }

    /// Where the locked range that holds `address` ends.
    pub fn end_of(&self, address: u64) -> Option<u64> {
        self.ranges.iter().find(|&&(start, end)| start <= address && address < end).map(|&(_, end)| end)
    }

    pub fn additional(&self, start: u64, end: u64) -> u64 {
        end - start
            - self
                .ranges
                .iter()
                .map(|&(a, b)| end.min(b).saturating_sub(start.max(a)))
                .sum::<u64>()
    }

    pub fn insert(&mut self, start: u64, end: u64) -> Result<(), u64> {
        self.ranges.try_reserve(2).map_err(|_| ENOMEM as u64)?;
        self.insert_reserved(start, end)
    }

    pub fn can_insert(&self, start: u64, end: u64) -> bool {
        start == end
            || self.ranges.len() < self.ranges.capacity()
            || self.ranges.iter().any(|&(a, b)| a <= end && start <= b)
    }

    // Fault paths use capacity reserved by a syscall, without heap allocation.
    pub fn insert_reserved(&mut self, mut start: u64, mut end: u64) -> Result<(), u64> {
        if start == end {
            return Ok(());
        }
        if !self.can_insert(start, end) {
            return Err(ENOMEM as u64);
        }
        let mut first = 0;
        while first < self.ranges.len() && self.ranges[first].1 < start {
            first += 1;
        }
        let mut last = first;
        while last < self.ranges.len() && self.ranges[last].0 <= end {
            start = start.min(self.ranges[last].0);
            end = end.max(self.ranges[last].1);
            last += 1;
        }
        self.ranges.drain(first..last);
        self.ranges.insert(first, (start, end));
        Ok(())
    }

    // Reserve before any unmap: deleting a middle range can split one interval.
    pub fn reserve_split(&mut self) -> Result<(), u64> {
        self.ranges.try_reserve(2).map_err(|_| ENOMEM as u64)
    }

    pub fn remove(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut i = 0;
        while i < self.ranges.len() {
            let (a, b) = self.ranges[i];
            if b <= start || a >= end {
                i += 1;
                continue;
            }
            if a < start && end < b {
                self.ranges[i] = (a, start);
                self.ranges.insert(i + 1, (end, b));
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
        if self.ranges.len() == self.ranges.capacity() {
            self.ranges.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        }
        self.remove(start, end);
        Ok(())
    }

    /// Make room for `relocate` of `old`, and for one interval more.
    pub fn reserve_relocation(&mut self, old: Range<u64>) -> Result<(), u64> {
        let locked = self.ranges.iter().filter(|&&(a, b)| a < old.end && old.start < b).count();
        // Cutting the old range out can split one interval, and unmapping a
        // fixed target another.
        self.ranges.try_reserve(locked + 3).map_err(|_| ENOMEM as u64)
    }

    /// The locks in `old` go to `new`, which has none and does not overlap it,
    /// as far as they fit. `reserve_relocation` made the room.
    pub fn relocate(&mut self, old: Range<u64>, new: Range<u64>) {
        let in_old = |&&(a, b): &&(u64, u64)| !old.is_empty() && a < old.end && old.start < b;
        while let Some(&(a, b)) = self.ranges.iter().find(in_old) {
            let (a, b) = (a.max(old.start), b.min(old.end));
            self.remove(a, b);
            let moved = |address: u64| (address - old.start + new.start).min(new.end);
            self.insert_reserved(moved(a), moved(b)).expect("reserved memory lock interval");
        }
    }

    pub fn clear(&mut self) {
        self.ranges.clear();
        self.future = false;
        self.onfault = false;
    }
}
