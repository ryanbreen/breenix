//! How long a path keeps interrupts masked: the host's stand-ins for the
//! kernel's interrupt mask and its `IrqSpinLock`. A hold is measured in the
//! thread's own processor time, so a busy host does not lengthen it.
use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::time::Duration;

use spin::{Mutex, MutexGuard};

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static SINCE: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static LONGEST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// Kept from a destructor, whose registration allocates in what a check counts.
    static PAUSE: Cell<Option<ManuallyDrop<Box<dyn FnMut()>>>> = const { Cell::new(None) };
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
            // Out of its place meanwhile: what it calls masks interrupts too.
            if let Some(mut pause) = PAUSE.take() {
                (*pause)();
                PAUSE.set(Some(pause));
            }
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

/// Run `f`, and `pause` each time that `f` lets interrupts in again, where the
/// calls of other programs can come between.
#[allow(dead_code)]
pub fn with_pauses<R>(pause: impl FnMut() + 'static, f: impl FnOnce() -> R) -> R {
    PAUSE.set(Some(ManuallyDrop::new(Box::new(pause))));
    let result = f();
    drop(PAUSE.take().map(ManuallyDrop::into_inner));
    result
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

/// The threads that wait for a `SleepLock` now.
static SLEEPERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[allow(dead_code)]
pub fn sleepers() -> usize {
    SLEEPERS.load(std::sync::atomic::Ordering::SeqCst)
}

#[allow(dead_code)]
impl<T> SleepLock<T> {
    pub fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }

    pub fn lock(&self) -> SleepGuard<'_, T> {
        use std::sync::atomic::Ordering::SeqCst;
        self.0.try_lock().unwrap_or_else(|| {
            SLEEPERS.fetch_add(1, SeqCst);
            let guard = self.0.lock();
            SLEEPERS.fetch_sub(1, SeqCst);
            guard
        })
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
