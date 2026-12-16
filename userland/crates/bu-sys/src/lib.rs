//! Process and I/O support for Breenix userland commands.

pub use libbreenix::accounts;
pub use libbreenix::fs::{access, R_OK, W_OK, X_OK};
pub use libbreenix::fs::{S_IFBLK, S_IFCHR, S_IFIFO};
mod system;
mod scratch;
pub use scratch::ScratchFile;
mod pattern;
pub use pattern::BasicPattern;
pub mod configuration;
pub use libbreenix::signal as signals;
pub use libbreenix::termios::{self, Termios};
use libbreenix::{error::Error, types::Fd};
pub use libbreenix::{time::clock_settime, types::Timespec};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::process::ExitCode;
pub use system::*;

/// Set access and modification times as (seconds, nanoseconds) since the epoch.
pub fn set_file_times(
    path: &std::path::Path,
    accessed: (i64, i64),
    modified: (i64, i64),
    no_follow: bool,
) -> io::Result<()> {
    use libbreenix::types::Timespec;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const AT_FDCWD: i32 = -100;
    const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    extern "C" {
        fn utimensat(
            dir: i32,
            path: *const std::ffi::c_char,
            times: *const Timespec,
            flags: i32,
        ) -> i32;
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let times = [accessed, modified].map(|(tv_sec, tv_nsec)| Timespec { tv_sec, tv_nsec });
    let flags = if no_follow { AT_SYMLINK_NOFOLLOW } else { 0 };
    // SAFETY: the terminated path and both C-layout timespecs outlive the call.
    if unsafe { utimensat(AT_FDCWD, path.as_ptr(), times.as_ptr(), flags) } == -1 {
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
    termios::isatty(descriptor(fd))
}

/// Probe an argument supplied by the caller, which may name a closed descriptor.
pub fn isatty_fd(fd: u32) -> bool {
    termios::isatty(Fd::from_raw(fd.into()))
}

pub fn terminal_columns(fd: BorrowedFd<'_>) -> Option<u16> {
    termios::get_winsize(descriptor(fd))
        .ok()
        .map(|ws| ws.ws_col)
}

pub fn tcgetattr(fd: BorrowedFd<'_>) -> Result<Termios, Error> {
    let mut attrs = Termios::default();
    termios::tcgetattr(descriptor(fd), &mut attrs)?;
    Ok(attrs)
}

pub fn tcsetattr(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> Result<(), Error> {
    termios::tcsetattr(descriptor(fd), action, attrs)
}

const SIGPIPE: i32 = 13;
const SIG_DFL: usize = 0;
const SIG_ERR: usize = usize::MAX;
const STDOUT_FILENO: i32 = 1;

extern "C" {
    fn signal(number: i32, handler: usize) -> usize;
    fn write(fd: i32, buffer: *const u8, count: usize) -> isize;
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

/// Write to fd 1 and propagate descriptor errors to the command.
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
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
pub fn finish(name: &str, result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{name}: {error}");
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
    const O_NONBLOCK: i32 = 0x800;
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
pub fn prepare_case_child(command: &mut std::process::Command, caps: &'static [(Resource, u64)]) {
    use std::os::unix::process::CommandExt;
    use std::ptr::{null, null_mut};

    // SAFETY: the callback uses stack storage, setsid and prlimit syscall
    // wrappers and raw OS errors only, with no allocation or locks after fork.
    unsafe {
        command.pre_exec(move || {
            // Drop the caller's terminal. The child still leads its own group for cleanup.
            if setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for &(resource, cap) in caps {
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

#[cfg(feature = "bench")]
pub mod bench;
#[cfg(feature = "bench")]
mod bench_dir;
pub mod datetime;
mod directory;
pub use directory::{directory_names, Entry};
pub use libbreenix::fs::Stat;

mod file_status;
pub use file_status::{
    fstatfs, group_name, mode_string, mounts, owner_name, statfs, Mount, Statfs,
};

/// Wait for any child. For commands that own all children of the process.
pub fn wait_any(block: bool) -> io::Result<Option<(u32, std::process::ExitStatus)>> {
    use std::os::unix::process::ExitStatusExt;
    extern "C" {
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    }
    let options = if block { 0 } else { libbreenix::process::WNOHANG };
    loop {
        let mut status = 0;
        // SAFETY: status is writable throughout the call.
        match unsafe { waitpid(-1, &mut status, options) } {
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            0 => return Ok(None),
            pid => return Ok(Some((pid as u32, std::process::ExitStatus::from_raw(status)))),
        }
    }
}
