//! When an idle CPU may stop its timer tick, for how long, and whether its
//! last polls paid.
//!
//! The tick is off only while a CPU waits in its idle loop. The rule that
//! keeps work from being stranded: work is posted by a CPU that is awake, and
//! an awake CPU has its tick. It either does the work before it waits, or
//! finds the work still there when it decides whether to stop its own tick,
//! and keeps it. A CPU whose tick is on wakes the stopped ones for as long as
//! there is work for them. So the last CPU to stop its tick has seen no work,
//! and a store another CPU has yet to see costs one tick and not the work.
//! What names one CPU (a thread queued there, a wake inbox entry) is sent as a
//! reschedule interrupt, which ends the wait whether or not there is a tick.
//!
//! Core only: the host model `tests/idle_tick_model.rs` compiles this file.

use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// The longest a CPU goes without a timer interrupt, however often something
/// else wakes it. CPU 0's looks for a soft lockup of 5 s, and each CPU's shows
/// the others that its timer is alive.
pub const LONGEST_WAIT_MS: u64 = 1_000;

/// Set in a CPU's word while its tick is stopped. The rest is a tick: while
/// stopped, the one it will wake by; otherwise the one it last woke at.
const STOPPED: u64 = 1;

/// Written by its CPU twice in each wait, so on a cache line of its own.
#[repr(align(128))]
struct Cpu {
    word: AtomicU64,
    /// How late its last timed waits ended, in `EIGHTH`s of the time they were
    /// armed for (`arm_ahead`).
    late: AtomicU8,
    /// An eighth of that time for the wait it is in, 0 when too short to tell.
    eighth: AtomicU64,
}

/// Which CPUs have stopped their tick, and until when all keep it.
pub struct IdleTicks<const CPUS: usize> {
    cpus: [Cpu; CPUS],
    held_until: AtomicU64,
}

impl<const CPUS: usize> IdleTicks<CPUS> {
    pub const fn new() -> Self {
        Self {
            cpus: [const {
                Cpu { word: AtomicU64::new(0), late: AtomicU8::new(EIGHTH as u8), eighth: AtomicU64::new(0) }
            }; CPUS],
            held_until: AtomicU64::new(0),
        }
    }

    /// Have idle CPUs keep their tick, and those that stopped it start it
    /// again, for `ticks` from `now`: something was deferred to idle passes or
    /// waits for every CPU to pass through the scheduler.
    pub fn hold(&self, now: u64, ticks: u64) {
        self.held_until.fetch_max(now + ticks, Ordering::Relaxed);
    }

    pub fn held(&self, now: u64) -> bool {
        now < self.held_until.load(Ordering::Relaxed)
    }

    /// `cpu`, about to wait with its tick stopped, will wake by tick `until`.
    pub fn stop(&self, cpu: usize, until: u64) {
        self.cpus[cpu].word.store(until << 1 | STOPPED, Ordering::Relaxed);
    }

    /// How long to arm `cpu`'s timer for, for an interrupt due in `wait`.
    pub fn arm(&self, cpu: usize, wait: u64, tick: u64) -> u64 {
        let cpu = &self.cpus[cpu];
        let armed = arm_ahead(wait, tick, cpu.late.load(Ordering::Relaxed));
        // The cost of any wake hides an eighth of a short wait.
        let eighth = if armed < tick / 2 { 0 } else { (armed / 8).min(tick) };
        cpu.eighth.store(eighth, Ordering::Relaxed);
        armed
    }

    /// `cpu`'s wait ended `late` after the time its timer was armed for, or
    /// before it (0). A wait that something else ended says too little, so the
    /// estimate rises at once and falls slowly.
    pub fn ended(&self, cpu: usize, late: u64) {
        let cpu = &self.cpus[cpu];
        let eighth = cpu.eighth.load(Ordering::Relaxed);
        if late != 0 && eighth != 0 {
            let seen = ((late + eighth / 2) / eighth).min(MOST_LATE) * EIGHTH;
            let before = cpu.late.load(Ordering::Relaxed);
            cpu.late.store((seen as u8).max(before.saturating_sub(1)), Ordering::Relaxed);
        }
    }

