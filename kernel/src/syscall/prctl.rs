//! Shared process-control extensions in the C library's reserved BR namespace,
//! prctl(2)'s signal for the end of a parent, its "dumpable" setting, its names of threads, its requests about capabilities and no_new_privs
//! (`syscall::capability`) and about seccomp filters (`syscall::seccomp`), and
//! its PR_SCHED_CORE, which Breenix does not support.

use super::errno::{EINVAL, ESRCH};
use super::{userptr::{copy_from_user, copy_to_user}, SyscallResult};
use crate::process::comm::{Comm, SIZE};

/// PR_SET_PDEATHSIG(2const) and PR_GET_PDEATHSIG(2const): the signal that the caller
/// gets when its parent ends (rust-lang libc crate, 1 and 2).
const PR_SET_PDEATHSIG: u32 = 1;
const PR_GET_PDEATHSIG: u32 = 2;

/// PR_GET_DUMPABLE(2const) and PR_SET_DUMPABLE(2const): whether other
/// processes of the same user may look into this one (rust-lang libc crate, 3
/// and 4).
const PR_GET_DUMPABLE: u32 = 3;
const PR_SET_DUMPABLE: u32 = 4;

/// PR_SET_NAME(2const) and PR_GET_NAME(2const): the name of the calling thread
/// (rust-lang libc crate, 15 and 16).
const PR_SET_NAME: u32 = 15;
const PR_GET_NAME: u32 = 16;

/// PR_SET_CHILD_SUBREAPER(2const) and PR_GET_CHILD_SUBREAPER(2const) (rust-lang
/// libc crate, 36 and 37).
const PR_SET_CHILD_SUBREAPER: u64 = 36;
const PR_GET_CHILD_SUBREAPER: u64 = 37;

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
    // prctl(2) passes the option as an int: only its low 32 bits.
    let option = u64::from(option as u32);
    #[cfg(target_arch = "x86_64")]
    if option == crate::task::cpu_progress::PR_CPU_PROGRESS {
        return crate::task::cpu_progress::sys_cpu_progress(arg);
    }
    if option == crate::memory::heap::PR_HEAP_CASE {
        return crate::memory::heap::sys_heap_case(arg);
    }
    if let Some(answer) = super::capability::prctl(option as u32, [arg, arg2, arg3, arg4]) {
        return answer;
    }
    if let Some(answer) = super::seccomp::prctl(option as u32, arg, arg2) {
        return answer;
    }
    match option as u32 {
        PR_SET_PDEATHSIG => return result(set_death_signal(arg)),
        PR_GET_PDEATHSIG => return result(death_signal(arg)),
        PR_GET_DUMPABLE => return result(dumpable()),
        PR_SET_DUMPABLE => return result(set_dumpable(arg)),
        PR_SET_NAME => return result(set_name(arg)),
        PR_GET_NAME => return result(name(arg)),
        _ => (),
    }
    match option {
        PR_SCHED_CORE => return SyscallResult::Err(EINVAL as u64),
        PR_SET_LOGIN_TAG => return result(crate::process::login_tag::set(arg)),
        PR_GET_LOGIN_TAG => return result(crate::process::login_tag::get(arg)),
        PR_KILL_LOGIN_TAG => return crate::process::login_tag::kill(arg, arg2),
        _ => (),
    }
    if option != PR_SET_CHILD_SUBREAPER && option != PR_GET_CHILD_SUBREAPER {
        // prctl(2)'s errno for an operation that is not recognized.
        return SyscallResult::Err(EINVAL as u64);
    }
    let state = match caller_state() {
        Ok(state) => state,
        Err(errno) => return SyscallResult::Err(errno),
    };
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

/// The caller's `ReaperState`. PM is dropped before a caller copies to userspace: a
/// copy may fault and resolve CoW.
fn caller_state() -> Result<crate::process::process::ReaperState, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let guard = crate::process::manager();
    guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid))
        .map(|(_, row)| row.reaper.share_thread())
        .ok_or(ESRCH as u64)
}

fn set_death_signal(signal: u64) -> Result<u64, u64> {
    if signal > u64::from(crate::signal::constants::NSIG) {
        return Err(EINVAL as u64);
    }
    caller_state()?.set_death_signal(signal as u32);
    Ok(0)
}

fn death_signal(at: u64) -> Result<u64, u64> {
    let signal = caller_state()?.death_signal();
    copy_to_user(at as *mut i32, &(signal as i32)).map(|()| 0)
}

/// The string at `at`, read to its NUL or for 15 bytes: what follows need not
/// be readable.
fn set_name(at: u64) -> Result<u64, u64> {
    let mut name = [0u8; SIZE - 1];
    for (offset, byte) in (0u64..).zip(&mut name) {
        *byte = copy_from_user(at.wrapping_add(offset) as *const u8)?;
        if *byte == 0 {
            break;
        }
    }
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let (_, row) = guard.as_mut().and_then(|manager| manager.find_process_by_thread_mut(tid)).ok_or(ESRCH as u64)?;
    row.comm = Comm::new(&name);
    Ok(0)
}

/// All 16 bytes, the unused ones 0.
fn name(at: u64) -> Result<u64, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let comm = {
        let guard = crate::process::manager();
        guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(ESRCH as u64)?.1.comm
    };
    copy_to_user(at as *mut [u8; SIZE], comm.padded()).map(|()| 0)
}

/// 1 while the caller may be looked into, else 0.
fn dumpable() -> Result<u64, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let guard = crate::process::manager();
    guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid))
        .map(|(_, row)| u64::from(row.cred.dumpable()))
        .ok_or(ESRCH as u64)
}

/// The setting is the process's, so each row of its thread group takes it.
/// The page's third value, 2, is not one a program may set.
fn set_dumpable(value: u64) -> Result<u64, u64> {
    if value > 1 {
        return Err(EINVAL as u64);
    }
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let group = manager.find_process_by_thread(tid)
        .map(|(pid, row)| row.thread_group_id.unwrap_or(pid.as_u64()))
        .ok_or(ESRCH as u64)?;
    for row in manager.group_rows_mut(group) {
        row.cred.set_dumpable(value == 1);
    }
    Ok(0)
}

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}
