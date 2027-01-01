//! How long something held, in ticks of the counter, for readers on other processors. Whoever
//! reads gets the state and its sum from before a change or from after it. While it holds, the
//! sum lacks the moment at which it will have ended.

use crate::time::tsc::read_tsc;
use core::sync::atomic::{fence, AtomicU64, Ordering::*};

/// What was last read of a span, and the counter's value then.
pub(super) type Reading = (u64, u64);

/// The reading after `last`, in which the span has `ticks`. The counters of two processors can
/// differ by a little, and the time of a span neither falls for it nor outruns the clock.
fn after((last, at): Reading, ticks: u64, now: u64) -> Reading {
    let more = (ticks.wrapping_sub(last) as i64).clamp(0, (now - at) as i64);
    (last + more as u64, now)
}

/// A span that any processor can begin and end: one word, whose lowest bit says that it holds.
/// So its moments are even numbers.
pub(super) struct Span(AtomicU64);

impl Span {
    pub(super) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Say whether it holds from now on.
    pub(super) fn set(&self, holds: bool) {
        let mut word = self.0.load(SeqCst);
        while (word & 1 != 0) != holds {
            let now = read_tsc() & !1;
            let next = if holds { word.wrapping_sub(now) | 1 } else { (word & !1).wrapping_add(now) };
            match self.0.compare_exchange(word, next, SeqCst, SeqCst) {
                Ok(_) => return,
                Err(other) => word = other,
            }
        }
    }

    pub(super) fn read(&self, last: Reading) -> Reading {
        let word = self.0.load(Acquire);
        let now = read_tsc().max(last.1);
        after(last, if word & 1 != 0 { (word & !1).wrapping_add(now) } else { word }, now)
    }
}

/// A part of the sum of a span that holds while a word is not 0 in which each processor has bits
/// of its own. Only the holder of the processor's lock changes those, and this, with interrupts
/// masked. So a change writes no other memory that processors share than that word.
#[repr(align(128))]
pub(super) struct Part {
    /// Odd while the word and the sum change.
    changes: AtomicU64,
    sum: AtomicU64,
}

impl Part {
    pub(super) const fn new() -> Self {
        Self { changes: AtomicU64::new(0), sum: AtomicU64::new(0) }
    }

    /// Have `change` change the word, by at least a release, and say what it was and is.
    #[inline]
    pub(super) fn change(&self, change: impl FnOnce() -> (u64, u64)) -> (u64, u64) {
        let changes = self.changes.load(Relaxed);
        self.changes.store(changes + 1, Relaxed);
        let (was, is) = change();
        if (was == 0) != (is == 0) {
            let now = read_tsc();
            let turned = if is != 0 { now.wrapping_neg() } else { now };
            self.sum.store(self.sum.load(Relaxed).wrapping_add(turned), Release);
        }
        self.changes.store(changes + 2, Release);
        (was, is)
    }
}

/// Read a span of which `parts` have the sum, and `holds` reads the word, by at least an
/// acquire. The reading before stands if they change all the time.
pub(super) fn read(parts: &[Part], holds: impl Fn() -> bool, last: Reading) -> Reading {
    let changes = || parts.iter().try_fold(0u64, |all, part| {
        let changes = part.changes.load(Acquire);
        (changes & 1 == 0).then(|| all + changes)
    });
    for _ in 0..64 {
        if let Some(before) = changes() {
            let held = holds();
            let sum = parts.iter().fold(0u64, |sum, part| sum.wrapping_add(part.sum.load(Acquire)));
            fence(Acquire);
            if changes() == Some(before) {
                let now = read_tsc().max(last.1);
                return after(last, if held { sum.wrapping_add(now) } else { sum }, now);
            }
        }
        core::hint::spin_loop();
    }
    last
}
