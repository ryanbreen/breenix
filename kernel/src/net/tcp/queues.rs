//! What finds an entry of a table without looking at the others: queues that run
//! through the entries, and the entries' deadlines in order. Both name an entry by
//! its place in the table, and hear of it when the table moves one.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use super::buckets::{Buckets, NONE};
use crate::syscall::errno::ENOMEM;

/// An entry's place in one queue.
#[derive(Clone, Copy)]
pub(super) struct Link {
    prev: usize,
    next: usize,
    /// Whether it is in the queue.
    pub on: bool,
}

impl Link {
    pub const OFF: Self = Self { prev: NONE, next: NONE, on: false };

    /// The entry behind this one.
    pub fn next(&self) -> Option<usize> {
        Some(self.next).filter(|&at| at != NONE)
    }
}

/// The two ends of a queue and its length. They change under the table's lock
/// alone, and are atomics for the queues that a listener shares with its children.
pub(super) struct Queue {
    first: AtomicUsize,
    last: AtomicUsize,
    len: AtomicUsize,
}

impl Queue {
    pub const fn new() -> Self {
        Self { first: AtomicUsize::new(NONE), last: AtomicUsize::new(NONE), len: AtomicUsize::new(0) }
    }

    pub fn len(&self) -> usize {
        self.len.load(Relaxed)
    }

    pub fn first(&self) -> Option<usize> {
        Some(self.first.load(Relaxed)).filter(|&at| at != NONE)
    }

    /// Put the entry at `at` at the end, or `ahead` of the others.
    pub fn push<T>(&self, table: &mut Buckets<T>, at: usize, link: impl Fn(&mut T) -> &mut Link, ahead: bool) {
        let (prev, next) = if ahead { (NONE, self.first.load(Relaxed)) } else { (self.last.load(Relaxed), NONE) };
        *link(table.get_mut(at)) = Link { prev, next, on: true };
        self.join(table, prev, at, &link);
        self.join(table, at, next, &link);
        self.len.fetch_add(1, Relaxed);
    }

    pub fn remove<T>(&self, table: &mut Buckets<T>, at: usize, link: impl Fn(&mut T) -> &mut Link) {
        let Link { prev, next, .. } = core::mem::replace(link(table.get_mut(at)), Link::OFF);
        self.join(table, prev, next, &link);
        self.len.fetch_sub(1, Relaxed);
    }

    /// The table has moved an entry of this queue to `at`.
    pub fn moved<T>(&self, table: &mut Buckets<T>, at: usize, link: impl Fn(&mut T) -> &mut Link) {
        let Link { prev, next, .. } = *link(table.get_mut(at));
        self.join(table, prev, at, &link);
        self.join(table, at, next, &link);
    }

    /// Have `next` follow `prev`. NONE is what is beyond either end.
    fn join<T>(&self, table: &mut Buckets<T>, prev: usize, next: usize, link: impl Fn(&mut T) -> &mut Link) {
        match prev {
            NONE => self.first.store(next, Relaxed),
            _ => link(table.get_mut(prev)).next = next,
        }
        match next {
            NONE => self.last.store(prev, Relaxed),
            _ => link(table.get_mut(next)).prev = prev,
        }
    }
}

/// The entries of a table with their deadlines, the earliest first: a binary heap
/// in which each entry knows its place. `placed(entry, place)` tells it.
pub(super) struct Deadlines {
    heap: Vec<(u64, usize)>,
}

/// The deadline of an entry that has none.
pub(super) const NEVER: u64 = u64::MAX;

impl Deadlines {
    pub const fn new() -> Self {
        Self { heap: Vec::new() }
    }

    pub fn try_reserve_one(&mut self) -> Result<(), i32> {
        self.heap.try_reserve(1).map_err(|_| ENOMEM)
    }

    /// Move into `room`, unless more came since it was made.
    pub fn move_into(&mut self, room: &mut Vec<(u64, usize)>) {
        if room.capacity() > self.heap.len() {
            room.append(&mut self.heap);
            core::mem::swap(room, &mut self.heap);
        }
    }

    /// The earliest deadline and its entry.
    pub fn first(&self) -> Option<(u64, usize)> {
        self.heap.first().copied().filter(|(deadline, _)| *deadline != NEVER)
    }

    pub fn at(&self, place: usize) -> u64 {
        self.heap[place].0
    }

    pub fn push_reserved(&mut self, entry: usize, placed: impl FnMut(usize, usize)) {
        self.heap.push((NEVER, entry));
        self.sift(self.heap.len() - 1, placed);
    }

    pub fn set(&mut self, place: usize, deadline: u64, placed: impl FnMut(usize, usize)) {
        self.heap[place].0 = deadline;
        self.sift(place, placed);
    }

    pub fn remove(&mut self, place: usize, placed: impl FnMut(usize, usize)) {
        self.heap.swap_remove(place);
        if place < self.heap.len() {
            self.sift(place, placed);
        }
    }

    /// The table has moved the entry whose deadline is at `place` to `entry`.
    pub fn moved(&mut self, place: usize, entry: usize) {
        self.heap[place].1 = entry;
    }

    /// Take the deadline at `place` up or down to where it belongs.
    fn sift(&mut self, mut place: usize, mut placed: impl FnMut(usize, usize)) {
        while place != 0 && self.heap[place].0 < self.heap[(place - 1) / 2].0 {
            self.heap.swap(place, (place - 1) / 2);
            placed(self.heap[place].1, place);
            place = (place - 1) / 2;
        }
        loop {
            let children = 2 * place + 1..(2 * place + 3).min(self.heap.len());
            let Some(least) = children.min_by_key(|&child| self.heap[child].0) else { break };
            if self.heap[place].0 <= self.heap[least].0 {
                break;
            }
            self.heap.swap(place, least);
            placed(self.heap[place].1, place);
            place = least;
        }
        placed(self.heap[place].1, place);
    }
}
