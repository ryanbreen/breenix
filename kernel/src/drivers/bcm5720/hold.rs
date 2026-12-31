//! What a port that has been started keeps, and until when: its memory, its worker,
//! and the tries it gets.

use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};

/// Memory that the controller has the addresses of, and writes to by DMA for as long
/// as it runs. Dropping this gives nothing back: a page in use by someone else would
/// change under them. Only `end` does, once the controller has said that it stopped.
pub struct Held<T>(ManuallyDrop<T>);

impl<T> Held<T> {
    pub const fn new(memory: T) -> Self {
        Self(ManuallyDrop::new(memory))
    }

    /// Give the memory back when the controller has `stopped`, and otherwise leave it
    /// taken for good.
    pub fn end(self, stopped: bool) {
        if stopped {
            drop(ManuallyDrop::into_inner(self.0));
        }
    }
}

impl<T> Deref for Held<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Held<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// Make the worker of a port with `start`. The worker takes the port, which may run
/// already, from where it waits. Without a worker nobody would, so then the port is
/// taken from there and stopped.
pub fn employ<P, E>(
    start: impl FnOnce() -> Result<(), E>,
    waiting: impl FnOnce() -> Option<P>,
    stop: impl FnOnce(P),
) -> Result<(), E> {
    let started = start();
    if started.is_err() {
        if let Some(port) = waiting() {
            stop(port);
        }
    }
    started
}

/// How often a worker tries to bring its port into service, and the time between the
/// first two tries, which doubles.
pub const TRIES: u32 = 5;
const RETRY_MS: u64 = 10_000;

/// The milliseconds until the next try after `failures` in a row, and none when the
/// port is to be left alone.
pub fn next_try(failures: u32) -> Option<u64> {
    (failures < TRIES).then(|| RETRY_MS << failures.saturating_sub(1))
}
