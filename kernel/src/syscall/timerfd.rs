//! timerfd_create(2): a timer whose expirations are read from a descriptor.
//!
//! No kernel timer runs for one. A look works out from the clock how often it has
//! expired, and a thread that waits for it sleeps until it is due (`Timer::wake`).
use super::errno::{EAGAIN, EINVAL, ENOMEM, EPERM};
use super::timerfd_rules::{Clock, Itimerspec, Now, Timer, Wake, TFD_CLOEXEC, TFD_NONBLOCK};
use super::SyscallResult;
use crate::ipc::fd::status_flags::O_RDWR;
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::wait::{monotonic_ns, wait_on, IpcDeadline, WaitEnd};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;

/// The bytes of the count that a read gives.
const WORD: usize = 8;

/// The timer of a descriptor, which a wait can keep without the file.
pub struct Clockwork {
    timer: IrqSafeMutex<Timer>,
    /// Readers and polls: a new setting, and a read, wake them to look when it is due.
    waits: WaitQueue,
}

impl Clockwork {
    pub(crate) fn waits(&self) -> &WaitQueue {
        &self.waits
    }

    /// When a wait has to look again.
    pub(crate) fn wake(&self) -> IpcDeadline {
        deadline(&self.timer.lock())
    }
}

fn deadline(timer: &Timer) -> IpcDeadline {
    match timer.wake(&now()) {
        Wake::Never => IpcDeadline::Never,
        Wake::Monotonic(at) => IpcDeadline::Monotonic(at),
        Wake::Wall(at) => IpcDeadline::Realtime(at),
    }
}

fn now() -> Now {
    // Before the clock, so that a set after it is told by the next look.
    let wall_sets = super::sleep::clock_sets();
    let sample = crate::time::wall_sample();
    let wall = sample.realtime().clamp(0, i128::from(u64::MAX)) as u64;
    Now { monotonic: monotonic_ns(), wall, wall_sets }
}

pub struct TimerFd(Arc<Clockwork>);

impl TimerFd {
    pub(crate) fn clockwork(&self) -> &Arc<Clockwork> {
        &self.0
    }
}

impl core::fmt::Debug for TimerFd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("TimerFd")
    }
}

impl IpcFile for TimerFd {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_mode = 0o600;
        st.st_nlink = 1;
        st.st_blksize = 4096;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:[timerfd]"
    }

    /// proc_pid_fdinfo(5). The flags are in octal.
    fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let now = now();
        let (clock, due, flags, [interval, interval_ns, left, left_ns]) = {
            let timer = self.0.timer.lock();
            (timer.clock().id(), u32::from(timer.is_due(&now)), timer.flags(), timer.get(&now))
        };
        writeln!(out, "clockid: {clock}\nticks: {due}\nsettime flags: 0{flags:o}")?;
        writeln!(out, "it_value: ({left}, {left_ns})\nit_interval: ({interval}, {interval_ns})")
    }

    /// Nothing to seek, and no error, as on Linux.
    fn seek(&self, _offset: i64, _whence: i32) -> Result<u64, u64> {
        Ok(0)
    }

    fn poll_events(&self) -> i16 {
        i16::from(self.0.timer.lock().is_ready(&now())) * crate::ipc::poll::events::POLLIN
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.0.timer.lock().changes(&now()), 0))
    }

    fn has_records(&self) -> bool {
        true
    }

    /// "If the timer has already expired one or more times ..., then the buffer
    /// given to read(2) returns an unsigned 8-byte integer".
    fn read_records(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        if count < WORD {
            return Err(EINVAL as u64);
        }
        let expired = loop {
            let (taken, until) = {
                let mut timer = self.0.timer.lock();
                (timer.take(&now()), deadline(&timer))
            };
            if !matches!(taken, Err(EAGAIN)) {
                // An edge-triggered wait slept on past an expiration that nobody had
                // read. The one after this read is news to it.
                self.0.waits.notify_all();
            }
            match taken {
                Ok(expired) => break expired,
                Err(EAGAIN) if !nonblocking => {}
                Err(errno) => return Err(errno as u64),
            }
            let unchanged = || {
                let timer = self.0.timer.lock();
                !timer.is_ready(&now()) && deadline(&timer) == until
            };
            if let WaitEnd::Interrupted(errno) = wait_on(&self.0.waits, &until, unchanged) {
                return Err(errno);
            }
        };
        deliver(&expired.to_ne_bytes())?;
        Ok(WORD as u64)
    }
}

fn result(result: Result<u64, u64>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}

pub fn sys_timerfd_create(clock: i32, flags: u32) -> SyscallResult {
    result((|| {
        let clock = Clock::from_id(clock).map_err(|errno| errno as u64)?;
        if flags & !(TFD_CLOEXEC | TFD_NONBLOCK) != 0 {
            return Err(EINVAL as u64);
        }
        if clock.is_alarm() && !crate::fs::permissions::Credentials::current(false)?.has(crate::process::capability::WAKE_ALARM, crate::process::user_ns::Over::First) {
            return Err(EPERM as u64);
        }
        let clockwork = Clockwork { timer: IrqSafeMutex::new(Timer::new(clock)), waits: WaitQueue::new() };
        let clockwork = Arc::try_new(clockwork).map_err(|_| ENOMEM as u64)?;
        let file = Arc::try_new(TimerFd(clockwork)).map_err(|_| ENOMEM as u64)?;
        super::pidfd::install(file, O_RDWR | flags).map(|fd| fd as u64).map_err(|errno| errno as u64)
    })())
}

/// The timer behind descriptor `fd`: EINVAL for a file of another kind.
fn clockwork(fd: i32) -> Result<Arc<Clockwork>, u64> {
    let object = super::pidfd::object(fd)?;
    object.as_any().downcast_ref::<TimerFd>().map(|timer| timer.0.clone()).ok_or(EINVAL as u64)
}

pub fn sys_timerfd_settime(fd: i32, flags: u32, new: u64, old: u64) -> SyscallResult {
    result((|| {
        let new: Itimerspec = super::userptr::copy_from_user(new as *const Itimerspec)?;
        let clockwork = clockwork(fd)?;
        let was = clockwork.timer.lock().set(flags, &new, &now()).map_err(|errno| errno as u64)?;
        clockwork.waits.notify_all();
        if old != 0 {
            super::userptr::copy_to_user(old as *mut Itimerspec, &was)?;
        }
        Ok(0)
    })())
}

pub fn sys_timerfd_gettime(fd: i32, current: u64) -> SyscallResult {
    result((|| {
        let value = clockwork(fd)?.timer.lock().get(&now());
        super::userptr::copy_to_user(current as *mut Itimerspec, &value)?;
        Ok(0)
    })())
}
