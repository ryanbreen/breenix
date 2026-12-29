//! POSIX per-process timers: timer_create, timer_settime, timer_gettime,
//! timer_getoverrun and timer_delete.
//!
//! A process's timers live beside its interval timers in `IntervalTimers`,
//! which every thread of the process shares and which the scheduler visits on
//! its tick while any timer in it is armed (`scheduler/timer_groups.rs`).
//! On expiry the scheduler moves the deadline on by the interval. For a timer
//! that notifies by signal it then either marks the timer's signal due for one
//! recipient thread or, while that signal is still pending, counts the
//! expiries as overruns: a timer has at most one signal pending at a time.
//! The recipient's next signal check queues the due signal as an instance that
//! carries SI_TIMER, the timer's ID and its sigev_value, and that holds the
//! timer's `TimerSignal`; taking the instance for delivery reads the overrun
//! count off it. Expiries after a copied siginfo become a new due signal.
//!
//! A recipient that exits before its check gives the due signal back for the
//! scheduler's next pass to bind to another thread (`release_due`). SIGCONT
//! and the stop signals act on the whole process, which takes the process
//! manager, so their due signals are generated from the timer softirq rather
//! than at a recipient's check (`JOB_DUE`).

use super::types::ThreadSignals;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const SIGEV_SIGNAL: i32 = 0;
pub const SIGEV_NONE: i32 = 1;
/// A C library runs the notification function on a thread of its own; to the
/// kernel it is a signal, as SIGEV_SIGNAL.
pub const SIGEV_THREAD: i32 = 2;
pub const SIGEV_THREAD_ID: i32 = 4;

/// si_code of a signal a POSIX timer's expiry sent.
pub const SI_TIMER: i32 = -2;

/// timer_settime's flag: it_value is an absolute time on the timer's clock.
pub const TIMER_ABSTIME: u64 = 1;

use super::timer_signal::{JOB, JOB_DUE, NEXT_DUE, REBIND};

/// Whether `sig` acts on the whole process when generated: SIGCONT continues
/// it and a stop signal may stop it, which `kill` does under the process
/// manager.
fn is_job_control(sig: u32) -> bool {
    sig == super::constants::SIGCONT || super::constants::sig_mask(sig) & super::constants::STOP_SIGNALS != 0
}

pub use super::timer_signal::TimerSignal;

/// How a timer tells of its expiry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Notify {
    /// SIGEV_NONE: it does not; timer_gettime shows it.
    Nothing,
    /// SIGEV_SIGNAL: a signal to the process.
    Process,
    /// SIGEV_THREAD_ID: a signal to this thread of the process.
    Thread(u64),
}

/// The clock a timer's deadline is on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    Monotonic,
    Realtime,
    ProcessCpu,
    ThreadCpu,
}

/// The clocks a timer may count, read once for a pass over a process's timers.
pub struct Now {
    pub monotonic: u64,
    pub realtime: u64,
    wall: crate::time::WallSample,
    /// The process's CPU time, user and system.
    pub process_cpu: u64,
}

impl Now {
    /// CLOCK_MONOTONIC and CLOCK_REALTIME now, with the process CPU time given.
    pub fn read(process_cpu: u64) -> Self {
        let wall = crate::time::wall_sample();
        let realtime = wall.realtime().clamp(0, u64::MAX.into()) as u64;
        Self { monotonic: wall.monotonic, realtime, wall, process_cpu }
    }
}

struct PosixTimer {
    signal: Arc<TimerSignal>,
    /// The clock timer_create was given.
    clock: i32,
    /// CLOCK_THREAD_CPUTIME_ID: the creating thread, whose CPU time it counts.
    thread_clock: Option<Arc<ThreadSignals>>,
    notify: Notify,
    /// The signal it sends; 0 for SIGEV_NONE.
    signo: u32,
    value: u64,
    base: Base,
    /// The next expiry on `base`, in nanoseconds; 0 while disarmed.
    deadline: u64,
    interval: u64,
}

