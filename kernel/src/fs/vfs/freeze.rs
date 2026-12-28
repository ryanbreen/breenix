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
//! init does not wait for a freeze: its change fails with EAGAIN. It supervises every service
//! and shuts the machine down, which ends each freeze, so a freeze that nobody
//! ends must not stop it. It keeps what it has to write until the thaw
//! (`libbreenix::service_logs`).
//!
//! A writer and the freezer pair their accesses like two flags: a writer adds
//! itself to `writers` and then reads `state`; the freezer stores `state` and
//! then reads `writers`. The four accesses are SeqCst, so either the writer sees the
//! freeze and backs out, or the freezer counts the writer and waits for it.
//!
//! A filesystem's background pass, which writes out what earlier changes
//! left, pairs with the freezer the same way through `passes`. It may run
//! while a freeze is starting, whose sync needs it, but it does not begin
//! once the freeze holds, and the freezer, after it stores FROZEN, waits for
//! the passes already under way before FIFREEZE returns.
//!
//! A writer the freezer waits for can itself wait for a loop device's worker
//! (`block::stacked`), which writes this filesystem, and so can the freeze's
//! sync, which waits at the dirty limit as a writer does. So a freeze starts in
//! DRAINING, which still admits a worker (`enter_worker`). Once the writers have
//! gone and a first sync is done it goes on to FREEZING, waits for the workers
//! under way, which pair with it through `workers` as writers do through
//! `writers`, and syncs what they wrote.
//!
//! A change that needs the filesystem still, such as a snapshot, holds the
//! others back the same way for as long as it takes (`pause`). To programs
//! that is a slow write and no freeze: nothing is refused.
use crate::fs::errno::Errno;
use crate::syscall::errno::{EAGAIN, EBUSY, EINVAL};
use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering::SeqCst};

/// FIFREEZE and FITHAW: `_IOWR('X', 119, int)` and `_IOWR('X', 120, int)`,
/// from the published ABI header as interface facts (the rust-lang libc
/// crate does not bind them; plan section 1).
pub const FIFREEZE: u64 = 0xC004_5877;
pub const FITHAW: u64 = 0xC004_5878;

const THAWED: u8 = 0;
const FREEZING: u8 = 1;
const FROZEN: u8 = 2;
const DRAINING: u8 = 3;
/// A pause waits for the writers under way, with loop devices' workers admitted.
const PAUSING: u8 = 4;
const PAUSED: u8 = 5;

pub struct FreezeGate {
    state: AtomicU8,
    writers: AtomicUsize,
    /// Loop devices' workers that write (`enter_worker`).
    workers: AtomicUsize,
    /// Background passes under way (`begin_pass`).
    passes: AtomicUsize,
    /// Writers held by a freeze wait here for the thaw, and write-outs
    /// (`enter_unless_frozen`) for a starting freeze to hold or fail.
    thawed: Signal,
    /// The freezer waits here for the writers it counted to finish.
    drained: Signal,
}

/// One admitted change. The freezer waits for the holds to drop.
pub struct WriteHold<'a> {
    gate: &'a FreezeGate,
    /// Where it is counted: `writers` or `workers`.
    count: &'a AtomicUsize,
}

impl Drop for WriteHold<'_> {
    fn drop(&mut self) {
        self.gate.leave(self.count);
    }
}

/// Holds every other change back until it drops (`FreezeGate::pause`).
pub struct Pause<'a>(&'a FreezeGate);

