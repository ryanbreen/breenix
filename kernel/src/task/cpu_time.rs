//! A clock per CPU, separate from the migratable per-thread clocks.
//! proc_stat(5) columns in order. The CPU stays in system mode between
//! stopping one task and dispatching another, even if neither clock runs.
use core::sync::atomic::{fence, AtomicI64, AtomicU64, AtomicUsize, Ordering::*};

#[derive(Clone, Copy)]
pub enum Mode {
    User,
    Nice,
    System,
    Idle,
}

/// A blocked thread can keep its CPU until an interrupt, with no idle
/// dispatch. Resolve the local clock again on return in case it migrated.
#[inline]
pub fn account_halt(blocked: bool, enter: impl Fn(Mode), halt: impl FnOnce()) {
    if blocked {
        enter(Mode::Idle);
    }
    halt();
    if blocked {
        enter(Mode::System);
    }
}

// proc_stat(5), USER_HZ = 100 as in times(2).
const TICK: u64 = 10_000_000;

#[repr(align(64))]
pub struct Clock {
    sequence: AtomicU64,
    mode: AtomicUsize,
    since: AtomicU64,
    // Whole ticks, in ns, and the per-column remainder after rounding.
    credited: [AtomicU64; 4],
    remainder: [AtomicI64; 4],
}

impl Clock {
    pub const fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            mode: AtomicUsize::new(Mode::System as usize),
            since: AtomicU64::new(0),
            credited: [const { AtomicU64::new(0) }; 4],
            remainder: [const { AtomicI64::new(0) }; 4],
        }
    }

    // At a tick boundary, give the tick to the column owed the most
    // time. Carry its debit forward. Short slices count, no column can
    // go backwards, and a read partway through a run predicts the same
    // allocation as the eventual switch. Further whole ticks in this
    // uninterrupted run go directly to its mode.
    fn award(&self, mode: usize, since: u64, now: u64) -> (usize, u64) {
        let first = TICK - since % TICK;
        let mut winner = mode;
        let mut most = self.remainder[mode].load(Relaxed) + first as i64;
        for (i, balance) in self.remainder.iter().enumerate() {
            let owed = balance.load(Relaxed);
            if owed > most {
                most = owed;
                winner = i;
            }
        }
        (winner, (now - since - first) / TICK * TICK)
    }

    /// Only the local CPU writes, with interrupts masked. No atomic
    /// read-modify-write or reader lock on a mode change. The time is read once
    /// the sequence is odd, so a reader that saw a later one looks again, and
    /// does not give the old mode time that the new one gets. Only a full
    /// barrier would make that certain, which is too dear here: `CpuReport`
    /// makes up for a reader that did not see the odd sequence yet.
    #[inline]
    pub fn enter(&self, next: Mode, time: impl FnOnce() -> u64) {
        let mode = self.mode.load(Relaxed);
        if mode == next as usize {
            return;
        }
        let since = self.since.load(Relaxed);
        let seq = self.sequence.load(Relaxed);
        self.sequence.store(seq.wrapping_add(1), Relaxed);
        fence(Release);
        let now = time().max(since);
        let mut elapsed = now - since;
        if now / TICK != since / TICK {
            let (winner, full) = self.award(mode, since, now);
            self.credited[winner].store(self.credited[winner].load(Relaxed) + TICK, Relaxed);
            self.remainder[winner]
                .store(self.remainder[winner].load(Relaxed) - TICK as i64, Relaxed);
            self.credited[mode].store(self.credited[mode].load(Relaxed) + full, Relaxed);
            elapsed -= full;
        }
        self.remainder[mode].store(self.remainder[mode].load(Relaxed) + elapsed as i64, Relaxed);
        self.since.store(now, Relaxed);
        self.mode.store(next as usize, Relaxed);
        self.sequence.store(seq.wrapping_add(2), Release);
    }

    /// Include the still-open interval, without advancing another CPU's clock.
    pub fn sample(&self, time: impl Fn() -> u64) -> [u64; 4] {
        loop {
            let seq = self.sequence.load(Acquire);
            if seq & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let mode = self.mode.load(Relaxed);
            let since = self.since.load(Relaxed);
            let mut ns = self.credited.each_ref().map(|n| n.load(Relaxed));
            let now = time().max(since);
            if now / TICK != since / TICK {
                let (winner, full) = self.award(mode, since, now);
                ns[winner] += TICK;
                ns[mode] += full;
            }
            fence(Acquire);
            if self.sequence.load(Relaxed) == seq {
                return ns;
            }
        }
    }
}
