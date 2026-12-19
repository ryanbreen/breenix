//! A directory's names. Entries keep the order they were made in, and each
//! keeps its cookie, so a directory read that stopped after one resumes at the
//! next whatever was added or removed meanwhile. A hash table of entry
//! positions finds a name.
use crate::fs::{errno::Errno, vfs::NodeKind};
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;

const EMPTY: u32 = 0;
const REMOVED: u32 = u32::MAX;
/// Removed entries a directory keeps before it closes the gaps.
const SLACK: usize = 32;
/// The first entry's cookie. The VFS supplies "." and ".." itself.
const FIRST: u64 = 2;

pub(super) struct Entry {
    cookie: u64,
    hash: u32,
    /// 0 marks a removed entry.
    pub ino: u64,
    pub kind: NodeKind,
    pub name: Vec<u8>,
}

pub(super) struct Dir {
    pub parent: u64,
    entries: Vec<Entry>,
    /// Entry positions plus one, `EMPTY`, or `REMOVED`; a power of two long.
    slots: Vec<u32>,
    /// Slots that are not `EMPTY`.
    filled: usize,
    live: usize,
    next: u64,
}

impl Dir {
    pub fn new(parent: u64) -> Self {
        Self { parent, entries: Vec::new(), slots: Vec::new(), filled: 0, live: 0, next: FIRST }
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn get(&self, name: &[u8]) -> Option<&Entry> {
        let slot = self.slot(name)?;
        Some(&self.entries[self.slots[slot] as usize - 1])
    }

    pub fn get_mut(&mut self, name: &[u8]) -> Option<&mut Entry> {
        let slot = self.slot(name)?;
        Some(&mut self.entries[self.slots[slot] as usize - 1])
    }

    /// Room for one more entry, so that `insert` cannot fail.
    pub fn reserve(&mut self) -> Result<(), Errno> {
        let no_memory = |_| Errno(ENOMEM);
        self.entries.try_reserve(1).map_err(no_memory)?;
        if (self.filled + 1) * 4 <= self.slots.len() * 3 {
            return Ok(());
        }
        let length = ((self.live + 1) * 2).next_power_of_two().max(8);
        if length > self.slots.len() {
            let mut slots = Vec::new();
            slots.try_reserve_exact(length).map_err(no_memory)?;
            slots.resize(length, EMPTY);
            self.slots = slots;
        }
        self.index();
        Ok(())
    }

    /// Add `name`, which is absent, after `reserve`.
    pub fn insert(&mut self, name: Vec<u8>, ino: u64, kind: NodeKind) {
        let hash = hash(&name);
        self.entries.push(Entry { cookie: self.next, hash, ino, kind, name });
        self.next += 1;
        self.live += 1;
        self.place(self.entries.len() - 1);
    }

    pub fn remove(&mut self, name: &[u8]) {
        let Some(slot) = self.slot(name) else { return };
        let entry = &mut self.entries[self.slots[slot] as usize - 1];
        entry.ino = 0;
        entry.name = Vec::new();
        self.slots[slot] = REMOVED;
        self.live -= 1;
        if self.entries.len() > 2 * self.live + SLACK {
            self.entries.retain(|entry| entry.ino != 0);
            self.index();
        }
    }

    /// Entries from `cookie` on, each with the cookie after it.
    pub fn from(&self, cookie: u64) -> impl Iterator<Item = (&Entry, u64)> {
        let first = self.entries.partition_point(|entry| entry.cookie < cookie);
        self.entries[first..].iter().filter(|entry| entry.ino != 0).map(|entry| (entry, entry.cookie + 1))
    }

    fn slot(&self, name: &[u8]) -> Option<usize> {
        let mask = self.slots.len().checked_sub(1)?;
        let hash = hash(name);
        let mut at = hash as usize & mask;
        loop {
            match self.slots[at] {
                EMPTY => return None,
                REMOVED => {}
                position => {
                    let entry = &self.entries[position as usize - 1];
                    if entry.hash == hash && entry.name == name {
                        return Some(at);
                    }
                }
            }
            at = (at + 1) & mask;
        }
    }

    /// Point a free slot at the entry at `position`. `reserve` keeps a
    /// quarter of the slots empty, so the search ends.
    fn place(&mut self, position: usize) {
        let mask = self.slots.len() - 1;
        let mut at = self.entries[position].hash as usize & mask;
        while self.slots[at] != EMPTY {
            at = (at + 1) & mask;
        }
        self.slots[at] = position as u32 + 1;
        self.filled += 1;
    }

    /// Build the table again over the entries, in the slots it has.
    fn index(&mut self) {
        self.slots.fill(EMPTY);
        self.filled = 0;
        for position in 0..self.entries.len() {
            if self.entries[position].ino != 0 {
                self.place(position);
            }
        }
    }
}

/// FNV-1a (Fowler, Noll, and Vo), 32 bits.
fn hash(name: &[u8]) -> u32 {
    name.iter().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193))
}
