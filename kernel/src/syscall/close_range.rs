//! Inclusive close_range(first, last, 0), shared by both architectures.
//! Designed from close_range(2), DESCRIPTION and ERRORS. Nonzero flags are
//! unsupported and refused. Endpoint cleanup uses the ordinary close path.
use super::{errno, pipe, SyscallResult};

pub fn sys_close_range(first: u32, last: u32, flags: u32) -> SyscallResult {
    if first > last || flags != 0 {
        return SyscallResult::Err(errno::EINVAL as u64);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(errno::ESRCH as u64);
    };
    const MAX_FDS: usize = crate::ipc::fd::MAX_FDS;
    let mut victims = [0u64; MAX_FDS.div_ceil(64)];
    {
        let guard = crate::process::manager();
        let Some(manager) = guard.as_ref() else {
            return SyscallResult::Err(errno::ESRCH as u64);
        };
        let Some((_, process)) = manager.find_process_by_thread(tid) else {
            return SyscallResult::Err(errno::ESRCH as u64);
        };
        for fd in first as usize..=last.min(MAX_FDS as u32 - 1) as usize {
            if process.fd_table.get(fd as i32).is_some() {
                victims[fd / 64] |= 1 << (fd % 64);
            }
        }
    }
    // No process-manager guard crosses endpoint cleanup. Holes and individual
    // close errors are ignored, as close_range(2) specifies.
    for (word, mut bits) in victims.into_iter().enumerate() {
        while bits != 0 {
            let fd = word * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let _ = pipe::sys_close(fd as i32);
        }
    }
    SyscallResult::Ok(0)
}
