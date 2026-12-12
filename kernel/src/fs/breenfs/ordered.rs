//! Reservable ordered map (plan 14.4, DEV-79(3)).
//!
//! Entries are kept sorted in fixed-capacity chunks, and the chunk directory is
//! searched by each chunk's first key. Each allocation goes through
//! `try_reserve`, so a refusal is `NoMemory` with the map unchanged.
//! `reserve_inserts(n)` sets aside the chunks and directory room that `n` later
//! inserts can need, so code that must not fail once it has changed state
//! reserves first and then uses `insert_reserved`, which then makes no heap request.
//! Removed chunks return to a spare list and are reused by later inserts.
use alloc::vec::Vec;
use core::borrow::Borrow;
use core::ops::{Bound, RangeBounds};

/// Host checks: the entries this thread's inserts and removals moved within
/// and between chunks, and the chunk slots its directory updates moved.
#[cfg(test)]
pub mod measurement {
    use core::cell::Cell;
    std::thread_local! {
        static MOVED: Cell<u64> = const { Cell::new(0) };
    }
    pub fn moved() -> u64 {
        MOVED.with(Cell::get)
    }
    pub(super) fn add(entries: usize) {
        MOVED.with(|moved| moved.set(moved.get() + entries as u64));
    }
}
/// The heap refused the memory an insert or a reservation needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoMemory;

/// Entries per chunk. A full chunk splits into two halves.
const CAP: usize = 64;
const HALF: usize = CAP / 2;

pub struct OrderedMap<K, V> {
    chunks: Vec<Vec<(K, V)>>,
    spare: Vec<Vec<(K, V)>>,
    len: usize,
    // full[l] counts chunks holding exactly CAP - l entries, for l < HALF:
    // the chunks that n <= HALF inserts can split.
    near_full: [u32; HALF],
    // Inserts the last reservation still covers: a later reservation of no
    // more than this needs no new room.
    promised: usize,
}

impl<K, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> OrderedMap<K, V> {
    pub const fn new() -> Self {
        Self { chunks: Vec::new(), spare: Vec::new(), len: 0, near_full: [0; HALF], promised: 0 }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.spare.clear();
        self.len = 0;
        self.near_full = [0; HALF];
        self.promised = 0;
    }
    fn count(&mut self, len: usize, delta: i32) {
        if len > HALF && len <= CAP {
            let slot = &mut self.near_full[CAP - len];
            *slot = slot.checked_add_signed(delta).expect("chunk histogram");
        }
    }
    /// The chunk splits that `n` inserts can cause (module comment). A
    /// split is triggered by an insert into a full chunk. With n <= HALF only
    /// chunks already holding more than CAP - n entries can split, each once;
    /// otherwise each original chunk splits once and each later split needs
    /// HALF inserts into a chunk made by an earlier split: the half that
    /// took the splitting insert holds HALF + 1 entries and splits on the
    /// insert after it holds CAP (review M8). A merged chunk holds at most HALF.
    fn splits(&self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        let bound = if n <= HALF {
            self.near_full[..n].iter().map(|&c| c as usize).sum::<usize>()
        } else {
            self.chunks.len().saturating_add(n / HALF + 1)
        };
        // One more chunk: removals between the reservation and the inserts
        // can empty the map, and its first insert then needs a chunk.
        bound.min(n) + 1
    }
    /// Room for `n` more inserts: after Ok, the next `n` calls to
    /// `insert_reserved` (or `try_insert`) do not allocate.
    /// A reservation covers any `n` later inserts, with removals between
    /// them, so a smaller later request is already covered.
    pub fn reserve_inserts(&mut self, n: usize) -> Result<(), NoMemory> {
        if n <= self.promised {
            return Ok(());
        }
        let splits = self.splits(n);
        self.chunks.try_reserve(splits).map_err(|_| NoMemory)?;
        // Room to keep a retired chunk as a spare, as well as the splits'.
        if self.spare.capacity() < splits + 1 {
            self.spare.try_reserve(splits + 1 - self.spare.len()).map_err(|_| NoMemory)?;
        }
        while self.spare.len() < splits {
            let mut chunk = Vec::new();
            chunk.try_reserve_exact(CAP).map_err(|_| NoMemory)?;
            self.spare.push(chunk);
        }
        self.promised = n;
        Ok(())
    }
    /// Inserts the last reservation still covers.
    pub fn reserved(&self) -> usize {
        self.promised
    }
    /// The spare chunks kept for later inserts.
    #[cfg(test)]
    pub fn spare_chunks(&self) -> usize {
        self.spare.len()
    }
    /// Release spare chunks beyond what `n` inserts need.
    pub fn trim_spare(&mut self, n: usize) {
        let keep = self.splits(n);
        self.spare.truncate(keep);
        self.promised = self.promised.min(n);
    }
    /// Detach unused admission-funded storage from an installed index.
    pub fn release_spare(&mut self) {
        self.spare = Vec::new();
        self.promised = 0;
    }
    fn take_chunk(&mut self) -> Result<Vec<(K, V)>, NoMemory> {
        if let Some(chunk) = self.spare.pop() {
            return Ok(chunk);
        }
        let mut chunk = Vec::new();
        chunk.try_reserve_exact(CAP).map_err(|_| NoMemory)?;
        Ok(chunk)
    }
    fn retire_chunk(&mut self, index: usize) {
        #[cfg(test)]
        measurement::add(self.chunks.len() - index - 1);
        let chunk = self.chunks.remove(index);
        debug_assert!(chunk.is_empty());
        // A spare can be pushed without allocating only into existing room.
        if self.spare.len() < self.spare.capacity() {
            self.spare.push(chunk);
        }
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> + '_ {
        self.chunks.iter().flatten().map(|(k, v)| (k, v))
    }
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + '_ {
        self.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + '_ {
        self.iter().map(|(_, v)| v)
    }
    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut V> + '_ {
        self.chunks.iter_mut().flatten().map(|(_, v)| v)
    }
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        self.chunks.first().and_then(|c| c.first()).map(|(k, v)| (k, v))
    }
    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        self.chunks.last().and_then(|c| c.last()).map(|(k, v)| (k, v))
    }
}

