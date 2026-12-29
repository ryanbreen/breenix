//! Shared poll/select waits. User buffers are copied before parking, and no
//! process-manager guard survives a readiness check or a scheduler operation.
use super::epoll::{EpollInstance, MAX_NESTING};
use super::{
    errno::{EINTR, ENOMEM, RESTART_CALL},
    userptr, SyscallResult,
};
use crate::signal::types::Again;
use super::signalfd::{Listening, SignalFd};
use super::sleep::WallClockWait;
use super::timerfd::{Clockwork, TimerFd};
use crate::ipc::{
    wait::IpcDeadline,
    fd::{FdKind, FileDescriptor, MAX_FDS},
    pipe::PipeBuffer,
    poll::{self, events, PollFd, Wakes},
};
use crate::fs::devfs::DeviceType;
use crate::socket::object::{DeferRelease, Side, Socket};
use crate::task::waitqueue::WaitQueue;
use crate::tty::{pty::PtyPair, vt_ioctl};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(n) => SyscallResult::Ok(n),
        Err(e) => SyscallResult::Err(e),
    }
}
/// CLOCK_MONOTONIC in nanoseconds, which deadlines are measured in.
pub(super) fn now() -> u64 {
    let (s, n) = crate::time::get_monotonic_time_ns();
    (s as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(n as u64)
}

/// A source a poll-style wait sleeps on. None holds a file open: epoll sleeps
/// while the files it watches are closed (epoll(7)). A pipe and a terminal count
/// their ends apart from the references to them.
enum Source {
    /// A pipe or FIFO with data to read.
    PipeReader(Arc<spin::Mutex<PipeBuffer>>),
    /// A socket whose protocol publishes through `notify`.
    Socket(Weak<Socket>),
    /// One side of such a socket, a change of which wakes one of these waits,
    /// not all; the epoll interest that asked for it; and whether the last sleep
    /// got such a wake.
    Exclusive(Weak<Socket>, Side, u64, bool),
    /// A wait queue.
    Queue(Waiters),
}

/// The wait queue of a source, by what keeps it.
pub(crate) enum Waiters {
    /// A pipe's writers, an IPC object's pollers, an epoll instance's waiters.
    Shared(Arc<WaitQueue>),
    /// A console terminal's readers.
    Static(&'static WaitQueue),
    /// What a device's changes woke when it was watched. /dev/tty0's is another
    /// terminal's once the foreground has changed. With the number of TIOCCONS's
    /// changes until then (`vt_ioctl::routes`).
    Device(DeviceType, &'static WaitQueue, u64),
    /// One of a pseudo-terminal's.
    Terminal(Arc<PtyPair>, fn(&PtyPair) -> &WaitQueue),
    /// A timerfd's, which also ends the wait when it is due.
    Timer(Arc<Clockwork>),
    /// A signalfd's: the thread waits for the signals of its set as well.
    Signals(Arc<Listening>),
    /// A watched epoll instance's, which EPOLL_CTL_ADD and MOD wake, and its
    /// generation from before the files in it were watched. The instance itself is
    /// not held, so that the last close ends its nestings (`epoll::NESTINGS`).
    Nested(Arc<WaitQueue>, Weak<EpollInstance>, u64),
}

impl Waiters {
    fn queue(&self) -> &WaitQueue {
        match self {
            Waiters::Shared(queue) | Waiters::Nested(queue, ..) => queue,
            Waiters::Static(queue) | Waiters::Device(_, queue, _) => queue,
            Waiters::Terminal(pair, side) => side(pair),
            Waiters::Timer(timer) => timer.waits(),
            Waiters::Signals(listening) => listening.waits(),
        }
    }
}

/// What the sources of a wait ask for besides their wakes.
struct Asked {
    /// The signals of signalfd(2) descriptors.
    signals: u64,
    /// When the first timerfd(2) timer is due, in CLOCK_MONOTONIC.
    due: u64,
    /// Held when a timer goes by the wall clock, a set of which wakes the thread.
    wall_clock: Option<WallClockWait>,
}

/// The sources one poll, select or epoll wait sleeps on.
pub(super) struct WaitSet {
    tid: u64,
    sources: Vec<Source>,
    /// False once a file is watched that has no wake to send
    /// (`Wakes::Unannounced`): the wait then looks again every millisecond.
    notified: bool,
    /// How many epoll instances deep `watch` is now.
    depth: usize,
}

impl WaitSet {
    pub(super) fn new(tid: u64) -> Self {
        WaitSet {
            tid,
            sources: Vec::new(),
            notified: true,
            depth: 0,
        }
    }

    fn add(&mut self, source: Source) -> Result<(), u64> {
        self.sources.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        super::staging::push_reserved(&mut self.sources, source);
        Ok(())
    }

    fn add_queue(&mut self, waiters: Waiters) -> Result<(), u64> {
        self.add(Source::Queue(waiters))
    }

    /// Sleep on what wakes `entry` for `wanted` (poll events). `exclusive`, the
    /// epoll interest that asks for it, counts for a socket: a change of another
    /// file wakes every wait.
    ///
    /// An error or a hangup is reported whatever is asked for, so a file that can
    /// have one is watched for it with nothing wanted too. The match names each
    /// kind of file: a new one has to say what wakes its waits.
    pub(super) fn watch(&mut self, entry: &FileDescriptor, wanted: i16, exclusive: Option<u64>) -> Result<(), u64> {
        let reads = wanted & (events::POLLIN | events::POLLPRI | events::POLLRDHUP) != 0;
        let writes = wanted & events::POLLOUT != 0;
        match &entry.kind {
            FdKind::PipeRead(pipe) | FdKind::FifoRead(_, pipe, _) => self.add(Source::PipeReader(pipe.clone())),
            // Its last reader's leaving (POLLERR) wakes the same queue as room does.
            FdKind::PipeWrite(pipe) | FdKind::FifoWrite(_, pipe, _) => self.watch_room(pipe),
            // Both ends, so neither an end nor an error comes to it.
            FdKind::FifoReadWrite(_, pipe, _) => {
                if reads {
                    self.add(Source::PipeReader(pipe.clone()))?;
                }
                if writes {
                    self.watch_room(pipe)?;
                }
                Ok(())
            }
            FdKind::Socket(socket) if socket.notifies() => {
                let weak = Arc::downgrade(socket);
                // A wait for neither side is one for the socket's end alone.
                let Some(interest) = exclusive.filter(|_| reads || writes) else {
                    return self.add(Source::Socket(weak));
                };
                if reads {
                    self.add(Source::Exclusive(weak.clone(), Side::Receive, interest, false))?;
                }
                if writes {
                    self.add(Source::Exclusive(weak, Side::Send, interest, false))?;
                }
                Ok(())
            }
            // A protocol that still wakes by thread ID.
            FdKind::Socket(_) => {
                self.notified = false;
                Ok(())
            }
            FdKind::Ipc(object) => {
                if let Some(queue) = object.poll_queue() {
                    self.watch_queue(queue)
                } else if let Some(timer) = object.as_any().downcast_ref::<TimerFd>() {
                    self.add_queue(Waiters::Timer(timer.clockwork().clone()))
                } else if let Some(signals) = object.as_any().downcast_ref::<SignalFd>() {
                    self.listen(signals.listening())
                } else {
                    Ok(())
                }
            }
            // The end of either side's last file wakes the other side's queues.
            FdKind::PtyMaster(pair) => {
                if writes {
                    self.add_queue(Waiters::Terminal(pair.clone(), |pair| &pair.master_writers))?;
                }
                self.add_queue(Waiters::Terminal(pair.clone(), |pair| &pair.master_readers))
            }
            FdKind::PtySlave(pair) => {
                if writes {
                    self.add_queue(Waiters::Terminal(pair.clone(), |pair| &pair.slave_writers))?;
                }
                self.add_queue(Waiters::Terminal(pair.clone(), |pair| &pair.slave_readers))
            }
            // Input for tty1, and its output that goes on (`TtyDevice::wake_writers`).
            FdKind::StdIo(_) => self.add_queue(Waiters::Static(&crate::ipc::stdin::INPUT_READERS)),
            FdKind::Device(device) => {
                let routes = vt_ioctl::routes();
                if let Some(target) = vt_ioctl::redirected_writers(*device).filter(|_| writes) {
                    self.add_queue(target)?;
                }
                match poll::device_wakes(*device) {
                    Wakes::By(queue) => self.add_queue(Waiters::Device(*device, queue, routes)),
                    Wakes::Never => Ok(()),
                    Wakes::Unannounced => {
                        self.notified = false;
                        Ok(())
                    }
                }
            }
            FdKind::Epoll(instance) => self.watch_nested(instance),
            // The same answer at each look. Reading a procfs file only takes its
            // readiness away, and it has no seek to bring it back.
            FdKind::RegularFile(_) | FdKind::Directory(_) | FdKind::DevfsDirectory
            | FdKind::DevptsDirectory | FdKind::ProcfsFile(_) | FdKind::ProcfsDirectory { .. } => Ok(()),
        }
    }

    fn watch_room(&mut self, pipe: &spin::Mutex<PipeBuffer>) -> Result<(), u64> {
        let queue = pipe.lock().write_waiters.clone();
        self.watch_queue(queue)
    }

    /// Sleep on the files that `instance` watches, and on changes of which they
    /// are. Once for each instance, however many ways lead to it, and no deeper
    /// than a look goes (`epoll::Walk`).
    fn watch_nested(&mut self, instance: &Arc<EpollInstance>) -> Result<(), u64> {
        let watched = |source: &Source| {
            matches!(source, Source::Queue(Waiters::Nested(_, known, _)) if known.as_ptr() == Arc::as_ptr(instance))
        };
        if self.depth == MAX_NESTING || self.sources.iter().any(watched) {
            return Ok(());
        }
        self.add_queue(Waiters::Nested(instance.waiters(), Arc::downgrade(instance), instance.generation()))?;
        self.depth += 1;
        let result = instance.watch_files(self);
        self.depth -= 1;
        result
    }

    /// Whether a source changed before this thread was on its waiters, so that it
    /// waits on too little: an epoll instance got another interest, /dev/tty0
    /// became another terminal, or TIOCCONS changed where output goes.
    fn outdated(&self) -> bool {
        self.sources.iter().any(|source| match source {
            Source::Queue(Waiters::Nested(_, instance, seen)) => {
                instance.upgrade().is_some_and(|instance| instance.generation() != *seen)
            }
            Source::Queue(Waiters::Device(device, queue, routes)) => {
                *routes != vt_ioctl::routes()
                    || !matches!(poll::device_wakes(*device), Wakes::By(now) if core::ptr::eq(now, *queue))
            }
            _ => false,
        })
    }

    /// Sleep on a signalfd's signals as well.
    pub(super) fn listen(&mut self, listening: &Arc<Listening>) -> Result<(), u64> {
        self.add_queue(Waiters::Signals(listening.clone()))
    }

    /// The signals that the sources wait for, and when the first of their timers
    /// is due. Asked once this thread is on their waiters, where a change of
    /// either finds it.
    fn asked(&self) -> Asked {
        let mut asked = Asked { signals: 0, due: u64::MAX, wall_clock: None };
        for source in &self.sources {
            match source {
                Source::Queue(Waiters::Signals(listening)) => asked.signals |= listening.set(),
                Source::Queue(Waiters::Timer(timer)) => {
                    let mut due = timer.wake();
                    if matches!(due, IpcDeadline::Realtime(_)) && asked.wall_clock.is_none() {
                        asked.wall_clock = Some(WallClockWait::begin());
                        due = timer.wake();
                    }
                    asked.due = asked.due.min(due.wake_ns().unwrap_or(u64::MAX));
                }
                _ => {}
            }
        }
        asked
    }

    /// Sleep on `queue` as well.
    pub(super) fn watch_queue(&mut self, queue: Arc<WaitQueue>) -> Result<(), u64> {
        self.add_queue(Waiters::Shared(queue))
    }

    /// Put this thread on every source's waiters. False when one could not
    /// take it (no memory).
    fn register(&mut self) -> bool {
        let mut all = true;
        for source in &self.sources {
            let (socket, side) = match source {
                Source::PipeReader(pipe) => {
                    all &= pipe.lock().try_add_read_waiter(self.tid).is_ok();
                    continue;
                }
                Source::Queue(waiters) => {
                    all &= waiters.queue().add_waiter(self.tid);
                    continue;
                }
                Source::Socket(socket) => (socket, None),
                Source::Exclusive(socket, side, ..) => (socket, Some(*side)),
            };
            let Some(socket) = socket.upgrade() else { continue };
            all &= side.map_or(&socket.common.wq, |side| socket.common.exclusive(side)).add_waiter(self.tid);
            // After the waiter, which what this asks for is to wake.
            if socket.expect_changes().is_err() {
                self.notified = false;
            }
        }
        all
    }

    /// Whether no source has woken this thread since `register`: a wake takes
    /// the thread off its source's waiters. A socket closed meanwhile has no
    /// more to report. The caller is marked blocked, so a socket's last
    /// reference must not be released here.
    fn still_registered(&self) -> bool {
        let _deferred = DeferRelease::enter();
        self.sources.iter().all(|source| match source {
            Source::PipeReader(pipe) => pipe.lock().has_read_waiter(self.tid),
            Source::Socket(socket) => socket.upgrade().is_none_or(|socket| socket.common.wq.contains_waiter(self.tid)),
            Source::Exclusive(socket, side, ..) => {
                socket.upgrade().is_none_or(|socket| socket.common.exclusive(*side).contains_waiter(self.tid))
            }
            Source::Queue(waiters) => waiters.queue().contains_waiter(self.tid),
        })
    }

    /// Take this thread off every source's waiters.
    fn unregister(&mut self) {
        for source in &mut self.sources {
            match source {
                Source::PipeReader(pipe) => pipe.lock().remove_read_waiter(self.tid),
                Source::Socket(socket) => {
                    if let Some(socket) = socket.upgrade() {
                        socket.common.wq.take_waiter(self.tid);
                    }
                }
                Source::Exclusive(socket, side, _, woken) => {
                    *woken = socket.upgrade().is_some_and(|socket| !socket.common.exclusive(*side).take_waiter(self.tid));
                }
                Source::Queue(waiters) => {
                    waiters.queue().take_waiter(self.tid);
                }
            }
        }
    }

    /// Empty the set after a sleep and the look at its files that follows. A
    /// wake that was for this thread alone goes to the next wait in line, unless
    /// the interest that asked for it was `looked` at.
    pub(super) fn pass_on(&mut self, looked: impl Fn(u64) -> bool) {
        for source in self.sources.drain(..) {
            if let Source::Exclusive(socket, side, interest, true) = source {
                if let Some(socket) = socket.upgrade().filter(|_| !looked(interest)) {
                    socket.common.exclusive(side).notify_one();
                }
            }
        }
        self.notified = true;
    }

    /// Sleep until a source wakes the thread, `deadline` passes or a signal
    /// arrives (Err(EINTR)); `ready` says whether to stay awake.
    ///
    /// The thread registers on every source, then `ready` runs, then the
    /// thread is marked blocked and looks whether it is still registered. A
    /// change before the registration is seen by `ready`. A wake after it
    /// takes the thread off its source: before the look, that keeps the thread
    /// awake, and later it finds the thread blocked.
    ///
    /// `ready` runs before the thread is marked blocked, so it may let go of a
    /// file closed meanwhile, whose release can sleep.
    ///
    /// The look runs before preemption is enabled. It takes descriptor locks
    /// (a pipe buffer's) while the thread is already marked blocked,
    /// and an interrupt that preempted it there would switch it out holding
    /// the lock, for good: the writer that would wake it spins on that lock
    /// first. The signal check runs before it too (#1230): see
    /// `blocking_io::wait_prepared`.
    pub(super) fn park(&mut self, deadline: u64, ready: impl FnOnce() -> bool) -> Result<(), u64> {
        if !self.register() {
            self.unregister();
            return Err(ENOMEM as u64);
        }
        let asked = self.asked();
        // Before `ready` looks: a signal sent after that look finds the wait.
        let waits_for = (asked.signals != 0).then(crate::task::thread::current_thread_signals).flatten();
        let mut before = 0;
        if let Some(thread) = waits_for {
            before = super::signalfd::waiting(asked.signals).1;
            thread.wait_to_be_told(asked.signals);
        }
        let result = self.park_registered(deadline, &asked, before, ready);
        if let Some(thread) = waits_for {
            thread.wait_to_be_told(0);
            super::signalfd::pass_on(asked.signals, before);
        }
        result
    }

    /// `park`, for a thread that is on every source's waiters. `before` is the place
    /// of the latest of the asked signals from before `ready` looks.
    fn park_registered(
        &mut self, deadline: u64, asked: &Asked, before: u64, ready: impl FnOnce() -> bool,
    ) -> Result<(), u64> {
        if ready() || self.outdated() {
            self.unregister();
            return Ok(());
        }
        let deadline = deadline.min(asked.due);
        let wake = if self.notified {
            deadline
        } else {
            deadline.min(now().saturating_add(1_000_000))
        };
        crate::task::scheduler::with_current(|s| {
            s.block_current_for_io_with_timeout((wake != u64::MAX).then_some(wake));
        });
        // A signal takes the thread off no source, and the check below passes over one
        // that the thread blocks. One sent since `ready` looked may have woken the
        // thread while it still ran.
        let signaled = || asked.signals != 0 && super::signalfd::waiting(asked.signals).1 > before;
        let already_ready = !self.still_registered()
            || asked.wall_clock.as_ref().is_some_and(WallClockWait::moved)
            || signaled();
        // A descriptor deadline must not wait for the regular scheduler tick.
        // Preemption is disabled until the blocked state and one-shot are armed.
        if !already_ready && wake != u64::MAX {
            crate::time::wakeup::arm(wake);
        }
        let mut interrupted = false;
        // The thread ends its wait itself, with nobody having made it runnable.
        let mut awake = already_ready;
        while !already_ready {
            if super::check_signals_for_wait().is_some() {
                // One that a signalfd is to report makes that ready, even if it
                // has a handler too.
                interrupted = asked.signals == 0 || super::signalfd::waiting(asked.signals).0 == 0;
                awake = true;
                break;
            }
            let blocked = crate::task::scheduler::with_current(|s| {
                s.wake_expired_timers();
                s.current_thread_mut()
                    .is_some_and(|t| t.state == crate::task::thread::ThreadState::BlockedOnIO)
            })
            .unwrap_or(false);
            if !blocked {
                break;
            }
            crate::per_cpu::preemption_release();
            crate::task::scheduler::yield_current();
            crate::arch_halt_while_blocked();
            crate::per_cpu::preemption_hold();
        }
        crate::task::scheduler::with_current(|s| {
            if let Some(t) = s.current_thread_mut() {
                t.blocked_in_syscall = false;
                t.wake_time_ns = None;
                if awake {
                    t.set_ready();
                }
            }
        });
        self.unregister();
        #[cfg(target_arch = "aarch64")]
        super::handlers::poll_ensure_address_space();
        if interrupted {
            Err(4)
        } else {
            Ok(())
        }
    }
}

/// A step of a poll-style wait that needs memory, and waits for it
/// (`oom::with_memory`). A signal ends that wait as it ends the call's own, with what
/// `ended` says: one that only stops the thread, or that is ignored, does not.
pub(super) fn step<T>(ended: impl Fn() -> u64, mut step: impl FnMut() -> Result<T, u64>) -> Result<T, u64> {
    loop {
        match crate::memory::oom::with_memory(&mut step) {
            Err(error) if error == RESTART_CALL as u64 => {
                if super::check_signals_for_wait().is_some() {
                    return Err(ended());
                }
            }
            done => return done,
        }
    }
}

/// What a signal ends a wait of poll or select with. A traced thread's wait is made
/// once more, unless a handler runs, and then until the same `deadline`.
fn ended(select: bool, deadline: Option<u64>) -> u64 {
    super::interrupted(if select { Again::NoHandler } else { Again::Rest }, deadline)
}

fn snapshots(fds: &[PollFd]) -> Result<Vec<Option<FileDescriptor>>, u64> {
    // x86_64: from the table the caller's row publishes to it, without
    // PROCESS_MANAGER (#1650), unless a hold of that lock is changing it.
    #[cfg(target_arch = "x86_64")]
    if let Some(entries) = super::handlers::current_fd_table().and_then(|table| {
        table.try_read_lockless(|inner| inner.poll_snapshots(fds.iter().map(|f| f.fd)))
    }) {
        return entries.map_err(|error| error as u64);
    }
    let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(3u64)?;
    let (_, process) = manager.find_process_by_thread(tid).ok_or(3u64)?;
    process.fd_table.poll_snapshots(fds.iter().map(|f| f.fd))
        .map_err(|error| error as u64)
}

fn wait(fds: &mut [PollFd], timeout: Option<u64>, select: bool) -> Result<u64, u64> {
    let start = now();
    let deadline = timeout.map_or(u64::MAX, |n| super::kept_time().unwrap_or_else(|| start.saturating_add(n)));
    let ended = || ended(select, timeout.map(|_| deadline));
    let entries = step(ended, || snapshots(fds))?;
    if select && entries.iter().any(Option::is_none) {
        return Err(9);
    }
    loop {
        crate::net::drain_loopback_queue();
        let mut ready = 0;
        for (f, entry) in fds.iter_mut().zip(&entries) {
            f.revents = if f.fd < 0 {
                0
            } else if let Some(entry) = entry {
                poll::poll_fd(entry, f.events)
            } else {
                events::POLLNVAL
            };
            // select's exception set asks for priority data, not HUP/ERR.
            let interested = if select {
                ((f.events & events::POLLIN != 0)
                    && (f.revents & (events::POLLIN | events::POLLHUP | events::POLLERR) != 0))
                    || ((f.events & events::POLLOUT != 0)
                        && (f.revents & (events::POLLOUT | events::POLLERR) != 0))
                    || (f.events & f.revents & events::POLLPRI != 0)
            } else {
                f.revents != 0
            };
            if interested {
                ready += 1;
            }
        }
        if ready != 0 {
            return Ok(ready);
        }
        if now() >= deadline {
            if !select {
                let ms = timeout
                    .unwrap_or(0)
                    .div_ceil(1_000_000)
                    .min(i32::MAX as u64) as i32;
                super::handlers::poll_report_timeout(fds, &entries, start, deadline, ms);
            }
            return Ok(0);
        }
        if super::check_signals_for_wait().is_some() {
            return Err(ended());
        }
        // Sleep on every descriptor's wake source until an event or the
        // actual deadline; one that has no wake to send keeps a short rescan.
        let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
        // Without memory it has not slept yet.
        let ret = step(ended, || {
            let mut waits = WaitSet::new(tid);
            for (f, entry) in fds.iter().zip(&entries) {
                if let (true, Some(entry)) = (f.fd >= 0, entry) {
                    waits.watch(entry, f.events, None)?;
                }
            }
            waits.park(deadline, || {
                fds.iter().zip(&entries).any(|(f, entry)| {
                    let Some(entry) = entry else { return false };
                    let bits = poll::poll_fd(entry, f.events);
                    if select {
                        (f.events & events::POLLIN != 0
                            && bits & (events::POLLIN | events::POLLHUP | events::POLLERR) != 0)
                            || (f.events & events::POLLOUT != 0
                                && bits & (events::POLLOUT | events::POLLERR) != 0)
                            || (f.events & bits & events::POLLPRI != 0)
                    } else {
                        bits != 0
                    }
                })
            })
        });
        ret.map_err(|error| if error == EINTR as u64 { ended() } else { error })?;
    }
}

fn descriptor_limit() -> Result<u64, u64> {
    // x86_64: the limits the calling thread shares with its row, without
    // PROCESS_MANAGER (#1650).
    #[cfg(target_arch = "x86_64")]
    if let Some(limits) = crate::per_cpu::current_thread().and_then(|thread| thread.resource_limits.as_ref()) {
        return Ok(limits.get(crate::process::limits::NOFILE).soft);
    }
    let tid = crate::syscall::memory_common::get_current_thread_id().ok_or(3u64)?;
    let guard = crate::process::manager();
    let (_, process) = guard
        .as_ref()
        .and_then(|m| m.find_process_by_thread(tid))
        .ok_or(3u64)?;
    Ok(process.limits.get(crate::process::limits::NOFILE).soft)
}

/// Room for `count` descriptors that poll or select asks about.
fn room(count: usize, select: bool) -> Result<Vec<PollFd>, u64> {
    step(|| ended(select, None), || {
        let mut fds = Vec::new();
        fds.try_reserve_exact(count).map_err(|_| ENOMEM as u64)?;
        Ok(fds)
    })
}

fn poll_wait(ptr: u64, nfds: u64, timeout: Option<u64>) -> Result<u64, u64> {
    if nfds > descriptor_limit()? {
        return Err(22);
    }
    let mut fds = room(nfds as usize, false)?;
    for _ in 0..nfds {
        super::staging::push_reserved(&mut fds, PollFd::default());
    }
    userptr::read_user_bytes(
        fds.as_mut_ptr() as *mut u8,
        ptr,
        fds.len() * core::mem::size_of::<PollFd>(),
    )?;
    let ret = wait(&mut fds, timeout, false);
    if ret == Err(ENOMEM as u64) {
        return ret;
    }
    userptr::write_user_bytes(
        ptr,
        fds.as_ptr() as *const u8,
        fds.len() * core::mem::size_of::<PollFd>(),
    )?;
    ret
}

pub(super) fn poll(ptr: u64, nfds: u64, ms: i32) -> SyscallResult {
    result(poll_wait(
        ptr,
        nfds,
        if ms < 0 {
            None
        } else {
            Some(ms as u64 * 1_000_000)
        },
    ))
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TimePair {
    sec: i64,
    fraction: i64,
}
pub(super) fn duration(ptr: u64, scale: i64) -> Result<Option<u64>, u64> {
    if ptr == 0 {
        return Ok(None);
    }
    let t: TimePair = userptr::copy_from_user(ptr as *const TimePair)?;
    if t.sec < 0 || t.fraction < 0 || t.fraction >= scale {
        return Err(22);
    }
    Ok(Some(
        (t.sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(t.fraction as u64 * (1_000_000_000 / scale as u64)),
    ))
}

/// Set the temporary mask before any readiness scan. On EINTR leave it in
/// force until delivery selects the interrupting signal, then restores it.
/// Other exits restore immediately, including validation and copy failures.
pub(super) fn with_mask(
    mask: u64,
    size: u64,
    call: impl FnOnce() -> Result<u64, u64>,
) -> Result<u64, u64> {
    if mask == 0 {
        return call();
    }
    if size != 8 {
        return Err(22);
    }
    let new: u64 = userptr::copy_from_user(mask as *const u64)?;
    let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
    let saved = {
        let mut g = crate::process::manager();
        let m = g.as_mut().ok_or(3u64)?;
        let (_, p) = m.find_process_by_thread_mut(tid).ok_or(3u64)?;
        let saved = p.signals.blocked();
        p.signals
            .set_blocked(new & !crate::signal::constants::UNCATCHABLE_SIGNALS);
        m.route_pending_signals_to(tid);
        saved
    };
    let ret = call();
    let mut g = crate::process::manager();
    let m = g.as_mut().ok_or(3u64)?;
    let (_, p) = m.find_process_by_thread_mut(tid).ok_or(3u64)?;
    if matches!(ret, Err(e) if e == EINTR as u64 || e == RESTART_CALL as u64) {
        p.signals.thread.save_wait_mask(saved);
    } else {
        p.signals.set_blocked(saved);
    }
    ret
}

pub(super) fn ppoll(ptr: u64, nfds: u64, ts: u64, mask: u64, size: u64) -> SyscallResult {
    let ret = duration(ts, 1_000_000_000)
        .and_then(|timeout| with_mask(mask, size, || poll_wait(ptr, nfds, timeout)));
    if ret == Err(RESTART_CALL as u64) {
        // Unlike poll, it is made once more as it is, with its mask.
        if let Some(thread) = crate::task::thread::current_thread_signals() {
            thread.set_again(Again::NoHandler);
        }
    }
    result(ret)
}

fn select_wait(nfds: i32, ptrs: [u64; 3], timeout: Option<u64>) -> Result<u64, u64> {
    if nfds < 0 || nfds as u64 > descriptor_limit()? {
        return Err(22);
    }
    let words = (nfds as usize).div_ceil(64);
    let mut sets = [[0u64; MAX_FDS / 64]; 3];
    for (set, ptr) in sets.iter_mut().zip(ptrs) {
        if ptr != 0 {
            userptr::read_user_bytes(set.as_mut_ptr() as *mut u8, ptr, words * 8)?;
        }
    }
    let asked = (0..words).map(|word| (sets[0][word] | sets[1][word] | sets[2][word]).count_ones() as usize).sum();
    let mut fds = room(asked, true)?;
    for fd in 0..nfds as usize {
        let bit = 1u64 << (fd % 64);
        let mut events = 0;
        for (i, event) in [events::POLLIN, events::POLLOUT, events::POLLPRI]
            .iter()
            .enumerate()
        {
            if sets[i][fd / 64] & bit != 0 {
                events |= event;
            }
        }
        if events != 0 {
            super::staging::push_reserved(&mut fds, PollFd {
                fd: fd as i32,
                events,
                revents: 0,
            });
        }
    }
    wait(&mut fds, timeout, true)?;
    let mut out = [[0u64; MAX_FDS / 64]; 3];
    let mut count = 0;
    for f in fds {
        let read = f.revents & (events::POLLIN | events::POLLHUP | events::POLLERR) != 0;
        let write = f.revents & (events::POLLOUT | events::POLLERR) != 0;
        let except = f.revents & events::POLLPRI != 0;
        for (i, (event, ready)) in [
            (events::POLLIN, read),
            (events::POLLOUT, write),
            (events::POLLPRI, except),
        ]
        .into_iter()
        .enumerate()
        {
            if f.events & event != 0 && ready {
                out[i][f.fd as usize / 64] |= 1u64 << (f.fd % 64);
                count += 1;
            }
        }
    }
    for (set, ptr) in out.iter().zip(ptrs) {
        if ptr != 0 {
            userptr::write_user_bytes(ptr, set.as_ptr() as *const u8, words * 8)?;
        }
    }
    Ok(count)
}

pub(super) fn select(nfds: i32, read: u64, write: u64, except: u64, tv: u64) -> SyscallResult {
    let start = now();
    result(duration(tv, 1_000_000).and_then(|timeout| {
        let ret = select_wait(nfds, [read, write, except], timeout);
        let sticky = || super::leaf::caller_persona() & crate::process::persona::STICKY_TIMEOUTS != 0;
        if let Some(n) = timeout.filter(|_| !sticky()) {
            let left = n.saturating_sub(now().saturating_sub(start));
            // Timeout writeback is advisory and cannot erase a completed wait.
            let _ = userptr::copy_to_user(
                tv as *mut TimePair,
                &TimePair {
                    sec: (left / 1_000_000_000) as i64,
                    fraction: (left % 1_000_000_000 / 1000) as i64,
                },
            );
        }
        ret
    }))
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PselectMask {
    ptr: u64,
    size: u64,
}
pub(super) fn pselect6(
    nfds: i32,
    read: u64,
    write: u64,
    except: u64,
    ts: u64,
    arg: u64,
) -> SyscallResult {
    result((|| {
        let timeout = duration(ts, 1_000_000_000)?;
        let mask = if arg == 0 {
            PselectMask { ptr: 0, size: 0 }
        } else {
            userptr::copy_from_user(arg as *const PselectMask)?
        };
        with_mask(mask.ptr, mask.size, || {
            select_wait(nfds, [read, write, except], timeout)
        })
    })())
}

crate::syscall::plain_data::plain_data! {
    PselectMask { ptr, size }
    TimePair { sec, fraction }
}
