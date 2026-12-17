//! Breenix K6 kernel log. Action numbers and length semantics from syslog(2).
use std::{io, os::fd::BorrowedFd};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    Clear,
    ConsoleOff,
    ConsoleOn,
    ConsoleLevel(u8),
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn call(action: u64, buf: *mut u8, len: usize) -> io::Result<usize> {
    // Breenix kernel/src/syscall/mod.rs, SYSLOG_SYSCALL_NUMBER.
    #[cfg(target_arch = "aarch64")]
    const SYSLOG: u64 = 116;
    #[cfg(target_arch = "x86_64")]
    const SYSLOG: u64 = 103;
    // SAFETY: only snapshot passes read actions, with a live slice of len bytes.
    // The control and size queries ignore the pointer (syslog(2)).
    let n = unsafe { libbreenix::syscall::raw::syscall3(SYSLOG, action, buf as u64, len as u64) };
    libbreenix::error::Error::from_syscall(n as i64)
        .map(|v| v as usize)
        .map_err(super::os_error)
}

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn call(_: u64, _: *mut u8, _: usize) -> io::Result<usize> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn control(op: Control) -> io::Result<()> {
    let (action, len) = match op {
        Control::Clear => (5, 0),
        Control::ConsoleOff => (6, 0),
        Control::ConsoleOn => (7, 0),
        Control::ConsoleLevel(level) => (8, usize::from(level)),
    };
    call(action, std::ptr::null_mut(), len).map(|_| ())
}

pub fn snapshot(clear: bool, size: Option<usize>) -> io::Result<Vec<u8>> {
    let capacity = call(10, std::ptr::null_mut(), 0)?;
    let mut data = vec![0; size.unwrap_or(capacity).min(capacity)];
    let n = call(if clear { 4 } else { 3 }, data.as_mut_ptr(), data.len())?;
    data.truncate(n);
    Ok(data)
}

/// SEEK_DATA starts at the last clear, SEEK_END skips retained records.
/// See Breenix kernel/src/fs/devfs/kmsg.rs.
pub fn position(fd: BorrowedFd<'_>, new_only: bool) -> io::Result<()> {
    const SEEK_DATA: i32 = 3;
    let whence = if new_only {
        libbreenix::fs::SEEK_END
    } else {
        SEEK_DATA
    };
    libbreenix::fs::lseek(super::descriptor(fd), 0, whence)
        .map(|_| ())
        .map_err(super::os_error)
}

pub fn monotonic() -> io::Result<super::Timespec> {
    libbreenix::time::now_monotonic()
        .map(super::timestamp)
        .map_err(super::os_error)
}
