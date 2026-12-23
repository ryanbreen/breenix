//! The threads that carry out a stacked device's I/O.
//!
//! A stacked device's sectors are a file on another filesystem (a loop
//! device), so a commit of the filesystem mounted from it waits for a write
//! to that other one. A write there can be held back until dirty pages are
//! written out, and those may be the inner filesystem's. Its worker must
//! therefore not wait behind the writers it is serving: BreenFS's admission
//! asks `is_worker` and lets it past the dirty limit. The worker bounds what
//! it leaves unsynced itself (`loops`).

use crate::block::BlockError;
use crate::irq_safe_mutex::IrqSafeMutex;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The workers' thread tokens (`breenfs::node_cache::thread_token`).
static WORKERS: IrqSafeMutex<Vec<usize>> = IrqSafeMutex::new(Vec::new());
/// How many there are, so a caller takes no lock when that is 0.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// The current thread, `token`, is a worker until this drops.
pub struct Worker(usize);

impl Worker {
    pub fn enter(token: usize) -> Result<Self, BlockError> {
        let mut workers = WORKERS.lock();
        workers.try_reserve(1).map_err(|_| BlockError::OutOfMemory)?;
        workers.push(token);
        COUNT.store(workers.len(), Ordering::Release);
        Ok(Self(token))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut workers = WORKERS.lock();
        if let Some(index) = workers.iter().position(|token| *token == self.0) {
            workers.swap_remove(index);
        }
        COUNT.store(workers.len(), Ordering::Release);
    }
}

/// Whether the thread `token` is a stacked device's worker.
pub fn is_worker(token: usize) -> bool {
    COUNT.load(Ordering::Acquire) != 0 && WORKERS.lock().contains(&token)
}
