//! A system call that the kernel had no memory for, which waits until there may be
//! some.
//!
//! An allocation does not wait for memory itself: its caller can hold a lock that
//! reclaim, `swapd`, or the end of a process needs. It notes in the thread that it
//! was refused (`Call::refused`). What failed with that is made again after a wait
//! (`Call::go_on`), and only something that is known to have changed nothing:
//! - a whole call, if `syscall::again` lists it. The dispatcher makes it again.
//! - a step inside a call, at a place that holds nothing (`oom::with_memory`).
//!
//! A limit of the caller, such as RLIMIT_AS, refuses a call with no note, and is its
//! answer at once.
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
/// The call, or a step of it, is being made again.
const AGAIN: u8 = 2;
/// The whole call is not to be made again.
const ONCE: u8 = 4;

/// What a thread knows of the memory for the system call it makes. Only the
/// thread itself uses it, and no interrupt handler.
pub struct Call {
    state: AtomicU8,
    /// `Memory::freed` when the first request was refused, or after the last wait.
    seen: AtomicU64,
    /// When `PATIENCE_NS` is over.
    until: AtomicU64,
    waits: AtomicU32,
    /// The changes the call has made and not undone, in builds that check
    /// (`changed`).
    #[cfg(any(debug_assertions, feature = "testing"))]
    changes: AtomicU32,
}

/// What a wait needs from the kernel.
pub trait Memory {
    fn now(&mut self) -> u64;
    /// Whether the thread is to end.
    fn ends(&mut self) -> bool;
    /// Moves each time that memory comes free.
    fn freed(&mut self) -> u64;
    /// Whether some may come free soon: from reclaim, swap, or a process that ends.
    fn is_coming(&mut self) -> bool;
    /// Sleep until `freed` differs from `seen`, or a short time, and with nothing
    /// `coming` a very short one.
    fn wait(&mut self, seen: u64, coming: bool) -> Waited;
}

/// How a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    /// Memory came free, or the time is over.
    Slept,
    /// The thread may not sleep.
    Not,
    /// A signal ended it. What the call fails with.
    Interrupted(i32),
}

/// What becomes of something that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    /// It is made again.
    Again,
    /// Its error stands.
    Fails,
    /// A signal ended the wait: the call fails with this instead.
    Interrupted(i32),
}

impl Call {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            seen: AtomicU64::new(0),
            until: AtomicU64::new(0),
            waits: AtomicU32::new(0),
            #[cfg(any(debug_assertions, feature = "testing"))]
            changes: AtomicU32::new(0),
        }
    }

    /// Another call begins.
    #[inline]
    pub fn begin(&self) {
        self.state.store(0, Ordering::Relaxed);
        #[cfg(any(debug_assertions, feature = "testing"))]
        self.changes.store(0, Ordering::Relaxed);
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

    /// The whole call is not made again from here on, whatever it fails with.
    pub fn only_once(&self) {
        self.state.store(self.state() | ONCE, Ordering::Relaxed);
    }

    /// A step begins. What the call was refused before, and did without, is not the
    /// step's.
    pub fn begin_step(&self) {
        self.state.store(self.state() & !REFUSED, Ordering::Relaxed);
    }

    /// The step went through: the next one that waits has its own time for that.
    pub fn step_done(&self) {
        self.state.store(self.state() & !(REFUSED | AGAIN), Ordering::Relaxed);
    }

    /// The call has changed something that others or its caller can see: a file, a
    /// descriptor, a name, a queue, or a child.
    #[inline]
    pub fn changed(&self) {
        #[cfg(any(debug_assertions, feature = "testing"))]
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// It has undone the last of its changes.
    #[inline]
    pub fn undone(&self) {
        #[cfg(any(debug_assertions, feature = "testing"))]
        self.changes.store(self.changes().saturating_sub(1), Ordering::Relaxed);
    }

    /// The changes so far, and 0 in a build that does not check.
    #[inline]
    pub fn changes(&self) -> u32 {
        #[cfg(any(debug_assertions, feature = "testing"))]
        return self.changes.load(Ordering::Relaxed);
        #[cfg(not(any(debug_assertions, feature = "testing")))]
        0
    }

    /// The whole call failed, and is one that may be made again (`syscall::again`).
    pub fn dispatch_again(&self, kernel: &mut impl Memory) -> Then {
        if self.state() & ONCE != 0 {
            return Then::Fails;
        }
        let then = self.go_on(kernel);
        assert!(then != Then::Again || self.changes() == 0, "a call that has changed something is made again");
        then
    }

    /// Something failed that has changed nothing. Whether to make it again, after a
    /// wait if no memory came free since it was refused.
    pub fn go_on(&self, kernel: &mut impl Memory) -> Then {
        let state = self.state();
        if state & REFUSED == 0 || kernel.ends() {
            return Then::Fails;
        }
        if state & AGAIN == 0 {
            self.until.store(kernel.now().saturating_add(PATIENCE_NS), Ordering::Relaxed);
            self.waits.store(0, Ordering::Relaxed);
            self.state.store(state | AGAIN, Ordering::Relaxed);
        }
        let waits = self.waits.load(Ordering::Relaxed);
        if waits == MOST_WAITS {
            return Then::Fails;
        }
        let seen = self.seen.load(Ordering::Relaxed);
        if kernel.freed() == seen {
            let coming = kernel.is_coming();
            match kernel.wait(seen, coming) {
                Waited::Slept => {}
                Waited::Not => return Then::Fails,
                Waited::Interrupted(error) => return Then::Interrupted(error),
            }
            // Nothing can come free by itself: more waits would only delay the answer.
            if !coming && kernel.freed() == seen && !kernel.is_coming() {
                self.waits.store(MOST_WAITS, Ordering::Relaxed);
                return Then::Fails;
            }
        }
        if kernel.ends() {
            return Then::Fails;
        }
        let freed = kernel.freed();
        let counts = freed == seen || kernel.now() >= self.until.load(Ordering::Relaxed);
        self.waits.store(if counts { waits + 1 } else { 0 }, Ordering::Relaxed);
        self.seen.store(freed, Ordering::Relaxed);
        self.state.store(state & ONCE | AGAIN, Ordering::Relaxed);
        Then::Again
    }
}
