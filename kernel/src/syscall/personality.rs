//! personality(2): set or query the calling process's execution domain
//! (`process::persona` has the rules and their sources).

use super::errno::ESRCH;
use super::SyscallResult;
use crate::process::persona::{self, Request};

/// Whether this architecture has a 32-bit execution domain Breenix takes.
const DOMAIN32: bool = cfg!(target_arch = "x86_64");

/// personality(persona): the previous persona, after setting `persona` on
/// each row of the caller's thread group unless it is the 0xffffffff
/// query; EINVAL for PER_LINUX32 where 32-bit programs cannot run.
pub fn sys_personality(requested: u64) -> SyscallResult {
    let request = match persona::request(requested, DOMAIN32) {
        Ok(request) => request,
        Err(errno) => return SyscallResult::Err(errno as u64),
    };
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let mut guard = crate::process::manager();
    let Some(manager) = guard.as_mut() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let Some((pid, row)) = manager.find_process_by_thread(tid) else {
        return SyscallResult::Err(ESRCH as u64);
    };
    let previous = row.persona;
    let space = row.address_space.clone();
    let group = row.thread_group_id.unwrap_or(pid.as_u64());
    if let Request::Set(value) = request {
        for (id, process) in manager.iter_processes_mut() {
            if process.thread_group_id.unwrap_or(id.as_u64()) == group {
                process.persona = value;
            }
        }
        drop(guard);
        if let Some(space) = space {
            space.change_current().mapping.read_implies_exec = value & persona::READ_IMPLIES_EXEC != 0;
        }
    }
    SyscallResult::Ok(u64::from(previous))
}
