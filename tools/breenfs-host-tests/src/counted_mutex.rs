use core::cell::Cell;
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
        let guard = self.0.lock();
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
