//! `ipc::sleep_mutex` over the host's threads, where no signal ends a wait.
#![allow(dead_code)]
use std::sync::atomic::{AtomicUsize, Ordering};

/// How many have found one of these entered, and waited.
pub static WAITED: AtomicUsize = AtomicUsize::new(0);

pub struct SleepMutex<T>(std::sync::Mutex<T>);

impl<T> SleepMutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn enter(&self) -> Result<std::sync::MutexGuard<'_, T>, u64> {
        if let Ok(entered) = self.0.try_lock() {
            return Ok(entered);
        }
        WAITED.fetch_add(1, Ordering::SeqCst);
        Ok(self.0.lock().unwrap())
    }
}
