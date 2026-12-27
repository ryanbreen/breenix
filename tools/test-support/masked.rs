//! How long a path keeps interrupts masked: the host's stand-ins for the
//! kernel's interrupt mask and its `IrqSpinLock`. A hold is measured in the
//! thread's own processor time, so a busy host does not lengthen it.
use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::time::Duration;

use spin::{Mutex, MutexGuard};

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static SINCE: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static LONGEST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn thread_time() -> Duration {
    extern "C" {
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    }
    const THREAD_CPUTIME: i32 = if cfg!(target_os = "macos") { 16 } else { 3 };
    let mut time = [0; 2];
    // SAFETY: a timespec is two 64-bit words on the hosts these checks run on.
    assert_eq!(unsafe { clock_gettime(THREAD_CPUTIME, &mut time) }, 0);
    Duration::new(time[0] as u64, time[1] as u32)
}

/// Interrupts are masked while one of these lives.
pub struct Masked(());

impl Masked {
    pub fn enter() -> Self {
        if DEPTH.replace(DEPTH.get() + 1) == 0 {
            SINCE.set(thread_time());
        }
        Self(())
    }
}

impl Drop for Masked {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if DEPTH.get() == 0 {
            LONGEST.set(LONGEST.get().max(thread_time() - SINCE.get()));
        }
    }
}

#[allow(dead_code)]
pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let _masked = Masked::enter();
    f()
}

/// The longest that `f` kept interrupts masked on this thread.
#[allow(dead_code)]
pub fn longest(f: impl FnOnce()) -> Duration {
    LONGEST.set(Duration::ZERO);
    f();
    LONGEST.get()
}

#[derive(Debug, Default)]
pub struct IrqSpinLock<T>(Mutex<T>);

/// Unlocks before it unmasks, as the kernel's does.
#[allow(dead_code)]
pub struct IrqSpinLockGuard<'a, T>(MutexGuard<'a, T>, Masked);

#[allow(dead_code)]
impl<T> IrqSpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    pub fn lock(&self) -> IrqSpinLockGuard<'_, T> {
        let masked = Masked::enter();
        IrqSpinLockGuard(self.0.lock(), masked)
    }

    pub fn try_lock(&self) -> Option<IrqSpinLockGuard<'_, T>> {
        let masked = Masked::enter();
        Some(IrqSpinLockGuard(self.0.try_lock()?, masked))
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }
}

/// The kernel's `SleepLock`, which masks nothing.
#[allow(dead_code)]
pub struct SleepLock<T>(Mutex<T>);
#[allow(dead_code)]
pub type SleepGuard<'a, T> = MutexGuard<'a, T>;

#[allow(dead_code)]
impl<T> SleepLock<T> {
    pub fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    pub fn lock(&self) -> SleepGuard<'_, T> {
        self.0.lock()
    }
}

impl<T> Deref for IrqSpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for IrqSpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
