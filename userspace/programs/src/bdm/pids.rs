//! Process IDs as the kernel hands them out: 64-bit values from a counter that
//! does not reuse one (`kernel/src/process/manager.rs`). bdm carries them as `u64`
//! and passes them to kill and wait4 whole, so a large ID cannot turn into a
//! process group or another process.
use libbreenix::syscall::{nr, raw};

/// Whether `pid` names one process: positive, and within the kernel's signed range.
fn single(pid: u64) -> bool {
    pid != 0 && pid <= i64::MAX as u64
}

/// Send `sig` to the process `pid`; whether the kernel accepted it.
pub fn kill(pid: u64, sig: i32) -> bool {
    if !single(pid) {
        return false;
    }
    // SAFETY: kill takes two plain integers.
    let ret = unsafe { raw::syscall2(nr::KILL, pid, sig as u64) } as i64;
    ret == 0
}

/// wait4 for the child `pid`: an empty `Ok` when WNOHANG finds it still running,
/// `Ok(Some(status))` when it changed state, or the errno.
pub fn wait(pid: u64, options: i32) -> Result<Option<i32>, i64> {
    if !single(pid) {
        return Err(22);
    }
    let mut status = 0i32;
    // SAFETY: `status` outlives the call; no rusage is asked for.
    let ret = unsafe { raw::syscall4(nr::WAIT4, pid, &mut status as *mut i32 as u64, options as u64, 0) } as i64;
    match ret {
        r if r < 0 => Err(-r),
        0 => Ok(None),
        _ => Ok(Some(status)),
    }
}
