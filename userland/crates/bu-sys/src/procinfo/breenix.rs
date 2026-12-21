//! Breenix backend. The process table is Breenix's proc(5), which bu-proc
//! reads. Queued signals and record locks use the native system calls.
use libbreenix::syscall::{nr, raw::syscall3};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

fn result(raw: u64) -> io::Result<u64> {
    libbreenix::error::Error::from_syscall(raw as i64)
        .map_err(|libbreenix::error::Error::Os(errno)| io::Error::from_raw_os_error(errno as i32))
}

/// sigqueue(3), rt_sigqueueinfo(2). Same ABI as suite_signals::sigqueue.
pub fn sigqueue(pid: i32, signal: i32, value: i32) -> io::Result<()> {
    // Breenix syscall::mod native rt_sigqueueinfo numbers.
    #[cfg(target_arch = "aarch64")]
    const RT_SIGQUEUEINFO: u64 = 138;
    #[cfg(target_arch = "x86_64")]
    const RT_SIGQUEUEINFO: u64 = 129;
    // Breenix LinuxSigInfo: signo/errno, code/pad, pid/uid, and sigval.
    const SI_QUEUE: i32 = -1; // suite_signals, sigaction(2)
    let mut info = [0u64; 16];
    info[0] = signal as u32 as u64;
    info[1] = SI_QUEUE as u32 as u64;
    info[2] = u64::from(std::process::id()) | (u64::from(crate::user_ids().0) << 32);
    info[3] = value as u32 as u64;
    // SAFETY: the initialized siginfo buffer lives through the synchronous copy.
    result(unsafe {
        syscall3(
            RT_SIGQUEUEINFO,
            pid as u64,
            signal as u64,
            info.as_ptr() as u64,
        )
    })?;
    Ok(())
}

/// PID from F_GETLK for a conflicting write lock, if present.
pub fn record_lock_owner(fd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    // fcntl_locking(2), Breenix handlers::Flock, and suite_files_io.
    // record_lock_reports_the_child checks the request, kind, and PID.
    #[repr(C)]
    struct Lock {
        kind: i16,
        whence: i16,
        start: i64,
        len: i64,
        pid: i32,
    }
    const GETLK: u64 = 5;
    const RDLCK: i16 = 0;
    const UNLCK: i16 = 2;
    let mut lock = Lock {
        kind: RDLCK,
        whence: 0,
        start: 0,
        len: 0,
        pid: 0,
    };
    // SAFETY: borrowed descriptor, writable struct flock for the entire call.
    result(unsafe {
        syscall3(
            nr::FCNTL,
            fd.as_raw_fd() as u64,
            GETLK,
            &mut lock as *mut _ as u64,
        )
    })?;
    Ok((lock.kind != UNLCK).then_some(lock.pid))
}
