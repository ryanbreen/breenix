//! signalfd(2): the signals of a set, read from a descriptor.
//!
//! The descriptor keeps only its set. A look goes to the signals that wait for the
//! thread that looks and for its process, so each process sees its own through one
//! that fork(2) gave it. A thread that waits says which signals it waits for as
//! sigtimedwait(2) does (`ThreadSignals::wait_set`), and is woken as from there.
use super::errno::{EAGAIN, EINTR, EINVAL, ENOMEM, ESRCH};
use super::multiplex::WaitSet;
use super::signalfd_rules::{check, mask, record, RECORD, SFD_CLOEXEC, SFD_NONBLOCK};
use super::SyscallResult;
use crate::ipc::fd::status_flags::O_RDWR;
use crate::ipc::object::{Deliver, IpcFile};
use crate::process::ProcessManager;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

/// The set of a descriptor, which a wait can keep without the file.
pub struct Listening {
    set: AtomicU64,
    /// How often the set was made another, each of which is news to edge-triggered
    /// epoll: a signal that the new set brings in may be older than one reported.
    sets: AtomicU64,
    /// Those who wait for a signal of the set: another set wakes them to look.
    waits: WaitQueue,
}

impl Listening {
    pub(crate) fn waits(&self) -> &WaitQueue {
        &self.waits
    }

    pub(crate) fn set(&self) -> u64 {
        self.set.load(Ordering::SeqCst)
    }

    fn change(&self, set: u64) {
        self.set.store(set, Ordering::SeqCst);
        // After the set, which a look that sees the count is to see too.
        self.sets.fetch_add(1, Ordering::SeqCst);
        self.waits.notify_all();
    }
}

pub struct SignalFd {
    listening: Arc<Listening>,
    /// The latest place in the order of signals (`SignalState::newest`) that a
    /// look has seen, for edge-triggered epoll.
    newest: AtomicU64,
}

impl core::fmt::Debug for SignalFd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SignalFd")
    }
}

/// The signals of `set` that the calling thread could take, and the place of the
/// latest of them in the order of signals.
pub(super) fn waiting(set: u64) -> (u64, u64) {
    let look = |manager: &mut ProcessManager, tid| {
        let (own, process) = manager.find_process_by_thread(tid)?;
        let group = process.thread_group_id.unwrap_or(own.as_u64());
        let (mut signals, mut newest) = (0, 0);
        for row in manager.group_rows_mut(group) {
            row.signals.collect_timer_signals(&row.itimers);
            let mine = row.id == own;
            let found = set & if mine { row.signals.pending() } else { row.signals.process_pending };
            if found != 0 {
                signals |= found;
                newest = newest.max(row.signals.newest(found, !mine));
            }
        }
        Some((signals, newest))
    };
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return (0, 0) };
    crate::process::with_process_manager(|manager| look(manager, tid)).flatten().unwrap_or((0, 0))
}

/// Wake the process's other threads that wait for a signal of `set`, when one came
/// after place `before`. A signal wakes one thread that accepts it, which is enough
/// for sigtimedwait(2). Here each of them is to see it, so the one that it woke
/// passes it on as its wait ends.
pub(super) fn pass_on(set: u64, before: u64) {
    let (signals, newest) = waiting(set);
    let Some(tid) = crate::task::scheduler::current_thread_id().filter(|_| newest > before) else { return };
    let mut last = 0;
    let next = |manager: &mut ProcessManager, last: u64| {
        let (own, process) = manager.find_process_by_thread(tid)?;
        manager.group_rows(process.thread_group_id.unwrap_or(own.as_u64()))
            .filter(|row| row.id != own && row.id.as_u64() > last)
            .filter(|row| row.signals.thread.wait_set.load(Ordering::Acquire) & signals != 0)
            .filter_map(|row| Some((row.id.as_u64(), row.main_thread.as_ref()?.id)))
            .min()
    };
    while let Some((row, thread)) = crate::process::with_process_manager(|manager| next(manager, last)).flatten() {
        crate::task::scheduler::wake_for_signal(thread, true);
        last = row;
    }
}