impl<K: Ord, V> OrderedMap<K, V> {
    /// The chunk that holds `key` or would receive it.
    fn chunk_of<Q: Ord + ?Sized>(&self, key: &Q) -> usize
    where K: Borrow<Q> {
        self.chunks.partition_point(|c| c[0].0.borrow() <= key).saturating_sub(1)
    }
    fn find<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(usize, usize)>
    where K: Borrow<Q> {
        if self.chunks.is_empty() {
            return None;
        }
        let c = self.chunk_of(key);
        self.chunks[c].binary_search_by(|(k, _)| k.borrow().cmp(key)).ok().map(|i| (c, i))
    }
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where K: Borrow<Q> {
        self.find(key).map(|(c, i)| &self.chunks[c][i].1)
    }
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where K: Borrow<Q> {
        self.find(key).map(|(c, i)| &mut self.chunks[c][i].1)
    }
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where K: Borrow<Q> {
        self.find(key).is_some()
    }
    /// Insert or replace, returning the previous value. Replacement does not
    /// allocates; a new key may need one chunk.
    pub fn try_insert(&mut self, key: K, value: V) -> Result<Option<V>, (NoMemory, K, V)> {
        if self.chunks.is_empty() {
            let mut chunk = match self.take_chunk() {
                Ok(chunk) => chunk,
                Err(error) => return Err((error, key, value)),
            };
            if self.chunks.try_reserve(1).is_err() {
                if self.spare.len() < self.spare.capacity() { self.spare.push(chunk); }
                return Err((NoMemory, key, value));
            }
            chunk.push((key, value));
            self.chunks.push(chunk);
            self.count(1, 1);
            self.len = 1;
            self.promised = self.promised.saturating_sub(1);
            return Ok(None);
        }
        let c = self.chunk_of(&key);
        let i = match self.chunks[c].binary_search_by(|(k, _)| k.cmp(&key)) {
            Ok(i) => return Ok(Some(core::mem::replace(&mut self.chunks[c][i].1, value))),
            Err(i) => i,
        };
        if self.chunks[c].len() < CAP {
            let len = self.chunks[c].len();
            #[cfg(test)]
            measurement::add(len - i);
            self.chunks[c].insert(i, (key, value));
            self.count(len, -1);
            self.count(len + 1, 1);
            self.len += 1;
            self.promised = self.promised.saturating_sub(1);
            return Ok(None);
        }
        // Split: the upper half moves to a new chunk that follows this one.
        if self.chunks.try_reserve(1).is_err() {
            return Err((NoMemory, key, value));
        }
        let mut right = match self.take_chunk() {
            Ok(chunk) => chunk,
            Err(error) => return Err((error, key, value)),
        };
        right.extend(self.chunks[c].drain(HALF..));
        self.count(CAP, -1);
        let (target, at) = if i <= HALF { (c, i) } else { (c + 1, i - HALF) };
        #[cfg(test)]
        measurement::add(HALF + self.chunks.len() - c - 1 + HALF);
        self.chunks.insert(c + 1, right);
        let len = self.chunks[target].len();
        self.chunks[target].insert(at, (key, value));
        self.count(HALF, 1);
        self.count(HALF, 1);
        self.count(len, -1);
        self.count(len + 1, 1);
        self.len += 1;
        self.promised = self.promised.saturating_sub(1);
        Ok(None)
    }
    /// `try_insert` that drops the entry on refusal.
    pub fn put(&mut self, key: K, value: V) -> Result<Option<V>, NoMemory> {
        self.try_insert(key, value).map_err(|(error, _, _)| error)
    }
    /// Insert into room `reserve_inserts` set aside. Inserting past that room is a
    /// defect: it still takes a chunk if the heap gives one, and stops the
    /// kernel otherwise.
    pub fn insert_reserved(&mut self, key: K, value: V) -> Option<V> {
        match self.try_insert(key, value) {
            Ok(previous) => previous,
            Err(_) => panic!("ordered map insert past its reservation"),
        }
    }
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where K: Borrow<Q> {
        let (c, i) = self.find(key)?;
        Some(self.remove_at(c, i).1)
    }
    fn remove_at(&mut self, c: usize, i: usize) -> (K, V) {
        let len = self.chunks[c].len();
        #[cfg(test)]
        measurement::add(len - i - 1);
        let entry = self.chunks[c].remove(i);
        self.count(len, -1);
        self.len -= 1;
        if len == 1 {
            self.retire_chunk(c);
            return entry;
        }
        self.count(len - 1, 1);
        // Merge a sparse chunk into its successor when both fit in half a chunk,
        // so removals do not leave one chunk per entry.
        if len - 1 < CAP / 4 && c + 1 < self.chunks.len() && len - 1 + self.chunks[c + 1].len() <= HALF {
            let next = self.chunks[c + 1].len();
            #[cfg(test)]
            measurement::add(next);
            self.count(next, -1);
            self.count(len - 1, -1);
            let (left, right) = self.chunks.split_at_mut(c + 1);
            // Both chunks have CAP room, so the move does not allocate.
            left[c].extend(right[0].drain(..));
            self.count(len - 1 + next, 1);
            self.retire_chunk(c + 1);
        }
        entry
    }
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        if self.chunks.is_empty() { None } else { Some(self.remove_at(0, 0)) }
    }
    /// Keep only the entries `keep` accepts. It removes only, so it makes no
    /// heap request; an emptied chunk becomes a spare where there is room.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        let mut c = 0;
        while c < self.chunks.len() {
            let before = self.chunks[c].len();
            self.chunks[c].retain(|(k, v)| keep(k, v));
            let after = self.chunks[c].len();
            self.count(before, -1);
            self.len -= before - after;
            if after == 0 {
                self.retire_chunk(c);
            } else {
                self.count(after, 1);
                c += 1;
            }
        }
    }
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        let c = self.chunks.len().checked_sub(1)?;
        let i = self.chunks[c].len() - 1;
        Some(self.remove_at(c, i))
    }
    /// The entry for `key`, inserting `make()` first if it is absent.
    pub fn try_get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> Result<&mut V, NoMemory>
    where K: Clone {
        if self.find(&key).is_none() {
            self.try_insert(key.clone(), make()).map_err(|(error, _, _)| error)?;
        }
        let (c, i) = self.find(&key).expect("inserted above");
        Ok(&mut self.chunks[c][i].1)
    }
    fn start<Q: Ord + ?Sized>(&self, bound: Bound<&Q>) -> (usize, usize)
    where K: Borrow<Q> {
        let (key, inclusive) = match bound {
            Bound::Unbounded => return (0, 0),
            Bound::Included(key) => (key, true),
            Bound::Excluded(key) => (key, false),
        };
        if self.chunks.is_empty() { return (0, 0); }
        let c = self.chunk_of(key);
        let i = self.chunks[c].partition_point(|(k, _)| {
            if inclusive { k.borrow() < key } else { k.borrow() <= key }
        });
        (c, i)
    }
    fn end<Q: Ord + ?Sized>(&self, bound: Bound<&Q>) -> (usize, usize)
    where K: Borrow<Q> {
        let (key, inclusive) = match bound {
            Bound::Unbounded => return (self.chunks.len(), 0),
            Bound::Included(key) => (key, true),
            Bound::Excluded(key) => (key, false),
        };
        if self.chunks.is_empty() { return (0, 0); }
        let c = self.chunk_of(key);
        let i = self.chunks[c].partition_point(|(k, _)| {
            if inclusive { k.borrow() <= key } else { k.borrow() < key }
        });
        (c, i)
    }
    /// Entries with keys in `range`, in order.
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> Range<'_, K, V>
    where K: Borrow<Q> {
        let front = self.start(range.start_bound());
        let back = self.end(range.end_bound());
        let empty = (front.0, front.1) >= (back.0, back.1);
        Range { chunks: &self.chunks, front, back: if empty { front } else { back } }
    }
}