impl Drop for Pause<'_> {
    fn drop(&mut self) {
        self.0.state.store(THAWED, SeqCst);
        self.0.thawed.wake();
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
            workers: AtomicUsize::new(0),
            passes: AtomicUsize::new(0),
            thawed: Signal::new(),
            drained: Signal::new(),
        }
    }

    /// Whether the filesystem may change: no freeze holds or is starting, and
    /// no pause.
    pub fn is_thawed(&self) -> bool {
        self.state.load(SeqCst) == THAWED
    }

    /// Whether a freeze holds or is starting.
    pub fn is_freezing(&self) -> bool {
        matches!(self.state.load(SeqCst), DRAINING | FREEZING | FROZEN)
    }

    /// Whether a pause has only its own caller's change left under way.
    pub fn is_paused(&self) -> bool {
        self.state.load(SeqCst) == PAUSED
    }

    /// Whether a freeze holds: its writers drained and its sync done.
    pub fn is_frozen(&self) -> bool {
        self.state.load(SeqCst) == FROZEN
    }

    /// Host checks: callers waiting for a thaw, or for a starting freeze
    /// to hold or fail.
    #[cfg(test)]
    pub fn waiting_for_thaw(&self) -> usize {
        self.thawed.waiting.load(SeqCst)
    }

    /// Admit one change, waiting while a freeze or a pause holds. A kill ends the
    /// wait with EINTR. init does not wait for a freeze and gets EAGAIN.
    pub fn enter(&self) -> Result<WriteHold<'_>, Errno> {
        loop {
            if let Some(hold) = self.try_enter() {
                return Ok(hold);
            }
            let observed = self.thawed.epoch();
            if !self.is_thawed() {
                if self.is_freezing() && caller_is_init() {
                    return Err(Errno(EAGAIN));
                }
                self.thawed.wait(observed, || self.is_thawed())?;
            }
        }
    }

    /// Admit one change only if no freeze holds or is starting. Access-time
    /// updates use this: fsfreeze(8) says a freeze suspends them, and so does a
    /// pause, whose caller they could keep from its end.
    pub fn try_enter(&self) -> Option<WriteHold<'_>> {
        self.enter_in(&self.writers, |state| state == THAWED)
    }

    /// `try_enter` for a change that a pause admits too: one that only leaves a
    /// note for a later publication, so it costs the pause's caller nothing.
    pub fn try_enter_paused(&self) -> Option<WriteHold<'_>> {
        self.enter_in(&self.writers, |state| matches!(state, THAWED | PAUSING | PAUSED))
    }

    /// `enter` for a loop device's worker, which is admitted until the writers
    /// under way have gone.
    pub fn enter_worker(&self) -> Result<WriteHold<'_>, Errno> {
        let admits = |state| matches!(state, THAWED | DRAINING | PAUSING);
        loop {
            if let Some(hold) = self.enter_in(&self.workers, admits) {
                return Ok(hold);
            }
            let observed = self.thawed.epoch();
            let done = || admits(self.state.load(SeqCst));
            if !done() {
                self.thawed.wait(observed, done)?;
            }
        }
    }

    fn enter_in<'a>(&'a self, count: &'a AtomicUsize, admits: impl Fn(u8) -> bool) -> Option<WriteHold<'a>> {
        count.fetch_add(1, SeqCst);
        if admits(self.state.load(SeqCst)) {
            return Some(WriteHold { gate: self, count });
        }
        self.leave(count);
        None
    }

    /// Admit one change unless a freeze holds or is starting, after waiting for
    /// the end of a pause. A kill ends the wait with EINTR.
    pub fn enter_unless_freezing(&self) -> Result<Option<WriteHold<'_>>, Errno> {
        loop {
            if let Some(hold) = self.try_enter() {
                return Ok(Some(hold));
            }
            let observed = self.thawed.epoch();
            let paused = || matches!(self.state.load(SeqCst), PAUSING | PAUSED);
            if self.is_freezing() {
                return Ok(None);
            }
            if paused() {
                self.thawed.wait(observed, || !paused())?;
            }
        }
    }

    /// Wait while the filesystem is paused, for a change that enters no gate.
    /// The caller is not a loop device's worker inside the gate, which the pause
    /// waits for. A kill ends the wait with EINTR.
    pub fn wait_for_pause(&self) -> Result<(), Errno> {
        while self.is_paused() {
            let observed = self.thawed.epoch();
            if self.is_paused() {
                self.thawed.wait(observed, || !self.is_paused())?;
            }
        }
        Ok(())
    }

    /// Hold every other change back, once those under way have finished, for the
    /// caller, whose own change `_hold` is. `None` when a freeze is starting or
    /// another caller pauses: that one holds the others back already, and waits
    /// for this caller. A kill ends the wait, and the pause, with EINTR.
    pub fn pause(&self, _hold: &WriteHold<'_>) -> Result<Option<Pause<'_>>, Errno> {
        if self.state.compare_exchange(THAWED, PAUSING, SeqCst, SeqCst).is_err() {
            return Ok(None);
        }
        let pause = Pause(self);
        self.drain(&self.writers, 1)?;
        self.state.store(PAUSED, SeqCst);
        self.drain(&self.workers, 0)?;
        Ok(Some(pause))
    }

    /// Admit a write-out (sync(2)) unless a freeze holds, when the freeze's
    /// own sync has written the dirty state out and this returns no hold. A
    /// freeze still starting may yet fail before its sync, so this waits for
    /// it to hold or fail, and for the end of a pause. A kill ends the wait
    /// with EINTR. The caller holds no `WriteHold`: the freezer would wait for it.
    pub fn enter_unless_frozen(&self) -> Result<Option<WriteHold<'_>>, Errno> {
        loop {
            if let Some(hold) = self.try_enter() {
                return Ok(Some(hold));
            }
            let observed = self.thawed.epoch();
            let starting = || matches!(self.state.load(SeqCst), DRAINING | FREEZING | PAUSING | PAUSED);
            if self.is_frozen() {
                return Ok(None);
            }
            if starting() {
                self.thawed.wait(observed, || !starting())?;
            }
        }
    }

    fn leave(&self, count: &AtomicUsize) {
        // A freeze waits for the last one, and a pause for the last but its own.
        if count.fetch_sub(1, SeqCst) <= 2 && self.state.load(SeqCst) != THAWED {
            self.drained.wake();
        }
    }

    /// Begin a background pass; `false` while a freeze holds, when the
    /// pass must not write. A `true` answer is ended with `end_pass`.
    pub fn begin_pass(&self) -> bool {
        self.passes.fetch_add(1, SeqCst);
        if self.state.load(SeqCst) != FROZEN {
            return true;
        }
        self.end_pass();
        false
    }

    pub fn end_pass(&self) {
        if self.passes.fetch_sub(1, SeqCst) == 1 && self.state.load(SeqCst) == FROZEN {
            self.drained.wake();
        }
    }

    /// Freeze: refuse a second freeze with EBUSY, wait out a pause, then let
    /// `prepare` refuse
    /// (a filesystem that cannot stop some writer returns its errno), wait
    /// for the admitted changes to finish, `sync` the filesystem (twice: with
    /// loop devices' workers admitted, and then without), and take hold once the background passes under way have ended. A failure
    /// before the freeze holds leaves the filesystem thawed and wakes the
    /// writers it held. Once it holds, only a kill ends the wait for those
    /// passes: the freeze then stays, as a finished one does, until FITHAW
    /// (a thaw here could end a later caller's freeze).
    pub fn freeze(
        &self,
        prepare: impl FnOnce() -> Result<(), Errno>,
        sync: impl Fn() -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        while let Err(state) = self.state.compare_exchange(THAWED, DRAINING, SeqCst, SeqCst) {
            if !matches!(state, PAUSING | PAUSED) {
                return Err(Errno(EBUSY));
            }
            let observed = self.thawed.epoch();
            let paused = || matches!(self.state.load(SeqCst), PAUSING | PAUSED);
            if paused() {
                self.thawed.wait(observed, || !paused())?;
            }
        }
        let drained = prepare().and_then(|()| self.drain(&self.writers, 0)).and_then(|()| sync()).and_then(|()| {
            self.state.store(FREEZING, SeqCst);
            self.drain(&self.workers, 0)
        });
        if let Err(error) = drained.and_then(|()| sync()) {
            self.state.store(THAWED, SeqCst);
            self.thawed.wake();
            return Err(error);
        }
        self.state.store(FROZEN, SeqCst);
        // A write-out waiting for the freeze to hold or fail stops waiting.
        self.thawed.wake();
        self.settle()
    }

    /// Wait for the background passes begun before the freeze took hold, or
    /// for a thaw that ends it first.
    fn settle(&self) -> Result<(), Errno> {
        let done = || self.passes.load(SeqCst) == 0 || self.state.load(SeqCst) != FROZEN;
        loop {
            let observed = self.drained.epoch();
            if done() {
                return Ok(());
            }
            self.drained.wait(observed, done)?;
        }
    }

    /// Thaw a frozen filesystem and release its writers; EINVAL if it is not
    /// frozen (including while a freeze is still starting).
    pub fn thaw(&self) -> Result<(), Errno> {
        self.state.compare_exchange(FROZEN, THAWED, SeqCst, SeqCst).map_err(|_| Errno(EINVAL))?;
        self.thawed.wake();
        // A freezer still settling its passes stops waiting.
        self.drained.wake();
        Ok(())
    }

    /// Wait until at most `left` of the changes in `count` are under way.
    fn drain(&self, count: &AtomicUsize, left: usize) -> Result<(), Errno> {
        loop {
            let observed = self.drained.epoch();
            if count.load(SeqCst) <= left {
                return Ok(());
            }
            self.drained.wait(observed, || count.load(SeqCst) <= left)?;
        }
    }
}