impl PosixTimer {
    fn now(&self, now: &Now) -> u64 {
        match self.base {
            Base::Monotonic => now.monotonic,
            Base::Realtime => now.realtime,
            Base::ProcessCpu => now.process_cpu,
            Base::ThreadCpu => self.thread_clock.as_ref().map_or(0, |thread| {
                let (user, system) = thread.cpu_split_ns();
                user.saturating_add(system)
            }),
        }
    }

    /// The time left and the interval, in nanoseconds, as timer_gettime
    /// reports them. An expiry the scheduler has not yet processed is
    /// reported as processed.
    fn setting(&self, now: &Now) -> (u64, u64) {
        if self.deadline == 0 {
            return (0, self.interval);
        }
        let current = self.now(now);
        let left = if current < self.deadline {
            self.deadline - current
        } else if self.interval != 0 {
            self.interval - (current - self.deadline) % self.interval
        } else {
            0
        };
        (left, self.interval)
    }
}

#[derive(Default)]
struct Table {
    next_id: i32,
    timers: Vec<PosixTimer>,
}

/// One process's POSIX timers. Syscalls lock the table; the scheduler only
/// ever tries it, and skips a pass it cannot take.
#[derive(Default)]
pub struct PosixTimers {
    table: spin::Mutex<Table>,
    /// Timers with a deadline, so an idle table costs the scheduler one load.
    armed: AtomicUsize,
    /// Timers in the table, armed or not.
    count: AtomicUsize,
}

/// The clock IDs timer_create accepts.
pub mod clock {
    pub const REALTIME: i32 = 0;
    pub const MONOTONIC: i32 = 1;
    pub const PROCESS_CPUTIME: i32 = 2;
    pub const THREAD_CPUTIME: i32 = 3;
    pub const BOOTTIME: i32 = 7;
}


impl PosixTimers {
    /// Whether the scheduler visits this table: a timer is armed, or one has
    /// a due signal not yet queued, which the scheduler may have to bind to
    /// another thread. A table a syscall holds counts as active.
    pub fn is_active(&self) -> bool {
        self.armed.load(Ordering::Acquire) != 0
            || self.table.try_lock().map_or(true, |table| {
                table.timers.iter().any(|t| t.signal.is_pending())
            })
    }

    /// How many timers the process holds: each counts against its user's
    /// RLIMIT_SIGPENDING, as the signal it may have queued, and each is looked
    /// at when the scheduler visits the table.
    pub fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    fn recount(&self, table: &Table) {
        let armed = table.timers.iter().filter(|t| t.deadline != 0).count();
        self.armed.store(armed, Ordering::Release);
        self.count.store(table.timers.len(), Ordering::Release);
    }

    /// Create a timer on `clock`, telling of its expiry as `notify` with
    /// signal `signo` and `value`; its ID, or EAGAIN when there is no memory
    /// for it. The caller checks RLIMIT_SIGPENDING.
    pub fn create(
        &self,
        clock: i32,
        notify: Notify,
        signo: u32,
        value: Option<u64>,
        thread_clock: Option<Arc<ThreadSignals>>,
    ) -> Result<i32, u64> {
        let mut table = self.table.lock();
        let mut id = table.next_id;
        while table.timers.iter().any(|t| t.signal.id == id) {
            id = id.wrapping_add(1).max(0);
        }
        table
            .timers
            .try_reserve(1)
            .map_err(|_| crate::syscall::errno::EAGAIN as u64)?;
        let signal = Arc::try_new(TimerSignal::new(id)).map_err(|_| crate::syscall::errno::EAGAIN as u64)?;
        if notify != Notify::Nothing && is_job_control(signo) {
            register_job_control_softirq();
        }
        table.next_id = id.wrapping_add(1).max(0);
        table.timers.push(PosixTimer {
            signal,
            clock,
            thread_clock,
            notify,
            signo: if notify == Notify::Nothing { 0 } else { signo },
            // With no sigevent, sigev_value is the timer's ID.
            value: value.unwrap_or(id as u32 as u64),
            base: Base::Monotonic,
            deadline: 0,
            interval: 0,
        });
        self.recount(&table);
        Ok(id)
    }

