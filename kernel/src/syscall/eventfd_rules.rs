//! The count of an eventfd(2) object: what a read takes, what a write adds, and
//! when each has to wait. No lock and no user memory, so a host test drives it.
use super::errno::{EAGAIN, EINVAL};

/// eventfd(2) EFD_SEMAPHORE, EFD_CLOEXEC, and EFD_NONBLOCK; the last two are
/// O_CLOEXEC and O_NONBLOCK.
pub const EFD_SEMAPHORE: u32 = 1;
pub const EFD_CLOEXEC: u32 = 0o2000000;
pub const EFD_NONBLOCK: u32 = 0o4000;

/// "The maximum value that may be stored in the counter": the largest u64 less one.
pub const MOST: u64 = u64::MAX - 1;

const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;

pub struct Count {
    value: u64,
    semaphore: bool,
    /// Writes and reads so far, which edge-triggered epoll compares.
    writes: u64,
    reads: u64,
}

impl Count {
    pub fn new(initial: u32, flags: u32) -> Result<Self, i32> {
        if flags & !(EFD_SEMAPHORE | EFD_CLOEXEC | EFD_NONBLOCK) != 0 {
            return Err(EINVAL);
        }
        Ok(Self { value: initial.into(), semaphore: flags & EFD_SEMAPHORE != 0, writes: 0, reads: 0 })
    }

    /// A read: the whole count, or 1 of a semaphore's. EAGAIN while it is zero.
    pub fn take(&mut self) -> Result<u64, i32> {
        if self.value == 0 {
            return Err(EAGAIN);
        }
        let taken = if self.semaphore { 1 } else { self.value };
        self.value -= taken;
        self.reads = self.reads.wrapping_add(1);
        Ok(taken)
    }

    /// Whether `more` can be added now.
    pub fn has_room(&self, more: u64) -> bool {
        more <= MOST - self.value
    }

    /// A write: EAGAIN while the sum would pass `MOST`, and EINVAL for the one
    /// number that never fits.
    pub fn add(&mut self, more: u64) -> Result<(), i32> {
        if more > MOST {
            return Err(EINVAL);
        }
        if !self.has_room(more) {
            return Err(EAGAIN);
        }
        self.value += more;
        self.writes = self.writes.wrapping_add(1);
        Ok(())
    }

    /// The count, and whether it is a semaphore's.
    pub fn shown(&self) -> (u64, bool) {
        (self.value, self.semaphore)
    }

    pub fn is_zero(&self) -> bool {
        self.value == 0
    }

    pub fn events(&self) -> i16 {
        (if self.value > 0 { POLLIN } else { 0 }) | if self.has_room(1) { POLLOUT } else { 0 }
    }

    pub fn changes(&self) -> (u64, u64) {
        (self.writes, self.reads)
    }
}
