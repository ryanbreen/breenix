use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};
use spin_raw::{Mutex as RawMutex, MutexGuard};

std::thread_local! {
    static ACQUISITIONS: Cell<Option<u64>> = const { Cell::new(None) };
}

pub(crate) fn start_counting() {
    ACQUISITIONS.with(|count| count.set(Some(0)));
}

pub(crate) fn take_acquisitions() -> u64 {
    ACQUISITIONS.with(|count| count.replace(Some(0)).unwrap())
}

pub(crate) fn stop_counting() {
    ACQUISITIONS.with(|count| count.set(None));
}

/// A simulator that runs its threads in turns (tools/breenfs-sim) gives the
/// holder's thread its turn when a lock is contended; otherwise the caller
/// spins, as the spin lock's own `lock` does.
static CONTENDED: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)] // Only tools/breenfs-sim installs a hook.
pub(crate) fn on_contended(hook: Option<fn()>) {
    CONTENDED.store(hook.map_or(0, |hook| hook as usize), Ordering::Release);
}

fn contended() {
    let hook = CONTENDED.load(Ordering::Acquire);
    if hook == 0 {
        core::hint::spin_loop();
    } else {
        // SAFETY: `on_contended` stored this value from a `fn()`.
        let hook: fn() = unsafe { core::mem::transmute::<usize, fn()>(hook) };
        hook();
    }
}

fn acquired() {
    ACQUISITIONS.with(|count| {
        if let Some(acquisitions) = count.get() {
            count.set(Some(acquisitions + 1));
        }
    });
}

#[derive(Debug, Default)]
pub struct Mutex<T: ?Sized>(RawMutex<T>);

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(RawMutex::new(value))
    }
}

impl<T: ?Sized> Mutex<T> {
    pub fn lock(&self) -> MutexGuard<'_, T> {
        let guard = loop {
            if let Some(guard) = self.0.try_lock() {
                break guard;
            }
            contended();
        };
        acquired();
        guard
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        let guard = self.0.try_lock()?;
        acquired();
        Some(guard)
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }
}