    /// `cpu` woke at tick `now`, and its tick is on.
    pub fn resume(&self, cpu: usize, now: u64) {
        self.cpus[cpu].word.store(now << 1, Ordering::Relaxed);
    }

    pub fn stopped(&self, cpu: usize) -> bool {
        self.cpus[cpu].word.load(Ordering::Relaxed) & STOPPED != 0
    }

    /// `cpu` is being sent an interrupt at tick `now`, so it is expected awake
    /// from then and not when its wait would have ended.
    pub fn kicked(&self, cpu: usize, now: u64) {
        let word = self.cpus[cpu].word.load(Ordering::Relaxed);
        if word & STOPPED != 0 && word >> 1 > now {
            // A failure means the CPU woke, or another sender was first.
            let _ = self.cpus[cpu].word.compare_exchange(
                word,
                now << 1 | STOPPED,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    /// The latest tick, up to `now`, at which `cpu` was known to be live: it is
    /// waiting as it said it would, or it woke then. 0 before its first wait.
    pub fn live_tick(&self, cpu: usize, now: u64) -> u64 {
        (self.cpus[cpu].word.load(Ordering::Relaxed) >> 1).min(now)
    }
}

/// How long, in ns, an idle CPU may wait with its tick stopped, or None to
/// keep the tick, as there is work a tick finds. The wait is for `deadline`, the
/// earliest one the CPU answers for, within `waits`: one that passed since the
/// CPU's last scheduler entry is worth an interrupt sooner than the next tick.
/// The longest wait counts from the CPU's last timer interrupt, `ticked` ago. A
/// CPU that other interrupts keep waking would otherwise put its timer off each
/// time. Once that long has passed the tick stays on, and no wake moves it.
pub fn wait_ns(
    work: bool,
    now: u64,
    deadline: u64,
    ticked: u64,
    waits: RangeInclusive<u64>,
) -> Option<u64> {
    let left = waits.end().saturating_sub(ticked);
    (!work && left != 0).then(|| deadline.saturating_sub(now).min(left).max(*waits.start()))
}

/// An eighth of the time armed for, in the steps the estimate falls by.
const EIGHTH: u64 = 8;
/// The most eighths a wait is armed ahead for.
const MOST_LATE: u64 = 4;

/// How long to arm the timer for, for an interrupt due in `wait`. A host may
/// deliver a guest's timer late by a share of the time it was armed for: macOS
/// takes an eighth, at most 1 ms, or at other times a quarter, at most 2 ms.
/// `late` is that share in `EIGHTH`s, each at most a `tick`. The timer is armed
/// early by as much, so such an interrupt is on time, and one that comes early
/// is followed by a wait for the little that is left.
fn arm_ahead(wait: u64, tick: u64, late: u8) -> u64 {
    let late = late as u64;
    wait - (wait * late / (8 * EIGHTH + late)).min(late * tick / EIGHTH)
}

/// Misses in a row after which an idle CPU stops polling.
const POLL_MISSES: u8 = 3;
/// Of the waits it then goes into without polling, one in this many polls.
const POLL_PROBE: u8 = 16;

/// Whether an idle CPU's polls find work often enough to go on polling. A poll
/// that found work where a wait would have begun pays for a few that do not.
/// A CPU whose polls stopped paying polls now and then to find out when they
/// pay again, as they do within a request-and-reply exchange.
pub struct PollRecord {
    misses: u8,
    skipped: u8,
}

impl PollRecord {
    pub const fn new() -> Self {
        Self { misses: 0, skipped: 0 }
    }

    /// Whether to poll before this wait.
    pub fn poll_now(&mut self) -> bool {
        if self.misses < POLL_MISSES {
            return true;
        }
        self.skipped += 1;
        if self.skipped < POLL_PROBE {
            return false;
        }
        self.skipped = 0;
        true
    }

    /// A poll ended, after `checks` looks, with work found or not. Work found at
    /// the first look was there without polling, and says nothing.
    pub fn note(&mut self, found: bool, checks: u32) {
        if !found {
            self.misses = (self.misses + 1).min(POLL_MISSES);
        } else if checks > 1 {
            self.misses = 0;
        }
    }
}
