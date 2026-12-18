//! Process control for Breenix and Linux.

#[cfg(target_os = "linux")]
pub use crate::os::posix::jobs::{
    flock, getpriority, reap, setpriority, Scope, Usage, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN,
};
#[cfg(target_os = "breenix")]
use libbreenix::{
    error::Error,
    syscall::{nr, raw::*},
};
use std::io::Result;
#[cfg(any(test, target_os = "breenix"))]
use std::os::fd::AsRawFd;
#[cfg(target_os = "breenix")]
use std::os::fd::BorrowedFd;

#[cfg(any(test, target_os = "breenix"))]
use std::fs::File;
#[cfg(target_os = "breenix")]
use std::os::fd::FromRawFd;
#[cfg(target_os = "breenix")]
#[cfg(target_arch = "aarch64")]
const CALLS: [u64; 4] = [141, 140, 51, 144];
#[cfg(target_os = "breenix")]
#[cfg(target_arch = "x86_64")]
const CALLS: [u64; 4] = [140, 141, 161, 106];
#[cfg(target_os = "breenix")]
const GETPRIORITY: u64 = CALLS[0];
#[cfg(target_os = "breenix")]
const SETPRIORITY: u64 = CALLS[1];
#[cfg(target_os = "breenix")]
const CHROOT: u64 = CALLS[2];
#[cfg(target_os = "breenix")]
const SETGID: u64 = CALLS[3];

#[cfg(target_os = "breenix")]
fn result(raw: u64) -> Result<u64> {
    Error::from_syscall(raw as i64).map_err(super::os_error)
}