    /// Arm timer `id` to expire after `value` nanoseconds, or at `value` on
    /// its clock with TIMER_ABSTIME, and every `interval` after; a zero
    /// `value` disarms it. Returns the previous time left and interval.
    pub fn settime(&self, id: i32, flags: u64, interval: u64, value: u64, now: &Now) -> Result<(u64, u64), u64> {
        let mut table = self.table.lock();
        let timer = table
            .timers
            .iter_mut()
            .find(|t| t.signal.id == id)
            .ok_or(crate::syscall::errno::EINVAL as u64)?;
        let old = timer.setting(now);
        let absolute = flags & TIMER_ABSTIME != 0;
        // A relative CLOCK_REALTIME timer measures an interval, so setting
        // the clock does not move it: it runs on the monotonic clock, as on
        // Linux. An absolute one stays on CLOCK_REALTIME.
        timer.base = match timer.clock {
            clock::REALTIME if absolute => Base::Realtime,
            clock::PROCESS_CPUTIME => Base::ProcessCpu,
            clock::THREAD_CPUTIME => Base::ThreadCpu,
            _ => Base::Monotonic,
        };
        if value != 0 {
            timer.signal.reset_overruns();
        }
        timer.interval = if value == 0 { 0 } else { interval };
        timer.deadline = if value == 0 {
            0
        } else if absolute {
            value
        } else {
            timer.now(now).saturating_add(value)
        };
        self.recount(&table);
        Ok(old)
    }

    /// Timer `id`'s time left and interval.
    pub fn gettime(&self, id: i32, now: &Now) -> Result<(u64, u64), u64> {
        let table = self.table.lock();
        let timer = table
            .timers
            .iter()
            .find(|t| t.signal.id == id)
            .ok_or(crate::syscall::errno::EINVAL as u64)?;
        Ok(timer.setting(now))
    }

    /// The overrun count of timer `id`'s last delivered signal.
    pub fn getoverrun(&self, id: i32) -> Result<i32, u64> {
        let table = self.table.lock();
        table
            .timers
            .iter()
            .find(|t| t.signal.id == id)
            .map(|t| t.signal.last_overrun.load(Ordering::Acquire))
            .ok_or(crate::syscall::errno::EINVAL as u64)
    }

    /// Delete timer `id`. A signal of it still pending is delivered.
    pub fn delete(&self, id: i32) -> Result<(), u64> {
        let mut table = self.table.lock();
        let at = table
            .timers
            .iter()
            .position(|t| t.signal.id == id)
            .ok_or(crate::syscall::errno::EINVAL as u64)?;
        let timer = table.timers.remove(at);
        // A signal already queued stays; one due and not yet queued is gone.
        if timer.signal.due_for.load(Ordering::Acquire) != 0 {
            timer.signal.discard();
        }
        self.recount(&table);
        Ok(())
    }

