//! Worker requests and generation completion, separate from mount exclusion.
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::fs::errno::Errno;

pub struct CommitSignal {
    pub requested: AtomicBool,
    pub pressure: AtomicBool,
    pub mappings: AtomicBool,
    pub started: AtomicBool,
    pub stop: AtomicBool,
    // The commit worker is asked to end and has not answered yet. Whoever
    // clears it decides: the worker, which then ends, or `keep_worker`.
    ending: AtomicBool,
    // A VNode's last release left its cache dirty: the worker takes the
    // queued node notifications (E3 plan 4.2).
    pub released: AtomicBool,
    // Worker requests do not change admission or complete an fsync.
    pub worker: WakeSignal,
    waiters: WakeSignal,
}

// Host checks: the next commit waits on this thread end as a kill's does,
// with EINTR (the kernel's current_wait_must_unwind).
#[cfg(test)]
std::thread_local! {
    static INTERRUPTS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    static ENDS: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
/// Host checks: whether a signal that ends the process is pending for this thread.
#[cfg(test)]
pub fn set_process_ends(ends: bool) {
    ENDS.with(|slot| slot.set(ends));
}
/// Whether a signal that ends the calling process is pending. Called with no lock held.
pub fn process_ends() -> bool {
    #[cfg(test)]
    return ENDS.with(core::cell::Cell::get);
    #[cfg(not(test))]
    crate::syscall::ending_signal_pending()
}
/// Host checks: end this thread's next `count` commit waits with EINTR.
#[cfg(test)]
pub fn interrupt_waits(count: u32) {
    INTERRUPTS.with(|waits| waits.set(count));
}

pub struct WakeSignal {
    epoch: AtomicU64,
    #[cfg(not(test))]
    queue: crate::task::waitqueue::WaitQueue,
}

impl WakeSignal {
    pub const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            #[cfg(not(test))]
            queue: crate::task::waitqueue::WaitQueue::new(),
        }
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    pub fn wake(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
        #[cfg(not(test))]
        self.queue.notify_all_deferred();
    }
    /// Sleep until the epoch moves past `observed` or `deadline`. A claimed
    /// kill ends the wait with EINTR: the kill's wake returns the thread to
    /// the park, and its publication is then refused (`task::park`). A
    /// context that may not park gets a receipt and EINTR, so its caller
    /// unwinds. Since E2.4 the boot continuation reads no storage.
    #[cfg(not(test))]
    pub fn wait(&self, observed: u64, deadline: Option<u64>) -> Result<(), Errno> {
        use crate::task::{park::{self, WaitEnd, WaitMode}, thread::current_wait_must_unwind};
        const INTERRUPTED: Errno = Errno(crate::syscall::errno::EINTR);
        if current_wait_must_unwind() { return Err(INTERRUPTED); }
        crate::block::cache_kernel::assert_io_context();
        let end = park::wait(&self.queue, || self.epoch() != observed, deadline, WaitMode::Uninterruptible);
        let result = match end {
            Ok(WaitEnd::Condition | WaitEnd::Woken | WaitEnd::Timeout | WaitEnd::Interrupted(_)) => Ok(()),
            Ok(WaitEnd::NoMemory) => {
                if !current_wait_must_unwind() && deadline.is_none_or(|limit| monotonic_ns() < limit) {
                    crate::block::cache_kernel::park_for_wait_retry();
                }
                Ok(())
            }
            // A kill can refuse a blocked publication after the caller
            // checked its condition. Unwind instead of retrying that wait.
            Ok(WaitEnd::Killed) | Err(_) => Err(INTERRUPTED),
        };
        if current_wait_must_unwind() { Err(INTERRUPTED) } else { result }
    }
    /// Host checks: a wait yields once, as `CommitSignal::wait` does, and
    /// ends with EINTR as the thread's interrupted commit waits do.
    #[cfg(test)]
    pub fn wait(&self, observed: u64, deadline: Option<u64>) -> Result<(), Errno> {
        let _ = (observed, deadline);
        if INTERRUPTS.with(|count| count.replace(count.get().saturating_sub(1)) != 0) {
            return Err(Errno(crate::syscall::errno::EINTR));
        }
        if !host_wait::run() {
            std::thread::yield_now();
        }
        Ok(())
    }
}

/// Host checks: a simulator that runs its threads in turns (tools/breenfs-sim)
/// gives the other thread its turn at a wake-signal wait instead of yielding.
#[cfg(test)]
pub mod host_wait {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static HOOK: AtomicUsize = AtomicUsize::new(0);
    #[allow(dead_code)] // Only tools/breenfs-sim installs a hook.
    pub fn set(hook: Option<fn()>) {
        HOOK.store(hook.map_or(0, |hook| hook as usize), Ordering::Release);
    }
    /// Whether a hook ran.
    pub(super) fn run() -> bool {
        let hook = HOOK.load(Ordering::Acquire);
        if hook == 0 {
            return false;
        }
        // SAFETY: `set` stored this value from a `fn()`.
        let hook: fn() = unsafe { core::mem::transmute::<usize, fn()>(hook) };
        hook();
        true
    }
}

