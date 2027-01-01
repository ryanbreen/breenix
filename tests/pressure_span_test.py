"""The sums behind /proc/pressure (kernel/src/task/scheduler/span.rs), compiled on the host from
the tree, with atomics that let a reader look after each write of a writer. It gets the state
and the sum from before the change or from after it, and no sum ever falls.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

SPAN = Path(__file__).resolve().parents[1] / 'kernel/src/task/scheduler/span.rs'

MODEL = r'''
#![allow(dead_code)]
mod atomic {
    use std::cell::RefCell;
    pub use std::sync::atomic::{fence, Ordering};
    thread_local! { static LOOK: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) }; }

    /// Run `change` with `look` after each write.
    pub fn looking(look: impl FnMut() + 'static, change: impl FnOnce()) {
        LOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(look)));
        change();
        LOOK.with(|slot| *slot.borrow_mut() = None);
    }
    fn wrote() {
        // What looks can write nothing itself.
        let look = LOOK.with(|slot| slot.borrow_mut().take());
        if let Some(mut look) = look {
            look();
            LOOK.with(|slot| *slot.borrow_mut() = Some(look));
        }
    }
    pub struct AtomicU64(std::sync::atomic::AtomicU64);
    impl AtomicU64 {
        pub const fn new(value: u64) -> Self { Self(std::sync::atomic::AtomicU64::new(value)) }
        pub fn load(&self, order: Ordering) -> u64 { self.0.load(order) }
        pub fn store(&self, value: u64, order: Ordering) { self.0.store(value, order); wrote(); }
        pub fn swap(&self, value: u64, order: Ordering) -> u64 { let was = self.0.swap(value, order); wrote(); was }
        pub fn compare_exchange(&self, old: u64, new: u64, yes: Ordering, no: Ordering) -> Result<u64, u64> {
            let done = self.0.compare_exchange(old, new, yes, no);
            wrote();
            done
        }
    }
}

mod time { pub mod tsc {
    use std::cell::Cell;
    thread_local! {
        pub static NOW: Cell<u64> = const { Cell::new(0) };
        /// How far the counter of the processor that reads it is ahead of the others'.
        pub static AHEAD: Cell<u64> = const { Cell::new(0) };
    }
    pub fn read_tsc() -> u64 { NOW.get() + AHEAD.get() }
} }
use time::tsc::{AHEAD, NOW};

mod span {
@SPAN@
}
use atomic::{looking, AtomicU64, Ordering::*};
use span::{Part, Reading, Span};
use std::{cell::Cell, rc::Rc};

/// The span that `PARTS` has the sum of holds while `WORD` is not 0.
struct Queues { word: AtomicU64, parts: [Part; 3] }
impl Queues {
    fn set(&self, cpu: usize, queued: bool) {
        let was = self.word.load(Relaxed);
        let is = if queued { was | 1 << cpu } else { was & !(1 << cpu) };
        self.parts[cpu].change(|| (self.word.swap(is, Release), is));
    }
    fn read(&self, last: Reading) -> Reading { span::read(&self.parts, || self.word.load(Acquire) != 0, last) }
}

/// One of each kind, for as long as the program runs: `set(processor, holds)`, and `read(last)`.
fn kinds() -> [(Box<dyn Fn(usize, bool)>, Rc<dyn Fn(Reading) -> Reading>); 2] {
    let span: &'static Span = Box::leak(Box::new(Span::new()));
    let queues: &'static Queues =
        Box::leak(Box::new(Queues { word: AtomicU64::new(0), parts: [const { Part::new() }; 3] }));
    [
        (Box::new(move |_, holds| span.set(holds)), Rc::new(move |last| span.read(last))),
        (Box::new(move |cpu, holds| queues.set(cpu, holds)), Rc::new(move |last| queues.read(last))),
    ]
}

#[test]
fn a_reader_between_two_writes_sees_all_or_nothing() {
    for (kind, (set, read)) in kinds().into_iter().enumerate() {
        // It holds from 1000 to 1600, from 2000 to 2010, and then from 5000 on.
        let mut total = 0;
        for (begins, ends) in [(1_000, 1_600), (2_000, 2_010), (5_000, 9_000)] {
            for (at, holds) in [(begins, true), (ends, false)] {
                NOW.set(at - 2);
                total += if holds { 0 } else { ends - begins };
                let before = read((0, 0));
                assert_eq!(before, (if holds { total } else { total - 2 }, at - 2), "kind {kind}");
                // The change takes no time, so what comes before it and after it is the same. Who finds
                // that it is under way keeps what was read last.
                NOW.set(at);
                let looks = Rc::new(Cell::new(0));
                let (count, reader) = (looks.clone(), read.clone());
                looking(move || {
                    count.set(count.get() + 1);
                    for last in [(0, 0), before] {
                        let now = reader(last);
                        assert!(now == (total, at) || now == last, "kind {kind} at {at}: {now:?} after {last:?}");
                    }
                }, || set(0, holds));
                assert!(looks.get() > 0);
                assert_eq!(read(before), (total, at), "kind {kind}");
            }
        }
    }
}

#[test]
fn no_sum_falls_or_outruns_the_clock() {
    for (kind, (set, read)) in kinds().into_iter().enumerate() {
        let (mut seed, last) = (7u64, Rc::new(Cell::new((0, 0))));
        let mut random = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..20_000 {
            // Each change comes from one of three processors, whose counters differ by up to 3.
            NOW.set(NOW.get() + random(6));
            let (cpu, holds, ahead) = (random(3), random(2) == 1, random(4));
            AHEAD.set(cpu + 1);
            let (reader, seen) = (read.clone(), last.clone());
            let look = move || {
                let before: Reading = seen.get();
                let own = AHEAD.replace(ahead);
                let now = reader(before);
                AHEAD.set(own);
                assert!(now.0 >= before.0 && now.0 - before.0 <= now.1 - before.1, "kind {kind}: {before:?}, {now:?}");
                seen.set(now);
            };
            looking(look.clone(), || set(cpu as usize, holds));
            look.clone()();
        }
        assert!(last.get().0 > 1_000);
    }
}
'''


class PressureSpan(unittest.TestCase):
    def test_sums_are_published_whole(self):
        span = SPAN.read_text()
        real = 'use core::sync::atomic::{'
        self.assertEqual(span.count(real), 1)
        span = span.replace(real, 'use crate::atomic::{').replace('//!', '//')
        run_rust(self, MODEL.replace('@SPAN@', span))


if __name__ == '__main__':
    unittest.main()
