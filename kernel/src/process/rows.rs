//! The process table's rows, in the order of their process IDs.
//!
//! A new row is a program's request (fork(2), clone(2), and spawn), so a
//! refused allocation must be that call's ENOMEM. `reserve` allocates all a row
//! needs before anything is published, and `insert` then allocates nothing.
//! Each row is in a box of its own, so inserting and removing move pointers.

use crate::task::fallible::NoMemory;
use alloc::{boxed::Box, vec::Vec};
use core::{mem::MaybeUninit, ops::RangeBounds};

pub struct Rows<K, V> {
    rows: Vec<(K, Box<V>)>,
}

/// Room for one row. The table's part of it lasts until the next `insert`, so
/// both happen in one hold of PROCESS_MANAGER.
pub struct RowRoom<V>(Box<MaybeUninit<V>>);

impl<K: Copy + Ord, V> Rows<K, V> {
    pub const fn new() -> Self {
        Self { rows: Vec::new() }
    }

    /// `reserve` for a row that is in its box already, which `put` inserts.
    pub fn reserve_place(&mut self) -> Result<(), NoMemory> {
        self.rows.try_reserve(1).map_err(|_| NoMemory)
    }

    pub fn reserve(&mut self) -> Result<RowRoom<V>, NoMemory> {
        self.reserve_place()?;
        Box::try_new_uninit().map(RowRoom).map_err(|_| NoMemory)
    }

    /// Give back the room past the rows. False when the smaller allocation is refused.
    pub fn release_spare(&mut self) -> bool {
        crate::task::fallible::keep_room(&mut self.rows, 0)
    }

    pub fn insert(&mut self, room: RowRoom<V>, key: K, row: V) {
        self.put(key, Box::write(room.0, row));
    }

    /// Put a row in the place reserved for it, or one that `take` gave back in
    /// the room it left, under `key`.
    pub fn put(&mut self, key: K, row: Box<V>) {
        match self.find(&key) {
            Ok(at) => self.rows[at].1 = row,
            Err(at) => {
                assert!(self.rows.len() < self.rows.capacity(), "process row past the room reserved for it");
                self.rows.insert(at, (key, row));
            }
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.take(key).map(|row| *row)
    }

    pub fn take(&mut self, key: &K) -> Option<Box<V>> {
        let at = self.find(key).ok()?;
        Some(self.rows.remove(at).1)
    }

    fn find(&self, key: &K) -> Result<usize, usize> {
        self.rows.binary_search_by(|(held, _)| held.cmp(key))
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.find(key).ok().map(|at| &*self.rows[at].1)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.find(key).ok().map(|at| &mut *self.rows[at].1)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        self.rows.last().map(|(key, row)| (key, &**row))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.rows.iter().map(|(key, row)| (key, &**row))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&K, &mut V)> {
        self.rows.iter_mut().map(|(key, row)| (&*key, &mut **row))
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.rows.iter().map(|(_, row)| &**row)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.rows.iter_mut().map(|(_, row)| &mut **row)
    }

    /// The rows from the first key in `range` on, while they are in it.
    pub fn range(&self, range: impl RangeBounds<K>) -> impl Iterator<Item = (&K, &V)> {
        use core::ops::Bound::{Excluded, Included, Unbounded};
        let start = match range.start_bound() {
            Included(first) => self.rows.partition_point(|(key, _)| key < first),
            Excluded(before) => self.rows.partition_point(|(key, _)| key <= before),
            Unbounded => 0,
        };
        self.rows[start..].iter().map(|(key, row)| (key, &**row)).take_while(move |(key, _)| range.contains(key))
    }
}
