//! close_range(2), shared by both architectures. Endpoint cleanup uses the
//! ordinary close path.
use super::{errno, pipe, SyscallResult};

/// Do it in a table that no other process or thread shares.
const UNSHARE: u32 = 2;
/// Close them at the next exec instead.
const CLOEXEC: u32 = 4;

pub fn sys_close_range(first: u32, last: u32, flags: u32) -> SyscallResult {
    if first > last || flags & !(UNSHARE | CLOEXEC) != 0 {
        return SyscallResult::Err(errno::EINVAL as u64);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(errno::ESRCH as u64);
    };
    const MAX_FDS: usize = crate::ipc::fd::MAX_FDS;
    let mut victims = [0u64; MAX_FDS.div_ceil(64)];
    {
        let mut guard = crate::process::manager();
        let Some(manager) = guard.as_mut() else {
            return SyscallResult::Err(errno::ESRCH as u64);
        };
        let Some((_, process)) = manager.find_process_by_thread_mut(tid) else {
            return SyscallResult::Err(errno::ESRCH as u64);
        };
        if flags & UNSHARE != 0 {
            if let Err(errno) = process.fd_table.unshare() {
                return SyscallResult::Err(errno as u64);
            }
            // Reads and writes find the table by what the thread publishes.
            process.publish_fd_table();
        }
        for fd in first as usize..=last.min(MAX_FDS as u32 - 1) as usize {
            let Ok(own) = process.fd_table.get_fd_flags(fd as i32) else {
                continue;
            };
            if flags & CLOEXEC != 0 {
                let _ = process.fd_table.set_fd_flags(fd as i32, own | crate::ipc::fd::flags::FD_CLOEXEC);
            } else {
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
