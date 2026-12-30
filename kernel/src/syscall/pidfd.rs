//! pidfd_open(2) and the descriptor it gives, by which pidfd_send_signal(2)
//! and waitid(2)'s P_PIDFD name a process, or with PIDFD_THREAD one thread.
//! Breenix does not reuse a PID, so the descriptor holds the row's PID itself
//! and cannot come to name another process. claim-lint:ok:
//! kernel/src/process/manager.rs allocates PIDs from the monotonic counter
//! `next_pid`, and clone3's set_tid takes none that it has passed.
//!
//! CLONE_PIDFD gives the maker of a child such a descriptor for it.
use super::errno::{EBADF, EINVAL, ENOMEM, EPERM, ESRCH};
use super::pidfd_rules::{
    open_args, open_target, published_life, readiness, Life, Row, PIDFD_NONBLOCK, PIDFD_THREAD,
};
use super::SyscallResult;
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_NONBLOCK, O_RDWR};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::namespace::{Kind, Link};
use crate::process::pid_ns::PidNs;
use crate::process::process::Process;
use crate::process::{ProcessId, ProcessManager};
use crate::signal::ThreadSignals;
use crate::sync::SpinLock;
use crate::task::thread::CpuAccount;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

pub struct PidFd {
    thread: bool,
    /// Set before the descriptor is, but for CLONE_PIDFD's, which its maker
    /// has before the child is made. It names nothing until then.
    named: spin::Once<Named>,
    /// `WAITS`' queue.
    waits: Arc<WaitQueue>,
}

struct Named {
    /// The row the descriptor names: the process's leader, or with
    /// PIDFD_THREAD the thread's own row.
    pid: ProcessId,
    /// What the row and its thread group publish as they end and are reaped
    /// (`ThreadSignals::row_ended`, `CpuAccount::exited`), read when
    /// PROCESS_MANAGER is busy.
    row: Arc<ThreadSignals>,
    group: Arc<CpuAccount>,
    /// It is the first thread of its process, whose number goes on with the process
    /// when another thread executes a program.
    first: bool,
}

/// Who polls a pidfd, whatever it names: each exit and each
/// reaping (`ProcessManager::reap_row`) wakes them to look. Made for the first
/// pidfd.
static WAITS: spin::Once<Arc<WaitQueue>> = spin::Once::new();

/// A row has ended, has been reaped, or has gone to an exec's leader, and has
/// published it. The caller may hold PROCESS_MANAGER.
pub(crate) fn ended_or_reaped() {
    if let Some(waits) = WAITS.get() {
        waits.notify_all_deferred();
    }
}

impl core::fmt::Debug for PidFd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PidFd").field("pid", &self.pid()).field("thread", &self.thread).finish()
    }
}

/// The life of row `pid` under PROCESS_MANAGER. A process has exited once
/// its end is published (`ProcessManager::publish_end`), a thread once its row has
/// ended, the first one as well (pidfd_open(2)); either is reaped once its row
/// has gone.
fn life(manager: &ProcessManager, pid: ProcessId, thread: bool) -> Life {
    match manager.get_process(pid) {
        None => Life::Reaped,
        Some(row) if thread && row.is_terminated() => Life::Exited,
        Some(row) if !thread && row.cpu.exited() => Life::Exited,
        Some(_) => Life::Running,
    }
}

impl PidFd {
    fn new(thread: bool) -> Result<Self, i32> {
        let waits = WAITS.try_call_once(|| Arc::try_new(WaitQueue::new())).map_err(|_| ENOMEM)?.clone();
        Ok(Self { thread, named: spin::Once::new(), waits })
    }

    /// From now on it names `row`. PROCESS_MANAGER held.
    pub(crate) fn name(&self, row: &Process) {
        self.named.call_once(|| Named {
            pid: row.id,
            row: row.signals.thread.clone(),
            group: row.cpu.clone(),
            first: !row.is_non_leader_thread(),
        });
    }

    /// The row it names, or 0, the kernel's, which has none.
    fn pid(&self) -> ProcessId {
        self.named.get().map_or(ProcessId::new(0), |named| named.pid)
    }

    /// pidfd_open(2) and proc_pid_fdinfo(5): the process by its number in `pids`, the
    /// reader's, 0 where it has none, or -1 once it was reaped.
    pub(crate) fn describe(&self, pids: &PidNs, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let named = self.named.get().filter(|_| self.published() != Life::Reaped);
        let Some(named) = named else { return writeln!(out, "Pid:\t-1\nNSpid:\t-1") };
        write!(out, "Pid:\t{}\nNSpid:", pids.number(named.pid))?;
        named.group.pid_ns.write_numbers(named.pid, pids, out)?;
        writeln!(out)
    }

    fn published(&self) -> Life {
        let Some(named) = self.named.get() else {
            return Life::Running;
        };
        // The number of a first thread is its process's, which another thread may
        // take over by an exec, and that thread's row with it.
        let (ended, reaped) = if self.thread && !named.first {
            (named.row.row_ended.load(Ordering::Acquire), named.row.row_reaped.load(Ordering::Acquire))
        } else {
            (named.group.first_ended(), named.group.reaped())
        };
        published_life(self.thread, named.group.exited(), ended, reaped)
    }
}

