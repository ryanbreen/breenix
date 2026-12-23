//! Process information. Queued signals and record lock owners on Breenix,
//! Linux, FreeBSD, and macOS, and on macOS, which has no proc(5), the native
//! process table that bu-proc presents in proc(5) form.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "breenix")]
use breenix as native;
#[cfg(target_os = "freebsd")]
use freebsd as native;
#[cfg(target_os = "linux")]
use linux as native;
#[cfg(target_os = "macos")]
use macos as native;

#[cfg(target_os = "macos")]
pub use macos::{
    arguments, boot_time, descriptor, descriptors, directories, executable, memory, pids,
    processor_ticks, regions, task, thread, thread_ids, Counters, Descriptor, Internet, Memory,
    Region, Strings, Task, Thread,
};

use std::{io, os::fd::BorrowedFd};

/// sigqueue(3): send `signal` with the integer `value` to `pid`. macOS has
/// no queued signals and reports `Unsupported`.
pub fn sigqueue(pid: i32, signal: i32, value: i32) -> io::Result<()> {
    native::sigqueue(pid, signal, value)
}

/// The PID that fcntl(2) F_GETLK reports for a write lock conflicting with
/// a read request over the whole file, if any.
pub fn record_lock_owner(fd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    native::record_lock_owner(fd)
}

/// Whether another process holds a POSIX write lock on the file.
pub fn record_locked(fd: BorrowedFd<'_>) -> io::Result<bool> {
    Ok(record_lock_owner(fd)?.is_some())
}

/// fcntl(2) F_GETLK through the C library, for hosts whose struct flock
/// layout the backend supplies.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
fn query_lock<L>(fd: BorrowedFd<'_>, command: i32, lock: &mut L) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    // SAFETY: the descriptor is borrowed for the call, and F_GETLK reads and
    // rewrites the struct flock behind the exclusive borrow. Std has no
    // record locks.
    if unsafe { fcntl(fd.as_raw_fd(), command, lock as *mut L) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// sigqueue(3) through the C library. union sigval holds an int or a
/// pointer, and both LP64 ABIs pass the union in one integer register.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn queue(pid: i32, signal: i32, value: i32) -> io::Result<()> {
    extern "C" {
        fn sigqueue(pid: i32, signal: i32, value: usize) -> i32;
    }
    // SAFETY: sigqueue(3) takes integers only. Std has no queued signals.
    if unsafe { sigqueue(pid, signal, value as u32 as usize) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
