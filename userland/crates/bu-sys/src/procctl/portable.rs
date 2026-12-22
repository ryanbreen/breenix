//! Portable backend through the C library. Linux has every interface here;
//! pidfd_open(2) and reboot(2) go through syscall(2), whose numbers come from
//! the rust-lang libc crate's Linux bindings. macOS and FreeBSD have acct(2)
//! alone, so the other calls report ENOSYS there, and a process is watched
//! by probing it with kill(2) signal 0.
use std::{
    ffi::{c_char, CStr},
    io::{Error, Result},
};

mod c {
    extern "C" {
        pub fn acct(path: *const std::ffi::c_char) -> i32;
    }
}

fn checked(value: i64) -> Result<i64> {
    if value < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(value)
    }
}

pub fn acct(path: Option<&CStr>) -> Result<()> {
    let pointer: *const c_char = path.map_or(std::ptr::null(), CStr::as_ptr);
    // SAFETY: acct(2) reads a NUL-terminated path that outlives the call, or
    // takes NULL to turn accounting off. Std has no accounting call.
    checked(unsafe { c::acct(pointer) }.into()).map(drop)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{fcntl, reboot};
    use super::checked;
    use std::{
        io::Result,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::Duration,
    };

    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
        fn ioctl(fd: i32, request: usize, ...) -> i32;
        fn syscall(number: i64, ...) -> i64;
        fn poll(fds: *mut PollFd, count: usize, timeout: i32) -> i32;
    }

    // Linux system call numbers from the libc crate's per-architecture tables.
    #[cfg(target_arch = "x86_64")]
    const SYS_REBOOT: i64 = 169;
    #[cfg(target_arch = "aarch64")]
    const SYS_REBOOT: i64 = 142;
    const SYS_PIDFD_OPEN: i64 = 434;

    // poll(2), struct pollfd and POLLIN.
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    const POLLIN: i16 = 1;

    pub fn pipe_size(fd: i32, request: Option<i32>) -> Result<i32> {
        let (command, value) = match request {
            Some(bytes) => (fcntl::F_SETPIPE_SZ, bytes),
            None => (fcntl::F_GETPIPE_SZ, 0),
        };
        // SAFETY: both pipe-size commands take an int argument, not a
        // pointer. Std has no pipe-size calls.
        checked(unsafe { fcntl(fd, command, value) }.into()).map(|n| n as i32)
    }

    pub fn unread(fd: i32) -> Result<i32> {
        let mut count = 0i32;
        // SAFETY: FIONREAD writes one int to the live local. Std has no
        // FIONREAD.
        checked(unsafe { ioctl(fd, fcntl::FIONREAD as usize, &mut count as *mut i32) }.into())?;
        Ok(count)
    }

    pub struct Handle(OwnedFd);

    pub fn open(pid: i32) -> Result<Handle> {
        // SAFETY: pidfd_open(2) takes a PID and a flag word, no pointers.
        // Std has no process descriptors.
        let fd = checked(unsafe { syscall(SYS_PIDFD_OPEN, pid, 0u32) })?;
        // SAFETY: the call returned a new descriptor that nothing else owns.
        Ok(Handle(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
    }

    pub fn descriptor(handle: &Handle) -> Option<&OwnedFd> {
        Some(&handle.0)
    }

    pub fn wait(handles: &[&Handle], timeout: Option<Duration>) -> Result<Vec<usize>> {
        let mut fds: Vec<PollFd> = handles
            .iter()
            .map(|h| PollFd {
                fd: h.0.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            })
            .collect();
        let ms = timeout.map_or(-1, |t| {
            // Round up, so a short remainder does not spin at zero.
            i32::try_from(t.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        });
        // SAFETY: poll(2) reads and writes fds.len() live records.
        checked(unsafe { poll(fds.as_mut_ptr(), fds.len(), ms) }.into())?;
        Ok(fds
            .iter()
            .enumerate()
            .filter(|(_, fd)| fd.revents != 0)
            .map(|(i, _)| i)
            .collect())
    }

    pub fn ctrl_alt_del(hard: bool) -> Result<()> {
        let command = if hard { reboot::CAD_ON } else { reboot::CAD_OFF };
        // SAFETY: the Ctrl-Alt-Del commands take two magic numbers and a
        // command word; the argument pointer is unused and NULL. Std has no
        // reboot(2).
        checked(unsafe {
            syscall(
                SYS_REBOOT,
                reboot::MAGIC1,
                reboot::MAGIC2,
                command,
                std::ptr::null::<u8>(),
            )
        })
        .map(drop)
    }
}

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(not(target_os = "linux"))]
mod probe {
    use super::checked;
    use std::{
        io::{Error, Result},
        os::fd::OwnedFd,
        thread,
        time::Duration,
    };

    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }

    use crate::errno::ESRCH;
    // errno(2) on macOS and FreeBSD (the libc crate): ENOSYS is 78.
    const ENOSYS: i32 = 78;
    /// How often to probe a watched process.
    const INTERVAL: Duration = Duration::from_millis(50);

    fn unsupported<T>() -> Result<T> {
        Err(Error::from_raw_os_error(ENOSYS))
    }

    pub fn pipe_size(_fd: i32, _request: Option<i32>) -> Result<i32> {
        unsupported()
    }

    pub fn unread(_fd: i32) -> Result<i32> {
        unsupported()
    }

    pub fn ctrl_alt_del(_hard: bool) -> Result<()> {
        unsupported()
    }

    pub struct Handle(i32);

    /// kill(2) with signal 0: ESRCH means no such process, and EPERM means
    /// one the caller may not signal, which still exists.
    fn exists(pid: i32) -> Result<bool> {
        // SAFETY: signal 0 checks the PID without sending anything. Std
        // has no kill(2).
        match checked(unsafe { kill(pid, 0) }.into()) {
            Ok(_) => Ok(true),
            Err(e) if e.raw_os_error() == Some(ESRCH) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(true),
            Err(e) => Err(e),
        }
    }

    pub fn open(pid: i32) -> Result<Handle> {
        if pid <= 0 {
            return Err(Error::from_raw_os_error(22));
        }
        if exists(pid)? {
            Ok(Handle(pid))
        } else {
            Err(Error::from_raw_os_error(ESRCH))
        }
    }

    pub fn descriptor(_handle: &Handle) -> Option<&OwnedFd> {
        None
    }

    pub fn wait(handles: &[&Handle], timeout: Option<Duration>) -> Result<Vec<usize>> {
        let mut done = Vec::new();
        for (i, handle) in handles.iter().enumerate() {
            if !exists(handle.0)? {
                done.push(i);
            }
        }
        if done.is_empty() {
            thread::sleep(timeout.map_or(INTERVAL, |t| t.min(INTERVAL)));
        }
        Ok(done)
    }
}

#[cfg(not(target_os = "linux"))]
pub use probe::*;