impl PidFd {
    /// The namespaces of the process this names of each kind in `kinds`, a mask of
    /// CLONE_NEW* flags, for setns(2): EPERM unless the caller may inspect it,
    /// and ESRCH once it has ended.
    pub(crate) fn namespaces(&self, kinds: u32) -> Result<super::namespace::Joined, u64> {
        crate::process::with_process_manager(|manager| {
            let pid = self.pid();
            let row = manager.get_process(pid).ok_or(ESRCH as u64)?;
            if !crate::process::privilege::may_look(manager, pid) {
                return Err(EPERM as u64);
            }
            match life(manager, pid, self.thread) {
                Life::Running => {
                    let mut joined = super::namespace::Joined::default();
                    for kind in Kind::ALL.into_iter().filter(|kind| kinds & kind.flag() != 0) {
                        joined[kind.slot()] = Some(row.namespace(Link::of(kind)).map_err(|_| ESRCH as u64)?);
                    }
                    Ok(joined)
                }
                Life::Exited | Life::Reaped => Err(ESRCH as u64),
            }
        })
        .ok_or(ESRCH as u64)?
    }
}

impl IpcFile for PidFd {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    /// An anonymous inode with owner permissions only (0700 observed on
    /// Linux); read(2) and write(2) keep the trait's EINVAL, and lseek(2)
    /// its ESPIPE.
    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_mode = 0o700;
        st.st_nlink = 1;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:[pidfd]"
    }

    fn answers_empty_read(&self) -> bool {
        true
    }

    /// Poll may ask while its thread is marked blocked, so this does not wait
    /// for PROCESS_MANAGER. With the lock busy it answers from what the
    /// target published as it ended (`ProcessManager::publish_end`, `Process::terminate`,
    /// `claim_reap`), so even a poll that does not wait sees an exit.
    fn poll_events(&self) -> i16 {
        let exact = self.named.get().and_then(|named| {
            crate::process::try_manager()
                .and_then(|guard| guard.as_ref().map(|manager| life(manager, named.pid, self.thread)))
        });
        readiness(exact, self.published())
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.waits.clone())
    }

    /// Exit and the reaping after it each add an event. The one of a first
    /// thread's end goes away when another thread executes a program, and comes
    /// again.
    fn changes(&self) -> Option<(u64, u64)> {
        let turns = self.named.get().filter(|_| self.thread).map_or(0, |named| named.group.first_turns() / 2);
        Some((u64::from(turns) << 16 | self.poll_events() as u64, 0))
    }
}

