//! Process and I/O support for Breenix userland commands.

mod compat;
pub use compat::*;
mod os;
mod types;
pub use types::*;
pub mod signal;
pub use signal::{Signal, SignalSet};
pub mod terminal;
pub use terminal::Termios;
pub mod identity;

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

mod scratch;
mod stdio;
pub use stdio::{stderr, stdin, stdout_ready};
mod system;
pub use scratch::ScratchFile;
#[cfg(target_os = "breenix")]
mod pattern;
#[cfg(target_os = "breenix")]
pub use pattern::BasicPattern;
pub mod configuration;
pub mod launch;
pub mod process;
use libbreenix::{error::Error, types::Fd};

use std::io::{self, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::process::ExitCode;
pub use system::*;

pub fn access(path: impl AsRef<[u8]>, mode: u32) -> io::Result<()> {
    os::fs::access(path, mode).map_err(os_error)
}
pub fn random_bytes(buf: &mut [u8]) -> io::Result<usize> {
    libbreenix::crypto::rand::getrandom_bytes(buf)
        .map_err(|e| io::Error::from_raw_os_error(-e as i32))
}
pub fn clock_settime(clock: u32, t: &Timespec) -> io::Result<()> {
    libbreenix::time::clock_settime(clock, &os::native_time(*t)).map_err(os_error)
}

/// Set access and modification times as (seconds, nanoseconds) since the epoch.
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
pub fn set_link_times_at(
    dir: BorrowedFd<'_>,
    path: &std::ffi::CStr,
    time: Timespec,
) -> io::Result<()> {
    set_times_at(dir.as_raw_fd(), path, [time; 2], true)
}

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

pub fn isatty(fd: BorrowedFd<'_>) -> bool {
    os::tty::isatty(descriptor(fd))
}

/// Probe an argument supplied by the caller, which may name a closed descriptor.
pub fn isatty_fd(fd: u32) -> bool {
    os::tty::isatty(Fd::from_raw(fd.into()))
}

pub fn terminal_columns(fd: BorrowedFd<'_>) -> Option<u16> {
    terminal::window_size(fd).ok().map(|ws| ws.ws_col)
}

pub fn tcgetattr(fd: BorrowedFd<'_>) -> io::Result<Termios> {
    let mut attrs = os::tty::Termios::default();
    os::tty::tcgetattr(descriptor(fd), &mut attrs).map_err(os_error)?;
    Ok(os::attributes(attrs))
}
pub fn tcsetattr(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> io::Result<()> {
    os::tty::tcsetattr(descriptor(fd), action, &os::native_attributes(attrs)).map_err(os_error)
}

const SIGPIPE: i32 = signal::SIGPIPE;
const SIG_DFL: usize = 0;
const SIG_ERR: usize = usize::MAX;
const STDOUT_FILENO: i32 = 1;

extern "C" {
    fn signal(number: i32, handler: usize) -> usize;
    fn write(fd: i32, buffer: *const u8, count: usize) -> isize;
}

/// Poll for a tail follow interval, with no descriptors.
pub fn wait_interval(ns: u64) -> io::Result<()> {
    libbreenix::io::poll_ns(&mut [], Some(ns))
        .map(|_| ())
        .map_err(os_error)
}
pub fn process_gone(pid: i32) -> bool {
    matches!(
        os::signal::kill(pid, 0),
        Err(Error::Os(libbreenix::Errno::ESRCH))
    )
}

/// Use the default SIGPIPE action so an output pipeline can stop its producer.
pub fn default_sigpipe() -> io::Result<()> {
    // SAFETY: SIGPIPE and SIG_DFL are valid for the supported Unix ABIs,
    // which pass the disposition and return value as pointer-sized values.
    if unsafe { signal(SIGPIPE, SIG_DFL) } == SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Let a filter parent handle EPIPE while its children retain normal SIGPIPE.
pub fn ignore_sigpipe() -> io::Result<()> {
    // SAFETY: signal takes a process-wide disposition, with no borrowed data.
    if unsafe { signal(SIGPIPE, signal::SIG_IGN as usize) } == SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Write to fd 1 and propagate descriptor errors to the command.
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        stdout_ready()?;
        // SAFETY: bytes is readable for count bytes for the duration of write.
        let count = unsafe { write(STDOUT_FILENO, bytes.as_ptr(), bytes.len()) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(count as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Finish a command, reporting an I/O error on stderr if possible.
pub fn finish(name: impl AsRef<std::ffi::OsStr>, result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if let Ok(mut out) = stderr() {
                let _ = out
                    .write_all(name.as_ref().as_encoded_bytes())
                    .and_then(|()| writeln!(out, ": {error}"));
            }
            ExitCode::FAILURE
        }
    }
}

extern "C" {
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn getegid() -> u32;
    fn kill(pid: i32, signal: i32) -> i32;
}

/// The real and effective user IDs of the caller.
pub fn user_ids() -> (u32, u32) {
    // SAFETY: these calls take no arguments and return the caller's IDs.
    unsafe { (getuid(), geteuid()) }
}

pub fn effective_gid() -> u32 {
    // SAFETY: getegid takes no arguments and returns the caller's effective GID.
    unsafe { getegid() }
}

/// Kill a process group created for a child by the caller.
pub fn kill_process_group(leader: u32) -> io::Result<()> {
    let group = i32::try_from(leader)
        .ok()
        .filter(|&id| id > 1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process group ID"))?;
    // SAFETY: a negative ID addresses the child's group and SIGKILL takes no pointer.
    if unsafe { kill(-group, 9) } == 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        // ESRCH means the group already exited.
        if error.raw_os_error() == Some(3) {
            Ok(())
        } else {
            Err(error)
        }
    }
}

extern "C" {
    fn fcntl(fd: i32, command: i32, ...) -> i32;
}

/// Make reads on a case's capture pipe nonblocking.
pub fn nonblocking(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    const O_NONBLOCK: i32 = OpenFlags::NONBLOCK as i32;
    let fd = fd.as_raw_fd();
    // SAFETY: the descriptor is borrowed and these commands use no pointer.
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags < 0 || unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

/// Acquire a nonblocking exclusive lock until the caller closes this file.
pub fn lock_exclusive(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    // SAFETY: the descriptor is borrowed and flock takes no pointer.
    if unsafe { flock(fd.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Breenix resource IDs for limits inherited by children.
#[repr(i32)]
#[derive(Clone, Copy)]
pub enum Resource {
    CpuSeconds = 0,
    FileSize = 1,
    ProcessCount = 6,
    AddressSpace = 9,
}

extern "C" {
    fn setsid() -> i32;
    fn prlimit(pid: i32, resource: i32, new: *const [u64; 2], old: *mut [u64; 2]) -> i32;
}

/// Start a detached session and cap both limits before exec, preserving stricter limits.
/// Failure of either step fails the spawn.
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
pub use file_status::{fstatfs, group_name, mode_string, mounts, owner_name, statfs, Mount};

/// Restore waitable child exits even if the invoking shell ignored SIGCHLD.
pub fn default_sigchld() -> io::Result<()> {
    // SAFETY: SIG_DFL is a valid disposition for SIGCHLD.
    if unsafe { signal(signal::SIGCHLD, SIG_DFL) } == SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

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
    use libbreenix::syscall::{nr, raw};
    let mut mask = SignalSet::default();
    mask.insert(Signal::CHLD);
    let old = mask.block()?;
    let result = loop {
        match scan() {
            Ok(Some(done)) => break Ok(done),
            Err(e) => break Err(e),
            Ok(None) => {}
        }
        // SAFETY: the kernel reads one live signal mask, with no output or timeout.
        let ret = unsafe { raw::syscall4(nr::SIGTIMEDWAIT, &mask.0 as *const u64 as u64, 0, 0, 8) };
        if let Err(e) = Error::from_syscall(ret as i64).map_err(os_error) {
            if e.kind() != io::ErrorKind::Interrupted {
                break Err(e);
            }
        }
    };
    old.restore()?;
    result
}

/// Use an already opened directory in the child, including after a rename.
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

pub fn change_directory(dir: BorrowedFd<'_>) -> io::Result<()> {
    libbreenix::process::fchdir(descriptor(dir)).map_err(os_error)
}
