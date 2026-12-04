//! The set behind a boot oracle's frame tally (`frame_tally.rs`): the frames
//! one operation claimed and has not returned, by frame number, with counts by
//! owner class. Lock-free, so the allocator's claim and return paths may use
//! it with interrupts masked and zone or cache locks held. No allocation.
//!
//! One thread inserts (the tally's owner); any thread removes. A frame number
//! is in the set at most once, because the allocator claims a frame only while
//! it is free and the claim's insert happens before the claimant can hand the
//! frame to anyone who could return it.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Classes a slot can carry (4 bits): `FrameOwner`'s 7 owners, 0 for a site
/// the census does not name, and the tally's own classes above them.
pub const CLASSES: usize = 16;

const EMPTY: u64 = 0;
/// A slot whose frame came back. Lookups probe past it; inserts reuse it.
const GONE: u64 = u64::MAX;

fn encode(pfn: u64, class: usize) -> u64 {
    ((pfn + 1) << 4) | (class as u64 & 15)
}

fn pfn_of(slot: u64) -> u64 {
    (slot >> 4) - 1
}

fn class_of(slot: u64) -> usize {
    (slot & 15) as usize
}

/// What a tally holds at one reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// Frames claimed under the tally, by class.
    pub taken: [u64; CLASSES],
    /// Of those, frames returned, by class.
    pub returned: [u64; CLASSES],
    /// Frames the owner returned that were not claimed under the tally, by
    /// the class of the code that allocated them.
    pub foreign: [u64; CLASSES],
    /// Releases of structure pages the tally holds (`note_structure_release`).
    pub structure_released: u64,
    /// An insert found no free slot; the reading undercounts and fails.
    pub overflowed: bool,
}

impl Reading {
    /// Claimed under the tally and not returned.
    pub fn live(&self) -> u64 {
        let taken: u64 = self.taken.iter().sum();
        let returned: u64 = self.returned.iter().sum();
        taken.saturating_sub(returned)
    }

    /// Claimed under the tally in `class` and not returned.
    pub fn kept(&self, class: usize) -> u64 {
        self.taken[class].saturating_sub(self.returned[class])
    }

    /// The frame balance the global used-frame count gave the old oracles,
    /// restricted to this tally: claimed and kept, less foreign returns.
    pub fn net(&self) -> i64 {
        self.live() as i64 - self.foreign.iter().sum::<u64>() as i64
    }
}

pub struct TallySet<const N: usize> {
    slots: [AtomicU64; N],
    taken: [AtomicU64; CLASSES],
    returned: [AtomicU64; CLASSES],
    foreign: [AtomicU64; CLASSES],
    structure_released: AtomicU64,
    overflowed: AtomicBool,
}

impl<const N: usize> TallySet<N> {
    pub const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(EMPTY) }; N],
            taken: [const { AtomicU64::new(0) }; CLASSES],
            returned: [const { AtomicU64::new(0) }; CLASSES],
            foreign: [const { AtomicU64::new(0) }; CLASSES],
            structure_released: AtomicU64::new(0),
            overflowed: AtomicBool::new(false),
        }
    }

    fn home(pfn: u64) -> usize {
        (pfn.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize % N
    }

    /// Empty the set and reset the counts to 0. The caller keeps inserts and
    /// removes out while it runs.
    pub fn clear(&self) {
        for slot in &self.slots {
            slot.store(EMPTY, Ordering::Relaxed);
        }
        for count in self.taken.iter().chain(&self.returned).chain(&self.foreign) {
            count.store(0, Ordering::Relaxed);
        }
        self.structure_released.store(0, Ordering::Relaxed);
        self.overflowed.store(false, Ordering::SeqCst);
    }

    /// Record a claimed frame. Only the owner thread calls this.
    pub fn insert(&self, pfn: u64, class: usize) {
        let class = class % CLASSES;
        let value = encode(pfn, class);
        let mut index = Self::home(pfn);
        for _ in 0..N {
            let slot = &self.slots[index];
            let current = slot.load(Ordering::Acquire);
            if (current == EMPTY || current == GONE)
                && slot
                    .compare_exchange(current, value, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                self.taken[class].fetch_add(1, Ordering::SeqCst);
                return;
            }
            index = (index + 1) % N;
        }
        self.overflowed.store(true, Ordering::SeqCst);
    }

    /// Take a returned frame out of the set and give its class; a frame the
    /// tally did not claim gives no class.
    pub fn remove(&self, pfn: u64) -> Option<usize> {
        let mut index = Self::home(pfn);
        for _ in 0..N {
            let slot = &self.slots[index];
            let current = slot.load(Ordering::Acquire);
            if current == EMPTY {
                return None;
            }
            if current != GONE && pfn_of(current) == pfn {
                if slot
                    .compare_exchange(current, GONE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let class = class_of(current);
                    self.returned[class].fetch_add(1, Ordering::SeqCst);
                    return Some(class);
                }
                return None;
            }
            index = (index + 1) % N;
        }
        None
    }

    /// Whether the set holds frame `pfn` (claimed and not returned).
    fn holds(&self, pfn: u64) -> bool {
        let mut index = Self::home(pfn);
        for _ in 0..N {
            let current = self.slots[index].load(Ordering::Acquire);
            if current == EMPTY {
                return false;
            }
            if current != GONE && pfn_of(current) == pfn {
                return true;
            }
            index = (index + 1) % N;
        }
        false
    }

    /// Count a structure page the set holds that its owner is giving up: it
    /// must come back with a return. A page the set does not hold is not
    /// counted.
    pub fn note_structure_release(&self, pfn: u64) {
        if self.holds(pfn) {
            self.structure_released.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Count a frame the owner returned that the set does not hold.
    pub fn note_foreign(&self, class: usize) {
        self.foreign[class % CLASSES].fetch_add(1, Ordering::SeqCst);
    }

    pub fn reading(&self) -> Reading {
        let mut reading = Reading::default();
        for class in 0..CLASSES {
            reading.taken[class] = self.taken[class].load(Ordering::SeqCst);
            reading.returned[class] = self.returned[class].load(Ordering::SeqCst);
            reading.foreign[class] = self.foreign[class].load(Ordering::SeqCst);
        }
        reading.structure_released = self.structure_released.load(Ordering::SeqCst);
        reading.overflowed = self.overflowed.load(Ordering::SeqCst);
        reading
    }

    /// Up to `out.len()` frames still in the set, as (pfn, class), for a
    /// failing oracle to name. Returns how many were written.
    pub fn live_frames(&self, out: &mut [(u64, usize)]) -> usize {
        let mut written = 0;
        for slot in &self.slots {
            if written == out.len() {
                break;
            }
            let current = slot.load(Ordering::Acquire);
            if current != EMPTY && current != GONE {
                out[written] = (pfn_of(current), class_of(current));
                written += 1;
            }
        }
        written
    }
}