/// pidfd_open(pid, flags): a close-on-exec descriptor for process `pid`, or
/// with PIDFD_THREAD for thread `pid`, open for reading and writing,
/// nonblocking with PIDFD_NONBLOCK.
pub fn sys_pidfd_open(pid: u64, flags: u64) -> SyscallResult {
    match pidfd_open(pid as i32, flags as u32) {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

fn pidfd_open(pid: i32, flags: u32) -> Result<i32, i32> {
    open_args(pid, flags)?;
    let thread = flags & PIDFD_THREAD != 0;
    let named = crate::task::thread::current_pid_ns().process(pid as u64);
    let file = PidFd::new(thread)?;
    crate::process::with_process_manager(|manager| {
        let Some(row) = manager.get_process(named) else {
            return open_target(pid as u64, Row::Gone, thread).and(Err(ESRCH));
        };
        let group = row.thread_group_id.unwrap_or(named.as_u64());
        open_target(named.as_u64(), Row::Present { group }, thread)?;
        file.name(row);
        Ok(())
    })
    .ok_or(ESRCH)??;
    install(Arc::try_new(file).map_err(|_| ENOMEM)?, O_RDWR | O_CLOEXEC | flags & PIDFD_NONBLOCK)
}

/// pidfd_getfd(2): a close-on-exec copy of descriptor `fd` of the process that `pidfd`
/// names, for a caller that may look into it.
pub fn sys_pidfd_getfd(pidfd: i32, fd: i32, flags: u32) -> SyscallResult {
    if flags != 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let copy = target(pidfd).and_then(|target| {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
        crate::process::with_process_manager(|manager| {
            let (caller, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
            // The number first: a copy that is made is given to somebody.
            let number = process.fd_table.try_reserve_slot()?;
            let copy = copy_of(manager, caller, &target, fd);
            let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
            match copy {
                Ok(entry) => process.fd_table.install_reserved(number, entry),
                Err(errno) => {
                    process.fd_table.release_reserved(number);
                    Err(errno)
                }
            }
        })
        .ok_or(ESRCH as u64)?
        .map_err(|errno| errno as u64)
    });
    match copy {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn copy_of(manager: &ProcessManager, caller: ProcessId, target: &Target, fd: i32) -> Result<FileDescriptor, i32> {
    let row = manager.get_process(target.pid).ok_or(ESRCH)?;
    if life(manager, target.pid, target.thread) != Life::Running {
        return Err(ESRCH);
    }
    if !manager.may_access(caller, target.pid, crate::process::ptrace::Access::Look) {
        return Err(EPERM);
    }
    let entry = row.fd_table.get(fd).ok_or(EBADF);
    let mut copy = FileDescriptor::try_counted_copies(core::iter::once(entry))?.pop().ok_or(EBADF)?;
    copy.flags = crate::ipc::fd::flags::FD_CLOEXEC;
    Ok(copy)
}

/// The object behind descriptor `fd` of the calling process: EINVAL for a file
/// that is none.
pub(super) fn object(fd: i32) -> Result<Arc<dyn IpcFile>, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let guard = crate::process::manager();
    let (_, process) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(ESRCH as u64)?;
    match &process.fd_table.get_io(fd).ok_or(super::errno::EBADF as u64)?.kind {
        FdKind::Ipc(object) => Ok(object.clone()),
        _ => Err(super::errno::EINVAL as u64),
    }
}

/// A new descriptor of the calling process for `file`, opened with `flags`.
pub(super) fn install(file: Arc<dyn IpcFile>, flags: u32) -> Result<i32, i32> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let entry = FileDescriptor::try_opened(FdKind::Ipc(file), flags).map_err(|_| ENOMEM)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
        process.fd_table.alloc_with_entry(entry)
    })
    .ok_or(ESRCH)?
}

/// CLONE_PIDFD: a descriptor of the calling process for the child it is about to
/// make, a thread if `thread`, its number stored at `at`. What can be refused is
/// done before the child is made: the descriptor is, and its number is held. The
/// child's maker names the child in it (`PidFd::name`), and gives the caller the
/// descriptor once the child has its copies of the caller's table and memory,
/// neither of which shows it (`Placed::give`), or the number back
/// (`Placed::undo`).
#[derive(Clone)]
pub(crate) struct Placed {
    pub file: Arc<PidFd>,
    /// For the one that installs it.
    entry: Arc<SpinLock<Option<FileDescriptor>>>,
    fd: i32,
    at: u64,
}

impl Placed {
    pub(crate) fn new(at: u64, thread: bool) -> Result<Self, u64> {
        let file = Arc::try_new(PidFd::new(thread).map_err(|e| e as u64)?).map_err(|_| ENOMEM as u64)?;
        let entry = FileDescriptor::try_opened(FdKind::Ipc(file.clone()), O_RDWR | O_CLOEXEC)?;
        let entry = Arc::try_new(SpinLock::new(Some(entry))).map_err(|_| ENOMEM as u64)?;
        let fd = Self::table(|table| table.try_reserve_slot()).ok_or(ESRCH as u64)?.map_err(|e| e as u64)?;
        let placed = Self { file, entry, fd, at };
        let writable = crate::memory::address_space::current()
            .is_some_and(|space| crate::memory::foreign::may_write(&space, at, core::mem::size_of::<i32>()));
        if !writable {
            placed.undo();
            return Err(super::errno::EFAULT as u64);
        }
        Ok(placed)
    }

    /// The child is made and has not run: install the descriptor, and store its
    /// number. A thread that an exec's kill has marked gets neither, and ends.
    pub(crate) fn give(&self) {
        let entry = self.entry.lock().take();
        let given = entry.and_then(|entry| Self::table(|table| table.install_reserved(self.fd, entry)));
        if let Some(Ok(fd)) = given {
            let _ = super::userptr::copy_to_user(self.at as *mut i32, &fd);
        }
    }

    /// No child was made.
    pub(crate) fn undo(&self) {
        Self::table(|table| table.release_reserved(self.fd));
    }

    /// The calling process's table, under PROCESS_MANAGER.
    fn table<T>(change: impl FnOnce(&mut crate::ipc::fd::FdTable) -> T) -> Option<T> {
        let tid = crate::task::scheduler::current_thread_id()?;
        crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(tid)?;
            Some(change(&mut process.fd_table))
        })
        .flatten()
    }
}

/// What a pidfd names, as the calling process's descriptor gives it.
pub(crate) struct Target {
    /// The row: a process's leader, or a thread's own row.
    pub pid: ProcessId,
    /// Opened with PIDFD_THREAD.
    pub thread: bool,
    /// Opened with PIDFD_NONBLOCK, or set nonblocking since.
    pub nonblocking: bool,
}

/// What the calling process's descriptor `fd` names: EBADF if `fd` is not
/// an open pidfd.
pub(crate) fn target(fd: i32) -> Result<Target, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
        let entry = process.fd_table.get(fd).ok_or(EBADF as u64)?;
        let FdKind::Ipc(file) = &entry.kind else {
            return Err(EBADF as u64);
        };
        let pidfd = file.as_any().downcast_ref::<PidFd>().ok_or(EBADF as u64)?;
        Ok(Target { pid: pidfd.pid(), thread: pidfd.thread, nonblocking: entry.status_flags() & O_NONBLOCK != 0 })
    })
    .ok_or(ESRCH as u64)?
}