// getpriority(2), Breenix PRIO_* selectors.
#[cfg(target_os = "breenix")]
#[derive(Clone, Copy)]
pub enum Scope {
    Process = 0,
    Group = 1,
    User = 2,
}
#[cfg(target_os = "breenix")]
pub fn getpriority(scope: Scope, id: u32) -> Result<i32> {
    // The raw result is 20 minus niceness.
    // SAFETY: getpriority(2) takes two integers. Std has no priorities.
    let n = result(unsafe { syscall2(GETPRIORITY, scope as u64, id.into()) })?;
    Ok(20 - n as i32)
}
#[cfg(target_os = "breenix")]
pub fn setpriority(scope: Scope, id: u32, nice: i32) -> Result<()> {
    // SAFETY: setpriority(2) takes three integers. Std has no priorities.
    result(unsafe { syscall3(SETPRIORITY, scope as u64, id.into(), nice as u64) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setsid() -> Result<u64> {
    // SAFETY: setsid(2) takes no arguments. Std cannot start a session in the
    // running process.
    result(unsafe { syscall0(nr::SETSID) })
}
#[cfg(target_os = "breenix")]
pub fn flock(fd: BorrowedFd<'_>, operation: i32) -> Result<()> {
    // SAFETY: flock(2) takes the number of a live descriptor and an integer.
    // Std locks only a File it owns.
    result(unsafe { syscall2(nr::FLOCK, fd.as_raw_fd() as u64, operation as u64) })?;
    Ok(())
}
pub fn kill(pid: i32, signal: i32) -> Result<()> {
    super::signal::kill(pid, signal)
}

#[cfg(target_os = "breenix")]
pub fn chroot(path: &std::ffi::CStr) -> Result<()> {
    // SAFETY: chroot(2) only reads the terminated path, which outlives the
    // call. Std has no stable equivalent.
    result(unsafe { syscall1(CHROOT, path.as_ptr() as u64) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setgroups(groups: &[u32]) -> Result<()> {
    // SAFETY: setgroups(2) only reads groups.len() 32-bit IDs of the live
    // slice. Std has only an unstable equivalent.
    result(unsafe { syscall2(nr::SETGROUPS, groups.len() as u64, groups.as_ptr() as u64) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setuid(id: u32) -> Result<()> {
    // SAFETY: setuid(2) takes one integer. Std cannot change the IDs of the
    // running process.
    result(unsafe { syscall1(nr::SETUID, id.into()) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setresuid(real: u32, effective: u32, saved: u32) -> Result<()> {
    // SAFETY: setresuid(2) takes three integers. Std cannot change the IDs of
    // the running process.
    result(unsafe { syscall3(nr::SETRESUID, real.into(), effective.into(), saved.into()) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setgid(id: u32) -> Result<()> {
    // SAFETY: setgid(2) takes one integer. Std cannot change the IDs of the
    // running process.
    result(unsafe { syscall1(SETGID, id.into()) })?;
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setresgid(real: u32, effective: u32, saved: u32) -> Result<()> {
    // SAFETY: setresgid(2) takes three integers. Std cannot change the IDs of
    // the running process.
    result(unsafe { syscall3(nr::SETRESGID, real.into(), effective.into(), saved.into()) })?;
    Ok(())
}

#[cfg(target_os = "breenix")]
pub use crate::Usage;
#[cfg(target_os = "breenix")]
pub fn reap(child: std::process::Child) -> Result<(std::process::ExitStatus, Usage)> {
    use std::{io, os::unix::process::ExitStatusExt};
    extern "C" {
        fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut Usage) -> i32;
    }
    let mut usage = Usage::default();
    let mut status = 0;
    loop {
        // SAFETY: wait4(2) writes one i32 and one LP64 rusage to separate
        // locals. Owning the Child keeps its PID from being reused. Std's
        // wait does not report usage.
        if unsafe { wait4(child.id() as i32, &mut status, 0, &mut usage) } > 0 {
            return Ok((std::process::ExitStatus::from_raw(status), usage));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(target_os = "linux")]
pub use crate::os::abi::tty::{start_session as setsid, terminal_pair};
#[cfg(target_os = "linux")]
pub use crate::os::posix::credentials::*;

#[cfg(not(target_os = "linux"))]
pub fn terminal_pair() -> Result<(File, File)> {
    use libbreenix::pty;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let fd =
        pty::posix_openpt(pty::O_RDWR | pty::O_NOCTTY | pty::O_CLOEXEC).map_err(super::os_error)?;
    // SAFETY: posix_openpt(3) succeeded, so fd is a new descriptor with no
    // other owner. Std takes ownership only through this call.
    let master = unsafe { File::from_raw_fd(fd.raw() as i32) };
    pty::grantpt(fd).map_err(super::os_error)?;
    pty::unlockpt(fd).map_err(super::os_error)?;
    let mut path = [0; 32];
    let n = pty::ptsname(fd, &mut path).map_err(super::os_error)?;
    let slave = open_slave(OsStr::from_bytes(&path[..n]))?;
    super::os::tty::set_winsize(
        fd,
        &super::os::tty::Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .map_err(super::os_error)?;
    Ok((master, slave))
}

#[cfg(any(not(target_os = "linux"), test))]
fn open_slave(path: &std::ffi::OsStr) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // open(2) O_NOCTTY applies separately to the slave. Leave it unowned
    // for the child's setsid(2) and TIOCSCTTY, even for a detached caller.
    File::options()
        .read(true)
        .write(true)
        .custom_flags(crate::terminal::O_NOCTTY)
        .open(path)
}

// On Linux terminal_pair uses openpty. Exercise the named open used on
// Breenix from a session leader without a controlling terminal, like
// script with redirected standard input under the case supervisor.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn slave_is_available_to_child_session() {
    use std::process::Command;
    let mut child = Command::new(std::env::current_exe().unwrap());
    crate::launch::new_session(&mut child, false);
    if let Some(path) = std::env::var_os("TEST_SLAVE_PATH") {
        child.arg("--list").stdout(open_slave(&path).unwrap());
        crate::launch::controlling_stdout(&mut child);
        assert!(child.status().unwrap().success());
    } else {
        let (_master, slave) = terminal_pair().unwrap();
        let path = std::fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd())).unwrap();
        child.env("TEST_SLAVE_PATH", path).args([
            "--exact",
            "process::slave_is_available_to_child_session",
            "--nocapture",
        ]);
        assert!(child.status().unwrap().success());
    }
}
