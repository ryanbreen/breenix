//! Accounting for the window oracles' injected moves. Each oracle runs one
//! subject at a time and joins it before starting the next attempt.
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

pub static PREEMPT: Move = Move::new();
pub static SLAB: Move = Move::new();
pub static EXIT_KICK: Move = Move::new();

pub struct Move {
    tid: AtomicU64,
    source: AtomicUsize,
    home: AtomicUsize,
    refused: AtomicU64,
    held: AtomicU64,
    pending: AtomicBool,
    delivered: AtomicU64,
}

impl Move {
    const fn new() -> Self {
        Self {
            tid: AtomicU64::new(0),
            source: AtomicUsize::new(0),
            home: AtomicUsize::new(0),
            refused: AtomicU64::new(0),
            held: AtomicU64::new(0),
            pending: AtomicBool::new(false),
            delivered: AtomicU64::new(0),
        }
    }

    // Called with interrupts masked on the subject CPU just before the
    // pin change. Its scheduler lock publishes the move to other CPUs.
    pub fn begin(&self, tid: u64, source: usize, home: usize) {
        self.source.store(source, Relaxed);
        self.home.store(home, Relaxed);
        self.pending.store(false, Relaxed);
        self.tid.store(tid, Relaxed);
    }

    pub fn end(&self) {
        self.tid.store(0, Relaxed);
    }

    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.refused.load(Relaxed),
            self.held.load(Relaxed),
            self.delivered.load(Relaxed),
        )
    }
}

fn subject(tid: u64, home: usize) -> Option<&'static Move> {
    [&PREEMPT, &SLAB, &EXIT_KICK]
        .into_iter()
        .find(|m| tid != 0 && m.tid.load(Relaxed) == tid && m.home.load(Relaxed) == home)
}

pub fn refused(tid: u64, source: usize, home: usize) -> bool {
    subject(tid, home).is_some_and(|m| {
        if source != m.source.load(Relaxed) {
            return false;
        }
        m.refused.fetch_add(1, Relaxed);
        true
    })
}

pub fn held(tid: u64, source: usize, home: usize) -> bool {
    subject(tid, home).is_some_and(|m| {
        if source != m.source.load(Relaxed) {
            return false;
        }
        m.pending.store(true, Relaxed);
        m.held.fetch_add(1, Relaxed);
        true
    })
}

pub fn delivered(tid: u64, home: usize) -> bool {
    subject(tid, home).is_some_and(|m| {
        if !m.pending.swap(false, Relaxed) {
            return false;
        }
        m.delivered.fetch_add(1, Relaxed);
        true
    })
}

pub fn dispatched(tid: u64, cpu: usize) {
    if let Some(m) = subject(tid, cpu) {
        m.end();
    }
}
