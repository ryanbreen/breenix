//! What the kernel starts at its first use: a thread that then runs until the
//! machine stops (`kthread::service`).

use crate::sync::SleepLock;
use spin::Once;

/// `T` is what a start leaves, such as the thread's handle.
pub struct FirstUse<T> {
    started: Once<T>,
    /// Held by the one caller that starts it.
    starter: SleepLock<()>,
}

impl<T> FirstUse<T> {
    #[track_caller]
    pub const fn new() -> Self {
        Self { started: Once::new(), starter: SleepLock::new(()) }
    }

    /// What the start left, once one has succeeded.
    pub fn get(&self) -> Option<&T> {
        self.started.get()
    }

    /// Start it with `start`, unless it runs. One caller does at a time, and the
    /// others sleep. Only success is remembered: an error goes to the caller whose
    /// `start` failed, and the next use tries again.
    pub fn start<E>(&self, start: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        if let Some(started) = self.get() {
            return Ok(started);
        }
        let _starter = self.starter.lock();
        self.started.try_call_once(start)
    }

    /// `start` for a caller that may not sleep: None while another starts it.
    pub fn try_start<E>(&self, start: impl FnOnce() -> Result<T, E>) -> Option<Result<&T, E>> {
        if let Some(started) = self.get() {
            return Some(Ok(started));
        }
        let _starter = self.starter.try_lock()?;
        Some(self.started.try_call_once(start))
    }
}
