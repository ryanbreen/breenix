// Breenix and Linux exports. Included at crate root.
pub mod disk;
mod unmount;
pub use unmount::unmount;
#[cfg(target_os = "linux")]
pub use os::abi::{fallocate, seek_extent};
#[cfg(target_os = "linux")]
pub use os::abi::{prepare_case_child, set_terminal_attributes, terminal_attributes, Resource};
#[cfg(target_os = "linux")]
pub use os::posix::{
    change_directory, check_access, child_directory, directory_names, errno_name, fstatfs, isatty,
    isatty_fd, load_averages, make_node, process_gone, random_bytes, replace_umask, set_file_times,
    set_link_times_at, statfs, visit_directory, wait_interval, Entry,
};
#[cfg(target_os = "breenix")]
pub mod identity;
#[cfg(target_os = "linux")]
pub use os::posix::{
    group_name, identity, interface_addresses, owner_name, resolve_host, set_hostname,
    system_fields,
};
pub mod signal;
pub mod terminal;

mod system;
#[cfg(target_os = "linux")]
pub use os::posix::{datetime, processor_count, set_clock_time, sync_filesystem, sync_storage};
#[cfg(target_os = "breenix")]
pub mod launch;
#[cfg(target_os = "linux")]
pub use os::posix::launch;
pub mod process;
#[cfg(target_os = "breenix")]
use libbreenix::{error::Error, types::Fd};
#[cfg(target_os = "breenix")]
use std::os::fd::{AsRawFd, BorrowedFd};

#[cfg(target_os = "breenix")]
pub use system::*;

#[cfg(target_os = "breenix")]
pub fn check_access(path: impl AsRef<[u8]>, mode: u32) -> io::Result<()> {
    os::fs::access(path, mode).map_err(os_error)
}
/// lseek(2) reports ENXIO when no more data follows the requested offset.
#[cfg(target_os = "breenix")]
pub fn seek_extent(file: &std::fs::File, start: u64, hole: bool) -> io::Result<Option<u64>> {
    use libbreenix::fs::{lseek, SEEK_DATA, SEEK_HOLE};
    use std::os::fd::AsFd;
    let offset = i64::try_from(start).map_err(|_| io::ErrorKind::InvalidInput)?;
    let whence = if hole { SEEK_HOLE } else { SEEK_DATA };
    match lseek(descriptor(file.as_fd()), offset, whence) {
        Ok(position) => Ok(Some(position)),
        Err(Error::Os(libbreenix::Errno::ENXIO)) if !hole => Ok(None),
        Err(error) => Err(os_error(error)),
    }
}
#[cfg(target_os = "breenix")]
pub fn random_bytes(buf: &mut [u8]) -> io::Result<usize> {
    libbreenix::crypto::rand::getrandom_bytes(buf)
        .map_err(|e| io::Error::from_raw_os_error(-e as i32))
}
#[cfg(target_os = "breenix")]
pub fn set_clock_time(clock: u32, t: &Timespec) -> io::Result<()> {
    libbreenix::time::clock_settime(clock, &os::native_time(*t)).map_err(os_error)
}

/// Set access and modification times as (seconds, nanoseconds) since the epoch.
#[cfg(target_os = "breenix")]
pub fn set_file_times(
    path: &std::path::Path,
    accessed: (i64, i64),
    modified: (i64, i64),
    no_follow: bool,
) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    const AT_FDCWD: i32 = -100;
    let times = [accessed, modified].map(|(tv_sec, tv_nsec)| Timespec { tv_sec, tv_nsec });
    set_times_at(AT_FDCWD, &path, times, no_follow)
}

/// Set both times relative to the supplied directory without following a link.
#[cfg(target_os = "breenix")]
pub fn set_link_times_at(
    dir: BorrowedFd<'_>,
    path: &std::ffi::CStr,
    time: Timespec,
) -> io::Result<()> {
    set_times_at(dir.as_raw_fd(), path, [time; 2], true)
}

