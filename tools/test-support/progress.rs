//! The kernel's `sync::Progress` for host checks of who sleeps, and of who only
//! goes round: a check gives its CPU a thread of a lower class (`PARKED`), which
//! runs when the checked thread sleeps and at no other time.
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

thread_local! {
    /// The thread of a lower class that waits for this CPU.
    pub static PARKED: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// A pause or a yield, which leaves its caller ready to run.
#[allow(dead_code)]
#[track_caller]
pub fn goes_round() {
    let parked = PARKED.with_borrow(Option::is_some);
    assert!(!parked, "a thread goes round, and one of a lower class that it waits for never gets its CPU");
    std::thread::yield_now();
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressEnd {
    Advanced,
    Woken,
    Killed,
    Interrupted(i32),
    NoMemory,
    NotSleepable,
}

pub struct Progress(AtomicU64);

#[allow(dead_code)]
impl Progress {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn seq(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// While `look` says to wait, what to give `wait_past`. The number is read first, so
    /// all that the look reads is as new as it, and a change after the look ends the
    /// wait at once. What was read before this call says nothing here.
    pub fn while_seen(&self, look: impl FnOnce() -> bool) -> Option<u64> {
        let seen = self.seq();
        look().then_some(seen)
    }

    /// Sleep while `look` says to wait (`wait_moved`).
    #[track_caller]
    pub fn wait_while(&self, mut look: impl FnMut() -> bool) {
        while let Some(seen) = self.while_seen(&mut look) {
            self.wait_moved(seen);
        }
    }

    pub fn advance(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    pub fn advance_deferred(&self) {
        self.advance();
    }

    /// Sleep until the sequence moves: the parked thread runs, and those of other CPUs.
    #[track_caller]
    pub fn wait_past(&self, seen: u64) -> ProgressEnd {
        if self.seq() != seen {
            return ProgressEnd::Advanced;
        }
        if let Some(thread) = PARKED.take() {
            thread();
        }
        let start = Instant::now();
        while self.seq() == seen {
            assert!(start.elapsed() < Duration::from_secs(10), "nobody ends this sleep");
            std::thread::yield_now();
        }
        ProgressEnd::Woken
    }

    #[track_caller]
    pub fn wait_moved(&self, seen: u64) {
        self.wait_past(seen);
    }
}
