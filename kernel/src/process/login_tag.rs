//! The login-session tag (K78, desktop plan K7): a number a login program
//! gives the process that starts a session, which each process the session
//! starts inherits and which one call can signal (`docs/users/login.md`).
//!
//! - Only root sets a tag, and only its own (`PR_SET_LOGIN_TAG`): bdm's
//!   session leader sets it while it is still root, before setsid and before
//!   it takes the account's IDs. 0 means no tag.
//! - fork, clone, and spawn copy the tag (`Process::try_fork_child`,
//!   `SpawnInherit`); exec, setsid, and a change of IDs keep it. The rows of a
//!   thread group hold one value.
//! - Any process may read its own tag (`PR_GET_LOGIN_TAG`), and
//!   `/proc/<pid>/status` reports it on its `LoginTag:` line.
//! - Only root may signal a tag's holders (`PR_KILL_LOGIN_TAG`), with kill(2)'s
//!   signal numbers and results: success when any holder was sent the signal,
//!   ESRCH when no process holds the tag (signal 0 asks only that), and EINVAL
//!   for tag 0 or an invalid signal. A fork that races SIGKILL does not
//!   escape it (`syscall::signal::send_signal_to_login_tag`).
//!
//! The option numbers are Breenix's own, in the C library's reserved BR
//! namespace (`syscall::prctl`).

use crate::process::privilege::{self, Operation};
use crate::syscall::errno::{EFAULT, EINVAL, ESRCH};
use crate::syscall::SyscallResult;

/// PR_SET_LOGIN_TAG: give each row of the caller's thread group `tag`.
pub fn set(tag: u64) -> Result<u64, u64> {
    privilege::require(Operation::LoginTag)?;
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = super::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let (pid, row) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
    let group = row.thread_group_id.unwrap_or(pid.as_u64());
    for (id, process) in manager.iter_processes_mut() {
        if process.thread_group_id.unwrap_or(id.as_u64()) == group {
            process.login_tag = tag;
        }
    }
    Ok(0)
}

/// PR_GET_LOGIN_TAG: store the caller's tag in the `u64` at `out`.
pub fn get(out: u64) -> Result<u64, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    // Released before the copy, which may fault.
    let tag = {
        let guard = super::manager();
        guard
            .as_ref()
            .and_then(|manager| manager.find_process_by_thread(tid))
            .map(|(_, row)| row.login_tag)
            .ok_or(ESRCH as u64)?
    };
    crate::syscall::userptr::copy_to_user(out as *mut u64, &tag).map_err(|_| EFAULT as u64)?;
    Ok(0)
}

/// PR_KILL_LOGIN_TAG: send `sig` to each process holding `tag`.
pub fn kill(tag: u64, sig: u64) -> SyscallResult {
    if let Err(errno) = privilege::require(Operation::LoginTag) {
        return SyscallResult::Err(errno);
    }
    let valid = sig == 0 || (sig <= u64::from(u32::MAX) && crate::signal::constants::is_valid_signal(sig as u32));
    if tag == 0 || !valid {
        return SyscallResult::Err(EINVAL as u64);
    }
    crate::syscall::signal::send_signal_to_login_tag(tag, sig as u32)
}
