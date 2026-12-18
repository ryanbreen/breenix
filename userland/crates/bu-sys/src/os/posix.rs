//! Shared command edges on Linux, macOS, and FreeBSD. The C calls below use the
//! POSIX interfaces. Native records stay on this side of the boundary.
use super::abi;
#[cfg(target_os = "linux")]
use crate::process;
use crate::Timespec;
use std::{
    ffi::{c_char, CStr, CString},
    fs::File,
    io::{self, IsTerminal, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::Command,
};

#[cfg(not(target_os = "linux"))]
mod deferred;
mod directory;
mod filesystem;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod flags;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod jobs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod usage;
#[cfg(not(target_os = "linux"))]
pub use abi::device;
pub use directory::{directory_names, visit_directory, Entry};
pub use filesystem::{fstatfs, statfs};
#[cfg(not(target_os = "linux"))]
pub use filesystem::{mount_target, mounts};
#[cfg(target_os = "macos")]
pub mod terminal;
#[cfg(target_os = "macos")]
pub use terminal::{set_terminal_attributes, terminal_attributes};
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(not(target_os = "linux"))]
pub use deferred::*;
#[cfg(target_os = "macos")]
pub use notifications::wait_for_child;
#[cfg(test)]
pub(crate) mod config_probes;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod signal_probes;
use crate::configuration;
pub mod identity;
pub use identity::{group_name, owner_name};
mod names;
pub use names::{resolve_host, set_hostname, system_fields};
pub(crate) mod credentials;
#[cfg(all(test, target_os = "macos"))]
mod mac_times;

extern "C" {
    #[link_name = "access"]
    fn path_access(path: *const c_char, mode: i32) -> i32;
    fn utimensat(dir: i32, path: *const c_char, times: *const abi::Time, flags: i32) -> i32;
    fn futimens(fd: i32, times: *const abi::Time) -> i32;
    // mkfifo(2), mknod(2), and umask(2). See node_mode.
    #[cfg(not(target_os = "linux"))]
    fn mkfifo(path: *const c_char, mode: abi::Mode) -> i32;
    fn mknod(path: *const c_char, mode: abi::Mode, device: abi::Device) -> i32;
    fn umask(mode: abi::Mode) -> abi::Mode;
    fn fchdir(fd: i32) -> i32;
    #[link_name = "isatty"]
    fn terminal_fd(fd: i32) -> i32;
    #[cfg(not(target_os = "linux"))]
    fn getgid() -> u32;
    fn dup2(from: i32, to: i32) -> i32;
}

pub(crate) fn checked(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn random_bytes(buf: &mut [u8]) -> io::Result<usize> {
    // random(4). An interrupted or short read cannot become a partial seed.
    File::open("/dev/urandom")?.read_exact(buf)?;
    Ok(buf.len())
}

pub fn check_access(path: impl AsRef<[u8]>, mode: u32) -> io::Result<()> {
    let path = CString::new(path.as_ref())?;
    // SAFETY: the terminated path lives through access(2).
    checked(unsafe { path_access(path.as_ptr(), mode as i32) })
}

pub fn make_node(path: &Path, mode: u32, device: u64) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    #[cfg(not(target_os = "linux"))]
    if mode & abi::S_IFMT == abi::S_IFIFO {
        // SAFETY: mkfifo takes permissions and a terminated path. macOS
        // reserves mknod for privileged callers even for a pipe.
        return checked(unsafe { mkfifo(path.as_ptr(), (mode & 0o7777) as abi::Mode) });
    }
    #[cfg(target_os = "macos")]
    let device = {
        // MetadataExt widens signed dev_t. Accept that representation
        // and raw 32-bit IDs without truncating a larger device number.
        let native = device as abi::Device;
        if device != native as u64 && device != u64::from(native as u32) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        native
    };
    // SAFETY: the path lives through the call, and the scalar types match the host.
    checked(unsafe { mknod(path.as_ptr(), mode as abi::Mode, device) })
}

/// Changes the process-wide mask. Use only in a single-threaded command.
pub fn replace_umask(mask: u32) -> u32 {
    // SAFETY: only permission bits are passed to umask(2).
    unsafe { umask((mask & 0o777) as abi::Mode) as u32 }
}

fn times([a, b]: [(i64, i64); 2]) -> [abi::Time; 2] {
    // touch's two marker values are outside the nanosecond range.
    // Keep NOW and OMIT atomic for path, link, and descriptor updates.
    [a, b].map(|(sec, nsec)| abi::Time {
        sec,
        nsec: match nsec {
            0x3fff_ffff => abi::UTIME_NOW,
            0x3fff_fffe => abi::UTIME_OMIT,
            value => value,
        },
    })
}