#[cfg(target_os = "breenix")]
fn set_times_at(
    dir: i32,
    path: &std::ffi::CStr,
    times: [Timespec; 2],
    no_follow: bool,
) -> io::Result<()> {
    extern "C" {
        fn utimensat(
            dir: i32,
            path: *const std::ffi::c_char,
            times: *const libbreenix::types::Timespec,
            flags: i32,
        ) -> i32;
    }
    let times = times.map(os::native_time);
    let flags = if no_follow {
        os::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    // SAFETY: utimensat(2) only reads the terminated path and two native
    // timestamps, which outlive the call. Std sets times only through an
    // open file, and without the NOW and OMIT markers.
    if unsafe { utimensat(dir, path.as_ptr(), times.as_ptr(), flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Create a special node using the source file type and device number.
#[cfg(target_os = "breenix")]
pub fn make_node(path: &std::path::Path, mode: u32, device: u64) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn mknod(path: *const std::ffi::c_char, mode: u32, device: u64) -> i32;
    }
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: mknod(2) only reads the terminated path, which outlives the
    // call. Std cannot create special nodes.
    if unsafe { mknod(path.as_ptr(), mode, device) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "breenix")]
fn descriptor(fd: BorrowedFd<'_>) -> Fd {
    Fd::from_raw(fd.as_raw_fd() as u64)
}

#[cfg(target_os = "breenix")]
pub fn isatty(fd: BorrowedFd<'_>) -> bool {
    os::tty::isatty(descriptor(fd))
}

/// Probe an argument supplied by the caller, which may name a closed descriptor.
#[cfg(target_os = "breenix")]
pub fn isatty_fd(fd: u32) -> bool {
    os::tty::isatty(Fd::from_raw(fd.into()))
}

#[cfg(target_os = "breenix")]
pub fn terminal_attributes(fd: BorrowedFd<'_>) -> io::Result<Termios> {
    let mut attrs = os::tty::Termios::default();
    os::tty::tcgetattr(descriptor(fd), &mut attrs).map_err(os_error)?;
    Ok(os::attributes(attrs))
}
#[cfg(target_os = "breenix")]
pub fn set_terminal_attributes(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> io::Result<()> {
    os::tty::tcsetattr(descriptor(fd), action, &os::native_attributes(attrs)).map_err(os_error)
}

/// Poll for a tail follow interval, with no descriptors.
#[cfg(target_os = "breenix")]
pub fn wait_interval(ns: u64) -> io::Result<()> {
    libbreenix::io::poll_ns(&mut [], Some(ns))
        .map(|_| ())
        .map_err(os_error)
}
#[cfg(target_os = "breenix")]
pub fn process_gone(pid: i32) -> bool {
    matches!(
        os::signal::kill(pid, 0),
        Err(Error::Os(libbreenix::Errno::ESRCH))
    )
}

#[cfg(target_os = "breenix")]
/// Breenix resource IDs for limits inherited by children.
#[repr(i32)]
#[derive(Clone, Copy)]
pub enum Resource {
    CpuSeconds = 0,
    FileSize = 1,
    ProcessCount = 6,
    AddressSpace = 9,
}

#[cfg(target_os = "breenix")]
extern "C" {
    fn setsid() -> i32;
    fn prlimit(pid: i32, resource: i32, new: *const [u64; 2], old: *mut [u64; 2]) -> i32;
}

/// Start a detached session and cap both limits before exec, preserving stricter limits.
/// Failure of either step fails the spawn.
#[cfg(target_os = "breenix")]
pub fn prepare_case_child(command: &mut std::process::Command, caps: &[(Resource, u64)]) {
    use std::os::unix::process::CommandExt;
    use std::ptr::{null, null_mut};

    // Copy dynamic case limits in the parent, before fork.
    let caps = caps.to_vec();
    let prepare = move || {
        // Drop the caller's terminal. The child still leads its own group for cleanup.
        // SAFETY: setsid(2) only returns an integer. Std cannot start a
        // session.
        if unsafe { setsid() } < 0 {
            return Err(io::Error::last_os_error());
        }
        for &(resource, cap) in &caps {
            let mut inherited = [0; 2];
            // SAFETY: prlimit(2) writes two 64-bit words to the exclusive
            // array, and null leaves the limit alone. Std has no limits.
            if unsafe { prlimit(0, resource as i32, null(), &mut inherited) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let capped = inherited.map(|limit| limit.min(cap));
            // SAFETY: prlimit(2) only reads two live 64-bit words, and null
            // discards the old limit. Std has no limits.
            if unsafe { prlimit(0, resource as i32, &capped, null_mut()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    };
    // SAFETY: the callback owns a copy of the limits and only makes system
    // calls on its stack, so it neither allocates nor takes a lock after the
    // fork. Std has no safe hook between fork and exec.
    unsafe { command.pre_exec(prepare) };
}

#[cfg(target_os = "breenix")]
pub mod datetime;
#[cfg(target_os = "breenix")]
mod directory;
#[cfg(target_os = "breenix")]
pub use directory::{directory_names, Entry};

#[cfg(target_os = "breenix")]
pub use file_status::{group_name, owner_name};

#[cfg(target_os = "breenix")]
fn os_error(Error::Os(errno): Error) -> io::Error {
    io::Error::from_raw_os_error(errno as i32)
}

/// Preserve symbolic errno names in command diagnostics that used them.
#[cfg(target_os = "breenix")]
pub fn errno_name(error: &io::Error) -> String {
    if let Some(code) = error.raw_os_error() {
        let errno = libbreenix::Errno::from_raw(code.into());
        // from_raw maps unknown numbers to EINVAL.
        if errno as i32 == code {
            return format!("{errno:?}");
        }
    }
    error.to_string()
}

/// Block SIGCHLD before inspecting the children so an exit between the scan
/// and the wait remains pending. A notification is only a hint, never a reap.
pub fn wait_for_child<T>(mut scan: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let mut mask = SignalSet::default();
    mask.insert(Signal::CHLD);
    let old = mask.block()?;
    let result = loop {
        match scan() {
            Ok(Some(done)) => break Ok(done),
            Err(e) => break Err(e),
            Ok(None) => {}
        }
        #[cfg(target_os = "breenix")]
        let waited = {
            use libbreenix::syscall::{nr, raw};
            // SAFETY: rt_sigtimedwait(2) only reads the live mask, whose size
            // is the last argument. The null record and timeout are skipped.
            // Std cannot wait for a signal.
            let ret =
                unsafe { raw::syscall4(nr::SIGTIMEDWAIT, &mask.0 as *const u64 as u64, 0, 0, 8) };
            Error::from_syscall(ret as i64).map_err(os_error)
        };
        #[cfg(target_os = "linux")]
        let waited = launch::wait_signal(mask.0, None);
        if let Err(e) = waited {
            if e.kind() != io::ErrorKind::Interrupted {
                break Err(e);
            }
        }
    };
    old.restore()?;
    result
}

/// Use an already opened directory in the child, including after a rename.
#[cfg(target_os = "breenix")]
pub fn child_directory(cmd: &mut std::process::Command, dir: std::fs::File) {
    use std::os::{fd::AsFd, unix::process::CommandExt};
    // SAFETY: the callback owns the open directory and makes one fchdir
    // system call, so it neither allocates nor takes a lock after the fork.
    // Std's current_dir takes a path, which a rename can redirect.
    unsafe {
        cmd.pre_exec(move || {
            libbreenix::process::fchdir(descriptor(dir.as_fd())).map_err(os_error)
        });
    }
}

#[cfg(target_os = "breenix")]
pub fn change_directory(dir: BorrowedFd<'_>) -> io::Result<()> {
    libbreenix::process::fchdir(descriptor(dir)).map_err(os_error)
}