    /// The thread whose signal state is `signals` has exited. A signal due
    /// for it and not yet queued is bound to another thread of the process at
    /// the scheduler's next pass, which discards it if there is none, so the
    /// timer is not left counting overruns of a signal no thread will take.
    pub fn release_due(&self, signals: &ThreadSignals) {
        let me = signals as *const ThreadSignals as usize;
        let table = self.table.lock();
        for timer in table.timers.iter() {
            let _ = timer.signal.due_for.compare_exchange(me, REBIND, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    /// The process has exited: disarm every timer and discard what is due
    /// and not yet queued. Skipped while a syscall holds the table; the
    /// scheduler tries again on its next pass.
    pub fn try_disarm_all(&self) {
        let Some(mut table) = self.table.try_lock() else {
            return;
        };
        for timer in table.timers.iter_mut() {
            timer.deadline = 0;
            if timer.signal.due_for.load(Ordering::Acquire) != 0 {
                timer.signal.discard();
            }
        }
        self.recount(&table);
    }

    /// Delete every timer: exec.
    pub fn clear(&self) {
        let mut table = self.table.lock();
        for timer in table.timers.iter() {
            timer.signal.discard();
        }
        table.timers = Vec::new();
        table.next_id = 0;
        self.recount(&table);
    }

    /// Whether any timer counts the process's CPU time, so the scheduler
    /// charges running threads before a pass.
    pub fn counts_cpu(&self) -> bool {
        self.is_active()
            && self.table.try_lock().is_some_and(|table| {
                table.timers.iter().any(|t| t.deadline != 0 && matches!(t.base, Base::ProcessCpu | Base::ThreadCpu))
            })
    }

    /// Earliest wall deadline, or the next tick for a CPU clock whose future
    /// advance depends on dispatch. A held table requests an immediate retry.
    pub fn next_check_ns(&self, now: &Now) -> u64 {
        let Some(table) = self.table.try_lock() else { return now.monotonic; };
        table.timers.iter().filter(|t| t.deadline != 0 || t.signal.is_pending()).map(|timer| {
            if let Some(check) = timer.signal.next_notification_check(now.monotonic, crate::time::timer::MS_PER_TICK * 1_000_000) {
                return check;
            }
            match timer.base {
                Base::Monotonic => timer.deadline,
                Base::Realtime => now.wall.wake_ns(timer.deadline.into()),
                Base::ProcessCpu | Base::ThreadCpu => now.monotonic.saturating_add(crate::time::timer::MS_PER_TICK * 1_000_000),
            }
        }).min().unwrap_or(u64::MAX)
    }

    /// The scheduler's pass: expire every timer whose deadline `now` has
    /// reached. `pick` chooses the thread a newly generated signal goes to,
    /// given the thread SIGEV_THREAD_ID names and the signal. Returns true
    /// when a signal became due, so the scheduler wakes recipients that wait
    /// for it. Skips the pass when a syscall holds the table.
    pub fn expire<'a>(&self, now: &Now, mut pick: impl FnMut(Option<u64>, u32) -> Option<&'a ThreadSignals>) -> bool {
        if !self.is_active() {
            return false;
        }
        let Some(mut table) = self.table.try_lock() else {
            return false;
        };
        let mut due = false;
        let mut pass = 0;
        for timer in table.timers.iter_mut() {
            if timer.signal.rebind_job(is_job_control(timer.signo)) {
                crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::Timer);
            } else if timer.signal.due_for.load(Ordering::Acquire) == REBIND {
                let thread = match timer.notify {
                    Notify::Thread(tid) => Some(tid),
                    _ => None,
                };
                match pick(thread, timer.signo) {
                    Some(recipient) => {
                        timer.signal.due_for.store(recipient as *const ThreadSignals as usize, Ordering::Release);
                        recipient
                            .posix_pending
                            .fetch_or(super::constants::sig_mask(timer.signo), Ordering::Release);
                        due = true;
                    }
                    None => timer.signal.discard(),
                }
            }
            if timer.deadline == 0 {
                continue;
            }
            let current = timer.now(now);
            if current < timer.deadline {
                continue;
            }
            let late = current - timer.deadline;
            let expiries = if timer.interval == 0 {
                timer.deadline = 0;
                1
            } else {
                let periods = (current - timer.deadline) / timer.interval + 1;
                timer.deadline = timer.deadline.saturating_add(periods.saturating_mul(timer.interval));
                periods
            };
            if timer.signo == 0 {
                continue;
            }
            let thread = match timer.notify {
                Notify::Thread(tid) => Some(tid),
                _ => None,
            };
            if !timer.signal.expire(expiries) {
                continue;
            }
            if pass == 0 {
                pass = NEXT_DUE.fetch_add(1, Ordering::Relaxed);
            }
            timer.signal.due_seq.store(pass, Ordering::Relaxed);
            timer.signal.due_late.store(late, Ordering::Relaxed);
            if is_job_control(timer.signo) {
                timer.signal.due_for.store(JOB, Ordering::Release);
                JOB_DUE.fetch_add(1, Ordering::AcqRel);
                crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::Timer);
                continue;
            }
            match pick(thread, timer.signo) {
                Some(recipient) => {
                    timer.signal.due_for.store(recipient as *const ThreadSignals as usize, Ordering::Release);
                    recipient
                        .posix_pending
                        .fetch_or(super::constants::sig_mask(timer.signo), Ordering::Release);
                    due = true;
                }
                None => timer.signal.discard(),
            }
        }
        self.recount(&table);
        due
    }

