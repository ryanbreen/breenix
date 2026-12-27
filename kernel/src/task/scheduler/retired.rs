//! The terminated threads whose stacks a CPU may still be on, each with what
//! every CPU has to pass before its stack is free.
//!
//! A pass that reclaims threads runs under the scheduler's lock with interrupts
//! masked, and a program that ends thousands of threads at once decides how
//! many it finds. Entries are therefore kept in order of thread ID, and a pass
//! costs one sort of the threads it found and one search for each.

use crate::task::fallible::{push_reserved, NoMemory};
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

    /// Keep the entries of the threads in `dead`, and list the others of them
    /// with `fence`, which was taken after each of them had terminated. Leaves
    /// `dead` in order.
    pub(super) fn list(&mut self, dead: &mut [u64], fence: F) {
        dead.sort_unstable();
        self.0.retain(|(tid, _)| dead.binary_search(tid).is_ok());
        let known = self.0.len();
        for &tid in dead.iter() {
            if find(&self.0[..known], tid).is_none() {
                push_reserved(&mut self.0, (tid, fence));
            }
        }
        self.0.sort_unstable_by_key(|(tid, _)| *tid);
    }

    /// What has to pass before the stack of `tid` is free.
    pub(super) fn fence(&self, tid: u64) -> Option<&F> {
        find(&self.0, tid).map(|at| &self.0[at].1)
    }

    /// Drop the entries of the threads in `reclaimed`, a few of them at most.
    pub(super) fn forget(&mut self, reclaimed: &[u64]) {
        self.0.retain(|(tid, _)| !reclaimed.contains(tid));
    }
}

fn find<F>(entries: &[(u64, F)], tid: u64) -> Option<usize> {
    entries.binary_search_by_key(&tid, |(tid, _)| *tid).ok()
}
