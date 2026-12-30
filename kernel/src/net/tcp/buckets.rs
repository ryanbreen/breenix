//! Fallibly grown hash buckets with dense storage, for TCP's tables.

use alloc::vec::Vec;

use crate::random::siphash;
use crate::syscall::errno::ENOMEM;

/// The place of no entry.
pub(super) const NONE: usize = usize::MAX;
const INITIAL_BUCKETS: usize = 8;

struct Entry<T> {
    hash: u64,
    prev: usize,
    next: usize,
    value: T,
}

/// Values live in a dense vector. Chains use indices so growth can rebuild the
/// heads without moving values, and removal can repair the slot moved into the
/// hole without scanning either chain. Callers compare the full key and hold
/// the TCP lock throughout reservation, insertion, lookup and removal.
pub(super) struct Buckets<T> {
    key: [u8; 16],
    heads: Vec<usize>,
    entries: Vec<Entry<T>>,
}

/// Memory for a table of another size, taken before the lock is.
pub(super) struct Room<T> {
    heads: Vec<usize>,
    entries: Vec<Entry<T>>,
}

impl<T> Room<T> {
    pub fn new(size: usize) -> Result<Self, i32> {
        let mut room = Self { heads: Vec::new(), entries: Vec::new() };
        room.heads.try_reserve_exact(size).map_err(|_| ENOMEM)?;
        room.entries.try_reserve_exact(size).map_err(|_| ENOMEM)?;
        room.heads.resize(size, NONE);
        Ok(room)
    }
}

impl<T> Buckets<T> {
    pub const fn new() -> Self {
        Self {
            key: [0; 16],
            heads: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, index: usize) -> &T {
        #[cfg(test)]
        super::lookup_probe::step();
        &self.entries[index].value
    }

    pub fn get_mut(&mut self, index: usize) -> &mut T {
        #[cfg(test)]
        super::lookup_probe::step();
        &mut self.entries[index].value
    }

    /// The entry at `index`, and another one if `other` says so.
    pub fn get_with_other_mut(&mut self, index: usize, other: Option<usize>) -> (&mut T, Option<&mut T>) {
        match other {
            Some(other) => {
                let [entry, other] = self.entries.get_disjoint_mut([index, other]).unwrap();
                (&mut entry.value, Some(&mut other.value))
            }
            None => (self.get_mut(index), None),
        }
    }

    fn bucket(&self, hash: u64) -> usize {
        hash as usize & (self.heads.len() - 1)
    }

    pub fn candidates(&self, key: &[u8]) -> impl Iterator<Item = (usize, &T)> {
        let mut next = if self.entries.is_empty() {
            NONE
        } else {
            self.heads[self.bucket(siphash::hash(&self.key, key))]
        };
        core::iter::from_fn(move || {
            let index = next;
            let entry = self.entries.get(index)?;
            #[cfg(test)]
            super::lookup_probe::step();
            next = entry.next;
            Some((index, &entry.value))
        })
    }

    pub fn position(&self, key: &[u8], mut matches: impl FnMut(&T) -> bool) -> Option<usize> {
        self.candidates(key)
            .find_map(|(index, value)| matches(value).then_some(index))
    }

    /// Secure room without changing any membership. A resize just relinks
    /// the entries already published; after this succeeds insertion cannot allocate.
    pub fn try_reserve_one(&mut self) -> Result<(), i32> {
        self.try_reserve(1)
    }

    /// The same for a few.
    pub fn try_reserve(&mut self, more: usize) -> Result<(), i32> {
        self.entries.try_reserve(more).map_err(|_| ENOMEM)?;
        let old = self.heads.len();
        let len = self.entries.len() + more;
        if len <= old {
            return Ok(());
        }
        let new = len.checked_next_power_of_two().ok_or(ENOMEM)?.max(INITIAL_BUCKETS);
        self.heads
            .try_reserve_exact(new - old)
            .map_err(|_| ENOMEM)?;
        // Production seeds the index from the boot pool. The host fixture
        // keeps the initial key to choose exact collisions.
        #[cfg(not(test))]
        if old == 0 {
            crate::random::fill(&mut self.key);
        }
        self.heads.resize(new, NONE);
        self.heads.fill(NONE);
        for index in 0..self.entries.len() {
            self.link(index);
        }
        Ok(())
    }

    /// The entries there is memory for.
    #[cfg(test)]
    pub fn capacity(&self) -> usize {
        self.entries.capacity().max(self.heads.len())
    }

    fn size(&self) -> usize {
        self.entries.capacity().min(self.heads.len())
    }

    /// The size this table should have, if not the present one. It doubles once less
    /// than a quarter of the present entries still fits. An interrupt cannot always
    /// grow a table: a block above 512 KiB is mapped page by page, which only a
    /// thread may do. So a thread does it, in time. Once less than an eighth is in
    /// use, it shrinks to between two and four times what is: half of those left
    /// have to go before it shrinks again, and more than half as many have to come
    /// before it grows.
    pub fn wants_room(&self) -> Option<usize> {
        let (size, len) = (self.size(), self.len());
        if size - len < len / 4 {
            return Some((size * 2).next_power_of_two());
        }
        let less = (len * 2).next_power_of_two().max(INITIAL_BUCKETS);
        (len < size / 8 && less < size).then_some(less)
    }

    /// Move into `room` if this table still wants it: connections came and went since
    /// it was measured. What is left in it is for the caller to free, after the lock.
    pub fn move_into(&mut self, room: &mut Room<T>) {
        let (size, len) = (room.heads.len(), self.len());
        let wanted = self.wants_room().is_some_and(|wanted| (wanted > self.size()) == (size > self.size()));
        if !wanted || size <= len {
            return;
        }
        room.entries.append(&mut self.entries);
        core::mem::swap(&mut room.entries, &mut self.entries);
        core::mem::swap(&mut room.heads, &mut self.heads);
        for index in 0..self.entries.len() {
            self.link(index);
        }
    }

    pub fn push_reserved(&mut self, key: &[u8], value: T) {
        let index = self.entries.len();
        debug_assert!(index < self.entries.capacity() && index < self.heads.len());
        self.entries.push(Entry {
            hash: siphash::hash(&self.key, key),
            prev: NONE,
            next: NONE,
            value,
        });
        self.link(index);
    }

    fn link(&mut self, index: usize) {
        let bucket = self.bucket(self.entries[index].hash);
        let next = core::mem::replace(&mut self.heads[bucket], index);
        self.entries[index].prev = NONE;
        self.entries[index].next = next;
        if next != NONE {
            self.entries[next].prev = index;
        }
    }

    fn unlink(&mut self, index: usize) {
        let entry = &self.entries[index];
        let (prev, next) = (entry.prev, entry.next);
        if prev == NONE {
            let bucket = self.bucket(entry.hash);
            self.heads[bucket] = next;
        } else {
            self.entries[prev].next = next;
        }
        if next != NONE {
            self.entries[next].prev = prev;
        }
    }

    /// Take an entry out. The last one gets its place, if it was another.
    pub fn remove(&mut self, index: usize) -> T {
        self.unlink(index);
        let last = self.entries.len() - 1;
        if index == last {
            return self.entries.pop().unwrap().value;
        }
        self.unlink(last);
        let removed = self.entries.swap_remove(index);
        self.link(index);
        removed.value
    }
}
