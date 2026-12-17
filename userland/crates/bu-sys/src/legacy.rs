// Breenix and the transitional Linux backend. Included at crate root.
#[cfg(target_os = "linux")]
pub use os::abi::{prepare_case_child, tcgetattr, tcsetattr, Resource};
#[cfg(target_os = "linux")]
pub use os::posix::{
    access, change_directory, child_directory, isatty, isatty_fd, make_node, process_gone,
    random_bytes, set_file_times, set_link_times_at, wait_interval,
};
pub mod identity;
pub mod signal;
pub mod terminal;

// bu-machine depends on this crate. Share the source of its old entry
// points for one wave so the compatibility names cannot form a Cargo cycle.
extern crate self as bu_sys;
#[deprecated(note = "use bu_machine instead (PU2-5 removes these paths)")]
#[path = "../../bu-machine/src/lib.rs"]
mod machine;
#[cfg(target_arch = "x86_64")]
#[expect(deprecated, reason = "PU2-5 removes this compatibility export")]
pub use machine::cpuid;
#[expect(deprecated, reason = "PU2-5 removes this compatibility export")]
pub use machine::{klog, mounts_at, timex, vt};

#[cfg(target_os = "breenix")]
mod pattern;
mod system;
#[cfg(target_os = "breenix")]
pub use pattern::BasicPattern;
pub mod configuration;
pub mod launch;
pub mod process;
use libbreenix::{error::Error, types::Fd};
use std::os::fd::{AsRawFd, BorrowedFd};

pub use system::*;

#[cfg(target_os = "breenix")]
pub fn access(path: impl AsRef<[u8]>, mode: u32) -> io::Result<()> {
    os::fs::access(path, mode).map_err(os_error)
}
#[cfg(target_os = "breenix")]
pub fn random_bytes(buf: &mut [u8]) -> io::Result<usize> {
    libbreenix::crypto::rand::getrandom_bytes(buf)
        .map_err(|e| io::Error::from_raw_os_error(-e as i32))
}
pub fn clock_settime(clock: u32, t: &Timespec) -> io::Result<()> {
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
    // SAFETY: the terminated path and both native timestamps outlive the call.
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
    // SAFETY: the terminated path lives through the call.
    if unsafe { mknod(path.as_ptr(), mode, device) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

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
pub fn tcgetattr(fd: BorrowedFd<'_>) -> io::Result<Termios> {
    let mut attrs = os::tty::Termios::default();
    os::tty::tcgetattr(descriptor(fd), &mut attrs).map_err(os_error)?;
    Ok(os::attributes(attrs))
}
#[cfg(target_os = "breenix")]
pub fn tcsetattr(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> io::Result<()> {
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
    // SAFETY: the callback uses the immutable copy, stack storage, setsid, and prlimit syscall
    // wrappers and raw OS errors only, with no allocation or locks after fork.
    unsafe {
        command.pre_exec(move || {
            // Drop the caller's terminal. The child still leads its own group for cleanup.
            if setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for &(resource, cap) in &caps {
                let mut inherited = [0; 2];
                if prlimit(0, resource as i32, null(), &mut inherited) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let capped = inherited.map(|limit| limit.min(cap));
                if prlimit(0, resource as i32, &capped, null_mut()) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

pub mod datetime;
mod directory;
pub use directory::{directory_names, Entry};

mod file_status;
pub use file_status::{fstatfs, group_name, mounts, owner_name, statfs, Mount};

fn os_error(Error::Os(errno): Error) -> io::Error {
    io::Error::from_raw_os_error(errno as i32)
}

/// Preserve symbolic errno names in command diagnostics that used them.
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
            // SAFETY: the kernel reads one live signal mask, with no output or timeout.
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
    // SAFETY: the closure owns the descriptor and only runs fchdir and
    // converts a raw errno between fork and exec.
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

#[deprecated(note = "use random_bytes")]
pub fn getrandom_bytes(buf: &mut [u8]) -> Result<usize, i64> {
    libbreenix::crypto::rand::getrandom_bytes(buf)
}
#[cfg(feature = "bench")]
#[deprecated(note = "use bbench::bench")]
pub mod bench {
    pub use bbench::bench::*;
}

// These three paths formerly exposed whole backend modules. Keep even
// their low-level names available to branches that still use them.
#[deprecated(note = "use bu_sys::identity for command account lookups")]
pub mod accounts {
    pub use libbreenix::accounts::*;
}
#[deprecated(note = "use bu_sys::signal")]
pub mod signals {
    pub use libbreenix::signal::*;
}
#[deprecated(note = "use bu_sys::terminal and borrowed descriptors")]
pub mod termios {
    pub use libbreenix::termios::*;
    // Top-level tcgetattr now returns the owned record.
    pub use crate::terminal::{cfmakeraw, Termios};
    pub fn tcgetattr(fd: libbreenix::Fd, t: &mut Termios) -> Result<(), libbreenix::error::Error> {
        let mut native = libbreenix::termios::Termios::default();
        libbreenix::termios::tcgetattr(fd, &mut native)?;
        *t = crate::os::attributes(native);
        Ok(())
    }
    pub fn tcsetattr(
        fd: libbreenix::Fd,
        action: i32,
        t: &Termios,
    ) -> Result<(), libbreenix::error::Error> {
        libbreenix::termios::tcsetattr(fd, action, &crate::os::native_attributes(t))
    }
}
