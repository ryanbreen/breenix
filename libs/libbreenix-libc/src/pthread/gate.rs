//! The lock inside a read-write lock. A read-write lock belongs to the program, so a
//! `fork` copies it as it stands, and another thread can be inside it at that moment.
//! That thread is not in the child, and nothing lists the program's locks for
//! `__breenix_after_fork` to repair. So a held word names the copy of the process whose
//! thread holds it, by the number of forks behind that copy, and a word that another copy
//! left behind counts as free.
use super::{wait, wake};
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

/// 0 when free, and else the holder's number of forks above one of these.
pub(super) struct Gate(AtomicU32);
const HELD: u32 = 1;
/// Held, and a thread may wait for it.
const CONTENDED: u32 = 2;
const STATE: u32 = 3;

impl Gate {
    pub(super) const fn new() -> Self {
        Self(AtomicU32::new(0))
    }
    pub(super) fn lock(&self, forks: u32) {
        let copy = forks << 2;
        let mut seen = 0;
        let mut taken = copy | HELD;
        loop {
            if seen == 0 || seen & !STATE != copy {
                match self.0.compare_exchange(seen, taken, Acquire, Relaxed) {
                    Ok(_) => return,
                    Err(now) => seen = now,
                }
                continue;
            }
            // A thread that has waited cannot tell whether others still do.
            taken = copy | CONTENDED;
            if seen != taken {
                if let Err(now) = self.0.compare_exchange(seen, taken, Relaxed, Relaxed) {
                    seen = now;
                    continue;
                }
            }
            unsafe { wait(&self.0, taken) };
            seen = 0;
        }
    }
    pub(super) fn unlock(&self) {
        if self.0.swap(0, Release) & STATE == CONTENDED {
            unsafe { wake(&self.0, 1) };
        }
    }
}