#[cfg(not(test))]
fn caller_is_init() -> bool {
    crate::syscall::leaf::account_pid() == Some(crate::process::RESERVED_INIT_PID)
}

#[cfg(test)]
std::thread_local! {
    /// Host checks: whether the calling thread stands for init.
    pub static AS_INIT: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
#[cfg(test)]
fn caller_is_init() -> bool {
    AS_INIT.get()
}

/// An epoch and, in the kernel, the queue its waiters park on.
struct Signal {
    epoch: AtomicU64,
    #[cfg(not(test))]
    queue: crate::task::waitqueue::WaitQueue,
    /// Host checks: callers inside `wait`, so a check can order itself
    /// after a caller has started waiting.
    #[cfg(test)]
    waiting: AtomicUsize,
}

impl Signal {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            #[cfg(not(test))]
            queue: crate::task::waitqueue::WaitQueue::new(),
            #[cfg(test)]
            waiting: AtomicUsize::new(0),
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }

    fn wake(&self) {
        self.epoch.fetch_add(1, SeqCst);
        #[cfg(not(test))]
        self.queue.notify_all_deferred();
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
            Ok(WaitEnd::NoMemory) => {
                // Not queued: let others run before the caller looks again.
                park::retry_pause();
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    /// Host checks: yield until the epoch moves or `done` holds.
    #[cfg(test)]
    fn wait(&self, observed: u64, mut done: impl FnMut() -> bool) -> Result<(), Errno> {
        self.waiting.fetch_add(1, SeqCst);
        while self.epoch() == observed && !done() {
            std::thread::yield_now();
        }
        self.waiting.fetch_sub(1, SeqCst);
        Ok(())
    }
}
