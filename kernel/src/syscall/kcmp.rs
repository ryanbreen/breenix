//! kcmp(2): whether two processes share a part of the kernel's state.
use super::errno::{EBADF, EINVAL, EPERM, ESRCH};
use super::SyscallResult;
use crate::process::process::Process;
use crate::process::ProcessId;
use alloc::sync::Arc;
use core::cmp::Ordering;

const FILE: i32 = 0;
const VM: i32 = 1;
const FILES: i32 = 2;
const FS: i32 = 3;
const SIGHAND: i32 = 4;
const IO: i32 = 5;
const SYSVSEM: i32 = 6;

/// 0 for one object, else 1 or 2, by an order that all the objects of a kind have.
pub fn sys_kcmp(pids: [i32; 2], kind: i32, fds: [u64; 2]) -> SyscallResult {
    let tid = crate::task::scheduler::current_thread_id();
    let compared = crate::process::with_process_manager(|manager| {
        let (caller, _) = manager.find_process_by_thread(tid?)?;
        let mut objects = [0; 2];
        for (object, (pid, fd)) in objects.iter_mut().zip(pids.into_iter().zip(fds)) {
            let pid = ProcessId::new(pid as u64);
            let row = manager.get_process(pid)?;
            if !manager.may_access(caller, pid, crate::process::ptrace::Access::Look) {
                return Some(Err(EPERM as u64));
            }
            *object = match part(row, kind, fd) {
                Ok(object) => object,
                Err(errno) => return Some(Err(errno as u64)),
            };
        }
        Some(Ok(match objects[0].cmp(&objects[1]) {
            Ordering::Equal => 0,
            Ordering::Less => 1,
            Ordering::Greater => 2,
        }))
    });
    match compared.flatten() {
        Some(Ok(answer)) => SyscallResult::Ok(answer),
        Some(Err(errno)) => SyscallResult::Err(errno),
        None => SyscallResult::Err(ESRCH as u64),
    }
}

/// What stands for a part of the process, as nothing else of its kind does.
fn part(row: &Process, kind: i32, fd: u64) -> Result<usize, i32> {
    let group = row.thread_group_id.unwrap_or(row.id.as_u64()) as usize;
    Ok(match kind {
        FILE => row.fd_table.get(fd as i32).ok_or(EBADF)?.description_ref().as_ptr() as usize,
        VM => row.address_space.as_ref().map_or(0, |space| Arc::as_ptr(space) as usize),
        FILES => row.fd_table.identity(),
        FS => row.cwd.identity(),
        SIGHAND => row.shared_handlers.as_ref().map_or(group, |shared| Arc::as_ptr(shared) as usize),
        // Threads share both, and no other processes do here.
        IO | SYSVSEM => group,
        _ => return Err(EINVAL),
    })
}