fn set_times(dir: i32, path: &CStr, values: [abi::Time; 2], no_follow: bool) -> io::Result<()> {
    let flags = if no_follow {
        abi::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    // SAFETY: the name and two native timestamps remain live during utimensat.
    checked(unsafe { utimensat(dir, path.as_ptr(), values.as_ptr(), flags) })
}

pub fn set_file_times(
    path: &Path,
    accessed: (i64, i64),
    modified: (i64, i64),
    no_follow: bool,
) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    set_times(abi::AT_FDCWD, &path, times([accessed, modified]), no_follow)
}

pub fn set_link_times_at(dir: BorrowedFd<'_>, path: &CStr, time: Timespec) -> io::Result<()> {
    set_times(
        dir.as_raw_fd(),
        path,
        times([(time.tv_sec, time.tv_nsec); 2]),
        true,
    )
}

// sync(2) has no arguments and returns void on the three hosts.
pub fn sync_storage() {
    extern "C" {
        fn sync();
    }
    // SAFETY: sync does not borrow any caller storage.
    unsafe { sync() }
}

pub fn set_clock_time(clock: u32, stamp: &Timespec) -> io::Result<()> {
    extern "C" {
        fn clock_settime(id: i32, time: *const abi::Time) -> i32;
    }
    // Map public key 0 to realtime. Other clock IDs are host-specific.
    if clock != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let time = abi::Time {
        sec: stamp.tv_sec,
        nsec: stamp.tv_nsec,
    };
    // SAFETY: the native timestamp remains readable until clock_settime returns.
    checked(unsafe { clock_settime(abi::CLOCK_REALTIME, &time) })
}

pub fn processor_count(all: bool) -> usize {
    if all {
        if let Ok(Some(count @ 1..)) = configuration::system(83) {
            return count as usize;
        }
    }
    std::thread::available_parallelism().map_or(1, usize::from)
}

pub mod datetime {
    use super::*;
    pub fn resolution() -> io::Result<Timespec> {
        extern "C" {
            fn clock_getres(id: i32, time: *mut abi::Time) -> i32;
        }
        let mut time = abi::Time { sec: 0, nsec: 0 };
        // SAFETY: the native timestamp is writable for the duration of the call.
        checked(unsafe { clock_getres(abi::CLOCK_REALTIME, &mut time) })?;
        Ok(Timespec {
            tv_sec: time.sec,
            tv_nsec: time.nsec,
        })
    }

    pub fn set_fd_times(fd: i32, accessed: (i64, i64), modified: (i64, i64)) -> io::Result<()> {
        let values = times([accessed, modified]);
        // SAFETY: futimens checks the raw descriptor. No Rust borrow is forged.
        checked(unsafe { futimens(fd, values.as_ptr()) })
    }
}

pub fn isatty(fd: BorrowedFd<'_>) -> bool {
    fd.is_terminal()
}
pub fn isatty_fd(fd: u32) -> bool {
    // SAFETY: isatty(3) checks even closed descriptors.
    unsafe { terminal_fd(fd as i32) == 1 }
}

#[cfg(not(target_os = "linux"))]
pub fn real_gid() -> u32 {
    // SAFETY: getgid(2) has no arguments.
    unsafe { getgid() }
}

pub fn wait_interval(ns: u64) -> io::Result<()> {
    std::thread::sleep(std::time::Duration::from_nanos(ns));
    Ok(())
}
pub fn process_gone(pid: i32) -> bool {
    process::kill(pid, 0).is_err_and(|e| e.raw_os_error() == Some(abi::ESRCH))
}

pub fn change_directory(dir: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: fchdir borrows the live descriptor for this call.
    checked(unsafe { fchdir(dir.as_raw_fd()) })
}
pub fn child_directory(cmd: &mut Command, dir: File) {
    // SAFETY: only fchdir and raw errno conversion after fork.
    unsafe {
        cmd.pre_exec(move || change_directory(dir.as_fd()));
    }
}

#[cfg(not(target_os = "linux"))]
pub fn errno_name(error: &io::Error) -> String {
    // The signal and clock diagnostics keep symbolic names for OS errors.
    match error.raw_os_error() {
        Some(abi::EPERM) => "EPERM".into(),
        Some(_) if error.kind() == io::ErrorKind::InvalidInput => "EINVAL".into(),
        _ => error.to_string(),
    }
}

#[cfg(not(target_os = "linux"))]
pub mod process {
    use super::*;
    pub fn kill(pid: i32, signal: i32) -> io::Result<()> {
        // SAFETY: kill(2) takes two signed scalar arguments.
        checked(unsafe { crate::kill(pid, signal) })
    }
    #[cfg(target_os = "freebsd")]
    pub fn flock(fd: BorrowedFd<'_>, operation: i32) -> io::Result<()> {
        launch::lock_number(fd.as_raw_fd(), operation)
    }
    #[cfg(target_os = "macos")]
    pub use super::jobs::{
        flock, getpriority, reap, setpriority, Scope, Usage, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN,
    };
    #[cfg(target_os = "freebsd")]
    #[derive(Clone, Copy)]
    pub enum Scope {
        Process,
        Group,
        User,
    }
    #[cfg(target_os = "macos")]
    pub use super::terminal::terminal_pair;

