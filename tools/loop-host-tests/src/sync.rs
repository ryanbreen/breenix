//! Host locks behind the kernel's names. The sleeping types are the kernel's
//! own file, which parks on a condition variable in a host test.

#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;
#[path = "../../../kernel/src/sync/lock_core.rs"]
pub mod lock_core;
#[path = "../../../kernel/src/sync/sleep_lock.rs"]
pub mod sleep_lock;
#[path = "../../../kernel/src/sync/validator.rs"]
pub mod validator;
pub use sleep_lock::{Progress, SleepLock};

pub struct SpinLock<T>(std::sync::Mutex<T>);
pub type IrqSpinLock<T> = SpinLock<T>;

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    /// A test that failed while it held the lock does not fail the others.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
