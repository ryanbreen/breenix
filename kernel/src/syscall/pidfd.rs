//! pidfd_open(2) and the descriptor it gives, by which pidfd_send_signal(2)
//! and waitid(2)'s P_PIDFD name a process. Breenix does not reuse a PID, so
//! the descriptor holds the PID itself and cannot come to name another
//! process. claim-lint:ok: kernel/src/process/manager.rs allocates PIDs from
//! the monotonic counter `next_pid`.
use super::errno::{EBADF, ENOMEM, ESRCH};
use super::pidfd_rules::{open_args, open_target, poll_bits, Life, Row, PIDFD_NONBLOCK};
use super::SyscallResult;
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_NONBLOCK, O_RDWR};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::{ProcessId, ProcessManager};
use alloc::sync::Arc;

#[derive(Debug)]
pub struct PidFd {
    pid: ProcessId,
}

/// The life of process `pid`: exited once its group has no live thread
/// left, reaped once its row has gone.
fn life(manager: &ProcessManager, pid: ProcessId) -> Life {
    match manager.get_process(pid) {
        None => Life::Reaped,
        Some(row) if row.is_terminated() && !manager.group_has_other_live_rows(pid) => Life::Exited,
        Some(_) => Life::Running,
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
    /// for PROCESS_MANAGER: a busy lock reports 0 this time, and the
    /// one-millisecond rescan (`poll_queue` gives no queue) asks again.
    fn poll_events(&self) -> i16 {
        let Some(guard) = crate::process::try_manager() else {
            return 0;
        };
        guard.as_ref().map_or(0, |manager| poll_bits(life(manager, self.pid)))
    }
}

/// pidfd_open(pid, flags): a close-on-exec descriptor for process `pid`,
/// open for reading and writing, nonblocking with PIDFD_NONBLOCK.
pub fn sys_pidfd_open(pid: u64, flags: u64) -> SyscallResult {
    match pidfd_open(pid as i32, flags as u32) {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

fn pidfd_open(pid: i32, flags: u32) -> Result<i32, i32> {
    open_args(pid, flags)?;
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let pid = ProcessId::new(pid as u64);
    let file = Arc::try_new(PidFd { pid }).map_err(|_| ENOMEM)?;
    let open_flags = O_RDWR | O_CLOEXEC | (flags & PIDFD_NONBLOCK);
    let entry = FileDescriptor::try_opened(FdKind::Ipc(file), open_flags).map_err(|_| ENOMEM)?;
    crate::process::with_process_manager(|manager| {
        let row = match manager.get_process(pid) {
            None => Row::Gone,
            Some(row) => Row::Present { group: row.thread_group_id.unwrap_or(pid.as_u64()) },
        };
        open_target(pid.as_u64(), row)?;
        let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
        process.fd_table.alloc_with_entry(entry)
    })
    .ok_or(ESRCH)?
}

/// The process the calling process's descriptor `fd` names, and whether
/// that descriptor is nonblocking: EBADF if `fd` is not an open pidfd.
pub(crate) fn target(fd: i32) -> Result<(ProcessId, bool), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
        let entry = process.fd_table.get(fd).ok_or(EBADF as u64)?;
        let FdKind::Ipc(file) = &entry.kind else {
            return Err(EBADF as u64);
        };
        let pidfd = file.as_any().downcast_ref::<PidFd>().ok_or(EBADF as u64)?;
        Ok((pidfd.pid, entry.status_flags() & O_NONBLOCK != 0))
    })
    .ok_or(ESRCH as u64)?
}