    #[cfg(target_os = "freebsd")]
    pub fn terminal_pair() -> io::Result<(File, File)> {
        use std::os::fd::FromRawFd;
        // FreeBSD openpty(3), terminal_pair. Null optional arguments avoid
        // a shared name buffer and require no native termios layout.
        #[link(name = "util")]
        extern "C" {
            fn openpty(
                master: *mut i32,
                slave: *mut i32,
                name: *mut c_char,
                attrs: *const std::ffi::c_void,
                size: *const std::ffi::c_void,
            ) -> i32;
        }
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty fills two live slots with owned fds on success.
        let (master, slave) = unsafe {
            checked(openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            ))?;
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        // Return close-on-exec duplicates.
        Ok((master.try_clone()?, slave.try_clone()?))
    }
    pub fn setsid() -> io::Result<u64> {
        extern "C" {
            fn setsid() -> i32;
        }
        // SAFETY: setsid(2) takes no arguments.
        let sid = unsafe { setsid() };
        checked(sid)?;
        Ok(sid as u64)
    }
    #[cfg(target_os = "freebsd")]
    pub fn getpriority(_: Scope, _: u32) -> io::Result<i32> {
        unsupported()
    }
    #[cfg(target_os = "freebsd")]
    pub fn setpriority(_: Scope, _: u32, _: i32) -> io::Result<()> {
        unsupported()
    }
    pub use super::credentials::*;
}

pub mod launch {
    #[cfg(target_os = "linux")]
    pub use super::abi::{
        signals::wait_signal,
        tty::{controlling_stdout, session},
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub use super::jobs::{inherit, monitor};
    use super::*;
    #[cfg(target_os = "freebsd")]
    use std::time::Duration;
    pub fn redirect(from: &impl AsFd, to: u32) -> io::Result<()> {
        // SAFETY: dup2 validates the destination and borrows the source.
        checked(unsafe { dup2(from.as_fd().as_raw_fd(), to as i32) })
    }
    pub fn lock_number(number: i32, op: i32) -> io::Result<()> {
        // SAFETY: flock(2) checks a numeric descriptor without a Rust borrow.
        let result = checked(unsafe { crate::flock(number, op) });
        #[cfg(target_os = "macos")]
        if op & !abi::LOCK_NB == abi::LOCK_UN
            && result
                .as_ref()
                .is_err_and(|e| e.raw_os_error() == Some(abi::ENOTSUP))
            && abi::is_pipe(number)
        {
            // A pipe cannot hold an advisory lock on macOS. Releasing
            // an absent lock is idempotent. Acquisition still fails.
            return Ok(());
        }
        result
    }
    pub fn ignore_hangup() -> io::Result<()> {
        use crate::signal::{sigaction, Sigaction, SIGHUP};
        sigaction(SIGHUP, Some(&Sigaction::ignore()), None)
    }
    pub use crate::pager::{on_exit, with_pager_signals};
    pub fn group_leader() -> io::Result<bool> {
        extern "C" {
            fn getpgrp() -> i32;
        }
        // SAFETY: getpgrp(2) takes no arguments.
        Ok(unsafe { getpgrp() } as u32 == std::process::id())
    }
    #[cfg(not(target_os = "linux"))]
    pub fn session(ctty: bool) -> io::Result<()> {
        #[cfg(target_os = "freebsd")]
        if ctty {
            return unsupported();
        }
        process::setsid()?;
        #[cfg(target_os = "macos")]
        if ctty {
            terminal::controlling(0)?;
        }
        Ok(())
    }
    pub fn new_session(cmd: &mut Command, ctty: bool) {
        // SAFETY: setsid, an optional ioctl, and scalar error handling.
        unsafe {
            cmd.pre_exec(move || session(ctty));
        }
    }
    #[cfg(target_os = "freebsd")]
    pub fn inherit(_: i32, _: bool) -> io::Result<()> {
        unsupported()
    }
    #[cfg(target_os = "freebsd")]
    pub fn monitor(_: &mut Command, _: u64, _: bool) -> io::Result<fn()> {
        unsupported()
    }
    #[cfg(target_os = "macos")]
    pub use super::notifications::wait_signal;
    #[cfg(target_os = "freebsd")]
    pub fn wait_signal(_: u64, _: Option<Duration>) -> io::Result<Option<i32>> {
        unsupported()
    }
    #[cfg(not(target_os = "linux"))]
    pub fn controlling_stdout(cmd: &mut Command) {
        #[cfg(target_os = "macos")]
        // SAFETY: only ioctl and errno conversion between fork and exec.
        unsafe {
            cmd.pre_exec(|| terminal::controlling(1));
        }
        #[cfg(target_os = "freebsd")]
        refuse_spawn(cmd)
    }
}