    /// The oldest signal of this process's timers due for the thread whose
    /// signal state is `signals`, as (signal, siginfo, whether
    /// process-directed, timer), its due mark cleared. Allocates nothing.
    pub fn take_next_due(&self, signals: &ThreadSignals) -> Option<(u32, super::types::SigInfo, bool, Arc<TimerSignal>)> {
        let me = signals as *const ThreadSignals as usize;
        let table = self.table.lock();
        let timer = table
            .timers
            .iter()
            .filter(|t| t.signal.due_for.load(Ordering::Acquire) == me)
            .min_by_key(|t| t.signal.due_order())?;
        timer.signal.due_for.store(0, Ordering::Release);
        let process = !matches!(timer.notify, Notify::Thread(_));
        Some((timer.signo, super::types::SigInfo::timer(timer.signal.id, timer.value), process, timer.signal.clone()))
    }

    /// Claim a signal of `set` that this process's timers have due for the
    /// thread whose signal state is `signals`, the lowest-numbered, and of
    /// that signal's the oldest, as delivery and sigtimedwait take the lowest
    /// pending signal first; for an interrupt return or rt_sigtimedwait
    /// taking it without PROCESS_MANAGER. The claim holds the table until it
    /// is committed or dropped, so no syscall deletes, rearms or rebinds the
    /// timer while the handler frame or the siginfo is written, and a claim
    /// dropped uncommitted leaves the signal due exactly as it was. None,
    /// claiming nothing, when the table is busy or nothing of `set` is due.
    pub fn try_claim_due<'a>(&'a self, signals: &'a ThreadSignals, set: u64) -> Option<DueClaim<'a>> {
        let me = signals as *const ThreadSignals as usize;
        let table = self.table.try_lock()?;
        let index = table
            .timers
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                super::constants::sig_mask(t.signo) & set != 0 && t.signal.due_for.load(Ordering::Acquire) == me
            })
            .min_by_key(|(_, t)| (t.signo, t.signal.due_order()))?
            .0;
        Some(DueClaim { table, index, signals })
    }

    /// The oldest due SIGCONT or stop signal of this process's timers, as
    /// (signal, siginfo, the thread SIGEV_THREAD_ID names, timer), its due
    /// mark cleared. None too when a syscall holds the table.
    fn take_job_due(&self) -> Option<(u32, super::types::SigInfo, Option<u64>, Arc<TimerSignal>)> {
        let table = self.table.try_lock()?;
        let timer = table
            .timers
            .iter()
            .filter(|t| t.signal.due_for.load(Ordering::Acquire) == JOB)
            .min_by_key(|t| t.signal.due_order())?;
        timer.signal.clear_due();
        let thread = match timer.notify {
            Notify::Thread(tid) => Some(tid),
            _ => None,
        };
        Some((timer.signo, super::types::SigInfo::timer(timer.signal.id, timer.value), thread, timer.signal.clone()))
    }

    /// Mark `timer`'s signal due for the timer softirq again: there was no
    /// memory to queue it.
    fn redo_job_due(&self, timer: &TimerSignal) {
        timer.due_for.store(JOB, Ordering::Release);
        JOB_DUE.fetch_add(1, Ordering::AcqRel);
    }
}

/// A due POSIX timer signal claimed for delivery (`PosixTimers::try_claim_due`),
/// with the process's timer table held.
pub struct DueClaim<'a> {
    table: spin::MutexGuard<'a, Table>,
    index: usize,
    signals: &'a ThreadSignals,
}

