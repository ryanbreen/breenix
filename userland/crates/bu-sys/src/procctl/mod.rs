//! Process controls behind pipesz, waitpid, accton, and ctrlaltdel: pipe
//! buffer sizes (fcntl(2) F_GETPIPE_SZ and F_SETPIPE_SZ, with ioctl(2)
//! FIONREAD for the unread count), process descriptors (pidfd_open(2) and
//! poll(2)), process accounting (acct(2)), and the Ctrl-Alt-Del switch
//! (reboot(2) LINUX_REBOOT_CMD_CAD_ON and CAD_OFF).
//!
//! Breenix serves these through its needs K45, K47, K55, and K61. Linux serves
//! them through the C library and syscall(2). macOS and FreeBSD have acct(2)
//! but no pipe sizes, process descriptors, or Ctrl-Alt-Del switch: their
//! backend reports ENOSYS for those, and watches a process by probing it with
//! kill(2), as kill(2) documents for signal 0.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(not(target_os = "breenix"))]
mod portable;

#[cfg(target_os = "breenix")]
use breenix as backend;
#[cfg(not(target_os = "breenix"))]
use portable as backend;

use std::{
    ffi::CString,
    io,
    os::fd::{OwnedFd, RawFd},
    os::unix::ffi::OsStrExt,
    path::Path,
    time::{Duration, Instant},
};

/// The size of a pipe's buffer in bytes: fcntl(2) F_GETPIPE_SZ. A descriptor
/// that is not a pipe or FIFO gets EBADF.
pub fn pipe_size(fd: RawFd) -> io::Result<usize> {
    backend::pipe_size(fd, None).map(|n| n as usize)
}

/// Ask for a pipe buffer of at least `bytes` (fcntl(2) F_SETPIPE_SZ) and
/// return the size the kernel chose, which may be larger. The kernel reads
/// the request as an unsigned int; a larger one asks for the most it can
/// hold, which the kernel refuses as too large rather than wrapping.
pub fn set_pipe_size(fd: RawFd, bytes: usize) -> io::Result<usize> {
    let request = u32::try_from(bytes).unwrap_or(u32::MAX) as i32;
    backend::pipe_size(fd, Some(request)).map(|n| n as usize)
}

/// The bytes waiting to be read: ioctl(2) FIONREAD.
pub fn unread_bytes(fd: RawFd) -> io::Result<usize> {
    backend::unread(fd).map(|n| n as usize)
}

/// EINVAL is 22 on Breenix, Linux, macOS, and FreeBSD (the libc crate).
fn einval() -> i32 {
    22
}

/// A process watched for its exit.
pub struct Watch(backend::Handle);

impl Watch {
    /// Watch the process with this ID: pidfd_open(2) where the host has it.
    /// A process that does not exist gets ESRCH.
    pub fn open(pid: i32) -> io::Result<Self> {
        backend::open(pid).map(Self)
    }

    /// The descriptor behind the watch, where the host has one.
    pub fn descriptor(&self) -> Option<&OwnedFd> {
        backend::descriptor(&self.0)
    }
}

/// Wait until at least one of the watched processes has exited, or the
/// timeout passes, and return the indexes of those that have exited. An
/// empty list means the timeout passed first.
pub fn wait_exits(watches: &[&Watch], timeout: Option<Duration>) -> io::Result<Vec<usize>> {
    let deadline = timeout.map(|t| Instant::now().checked_add(t));
    loop {
        let remaining = match deadline {
            None => None,
            // A deadline too far away to represent is no deadline.
            Some(None) => None,
            Some(Some(end)) => Some(end.saturating_duration_since(Instant::now())),
        };
        let handles: Vec<_> = watches.iter().map(|w| &w.0).collect();
        match backend::wait(&handles, remaining) {
            Ok(done) if !done.is_empty() => return Ok(done),
            Ok(_) if remaining.is_some_and(|r| r.is_zero()) => return Ok(Vec::new()),
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Turn process accounting on, writing to `file`, or off: acct(2).
pub fn accounting(file: Option<&Path>) -> io::Result<()> {
    let path = file
        .map(|p| CString::new(p.as_os_str().as_bytes()))
        .transpose()
        .map_err(|_| io::Error::from_raw_os_error(einval()))?;
    backend::acct(path.as_deref())
}

/// Set what Ctrl-Alt-Del does: restart at once (`hard`), or send SIGINT to
/// init: reboot(2) LINUX_REBOOT_CMD_CAD_ON and LINUX_REBOOT_CMD_CAD_OFF.
pub fn set_ctrl_alt_del(hard: bool) -> io::Result<()> {
    backend::ctrl_alt_del(hard)
}

/// Read one decimal integer from a proc(5) file, as the kernel writes it.
fn read_number(path: &str) -> io::Result<i64> {
    let text = std::fs::read_to_string(path)?;
    text.trim()
        .parse()
        .map_err(|_| io::Error::from_raw_os_error(einval()))
}

/// A process's out-of-memory badness score, /proc/PID/oom_score
/// (proc_pid_oom_score(5)). Breenix has no OOM killer and no such file yet,
/// so there this gets ENOENT; so do hosts without proc(5).
pub fn oom_score(pid: i32) -> io::Result<i64> {
    read_number(&format!("/proc/{pid}/oom_score"))
}

/// A process's score adjustment, /proc/PID/oom_score_adj
/// (proc_pid_oom_score_adj(5)): Breenix K44 and Linux.
pub fn oom_score_adj(pid: i32) -> io::Result<i64> {
    read_number(&format!("/proc/{pid}/oom_score_adj"))
}

/// Write a process's score adjustment. The kernel checks the range
/// (-1000 to 1000, EINVAL) and the privilege to lower it (EACCES).
pub fn set_oom_score_adj(pid: i32, value: i32) -> io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/{pid}/oom_score_adj"))?;
    file.write_all(value.to_string().as_bytes())
}

/// What Ctrl-Alt-Del does now, from /proc/sys/kernel/ctrl-alt-del (proc(5)):
/// a positive value restarts at once (`true`); otherwise init gets SIGINT.
pub fn ctrl_alt_del() -> io::Result<bool> {
    read_number("/proc/sys/kernel/ctrl-alt-del").map(|n| n > 0)
}

/// The largest pipe an unprivileged process may ask for,
/// /proc/sys/fs/pipe-max-size (pipe(7)).
pub fn pipe_max_size() -> io::Result<usize> {
    read_number("/proc/sys/fs/pipe-max-size").map(|n| n.max(0) as usize)
}

/// reboot(2) magic numbers and commands, from the rust-lang libc crate's
/// Linux bindings (LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
/// LINUX_REBOOT_CMD_CAD_ON, and LINUX_REBOOT_CMD_CAD_OFF).
#[cfg(any(target_os = "breenix", target_os = "linux"))]
mod reboot {
    pub const MAGIC1: u32 = 0xfee1_dead;
    pub const MAGIC2: u32 = 672_274_793;
    pub const CAD_ON: u32 = 0x89ab_cdef;
    pub const CAD_OFF: u32 = 0;
}

/// fcntl(2) commands from the rust-lang libc crate's Linux bindings:
/// F_SETPIPE_SZ and F_GETPIPE_SZ are F_LINUX_SPECIFIC_BASE (1024) plus 7 and 8.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
mod fcntl {
    pub const F_SETPIPE_SZ: i32 = 1031;
    pub const F_GETPIPE_SZ: i32 = 1032;
    /// ioctl(2) FIONREAD, ioctl_list(2) and the libc crate: 0x541B.
    pub const FIONREAD: u64 = 0x541b;
}

#[cfg(test)]
mod tests;
