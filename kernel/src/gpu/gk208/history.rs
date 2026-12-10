//! A bounded record history whose storage is reserved once.
//!
//! The display evidence keeps up to its limit of records until the next
//! upload. Grown one record at a time, its buffer doubled inside the suites
//! that drew to the console, and each doubling's new block counted against
//! that suite's memory reading on the R240 (#3703). [`History::reserve`]
//! takes the whole limit at bring-up; pushes then drop the oldest record at
//! the limit instead of growing, and [`History::drain_into`] empties the
//! history without giving the reservation back.
use alloc::{collections::VecDeque, vec::Vec};

pub struct History<T> {
    items: VecDeque<T>,
    limit: usize,
    dropped: u64,
}

impl<T> History<T> {
    pub const fn new(limit: usize) -> Self {
        Self { items: VecDeque::new(), limit, dropped: 0 }
    }

    /// Reserve room for the whole limit. Refused, pushes take room one
    /// record at a time and drop a record they cannot make room for.
    pub fn reserve(&mut self) -> bool {
        let wanted = self.limit.saturating_sub(self.items.len());
        self.items.try_reserve_exact(wanted).is_ok()
    }

    /// Keep `item`, dropping the oldest record at the limit. False, and the
    /// item counted as dropped, when no room can be had for it.
    pub fn push(&mut self, item: T) -> bool {
        if self.items.len() == self.limit {
            self.items.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        if self.items.try_reserve(1).is_err() {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.items.push_back(item);
        true
    }

    /// Records kept now, awaiting the next drain.
    pub fn queued(&self) -> usize {
        self.items.len()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Move the records, oldest first, into `out`, as many as its spare
    /// capacity holds; the rest stay. The history keeps its reservation.
    pub fn drain_into(&mut self, out: &mut Vec<T>) {
        let moved = self.items.len().min(out.capacity() - out.len());
        out.extend(self.items.drain(..moved));
    }
}
