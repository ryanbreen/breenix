//! Process and I/O support for Breenix userland commands.

pub mod configuration;
pub mod errno;
mod file_status;
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub use file_status::mounts;
pub use file_status::Mount;
#[cfg(target_os = "breenix")]
pub use file_status::{fstatfs, statfs};
mod mode;
mod os;
mod types;
#[cfg(not(target_os = "breenix"))]
pub type Mode = os::abi::Mode;
pub use mode::mode_string;
pub use types::*;
mod pager;
mod scratch;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "breenix"))]
pub mod screen;
mod stdio;
pub use scratch::ScratchFile;
use std::io::{self, Write};
use std::process::ExitCode;
pub use stdio::{preserve_sigpipe, restore_sigpipe, stderr, stdin, stdout_ready};

/// Make a pipe reader available as a file operand in the next child.
/// Keep the reader alive through spawn, then drop it before feeding the pipe.
pub fn inherit_pipe(reader: &io::PipeReader) -> io::Result<String> {
    use std::os::fd::AsRawFd;
    let fd = reader.as_raw_fd();
    launch::inherit(fd, false)?;
    #[cfg(target_os = "breenix")]
    let directory = "/proc/self/fd";
    #[cfg(not(target_os = "breenix"))]
    let directory = "/dev/fd";
    Ok(format!("{directory}/{fd}"))
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
include!("legacy.rs");
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub use os::posix::*;

pub use signal::{Signal, SignalSet};
pub use terminal::Termios;
pub fn terminal_columns(fd: std::os::fd::BorrowedFd<'_>) -> Option<u16> {
    terminal::window_size(fd).ok().map(|ws| ws.ws_col)
}

const SIGPIPE: i32 = signal::SIGPIPE;
#[cfg(target_os = "breenix")]
const SIG_DFL: usize = 0;
#[cfg(target_os = "breenix")]
const SIG_ERR: usize = usize::MAX;
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
use os::abi::{SIG_DFL, SIG_ERR};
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
    if unsafe { kill(-group, signal::SIGKILL) } == 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        // ESRCH means the group already exited.
        if error.raw_os_error() == Some(os::ESRCH) {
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
    use os::{F_GETFL, F_SETFL};
    use std::os::fd::AsRawFd;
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
    use os::{LOCK_EX, LOCK_NB};
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is borrowed and flock takes no pointer.
    if unsafe { flock(fd.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Restore waitable child exits even if the invoking shell ignored SIGCHLD.
pub fn default_sigchld() -> io::Result<()> {
    // SAFETY: SIG_DFL is a valid disposition for SIGCHLD.
    if unsafe { signal(signal::SIGCHLD, SIG_DFL) } == SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