/// Take the first signal of `set` that waits for the calling thread or else for its
/// process, with its siginfo_t.
fn take(set: u64) -> Result<Option<(u32, [u64; 16])>, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(tid)?;
        // One sent to the process may wait on another of its threads that blocks
        // it. The set brings it here.
        let thread = process.signals.thread.clone();
        let before = thread.wait_set.swap(set, Ordering::SeqCst);
        manager.route_pending_signals_to(tid);
        thread.wait_set.store(before, Ordering::SeqCst);
        let (_, process) = manager.find_process_by_thread_mut(tid)?;
        process.signals.collect_timer_signals(&process.itimers);
        Some(process.signals.take_first(set).map(|(signal, info)| (signal, info.to_linux(signal).0)))
    })
    .flatten()
    .ok_or(ESRCH as u64)
}

/// The process whose signals a look of the calling thread sees.
pub(super) fn reader() -> Option<u64> {
    let tid = crate::task::scheduler::current_thread_id()?;
    let guard = crate::process::manager();
    let (pid, process) = guard.as_ref()?.find_process_by_thread(tid)?;
    Some(process.thread_group_id.unwrap_or(pid.as_u64()))
}

impl SignalFd {
    pub(crate) fn listening(&self) -> &Arc<Listening> {
        &self.listening
    }

    /// Sleep until a signal of the set may wait, or the set is another.
    fn sleep(&self) -> Result<(), u64> {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
        let mut waits = WaitSet::new(tid);
        waits.listen(&self.listening)?;
        waits.park(u64::MAX, || waiting(self.listening.set()).0 != 0).map_err(|errno| {
            // The call is made again after a handler with SA_RESTART.
            if errno == EINTR as u64 { super::check_signals_for_restartable_wait().map_or(errno, |errno| errno as u64) } else { errno }
        })
    }
}

impl IpcFile for SignalFd {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_mode = 0o600;
        st.st_nlink = 1;
        st.st_blksize = 4096;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:[signalfd]"
    }

    /// proc_pid_fdinfo(5).
    fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        writeln!(out, "sigmask:\t{:016x}", self.listening.set())
    }

    /// Nothing to seek, and no error, as on Linux.
    fn seek(&self, _offset: i64, _whence: i32) -> Result<u64, u64> {
        Ok(0)
    }

    fn poll_events(&self) -> i16 {
        i16::from(waiting(self.listening.set()).0 != 0) * crate::ipc::poll::events::POLLIN
    }

    fn changes(&self) -> Option<(u64, u64)> {
        // Both only grow, and so does their sum.
        let sets = self.listening.sets.load(Ordering::SeqCst);
        let (_, newest) = waiting(self.listening.set());
        Some((self.newest.fetch_max(newest, Ordering::Relaxed).max(newest).wrapping_add(sets), 0))
    }

    fn has_records(&self) -> bool {
        true
    }

    /// "The buffer must be at least sizeof(struct signalfd_siginfo) bytes. ... the
    /// read(2) returns information for as many signals as are pending and will fit
    /// in the supplied buffer."
    fn read_records(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        let room = count / RECORD;
        if room == 0 {
            return Err(EINVAL as u64);
        }
        let mut done = 0;
        while done < room {
            let step = match take(self.listening.set())? {
                Some((signal, info)) => deliver(&record(signal, &info)).map(|()| done += 1),
                None if done != 0 => break,
                None if nonblocking => Err(EAGAIN as u64),
                None => self.sleep(),
            };
            match step {
                Err(_) if done != 0 => break,
                other => other?,
            }
        }
        Ok((done * RECORD) as u64)
    }
}

/// signalfd4(2): a new descriptor when `fd` is -1, else another set for `fd`.
pub fn sys_signalfd4(fd: i32, set: u64, size: u64, flags: u32) -> SyscallResult {
    let call = || {
        check(flags, size).map_err(|errno| errno as u64)?;
        let set = mask(super::userptr::copy_from_user(set as *const u64)?);
        if fd != -1 {
            let object = super::pidfd::object(fd)?;
            let file = object.as_any().downcast_ref::<SignalFd>().ok_or(EINVAL as u64)?;
            file.listening.change(set);
            return Ok(fd as u64);
        }
        let listening = Listening { set: AtomicU64::new(set), sets: AtomicU64::new(0), waits: WaitQueue::new() };
        let listening = Arc::try_new(listening).map_err(|_| ENOMEM as u64)?;
        let file = Arc::try_new(SignalFd { listening, newest: AtomicU64::new(0) }).map_err(|_| ENOMEM as u64)?;
        super::pidfd::install(file, O_RDWR | flags & (SFD_CLOEXEC | SFD_NONBLOCK))
            .map(|fd| fd as u64)
            .map_err(|errno| errno as u64)
    };
    match call() {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}
