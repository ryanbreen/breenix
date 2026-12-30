//! The terminated threads whose stacks a CPU may still be on, each with what
//! every CPU has to pass before its stack is free.
//!
//! A pass that reclaims threads runs under the scheduler's lock with interrupts
//! masked, and a program that ends thousands of threads at once decides how
//! many it finds. Entries are therefore kept in order of thread ID, and a pass
//! goes through them and the threads it found side by side, once those are
//! sorted. A thread that starts and ends others all the time has a few dozen
//! waiting here, and pays for this pass each time.

use crate::task::fallible::{keep_room, push_reserved, NoMemory};
use alloc::vec::Vec;

pub(super) struct Retired<F>(Vec<(u64, F)>);

impl<F: Copy> Retired<F> {
    pub(super) const fn new() -> Self {
        Self(Vec::new())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Room for `count` more threads, so `list` does not allocate.
    pub(super) fn try_reserve(&mut self, count: usize) -> Result<(), NoMemory> {
        self.0.try_reserve(count).map_err(|_| NoMemory)
    }

    /// Give back the room past the entries. A pass reserves its own (`try_reserve`).
    pub(super) fn release_spare(&mut self) -> bool {
        keep_room(&mut self.0, 0)
    }

    /// Keep the entries of the threads in `dead`, and list the others of them
    /// with `fence`, which was taken after each of them had terminated. Leaves
    /// `dead` in order.
    pub(super) fn list(&mut self, dead: &mut [u64], fence: F) {
        dead.sort_unstable();
        let mut next = 0;
        self.0.retain(|(tid, _)| {
            next += dead[next..].iter().take_while(|dead| *dead < tid).count();
            dead.get(next) == Some(tid)
        });
        let known = self.0.len();
        if known == dead.len() {
            return;
        }
        let mut next = 0;
        for &tid in dead.iter() {
            if self.0[..known].get(next).is_some_and(|(known, _)| *known == tid) {
                next += 1;
            } else {
                push_reserved(&mut self.0, (tid, fence));
            }
        }
        // A new thread mostly has the highest ID, and then this moves nothing.
        self.0.sort_unstable_by_key(|(tid, _)| *tid);
    }

    /// The thread at `place` in the order of thread IDs, with its fence.
    #[cfg(any(target_arch = "x86_64", test))]
    pub(super) fn at(&self, place: usize) -> Option<&(u64, F)> {
        self.0.get(place)
    }

    /// What has to pass before the stack of `tid` is free.
    pub(super) fn fence(&self, tid: u64) -> Option<&F> {
        find(&self.0, tid).map(|at| &self.0[at].1)
    }

    /// Drop the entries of the threads in `reclaimed`, a few of them at most.
    pub(super) fn forget(&mut self, reclaimed: &[u64]) {
        if let &[tid] = reclaimed {
            find(&self.0, tid).map(|at| self.0.remove(at));
            return;
        }
        self.0.retain(|(tid, _)| !reclaimed.contains(tid));
    }
}

fn find<F>(entries: &[(u64, F)], tid: u64) -> Option<usize> {
    entries.binary_search_by_key(&tid, |(tid, _)| *tid).ok()
}
