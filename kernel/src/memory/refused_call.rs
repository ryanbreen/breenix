//! A system call that the kernel had no memory for, made once more when there
//! may be some.
//!
//! An allocation does not wait for memory itself: its caller can hold a lock that
//! reclaim, `swapd`, or the end of a process needs. It notes in the thread that it
//! was refused (`Call::refused`). A call that then fails has changed nothing and
//! holds nothing, so the dispatcher waits there and makes it again
//! (`Call::go_on`). A limit of the caller, such as RLIMIT_AS, refuses it with no
//! note, and is its answer at once.
//!
//! The module has no kernel dependency.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

/// The waits in a row in which no memory comes free before a call fails.
pub const MOST_WAITS: u32 = 4;
/// How long the waits in which memory comes free do not count: others can have
/// taken it.
pub const PATIENCE_NS: u64 = 30_000_000_000;

/// The kernel had no memory for a request of this call.
const REFUSED: u8 = 1;
/// The call is being made again.
const AGAIN: u8 = 2;
/// `timed_from` is this call's.
const TIMED: u8 = 4;
/// The call is being made again, and is to have `timed_from` back.
const TIMED_AGAIN: u8 = 8;

/// What a thread knows of the memory for the system call it makes. Only the
/// thread itself uses it, and no interrupt handler.
pub struct Call {
    state: AtomicU8,
    /// `Memory::freed` when the first request was refused, or after the last wait.
    seen: AtomicU64,
    /// When `PATIENCE_NS` is over.
    until: AtomicU64,
    waits: AtomicU32,
    timed_from: AtomicU64,
}

/// What a wait needs from the kernel.
pub trait Memory {
    fn now(&mut self) -> u64;
    /// Whether the thread is to end.
    fn ends(&mut self) -> bool;
    /// Moves each time that memory comes free.
    fn freed(&mut self) -> u64;
    /// Sleep until that differs from `seen`, or a short time. False if the thread
    /// may not sleep, or is to end.
    fn wait(&mut self, seen: u64) -> bool;
}

impl Call {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            seen: AtomicU64::new(0),
            until: AtomicU64::new(0),
            waits: AtomicU32::new(0),
            timed_from: AtomicU64::new(0),
        }
    }

    /// Another call begins.
    #[inline]
    pub fn begin(&self) {
        self.state.store(0, Ordering::Relaxed);
    }

    fn state(&self) -> u8 {
        self.state.load(Ordering::Relaxed)
    }

    /// There was no memory for a request, when `freed` was as it is.
    pub fn refused(&self, freed: u64) {
        let state = self.state();
        if state & (REFUSED | AGAIN) == 0 {
            self.seen.store(freed, Ordering::Relaxed);
        }
        self.state.store(state | REFUSED, Ordering::Relaxed);
    }

    /// The call fails with what it was refused: it is not one to make again.
    pub fn answer(&self) {
        self.state.store(self.state() & !REFUSED, Ordering::Relaxed);
    }

    /// The time from which a timeout of this call counts: `now`, or what that was
    /// when the call was first made.
    pub fn timed_from(&self, now: u64) -> u64 {
        let state = self.state();
        if state & TIMED_AGAIN != 0 {
            self.state.store(state & !TIMED_AGAIN, Ordering::Relaxed);
            return self.timed_from.load(Ordering::Relaxed);
        }
        self.timed_from.store(now, Ordering::Relaxed);
        self.state.store(state | TIMED, Ordering::Relaxed);
        now
    }

    /// The call failed. Whether to make it again, after a wait if no memory came
    /// free since it was refused.
    pub fn go_on(&self, kernel: &mut impl Memory) -> bool {
        let state = self.state();
        if state & REFUSED == 0 || kernel.ends() {
            return false;
        }
        if state & AGAIN == 0 {
            self.until.store(kernel.now().saturating_add(PATIENCE_NS), Ordering::Relaxed);
            self.waits.store(0, Ordering::Relaxed);
        }
        let waits = self.waits.load(Ordering::Relaxed);
        if waits == MOST_WAITS {
            return false;
        }
        let seen = self.seen.load(Ordering::Relaxed);
        if kernel.freed() == seen && (!kernel.wait(seen) || kernel.ends()) {
            return false;
        }
        let freed = kernel.freed();
        let counts = freed == seen || kernel.now() >= self.until.load(Ordering::Relaxed);
        self.waits.store(if counts { waits + 1 } else { 0 }, Ordering::Relaxed);
        self.seen.store(freed, Ordering::Relaxed);
        let timed = if state & TIMED != 0 { TIMED | TIMED_AGAIN } else { 0 };
        self.state.store(AGAIN | timed, Ordering::Relaxed);
        true
    }
}
