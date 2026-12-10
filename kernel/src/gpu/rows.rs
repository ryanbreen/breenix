//! Key-ordered device metadata with explicit capacity reservation.
use alloc::{collections::TryReserveError, vec::Vec};
use core::ops::Bound;
use core::{iter::Map, slice};

type Iter<'a, K, V> = Map<slice::Iter<'a, (K, V)>, fn(&(K, V)) -> (&K, &V)>;

pub struct Rows<K, V>(Vec<(K, V)>);

impl<K: Ord, V> Rows<K, V> {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        self.0.try_reserve(additional)
    }

    fn find(&self, key: &K) -> Result<usize, usize> {
        self.0.binary_search_by(|(current, _)| current.cmp(key))
    }

    pub fn insert_reserved(&mut self, key: K, value: V) -> Option<V> {
        match self.find(&key) {
            Ok(at) => Some(core::mem::replace(&mut self.0[at].1, value)),
            Err(at) => {
                assert!(self.0.len() < self.0.capacity(), "device metadata slot was not reserved");
                self.0.insert(at, (key, value));
                None
            }
        }
    }

    pub fn try_insert(&mut self, key: K, value: V) -> Result<Option<V>, TryReserveError> {
        match self.find(&key) {
            Ok(at) => Ok(Some(core::mem::replace(&mut self.0[at].1, value))),
            Err(at) => {
                self.0.try_reserve(1)?;
                self.0.insert(at, (key, value));
                Ok(None)
            }
        }
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.find(key).is_ok()
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.find(key).ok().map(|at| &self.0[at].1)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.find(key).ok().map(|at| &mut self.0[at].1)
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.find(key).ok().map(|at| self.0.remove(at).1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.0.retain_mut(|(key, value)| keep(key, value));
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }

    /// Keep room for the rows and no more. False when the smaller allocation fails; the
    /// table then keeps its memory and its rows. Call it only where no reservation of this
    /// table is outstanding: it takes reserved room back.
    pub fn release_spare(&mut self) -> bool {
        if self.0.capacity() == self.0.len() {
            return true;
        }
        let mut exact = Vec::new();
        if exact.try_reserve_exact(self.0.len()).is_err() {
            return false;
        }
        exact.append(&mut self.0);
        self.0 = exact;
        true
    }

    /// An empty table with room for `rows` rows, made before taking the lock that guards
    /// the table `swap_room` moves into it.
    pub fn with_room(rows: usize) -> Result<Self, TryReserveError> {
        let mut room = Vec::new();
        room.try_reserve_exact(rows)?;
        Ok(Self(room))
    }

    /// Move the rows into `room` (from `with_room`) when it is empty, holds `keep` rows or the
    /// rows held if more, and is smaller than this table's storage. Answers the table that
    /// leaves: the old storage, now empty, or `room` unused. Moving does not allocate, so a
    /// caller can do it under a lock that forbids allocation and drop the answer after it.
    pub fn swap_room(&mut self, mut room: Self, keep: usize) -> Self {
        let keep = keep.max(self.0.len());
        if !room.0.is_empty() || room.0.capacity() < keep || room.0.capacity() >= self.0.capacity() {
            return room;
        }
        room.0.append(&mut self.0);
        core::mem::replace(self, room)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> Iter<'_, K, V> {
        self.0.iter().map(|(key, value)| (key, value))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> {
        self.0.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.0.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.0.iter_mut().map(|(_, value)| value)
    }

    pub fn from_bound(&self, lower: Bound<K>) -> Iter<'_, K, V> {
        let at = match lower {
            Bound::Unbounded => 0,
            Bound::Excluded(key) => self.find(&key).map_or_else(|at| at, |at| at + 1),
            Bound::Included(key) => self.find(&key).unwrap_or_else(|at| at),
        };
        self.0[at..].iter().map(|(key, value)| (key, value))
    }
}

impl<K, V> IntoIterator for Rows<K, V> {
    type Item = (K, V);
    type IntoIter = alloc::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<K: Ord, V> Default for Rows<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Ord + Copy, V: Copy> Rows<K, V> {
    pub fn try_copy(&self) -> Result<Self, TryReserveError> {
        let mut copy = Self::new();
        copy.0.try_reserve_exact(self.len())?;
        copy.0.extend_from_slice(&self.0);
        Ok(copy)
    }
}