impl<K: Ord + Clone, V: Clone> OrderedMap<K, V> {
    /// A copy with the same entries, or NoMemory after freeing what it allocated.
    pub fn try_clone(&self) -> Result<Self, NoMemory> {
        self.try_clone_with(|value| Ok(value.clone()))
    }
}

impl<K: Ord + Clone, V> OrderedMap<K, V> {
    /// A copy whose values `copy` makes, for values with their own fallible copy.
    pub fn try_clone_with(&self, mut copy: impl FnMut(&V) -> Result<V, NoMemory>) -> Result<Self, NoMemory> {
        let mut out = Self::new();
        out.chunks.try_reserve_exact(self.chunks.len()).map_err(|_| NoMemory)?;
        for chunk in &self.chunks {
            let mut entries = Vec::new();
            entries.try_reserve_exact(CAP).map_err(|_| NoMemory)?;
            for (key, value) in chunk {
                entries.push((key.clone(), copy(value)?));
            }
            out.chunks.push(entries);
        }
        out.len = self.len;
        out.near_full = self.near_full;
        Ok(out)
    }
    /// Move the entries at or above `key` into a new map. The new map's room
    /// is taken first, so a refusal leaves this map unchanged.
    pub fn split_off(&mut self, key: &K) -> Result<Self, NoMemory> {
        let mut tail = Self::new();
        if self.chunks.is_empty() {
            return Ok(tail);
        }
        let (c, i) = self.start(Bound::Included(key));
        let (from, partial) = if c >= self.chunks.len() || i == self.chunks[c].len() {
            (c + 1, None)
        } else if i == 0 {
            (c, None)
        } else {
            (c + 1, Some((c, i)))
        };
        let from = from.min(self.chunks.len());
        let moved = self.chunks.len() - from + usize::from(partial.is_some());
        tail.chunks.try_reserve_exact(moved).map_err(|_| NoMemory)?;
        if let Some((c, i)) = partial {
            let mut chunk = Vec::new();
            chunk.try_reserve_exact(CAP).map_err(|_| NoMemory)?;
            chunk.extend(self.chunks[c].drain(i..));
            tail.chunks.push(chunk);
        }
        tail.chunks.extend(self.chunks.drain(from..));
        self.recount();
        tail.recount();
        Ok(tail)
    }
    fn recount(&mut self) {
        self.near_full = [0; HALF];
        self.len = 0;
        for c in 0..self.chunks.len() {
            let len = self.chunks[c].len();
            self.len += len;
            self.count(len, 1);
        }
    }
}

