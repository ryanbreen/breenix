//! Breenix backend: the kernel's own system calls, which take Linux's numbers
//! and layouts for these interfaces (Breenix #4389: K45, K47, K55, and K61).
use super::{fcntl, reboot};
use libbreenix::io::{poll_events::POLLIN, PollFd};
use libbreenix::syscall::{
    nr,
    raw::{syscall1, syscall2, syscall3, syscall4},
};
use std::{
    ffi::CStr,
    io::{Error, Result},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::Duration,
};

fn result(raw: u64) -> Result<u64> {
    libbreenix::error::Error::from_syscall(raw as i64)
        .map_err(|libbreenix::error::Error::Os(errno)| Error::from_raw_os_error(errno as i32))
}

pub fn pipe_size(fd: i32, request: Option<i32>) -> Result<i32> {
    let (command, value) = match request {
        Some(bytes) => (fcntl::F_SETPIPE_SZ, bytes),
        None => (fcntl::F_GETPIPE_SZ, 0),
    };
    // SAFETY: both pipe-size commands take an integer argument, not a pointer.
    result(unsafe { syscall3(nr::FCNTL, fd as u64, command as u64, value as u32 as u64) })
        .map(|n| n as i32)
}

pub fn unread(fd: i32) -> Result<i32> {
    let mut count = 0i32;
    // SAFETY: FIONREAD writes one int to the live local before returning.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd as u64,
            fcntl::FIONREAD,
            &mut count as *mut i32 as u64,
        )
    })?;
    Ok(count)
}

pub struct Handle(OwnedFd);

pub fn open(pid: i32) -> Result<Handle> {
    // SAFETY: pidfd_open(2) takes a PID and a flag word (0), no pointers.
    let fd = result(unsafe { syscall2(nr::PIDFD_OPEN, pid as u32 as u64, 0) })?;
    // SAFETY: the call returned a new descriptor that nothing else owns.
    Ok(Handle(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
}

pub fn descriptor(handle: &Handle) -> Option<&OwnedFd> {
    Some(&handle.0)
}

/// pidfd_open(2): the descriptor polls readable once the process has exited.
pub fn wait(handles: &[&Handle], timeout: Option<Duration>) -> Result<Vec<usize>> {
    let mut fds: Vec<PollFd> = handles
        .iter()
        .map(|h| PollFd::new(libbreenix::Fd::from_raw(h.0.as_raw_fd() as u64), POLLIN))
        .collect();
    let nanos = timeout.map(|t| u64::try_from(t.as_nanos()).unwrap_or(u64::MAX));
    libbreenix::io::poll_ns(&mut fds, nanos)
        .map_err(|libbreenix::error::Error::Os(errno)| Error::from_raw_os_error(errno as i32))?;
    Ok(fds
        .iter()
        .enumerate()
        .filter(|(_, fd)| fd.revents != 0)
        .map(|(i, _)| i)
        .collect())
}

pub fn acct(path: Option<&CStr>) -> Result<()> {
    let pointer = path.map_or(0, |p| p.as_ptr() as u64);
    // SAFETY: acct(2) reads a NUL-terminated path that outlives the call, or
    // takes NULL to turn accounting off.
    result(unsafe { syscall1(nr::ACCT, pointer) }).map(drop)
}

pub fn ctrl_alt_del(hard: bool) -> Result<()> {
    let command = if hard { reboot::CAD_ON } else { reboot::CAD_OFF };
    // SAFETY: the Ctrl-Alt-Del commands take the two magic numbers and a
    // command word; the fourth argument is unused and NULL.
    result(unsafe {
        syscall4(
            nr::REBOOT,
            reboot::MAGIC1.into(),
            reboot::MAGIC2.into(),
            command.into(),
            0,
        )
    })
    .map(drop)
}
