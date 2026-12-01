//! Key-ordered device metadata with explicit capacity reservation.
use alloc::{collections::TryReserveError, vec::Vec};
use core::ops::Bound;
use core::{iter::Map, slice};

type Iter<'a, K, V> = Map<slice::Iter<'a, (K, V)>, fn(&(K, V)) -> (&K, &V)>;

pub struct Rows<K, V>(Vec<(K, V)>);

/// The capacity `Rows::release_spare` keeps however few rows a table holds.
const SPARE_FLOOR: usize = 8;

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

    /// Give back capacity a peak left behind: once the rows fill a quarter of it or less,
    /// keep twice what they hold (at least `SPARE_FLOOR` rows), so the table's memory follows
    /// what it holds rather than its high-water mark (DEV-144(2)(b)). The quarter keeps a
    /// table that grows and shrinks around one size from reallocating each time. A table
    /// that cannot get the smaller allocation keeps the larger one.
    ///
    /// Call it only where no reservation of this table is outstanding, that is where each
    /// `try_reserve` already had its insert: a shrink can take a reserved slot back.
    pub fn release_spare(&mut self) {
        let (len, capacity) = (self.0.len(), self.0.capacity());
        if capacity <= SPARE_FLOOR || len > capacity / 4 {
            return;
        }
        let mut smaller = Vec::new();
        if smaller.try_reserve_exact((len * 2).max(SPARE_FLOOR)).is_err() {
            return;
        }
        smaller.append(&mut self.0);
        self.0 = smaller;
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
