//! A filesystem freeze, FIFREEZE and FITHAW (fsfreeze(8)).
//!
//! fsfreeze(8): a freeze lets the changes already under way finish, halts new
//! write(2) calls and the other calls that would change the filesystem,
//! writes out dirty data and metadata, and holds the stopped writers until
//! a thaw. A filesystem that supports freezing keeps one `FreezeGate` per
//! mount and enters it, through `enter`, at the start of each operation that
//! changes the filesystem, before it takes a lock of its own. Entry is not
//! nested: an operation holding a `WriteHold` does not enter the gate again.
//!
//! fsfreeze(8) names no error numbers. Freezing a filesystem already frozen,
//! or being frozen, returns EBUSY, and thawing one that is not frozen returns
//! EINVAL (errno(3): "Device or resource busy" and "Invalid argument").
//!
//! A writer and the freezer pair their accesses like two flags: a writer adds
//! itself to `writers` and then reads `state`; the freezer stores `state` and
//! then reads `writers`. The four accesses are SeqCst, so either the writer sees the
//! freeze and backs out, or the freezer counts the writer and waits for it.
use crate::fs::errno::Errno;
use crate::syscall::errno::{EBUSY, EINVAL};
use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering::SeqCst};

/// FIFREEZE and FITHAW: `_IOWR('X', 119, int)` and `_IOWR('X', 120, int)`,
/// from the published ABI header as interface facts (the rust-lang libc
/// crate does not bind them; plan section 1).
pub const FIFREEZE: u64 = 0xC004_5877;
pub const FITHAW: u64 = 0xC004_5878;

const THAWED: u8 = 0;
const FREEZING: u8 = 1;
const FROZEN: u8 = 2;

pub struct FreezeGate {
    state: AtomicU8,
    writers: AtomicUsize,
    /// Writers held by a freeze wait here for the thaw.
    thawed: Signal,
    /// The freezer waits here for the writers it counted to finish.
    drained: Signal,
}

/// One admitted change. The freezer waits for the holds to drop.
pub struct WriteHold<'a>(&'a FreezeGate);

impl Drop for WriteHold<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

impl Default for FreezeGate {
    fn default() -> Self {
        Self::new()
    }
}

impl FreezeGate {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(THAWED),
            writers: AtomicUsize::new(0),
            thawed: Signal::new(),
            drained: Signal::new(),
        }
    }

    /// Whether the filesystem may change: no freeze holds or is starting.
    pub fn is_thawed(&self) -> bool {
        self.state.load(SeqCst) == THAWED
    }

    /// Whether a freeze holds: its writers drained and its sync done.
    pub fn is_frozen(&self) -> bool {
        self.state.load(SeqCst) == FROZEN
    }

    /// Admit one change, waiting while a freeze holds. A kill ends the wait
    /// with EINTR.
    pub fn enter(&self) -> Result<WriteHold<'_>, Errno> {
        loop {
            if let Some(hold) = self.try_enter() {
                return Ok(hold);
            }
            let observed = self.thawed.epoch();
            if !self.is_thawed() {
                self.thawed.wait(observed, || self.is_thawed())?;
            }
        }
    }

    /// Admit one change only if no freeze holds or is starting. Access-time
    /// updates use this: fsfreeze(8) says a freeze suspends them.
    pub fn try_enter(&self) -> Option<WriteHold<'_>> {
        self.writers.fetch_add(1, SeqCst);
        if self.state.load(SeqCst) == THAWED {
            return Some(WriteHold(self));
        }
        self.leave();
        None
    }

    fn leave(&self) {
        if self.writers.fetch_sub(1, SeqCst) == 1 && self.state.load(SeqCst) != THAWED {
            self.drained.wake();
        }
    }

    /// Freeze: refuse a second freeze with EBUSY, then let `prepare` refuse
    /// (a filesystem that cannot stop some writer returns its errno), wait
    /// for the admitted changes to finish, and `sync` the filesystem. Any
    /// failure leaves the filesystem thawed and wakes the writers it held.
    pub fn freeze(
        &self,
        prepare: impl FnOnce() -> Result<(), Errno>,
        sync: impl FnOnce() -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.state.compare_exchange(THAWED, FREEZING, SeqCst, SeqCst).map_err(|_| Errno(EBUSY))?;
        let result = prepare().and_then(|()| self.drain()).and_then(|()| sync());
        match result {
            Ok(()) => {
                self.state.store(FROZEN, SeqCst);
                Ok(())
            }
            Err(error) => {
                self.state.store(THAWED, SeqCst);
                self.thawed.wake();
                Err(error)
            }
        }
    }

    /// Thaw a frozen filesystem and release its writers; EINVAL if it is not
    /// frozen (including while a freeze is still starting).
    pub fn thaw(&self) -> Result<(), Errno> {
        self.state.compare_exchange(FROZEN, THAWED, SeqCst, SeqCst).map_err(|_| Errno(EINVAL))?;
        self.thawed.wake();
        Ok(())
    }

    fn drain(&self) -> Result<(), Errno> {
        loop {
            let observed = self.drained.epoch();
            if self.writers.load(SeqCst) == 0 {
                return Ok(());
            }
            self.drained.wait(observed, || self.writers.load(SeqCst) == 0)?;
        }
    }
}

/// An epoch and, in the kernel, the queue its waiters park on.
struct Signal {
    epoch: AtomicU64,
    #[cfg(not(test))]
    queue: crate::task::waitqueue::WaitQueueHead,
}

impl Signal {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            #[cfg(not(test))]
            queue: crate::task::waitqueue::WaitQueueHead::new(),
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }

    fn wake(&self) {
        self.epoch.fetch_add(1, SeqCst);
        #[cfg(not(test))]
        self.queue.wake_up_deferred();
    }

    /// Sleep until the epoch moves past `observed` or `done` holds. Only a
    /// kill ends the wait early, with EINTR.
    #[cfg(not(test))]
    fn wait(&self, observed: u64, mut done: impl FnMut() -> bool) -> Result<(), Errno> {
        use crate::syscall::errno::EINTR;
        use crate::task::{park::{self, WaitEnd, WaitMode}, thread::current_wait_must_unwind};
        if current_wait_must_unwind() {
            return Err(Errno(EINTR));
        }
        crate::block::cache_kernel::assert_io_context();
        match park::wait(&self.queue, || self.epoch() != observed || done(), None, WaitMode::Killable) {
            Ok(WaitEnd::Killed) | Err(_) => Err(Errno(EINTR)),
            Ok(_) if current_wait_must_unwind() => Err(Errno(EINTR)),
            Ok(_) => Ok(()),
        }
    }

    /// Host checks: yield until the epoch moves or `done` holds.
    #[cfg(test)]
    fn wait(&self, observed: u64, mut done: impl FnMut() -> bool) -> Result<(), Errno> {
        while self.epoch() == observed && !done() {
            std::thread::yield_now();
        }
        Ok(())
    }
}
