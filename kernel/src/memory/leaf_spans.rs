//! The leaf custody records of an address space by 2 MiB span, with no kernel
//! dependencies, so `tests/leaf_spans.rs` compiles this file as is.
//!
//! One node holds the records of one span, and the nodes form a digital search
//! tree: a node at depth `d` has the spans whose key bit `d` is 0 on its left
//! and the others on its right. Keys are read from their lowest bit, so the
//! spans of one mapping, whose keys are consecutive, fill the tree evenly, and
//! no address space makes it deeper than a key has bits, 27, however its
//! pages lie (#1365). Nothing is balanced or moved.
//!
//! The tree before this one was shaped like the page tables: a node of 512
//! slots for each table above the last level. A forked child has six of those
//! for its four spans, each past a page and so from the heap's slow path, and
//! making and freeing them took 2.6 us of a fork and exit.

use alloc::boxed::Box;

/// User pages in one span: those of one last-level table, 2 MiB.
pub(super) const SPAN_PAGES: u64 = 512;
const WORDS: usize = (SPAN_PAGES / 64) as usize;

/// The user address space's bits, and with them the bits of a span's key.
const ADDRESS_BITS: u32 = 48;

/// The records of the pages in one span: which are recorded, and which of
/// those own their frame.
pub(super) struct Span {
    pub(super) recorded: [u64; WORDS],
    pub(super) owned: [u64; WORDS],
    key: u32,
    /// The spans below with this depth's key bit 0, and 1.
    below: [Option<Box<Span>>; 2],
}

impl Span {
    /// The word and bit of `page`'s records.
    pub(super) fn bit(page: u64) -> (usize, u64) {
        let index = (page >> 12) % SPAN_PAGES;
        ((index / 64) as usize, 1 << (index % 64))
    }
}

/// The spans of one address space.
pub(super) struct Spans {
    root: Option<Box<Span>>,
}

/// `page`'s key, or None outside the 48-bit user range.
fn key(page: u64) -> Option<u32> {
    (page >> ADDRESS_BITS == 0).then_some((page >> 21) as u32)
}

impl Spans {
    pub(super) const fn new() -> Self {
        Self { root: None }
    }

    pub(super) fn get(&self, page: u64) -> Option<&Span> {
        let key = key(page)?;
        let mut at = self.root.as_deref()?;
        let mut bits = key;
        while at.key != key {
            at = at.below[(bits & 1) as usize].as_deref()?;
            bits >>= 1;
        }
        Some(at)
    }

    pub(super) fn get_mut(&mut self, page: u64) -> Option<&mut Span> {
        let key = key(page)?;
        let mut at = self.root.as_deref_mut()?;
        let mut bits = key;
        while at.key != key {
            at = at.below[(bits & 1) as usize].as_deref_mut()?;
            bits >>= 1;
        }
        Some(at)
    }

    /// Make sure `page`'s span has a node. Returns whether it made one: the
    /// only step that allocates, and it can fail.
    pub(super) fn try_make(&mut self, page: u64) -> Result<bool, &'static str> {
        let key = key(page).ok_or("User page outside leaf custody")?;
        let mut slot = &mut self.root;
        let mut bits = key;
        while let Some(span) = slot {
            if span.key == key {
                return Ok(false);
            }
            slot = &mut span.below[(bits & 1) as usize];
            bits >>= 1;
        }
        let span = Span { recorded: [0; WORDS], owned: [0; WORDS], key, below: [None, None] };
        *slot = Some(Box::try_new(span).map_err(|_| "Failed to reserve leaf custody")?);
        Ok(true)
    }

    /// Free nodes until none is left or `budget` is used up, one unit for each
    /// step, at most two steps for each node. Returns whether none is left.
    /// Until then the tree is only for this to go on with: a node that has
    /// two below it is first turned under its left one, which leaves both out
    /// of their keys' places.
    pub(super) fn clear_bounded(&mut self, budget: &mut u32) -> bool {
        while let Some(mut span) = self.root.take() {
            if *budget == 0 {
                self.root = Some(span);
                return false;
            }
            *budget -= 1;
            let [left, right] = &mut span.below;
            self.root = match (left.take(), right.take()) {
                (Some(mut upper), Some(lower)) => {
                    span.below = [upper.below[1].take(), Some(lower)];
                    upper.below[1] = Some(span);
                    Some(upper)
                }
                (one, other) => one.or(other),
            };
        }
        true
    }
}
