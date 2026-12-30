//! One CPU's timer heap: the deadlines of the timed waits that blocked there,
//! as `(wake_time_ns, thread_id)` min-heap entries.
//!
//! A deadline push does not allocate (#3369, DEV-94(2)). Admission reserves
//! one entry per admitted thread in each of the MAX_CPUS heaps
//! (`Scheduler::reserve_admission_capacity`), and a thread has at most one
//! live deadline. A wait that a wake ends early leaves its entry behind,
//! though, so the heap can fill with entries that no longer time out a wait.
//! A push into a full heap first drops those and any repeats, in place, which
//! leaves at most one entry per thread and so room for the new one.

use alloc::collections::{BinaryHeap, TryReserveError};
use alloc::vec::Vec;
use core::cmp::Reverse;

/// A heap entry: `Reverse((wake_time_ns, thread_id))`.
pub(crate) type Entry = Reverse<(u64, u64)>;

pub(crate) struct DeadlineHeap {
    heap: BinaryHeap<Entry>,
}

impl DeadlineHeap {
    pub(crate) const fn new() -> Self {
        Self { heap: BinaryHeap::new() }
    }

    pub(crate) fn peek(&self) -> Option<&Entry> {
        self.heap.peek()
    }

    pub(crate) fn pop(&mut self) -> Option<Entry> {
        self.heap.pop()
    }

    /// The host models read the entries; the kernel asks `holds`.
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.heap.iter()
    }

    /// Whether the heap still holds `entry`. A timed wait re-armed at the
    /// deadline an earlier block pushed counts that entry only while this
    /// holds: a full heap's compaction drops the entry of a wait a wake
    /// ended, and the thread's `timer_pop` record does not see that.
    pub(crate) fn holds(&self, entry: Entry) -> bool {
        self.heap.iter().any(|kept| *kept == entry)
    }

    /// Make room for `extra` more entries than the heap holds now, so that
    /// many pushes do not compact (the stale-entry boot oracle's room).
    #[cfg(feature = "boot_tests")]
    pub(crate) fn reserve_more(&mut self, extra: usize) -> Result<(), TryReserveError> {
        self.heap.try_reserve(extra)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.heap.len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.heap.capacity()
    }

    /// The address of the heap's storage, which a push must not move.
    #[cfg(test)]
    pub(crate) fn buffer(&self) -> *const Entry {
        self.heap.as_slice().as_ptr()
    }

    /// Make room for `total` entries, so that pushes up to that many do not
    /// allocate. Only `keep_total` takes room back.
    pub(crate) fn reserve_total(&mut self, total: usize) -> Result<(), TryReserveError> {
        self.heap.try_reserve(total.saturating_sub(self.heap.len()))
    }

    /// Give back the room past `total` entries, or past those held if they are more. False when
    /// the smaller allocation is refused.
    pub(crate) fn keep_total(&mut self, total: usize) -> bool {
        let total = total.max(self.heap.len());
        if self.heap.capacity() <= total {
            return true;
        }
        let mut exact = Vec::new();
        let reserved = exact.try_reserve_exact(total).is_ok();
        if reserved {
            exact.append(&mut core::mem::take(&mut self.heap).into_vec());
            self.heap = BinaryHeap::from(exact);
        }
        reserved
    }

    /// Push `entry` into reserved room. `live(wake_time_ns, thread_id)` tells
    /// whether an entry still times out its thread's wait; when the heap is
    /// full, the entries it rejects and any repeats are dropped first, and an
    /// entry equal to `entry` that survives makes the push unnecessary.
    pub(crate) fn push(&mut self, entry: Entry, mut live: impl FnMut(u64, u64) -> bool) {
        if self.heap.len() == self.heap.capacity() {
            self.compact(&mut live);
            if self.holds(entry) {
                return;
            }
        }
        assert!(
            self.heap.len() < self.heap.capacity(),
            "timer heap exceeded its admission reservation"
        );
        self.heap.push(entry);
    }

    /// Drop the entries `live` rejects and repeated entries. The storage is
    /// reused: `into_vec`, `retain`, `sort_unstable`, `dedup` and `from` keep
    /// the buffer and its capacity.
    fn compact(&mut self, live: &mut impl FnMut(u64, u64) -> bool) {
        let mut entries = core::mem::take(&mut self.heap).into_vec();
        entries.retain(|&Reverse((wake_time, tid))| live(wake_time, tid));
        entries.sort_unstable();
        entries.dedup();
        self.heap = BinaryHeap::from(entries);
    }
}
