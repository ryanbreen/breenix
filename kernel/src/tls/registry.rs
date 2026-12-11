//! Each live thread's TLS block address, by thread ID.
//!
//! Thread IDs only count up, and the table was a vector indexed by them:
//! it grew to the highest ID the boot had issued and kept a slot for each
//! thread that had exited. On the R240 the threads suite took it past
//! 15,000 slots, and each doubling's new block counted against that suite's
//! memory reading (#3703). This table holds an entry per thread that has
//! one, sorted by ID, and the reclaim of a thread removes its entry, so its
//! size follows the threads alive at once.
use alloc::vec::Vec;

/// The table refused to grow.
#[derive(Debug)]
pub struct NoRoom;

pub struct Registry {
    /// (thread ID, block address), sorted by ID. Address 0: reserved for a
    /// thread whose block is not registered yet.
    entries: Vec<(u64, u64)>,
}

impl Registry {
    pub const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn position(&self, thread_id: u64) -> Result<usize, usize> {
        self.entries.binary_search_by_key(&thread_id, |&(id, _)| id)
    }

    fn insert(&mut self, at: usize, entry: (u64, u64)) -> Result<(), NoRoom> {
        self.entries.try_reserve(1).map_err(|_| NoRoom)?;
        self.entries.insert(at, entry);
        Ok(())
    }

    /// Place `thread_id`'s entry, with no block yet, so `register` for it
    /// does not allocate.
    pub fn try_reserve_thread(&mut self, thread_id: u64) -> Result<(), NoRoom> {
        match self.position(thread_id) {
            Ok(_) => Ok(()),
            Err(at) => self.insert(at, (thread_id, 0)),
        }
    }

    /// Set `thread_id`'s block. Allocates only when the thread has no entry.
    pub fn register(&mut self, thread_id: u64, block: u64) -> Result<(), NoRoom> {
        match self.position(thread_id) {
            Ok(at) => {
                self.entries[at].1 = block;
                Ok(())
            }
            Err(at) => self.insert(at, (thread_id, block)),
        }
    }

    /// `thread_id`'s entry: its block, or 0 while only reserved.
    pub fn get(&self, thread_id: u64) -> Option<u64> {
        self.position(thread_id).ok().map(|at| self.entries[at].1)
    }

    /// Drop the entries of threads that have been reclaimed. Removing from
    /// a vector does not allocate.
    pub fn forget(&mut self, thread_ids: impl IntoIterator<Item = u64>) {
        for thread_id in thread_ids {
            if let Ok(at) = self.position(thread_id) {
                self.entries.remove(at);
            }
        }
    }
}
