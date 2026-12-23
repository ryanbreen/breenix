//! The slots of one swap area. Compiled unchanged by `tools/swap-host-tests`.
//!
//! A slot is one page of the area. It is in use while it is referred to by a
//! process's swapped page, the write that fills it, or a read that has not
//! finished. What a slot in use holds does not change, and it is not given out
//! again until the last reference goes, so a slow read or write cannot meet
//! another page's bytes.
//!
//! A slot names the frame its page is in until the write has reached the
//! device. A page wanted back before then, or after a failed write, is copied
//! from that frame, so the device is read only for a slot that was written.
//! swapoff(2) gives a slot a frame again (`refill`), for the other processes
//! that have the page.

use alloc::vec::Vec;

/// A word is `frame << REFS_BITS | REFILLED or 0 | references`, or, with no
/// references, `next free slot << REFS_BITS`.
const REFS_BITS: u32 = 24;
/// The device has the page as well as the frame.
const REFILLED: u64 = 1 << (REFS_BITS - 1);
const REFS: u64 = REFILLED - 1;
/// The slots `unfill` looks at in one call.
const LOOKS: usize = 512;
/// Frame numbers fit the rest: 40 bits, or 52 bits of physical address, the
/// most x86-64 and ARM64 have with 4 KiB pages.
const FRAMES: u64 = 1 << (64 - REFS_BITS);

pub struct Slots {
    /// Word 0 is the header's page, which is not given out.
    words: Vec<u64>,
    /// The first free slot, or 0.
    free: u32,
    used: u32,
    /// Slots whose page is still in a frame.
    framed: u32,
}

impl Slots {
    /// Slots 1 to `last`, free. Refused when there is no memory for them.
    pub fn new(last: u32) -> Option<Self> {
        let count = last as usize + 1;
        let mut words = Vec::new();
        words.try_reserve_exact(count).ok()?;
        words.extend((0..count as u64).map(|slot| if slot == u64::from(last) { 0 } else { (slot + 1) << REFS_BITS }));
        Some(Self { words, free: u32::from(last != 0), used: 0, framed: 0 })
    }

    pub fn total(&self) -> u32 {
        (self.words.len() - 1) as u32
    }

    pub fn used(&self) -> u32 {
        self.used
    }

    pub fn framed(&self) -> u32 {
        self.framed
    }

    /// Take a free slot for the page in `frame`, with two references: the
    /// swapped page's and the write's. Frame 0 is no frame.
    pub fn take(&mut self, frame: u64) -> Option<u32> {
        if self.free == 0 || frame == 0 || frame >= FRAMES {
            return None;
        }
        let slot = self.free;
        let word = &mut self.words[slot as usize];
        self.free = (*word >> REFS_BITS) as u32;
        *word = frame << REFS_BITS | 2;
        self.used += 1;
        self.framed += 1;
        Some(slot)
    }

    /// Another reference to a slot in use. False when it has the most a word
    /// can count.
    #[must_use]
    pub fn hold(&mut self, slot: u32) -> bool {
        let word = &mut self.words[slot as usize];
        assert!(*word & REFS != 0, "a free swap slot was referred to");
        let room = *word & REFS != REFS;
        *word += u64::from(room);
        room
    }

    /// The frame the slot's page is still in.
    pub fn frame(&self, slot: u32) -> Option<u64> {
        let word = self.words[slot as usize];
        assert!(word & REFS != 0, "a free swap slot was read");
        Some(word >> REFS_BITS).filter(|&frame| frame != 0)
    }

    /// The write reached the device: the slot gives up its frame.
    pub fn written(&mut self, slot: u32) -> u64 {
        let frame = self.frame(slot).expect("a swap slot was written once");
        self.words[slot as usize] &= REFS;
        self.framed -= 1;
        frame
    }

    /// The page is in `frame` again, which is the slot's until its last
    /// reference goes, or `unfill` takes it back.
    pub fn refill(&mut self, slot: u32, frame: u64) {
        assert!(self.frame(slot).is_none() && frame != 0 && frame < FRAMES);
        self.words[slot as usize] |= frame << REFS_BITS | REFILLED;
        self.framed += 1;
    }

    /// Take back the next frame that `refill` gave a slot from `from` on, which
    /// moves past the slots looked at. False once there is no more to look at.
    #[must_use = "the frame is the caller's to free"]
    pub fn unfill(&mut self, from: &mut usize) -> (Option<u64>, bool) {
        let end = self.words.len().min(*from + LOOKS);
        while *from < end {
            let word = &mut self.words[*from];
            *from += 1;
            if *word & REFILLED != 0 {
                let frame = *word >> REFS_BITS;
                *word &= REFS;
                self.framed -= 1;
                return (Some(frame), true);
            }
        }
        (None, end < self.words.len())
    }

    pub fn references(&self, slot: u32) -> u64 {
        self.words[slot as usize] & REFS
    }

    /// Give up a reference. The last one frees the slot, and returns the frame
    /// its page is in when the write failed or `refill` gave it one.
    #[must_use = "the frame is the caller's to free"]
    pub fn release(&mut self, slot: u32) -> Option<u64> {
        let frame = self.frame(slot);
        let word = &mut self.words[slot as usize];
        *word -= 1;
        if *word & REFS != 0 {
            return None;
        }
        *word = u64::from(self.free) << REFS_BITS;
        self.free = slot;
        self.used -= 1;
        self.framed -= u32::from(frame.is_some());
        frame
    }
}