impl<'a, K, V> IntoIterator for &'a OrderedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Range<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        let back = (self.chunks.len(), 0);
        Range { chunks: &self.chunks, front: (0, 0), back }
    }
}
impl<'a, K> IntoIterator for &'a OrderedSet<K> {
    type Item = &'a K;
    type IntoIter = core::iter::Map<Range<'a, K, ()>, fn((&'a K, &'a ())) -> &'a K>;
    fn into_iter(self) -> Self::IntoIter {
        (&self.map).into_iter().map(|(key, _)| key)
    }
}

/// A double-ended cursor over a key range.
pub struct Range<'a, K, V> {
    chunks: &'a [Vec<(K, V)>],
    // (chunk, index) positions; back is exclusive.
    front: (usize, usize),
    back: (usize, usize),
}
impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.front >= self.back { return None; }
            let (c, i) = self.front;
            if i < self.chunks[c].len() {
                self.front = (c, i + 1);
                let (k, v) = &self.chunks[c][i];
                return Some((k, v));
            }
            self.front = (c + 1, 0);
        }
    }
}
impl<K, V> DoubleEndedIterator for Range<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            if self.front >= self.back { return None; }
            let (c, i) = self.back;
            if i > 0 {
                self.back = (c, i - 1);
                let (k, v) = &self.chunks[c][i - 1];
                return Some((k, v));
            }
            let previous = c.checked_sub(1)?;
            self.back = (previous, self.chunks[previous].len());
        }
    }
}

