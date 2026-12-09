//! Which slots of a leaf-custody tree node hold a child, so the node's
//! bounded teardown passes over its empty slots a word at a time.
//!
//! A fork-exec child's two custody trees hold about a dozen children in
//! nodes of 512 slots each; stepping each empty slot cost its teardown
//! several thousand steps (DEV-315 profile). The bitmap is set when a slot
//! gains its child and cleared when the teardown frees it; slots are not
//! emptied in between (`process_memory::OwnedLeafFrames`).

/// Slots per node, as per page-table level.
pub(crate) const SLOTS: usize = 512;

/// One bit per slot, set while the slot holds a child; a cleared bitmap
/// marks the node empty, as `LeafZeroed` requires.
pub(crate) struct Occupancy {
    words: [u64; SLOTS / 64],
}

impl Occupancy {
    #[cfg(test)]
    pub(crate) const fn new() -> Self {
        Self { words: [0; SLOTS / 64] }
    }

    pub(crate) fn set(&mut self, index: usize) {
        self.words[index / 64] |= 1 << (index % 64);
    }

    pub(crate) fn clear(&mut self, index: usize) {
        self.words[index / 64] &= !(1 << (index % 64));
    }

    /// Move `*next` to the first occupied slot at or after it and return
    /// that slot. Each word of empty slots passed over costs one unit of
    /// `budget`. Without a slot to return, either the budget ran out first,
    /// leaving `*next` where the next call resumes, or no slot past
    /// `*next` is occupied, leaving `*next` at `SLOTS`.
    pub(crate) fn seek(&self, next: &mut usize, budget: &mut u32) -> Option<usize> {
        while *next < SLOTS {
            if *budget == 0 {
                return None;
            }
            let word = *next / 64;
            let bits = self.words[word] & (!0u64 << (*next % 64));
            if bits != 0 {
                *next = word * 64 + bits.trailing_zeros() as usize;
                return Some(*next);
            }
            *next = (word + 1) * 64;
            *budget -= 1;
        }
        None
    }
}
