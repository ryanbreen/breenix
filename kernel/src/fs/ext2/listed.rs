//! The list of orphans as a mount with a journal has it: in the order in which they
//! came, and each found at once, as a tree that is removed puts all its files here.

use alloc::vec::Vec;

/// An inode on the list, or none (0), and its neighbors.
#[derive(Clone, Copy, Default)]
struct Entry {
    ino: u32,
    older: u32,
    newer: u32,
}

/// The entries lie at the place that their number gives, or at the next that was
/// free. At least half of the places are free.
#[derive(Default)]
pub(super) struct Listed {
    places: Vec<Entry>,
    count: usize,
    last: u32,
}

impl Listed {
    /// Room that a short list may keep once it is empty.
    const SMALL: usize = 1024;

    pub(super) fn len(&self) -> usize {
        self.count
    }

    /// The one that came last, which is the first on the disk, or 0.
    pub(super) fn last(&self) -> u32 {
        self.last
    }

    fn home(&self, ino: u32) -> usize {
        // The upper bits of a product with 2^32 over the golden ratio.
        let mixed = u64::from(ino.wrapping_mul(0x9e37_79b1));
        (mixed * self.places.len() as u64 >> 32) as usize
    }

    fn after(&self, at: usize) -> usize {
        (at + 1) & (self.places.len() - 1)
    }

    fn find(&self, ino: u32) -> Option<usize> {
        if self.count == 0 || ino == 0 {
            return None;
        }
        let mut at = self.home(ino);
        while self.places[at].ino != ino {
            if self.places[at].ino == 0 {
                return None;
            }
            at = self.after(at);
        }
        Some(at)
    }

    pub(super) fn contains(&self, ino: u32) -> bool {
        self.find(ino).is_some()
    }

    /// The one that came before `ino`, and the one after it, each 0 if there is none.
    pub(super) fn neighbors(&self, ino: u32) -> Option<(u32, u32)> {
        self.find(ino).map(|at| (self.places[at].older, self.places[at].newer))
    }

    /// Room for one more. Returns whether there is.
    pub(super) fn reserve(&mut self) -> bool {
        if 2 * (self.count + 1) <= self.places.len() {
            return true;
        }
        let mut places = Vec::new();
        let size = (2 * self.places.len()).max(64);
        if places.try_reserve_exact(size).is_err() {
            return false;
        }
        places.resize(size, Entry::default());
        for entry in core::mem::replace(&mut self.places, places) {
            if entry.ino != 0 {
                self.put(entry);
            }
        }
        true
    }

    fn put(&mut self, entry: Entry) {
        let mut at = self.home(entry.ino);
        while self.places[at].ino != 0 {
            at = self.after(at);
        }
        self.places[at] = entry;
    }

    /// Put `ino` last, which is not on the list. `reserve` came before.
    pub(super) fn push(&mut self, ino: u32) {
        if let Some(at) = self.find(self.last) {
            self.places[at].newer = ino;
        }
        self.put(Entry { ino, older: self.last, newer: 0 });
        (self.last, self.count) = (ino, self.count + 1);
    }

    pub(super) fn remove(&mut self, ino: u32) {
        let Some(mut hole) = self.find(ino) else { return };
        let Entry { older, newer, .. } = self.places[hole];
        if let Some(at) = self.find(older) {
            self.places[at].newer = newer;
        }
        match self.find(newer) {
            Some(at) => self.places[at].older = older,
            None => self.last = older,
        }
        // Those behind it that would no longer be found move up.
        let mask = self.places.len() - 1;
        let mut at = self.after(hole);
        while self.places[at].ino != 0 {
            let away = at.wrapping_sub(self.home(self.places[at].ino)) & mask;
            if away >= at.wrapping_sub(hole) & mask {
                self.places[hole] = self.places[at];
                hole = at;
            }
            at = self.after(at);
        }
        self.places[hole] = Entry::default();
        self.count -= 1;
        if self.count == 0 && self.places.len() > Self::SMALL {
            self.places = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Beside a plain list, with numbers that follow each other and others.
    #[test]
    fn a_list_of_orphans_is_as_a_plain_one() {
        let (mut listed, mut plain, mut random) = (Listed::default(), Vec::<u32>::new(), 1u32);
        for round in 0..40_000 {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let pick = (random >> 4) as usize;
            // It grows, it shrinks to nothing, and so on.
            if plain.is_empty() || (round / 5000 % 2 == 0) == (pick % 4 != 0) {
                let ino = if pick % 3 == 0 { random | 1 } else { 11 + (pick % 9000) as u32 };
                assert_eq!(listed.contains(ino), plain.contains(&ino));
                if !plain.contains(&ino) {
                    assert!(listed.reserve());
                    listed.push(ino);
                    plain.push(ino);
                }
            } else {
                let at = if pick % 2 == 0 { pick % plain.len() } else { 0 };
                let ino = plain[at];
                let older = at.checked_sub(1).map_or(0, |at| plain[at]);
                assert_eq!(listed.neighbors(ino), Some((older, plain.get(at + 1).copied().unwrap_or(0))));
                listed.remove(ino);
                plain.remove(at);
                assert_eq!(listed.neighbors(ino), None);
            }
            assert_eq!((listed.len(), listed.last()), (plain.len(), plain.last().copied().unwrap_or(0)));
        }
        while listed.last() != 0 {
            assert_eq!(plain.pop(), Some(listed.last()));
            listed.remove(listed.last());
        }
        assert!(plain.is_empty());
    }
}
