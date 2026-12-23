//! Shared process-control extensions in the C library's reserved BR namespace,
//! prctl(2)'s requests about capabilities and no_new_privs
//! (`syscall::capability`) and about seccomp filters (`syscall::seccomp`), and
//! its PR_SCHED_CORE, which Breenix does not support.

use super::errno::{EINVAL, ENOSYS, ESRCH};
use super::{userptr::copy_to_user, SyscallResult};

const PR_SET_CHILD_SUBREAPER: u64 = 0x42520007;
const PR_GET_CHILD_SUBREAPER: u64 = 0x42520008;

/// PR_SCHED_CORE (rust-lang libc crate, 62): core scheduling, which keeps
/// tasks that do not trust each other off the SMT siblings of one core.
/// Breenix's scheduler does not know which CPUs are siblings, so a cookie it
/// stored would claim an isolation it does not give. Each PR_SCHED_CORE
/// request is refused with EINVAL, prctl(2)'s error for an operation "not
/// supported on this system". This is a stub.
pub const PR_SCHED_CORE: u64 = 62;

/// Breenix's login-session tag (`docs/users/login.md`): set the caller's
/// tag (root only), read it into an `u64` at `arg`, or send signal `arg2` to
/// each process holding tag `arg` (root only). Numbers in the BR namespace.
pub const PR_SET_LOGIN_TAG: u64 = 0x4252_000b;
pub const PR_GET_LOGIN_TAG: u64 = 0x4252_000c;
pub const PR_KILL_LOGIN_TAG: u64 = 0x4252_000d;

pub fn sys_prctl(option: u64, arg: u64, arg2: u64, arg3: u64, arg4: u64) -> SyscallResult {
    #[cfg(target_arch = "x86_64")]
    if option == crate::task::cpu_progress::PR_CPU_PROGRESS {
        return crate::task::cpu_progress::sys_cpu_progress(arg);
    }
    if option == crate::memory::heap::PR_HEAP_CASE {
        return crate::memory::heap::sys_heap_case(arg);
    }
    // prctl(2) passes the option as an int: only its low 32 bits.
    if let Some(answer) = super::capability::prctl(option as u32, [arg, arg2, arg3, arg4]) {
        return answer;
    }
    if let Some(answer) = super::seccomp::prctl(option as u32, arg, arg2) {
        return answer;
    }
    match option {
        o if o as u32 as u64 == PR_SCHED_CORE => return SyscallResult::Err(EINVAL as u64),
        PR_SET_LOGIN_TAG => return result(crate::process::login_tag::set(arg)),
        PR_GET_LOGIN_TAG => return result(crate::process::login_tag::get(arg)),
        PR_KILL_LOGIN_TAG => return crate::process::login_tag::kill(arg, arg2),
        _ => (),
    }
    if option != PR_SET_CHILD_SUBREAPER && option != PR_GET_CHILD_SUBREAPER {
        return SyscallResult::Err(ENOSYS as u64);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(ESRCH as u64);
    };
    // Drop PM before copying to userspace: a copy may fault and resolve CoW.
    let state = {
        let guard = crate::process::manager();
        guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid))
            .map(|(_, row)| row.reaper.share_thread())
    };
    let Some(state) = state else { return SyscallResult::Err(ESRCH as u64) };
    if option == PR_SET_CHILD_SUBREAPER {
        state.set_subreaper(arg != 0);
        SyscallResult::Ok(0)
    } else {
        let value = i32::from(state.is_subreaper());
        match copy_to_user(arg as *mut i32, &value) {
            Ok(()) => SyscallResult::Ok(0),
            Err(errno) => SyscallResult::Err(errno),
        }
    }
}

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}