impl DueClaim<'_> {
    /// The signal the timer sends.
    pub fn sig(&self) -> u32 {
        self.table.timers[self.index].signo
    }

    /// The siginfo the handler is given: SI_TIMER, the timer's ID, its
    /// sigev_value and the overruns so far, which stay as they are while the
    /// table is held.
    pub fn info(&self) -> super::types::SigInfo {
        let timer = &self.table.timers[self.index];
        super::types::SigInfo::timer(timer.signal.id, timer.value)
            .with_overrun(timer.signal.pending_overrun())
    }

    /// The handler frame is written: the signal is delivered. The thread's
    /// due bit for it is cleared unless another of its timers' signal of the
    /// same number is due for it too.
    pub fn commit(self) {
        let me = self.signals as *const ThreadSignals as usize;
        let timer = &self.table.timers[self.index];
        let sig = timer.signo;
        timer.signal.due_for.store(0, Ordering::Release);
        timer.signal.deliver();
        let still_due = self
            .table
            .timers
            .iter()
            .any(|t| t.signo == sig && t.signal.due_for.load(Ordering::Acquire) == me);
        if !still_due {
            self.signals
                .posix_pending
                .fetch_and(!super::constants::sig_mask(sig), Ordering::AcqRel);
        }
    }
}

/// Register the timer softirq that generates due SIGCONT and stop signals,
/// once, before the first timer that sends one can expire.
fn register_job_control_softirq() {
    static REGISTERED: spin::Once<()> = spin::Once::new();
    REGISTERED.call_once(|| {
        crate::task::deferred_work::set_deferred_handler(
            crate::task::deferred_work::DeferredKind::Timer,
            generate_job_control,
        );
    });
}

/// Ask for the timer softirq again while job-control signals are due: the
/// last run could not take the process manager. Called on the scheduler's
/// timer pass.
pub fn retry_job_control() {
    if JOB_DUE.load(Ordering::Acquire) != 0 {
        crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::Timer);
    }
}

/// The timer softirq: generate every due SIGCONT and stop signal of a POSIX
/// timer as `kill` generates them, with the process manager held. SIGCONT
/// continues the process and is then queued; a stop signal whose action is
/// the default stops the process now and is consumed, else it is queued.
/// Never waits for the process manager: when it is busy the scheduler's next
/// pass raises the softirq again.
fn generate_job_control(_: crate::task::deferred_work::DeferredKind) {
    if JOB_DUE.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(mut guard) = crate::process::try_manager() else {
        return;
    };
    let Some(manager) = guard.as_mut() else {
        return;
    };
    loop {
        let found = manager.iter_processes().find_map(|(pid, p)| {
            let leader = p.thread_group_id.map_or(true, |group| group == pid.as_u64());
            if !leader {
                return None;
            }
            p.itimers.posix.take_job_due().map(|due| (pid, p.itimers.clone(), due))
        });
        let Some((pid, timers, (sig, info, thread, timer))) = found else {
            break;
        };
        if sig == super::constants::SIGCONT {
            super::delivery::continue_thread_group_locked(manager, pid);
        } else if super::delivery::generate_stop_locked(manager, pid, sig, None) {
            timer.deliver();
            continue;
        }
        let recipient = match thread {
            Some(tid) => manager.find_process_by_thread(tid).map(|(row, _)| row),
            None => Some(manager.signal_recipient(pid, sig)),
        };
        let told = thread.is_none().then(|| manager.signal_told(pid, sig)).flatten();
        let Some(row) = recipient.and_then(|row| manager.get_process_mut(row)) else {
            timer.discard();
            continue;
        };
        if !row.signals.reserve_timer_signal() {
            timers.posix.redo_job_due(&timer);
            break;
        }
        row.signals.queue_timer_signal(sig, info, thread.is_none(), timer);
        let wake = row.main_thread.as_ref().filter(|_| row.job.stopped.is_none()).map(|t| t.id);
        for tid in wake.into_iter().chain(told) {
            crate::task::scheduler::wake_for_signal(tid, true);
        }
    }
}