/// An ordered set over `OrderedMap`.
pub struct OrderedSet<K> {
    map: OrderedMap<K, ()>,
}
impl<K> Default for OrderedSet<K> {
    fn default() -> Self { Self::new() }
}
impl<K> OrderedSet<K> {
    pub const fn new() -> Self { Self { map: OrderedMap::new() } }
    pub fn len(&self) -> usize { self.map.len() }
    pub fn is_empty(&self) -> bool { self.map.is_empty() }
    pub fn reserve_inserts(&mut self, n: usize) -> Result<(), NoMemory> { self.map.reserve_inserts(n) }
    pub fn reserved(&self) -> usize { self.map.reserved() }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &K> + '_ { self.map.keys() }
    pub fn first(&self) -> Option<&K> { self.map.first_key_value().map(|(k, _)| k) }
    pub fn last(&self) -> Option<&K> { self.map.last_key_value().map(|(k, _)| k) }
}
impl<K: Ord> OrderedSet<K> {
    pub fn contains<Q: Ord + ?Sized>(&self, key: &Q) -> bool where K: Borrow<Q> { self.map.contains_key(key) }
    /// Whether `key` was absent; Err leaves the set unchanged.
    pub fn try_insert(&mut self, key: K) -> Result<bool, NoMemory> {
        self.map.try_insert(key, ()).map(|old| old.is_none()).map_err(|(error, _, _)| error)
    }
    pub fn insert_reserved(&mut self, key: K) -> bool { self.map.insert_reserved(key, ()).is_none() }
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> bool where K: Borrow<Q> { self.map.remove(key).is_some() }
    pub fn pop_first(&mut self) -> Option<K> { self.map.pop_first().map(|(k, _)| k) }
    pub fn clear(&mut self) { self.map.clear() }
    /// Keep only the keys `keep` accepts, without allocating.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) { self.map.retain(|key, _| keep(key)) }
    pub fn release_spare(&mut self) { self.map.release_spare(); }
    pub fn try_clone(&self) -> Result<Self, NoMemory> where K: Clone {
        Ok(Self { map: self.map.try_clone()? })
    }
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> impl DoubleEndedIterator<Item = &K> + '_
    where K: Borrow<Q> { self.map.range(range).map(|(k, _)| k) }
}