impl CommitSignal {
    pub fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            pressure: AtomicBool::new(false),
            mappings: AtomicBool::new(false),
            started: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            released: AtomicBool::new(false),
            worker: WakeSignal::new(),
            waiters: WakeSignal::new(),
        }
    }
    /// Ask the commit worker to end at its next turn.
    pub fn end_worker(&self) {
        self.stop.store(true, Ordering::Release);
        self.ending.store(true, Ordering::Release);
        self.worker.wake();
    }
    /// For the worker: whether it is asked to end, and so does.
    pub fn worker_ends(&self) -> bool {
        self.ending.swap(false, Ordering::AcqRel)
    }
    /// Take `end_worker` back. False if the worker ends already.
    pub fn keep_worker(&self) -> bool {
        let keeps = self.ending.swap(false, Ordering::AcqRel);
        if keeps {
            self.stop.store(false, Ordering::Release);
        }
        keeps
    }
    /// Before a worker starts.
    pub fn begin_worker(&self) {
        self.ending.store(false, Ordering::Release);
        self.stop.store(false, Ordering::Release);
    }
    pub fn epoch(&self) -> u64 {
        self.waiters.epoch()
    }
    pub fn wake_waiters(&self) {
        self.waiters.wake();
    }
    // An install or failure makes both publication and waiter work runnable.
    pub fn wake_all(&self) {
        self.wake_waiters();
        self.worker.wake();
    }
    pub fn wait(&self, observed: u64, deadline: Option<u64>) -> Result<(), Errno> {
        // The park is cut into slices of STUCK_NS. A slice that ends with
        // the epoch unchanged and the caller's deadline not reached parks
        // again, so the caller sees the same wait; the first such slice of
        // a wait writes one line naming the signal's state (DEV-278: run
        // hl-seqmem-20261205-f lost its guest to an fsync that did not
        // return within the rig's timeout, and the serial did not say where
        // it waited).
        #[cfg(not(test))]
        {
            const STUCK_NS: u64 = 20_000_000_000;
            let mut reported = false;
            loop {
                let slice = monotonic_ns().saturating_add(STUCK_NS);
                let result = self.waiters.wait(observed, Some(deadline.map_or(slice, |limit| limit.min(slice))));
                let now = monotonic_ns();
                if result.is_ok() && self.waiters.epoch() == observed && now >= slice
                    && deadline.is_none_or(|limit| now < limit)
                {
                    if !reported {
                        reported = true;
                        self.report_stuck(observed, now);
                    }
                    continue;
                }
                return result;
            }
        }
        #[cfg(test)]
        {
            super::preempt::context::observe(super::preempt::context::Event::CommitWait {
                signal: self as *const Self as usize,
                epoch: observed,
            });
            let _ = deadline;
            if INTERRUPTS.with(|count| count.replace(count.get().saturating_sub(1)) != 0) {
                return Err(Errno(crate::syscall::errno::EINTR));
            }
            std::thread::yield_now();
            Ok(())
        }
    }
    /// One line for a commit wait that saw no wake for a slice, the first 8
    /// per boot: the waiting thread, the epoch it waits past, the worker's
    /// epoch and the request flags, so a stuck fsync or admission says
    /// whether the worker is idle, running, or was not asked.
    #[cfg(not(test))]
    fn report_stuck(&self, observed: u64, now: u64) {
        static REPORTED: AtomicU64 = AtomicU64::new(0);
        if REPORTED.fetch_add(1, Ordering::Relaxed) >= 8 {
            return;
        }
        let flag = |flag: &AtomicBool| u8::from(flag.load(Ordering::Acquire));
        log::warn!(
            "[breenfs] commit wait stuck tid={} uptime_ms={} observed={observed} waiter_epoch={} worker_epoch={} \
             requested={} pressure={} mappings={} started={} stop={} released={}",
            crate::task::scheduler::current_thread_id().unwrap_or(0),
            now / 1_000_000,
            self.waiters.epoch(),
            self.worker.epoch(),
            flag(&self.requested),
            flag(&self.pressure),
            flag(&self.mappings),
            flag(&self.started),
            flag(&self.stop),
            flag(&self.released),
        );
    }
}

/// Host builds: the clock `monotonic_ns` reads. Host checks leave it unset
/// and read 0; tools/breenfs-sim sets its virtual clock here.
#[cfg(test)]
pub mod host_clock {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static CLOCK: AtomicUsize = AtomicUsize::new(0);
    // Set only by tools/breenfs-sim; the host checks leave the clock unset.
    #[allow(dead_code)]
    pub fn set(clock: Option<fn() -> u64>) {
        CLOCK.store(clock.map_or(0, |clock| clock as usize), Ordering::Release);
    }
    pub(super) fn now() -> u64 {
        match CLOCK.load(Ordering::Acquire) {
            0 => 0,
            // SAFETY: only `set` stores a nonzero value, and it stores a `fn() -> u64`.
            clock => {
                let clock = unsafe { core::mem::transmute::<usize, fn() -> u64>(clock) };
                clock()
            }
        }
    }
}

pub fn monotonic_ns() -> u64 {
    #[cfg(test)]
    {
        host_clock::now()
    }
    #[cfg(not(test))]
    {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        (seconds as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(nanos as u64)
    }
}
