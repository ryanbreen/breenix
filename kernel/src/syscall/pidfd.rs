//! pidfd_open(2) and the descriptor it gives, by which pidfd_send_signal(2)
//! and waitid(2)'s P_PIDFD name a process, or with PIDFD_THREAD one thread.
//! Breenix does not reuse a PID, so the descriptor holds the row's PID itself
//! and cannot come to name another process. claim-lint:ok:
//! kernel/src/process/manager.rs allocates PIDs from the monotonic counter
//! `next_pid`.
use super::errno::{EBADF, ENOMEM, EPERM, ESRCH};
use super::pidfd_rules::{
    open_args, open_target, published_life, readiness, Life, Row, PIDFD_NONBLOCK, PIDFD_THREAD,
};
use super::SyscallResult;
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_NONBLOCK, O_RDWR};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::namespaces::Namespaces;
use crate::process::{ProcessId, ProcessManager};
use crate::signal::ThreadSignals;
use crate::task::thread::CpuAccount;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

pub struct PidFd {
    /// The row the descriptor names: the process's leader, or with
    /// PIDFD_THREAD the thread's own row.
    pid: ProcessId,
    thread: bool,
    /// What the row and its thread group publish as they end and are reaped
    /// (`ThreadSignals::row_ended`, `CpuAccount::exited`), read when
    /// PROCESS_MANAGER is busy.
    row: Arc<ThreadSignals>,
    group: Arc<CpuAccount>,
    /// `WAITS`' queue.
    waits: Arc<WaitQueue>,
}

/// Who polls a pidfd, whatever it names: each exit (`publish_exit`) and each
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
        f.debug_struct("PidFd").field("pid", &self.pid).field("thread", &self.thread).finish()
    }
}

/// The life of row `pid` under PROCESS_MANAGER. A process has exited once
/// its group has no live thread left, a thread once its row has ended; either
/// is reaped once its row has gone.
fn life(manager: &ProcessManager, pid: ProcessId, thread: bool) -> Life {
    match manager.get_process(pid) {
        None => Life::Reaped,
        Some(row) if thread && row.is_terminated() => Life::Exited,
        Some(row) if !thread && row.is_terminated() && !manager.group_has_other_live_rows(pid) => Life::Exited,
        Some(_) => Life::Running,
    }
}

impl PidFd {
    fn published(&self) -> Life {
        let reaped = if self.thread {
            self.row.row_reaped.load(Ordering::Acquire)
        } else {
            self.group.reaped()
        };
        published_life(self.thread, self.group.exited(), self.row.row_ended.load(Ordering::Acquire), reaped)
    }
}

impl PidFd {
    /// The namespaces of the process this names, for setns(2): EPERM unless
    /// the caller may inspect it, and ESRCH once it has ended.
    pub(crate) fn namespaces(&self) -> Result<Namespaces, u64> {
        let own = crate::fs::procfs::current_pid();
        let identity = crate::process::privilege::current_identity()?;
        crate::process::with_process_manager(|manager| {
            let row = manager.get_process(self.pid).ok_or(ESRCH as u64)?;
            let group = row.thread_group_id.unwrap_or(self.pid.as_u64());
            if own != Some(group) && !crate::process::privilege::may_inspect(&identity, &row.cred) {
                return Err(EPERM as u64);
            }
            match life(manager, self.pid, self.thread) {
                Life::Running => Ok(row.namespaces.clone()),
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

    /// Poll may ask while its thread is marked blocked, so this does not wait
    /// for PROCESS_MANAGER. With the lock busy it answers from what the
    /// target published as it ended (`publish_exit`, `Process::terminate`,
    /// `claim_reap`), so even a poll that does not wait sees an exit.
    fn poll_events(&self) -> i16 {
        let exact = crate::process::try_manager()
            .and_then(|guard| guard.as_ref().map(|manager| life(manager, self.pid, self.thread)));
        readiness(exact, self.published())
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.waits.clone())
    }

    /// Exit and the reaping after it each add an event, and none goes away.
    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.poll_events() as u64, 0))
    }
}

/// Row `pid` has ended, under PROCESS_MANAGER: when it was the last live
/// row of its thread group, the process has exited, which its pidfds read
/// without the lock (`CpuAccount::exited`).
pub(crate) fn publish_exit(manager: &ProcessManager, pid: ProcessId) {
    if let Some(row) = manager.get_process(pid) {
        if row.is_terminated() && !manager.group_has_other_live_rows(pid) {
            row.cpu.mark_exited();
        }
    }
    ended_or_reaped();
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
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let open_flags = O_RDWR | O_CLOEXEC | (flags & PIDFD_NONBLOCK);
    let named = ProcessId::new(pid as u64);
    let waits = WAITS.try_call_once(|| Arc::try_new(WaitQueue::new())).map_err(|_| ENOMEM)?.clone();
    let file = crate::process::with_process_manager(|manager| {
        // A thread is named by its thread ID, or a leader by its PID.
        let by_thread = thread
            .then(|| manager.find_process_by_thread(pid as u64))
            .flatten()
            .filter(|(_, row)| !row.is_tombstone());
        let Some((row_pid, row)) = by_thread.or_else(|| manager.get_process(named).map(|row| (named, row))) else {
            return open_target(pid as u64, Row::Gone, thread).and(Err(ESRCH));
        };
        let group = row.thread_group_id.unwrap_or(row_pid.as_u64());
        open_target(row_pid.as_u64(), Row::Present { group }, thread)?;
        Ok(PidFd { pid: row_pid, thread, row: row.signals.thread.clone(), group: row.cpu.clone(), waits })
    })
    .ok_or(ESRCH)??;
    let file = Arc::try_new(file).map_err(|_| ENOMEM)?;
    let entry = FileDescriptor::try_opened(FdKind::Ipc(file), open_flags).map_err(|_| ENOMEM)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
        process.fd_table.alloc_with_entry(entry)
    })
    .ok_or(ESRCH)?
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
        Ok(Target { pid: pidfd.pid, thread: pidfd.thread, nonblocking: entry.status_flags() & O_NONBLOCK != 0 })
    })
    .ok_or(ESRCH as u64)?
}
