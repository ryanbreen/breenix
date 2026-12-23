//! Process and I/O support for Breenix userland commands.

/// Overwrite secret bytes or words even when the buffer is about to be freed.
pub fn wipe<T: Copy + Default>(buffer: &mut [T]) {
    for slot in buffer {
        // SAFETY: the mutable slice yields a valid, aligned &mut T.
        // Copy rules out destructors that a volatile store would bypass.
        unsafe { std::ptr::write_volatile(slot, T::default()) };
    }
}

/// The OS string made of exactly these bytes. On the Unix targets this crate
/// builds for, names, arguments, and environment values are byte strings, so
/// the conversion keeps each byte as it is.
pub fn os_string(bytes: Vec<u8>) -> std::ffi::OsString {
    std::os::unix::ffi::OsStringExt::from_vec(bytes)
}

/// The OS string slice made of exactly these bytes, as for [`os_string`].
pub fn os_str(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}

pub mod accounts;
mod calls;
pub mod configuration;
pub mod console;
pub mod cpu;
pub mod disk;
mod unmount;
pub use unmount::unmount;
pub mod errno;
mod file_status;
#[cfg(target_os = "linux")]
pub use file_status::birth_time;
pub mod handlers;
pub mod icmp;
pub mod icmp6;
pub mod klog;
pub mod loopdev;
pub mod namespace;
pub mod netcfg;
pub mod nis;
pub mod acl;
pub mod persona;
pub mod privilege;
pub mod procctl;
pub mod procinfo;
pub mod sched;
pub mod swap;
pub mod sysinfo;
pub mod trace;
pub mod tunnel;
pub mod util;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub mod utmpx;
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub use file_status::mounts;
pub use file_status::Mount;
#[cfg(target_os = "breenix")]
pub use file_status::{fstatfs, statfs};
mod mode;
mod os;
mod tcp;
mod types;
#[cfg(target_os = "macos")]
pub use os::abi::disable_atime_updates;
pub use tcp::connect_bound;
#[cfg(not(target_os = "breenix"))]
pub type Mode = os::abi::Mode;
pub use mode::mode_string;
pub use types::*;
mod pager;
mod residency;
pub use residency::resident_pages;
mod scratch;
pub mod screen;
pub mod storage;
pub mod server;
pub mod shell;
mod stdio;
#[cfg(not(target_os = "breenix"))]
#[cfg_attr(target_os = "freebsd", path = "xattr/freebsd.rs")]
pub mod xattr;
pub use scratch::ScratchFile;
use std::io::{self, Write};
use std::process::ExitCode;
pub use stdio::{preserve_sigpipe, restore_sigpipe, stderr, stdin, stdout_ready};

mod pipe;
pub use pipe::{descriptor_path, inherit_pipe, PipeOperand};

#[cfg(any(target_os = "breenix", target_os = "linux"))]
include!("legacy.rs");
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub use os::posix::*;

pub use signal::{Signal, SignalSet};
pub use terminal::Termios;
pub fn terminal_columns(fd: std::os::fd::BorrowedFd<'_>) -> Option<u16> {
    terminal::window_size(fd).ok().map(|ws| ws.ws_col)
}

/// stty(1)'s iutf8, the same bit on Breenix, Linux, macOS, and FreeBSD.
const IUTF8: u32 = 0x4000;

/// Set whether the terminal's line editing erases whole UTF-8 characters.
pub fn set_utf8_input(fd: std::os::fd::BorrowedFd<'_>, on: bool) -> io::Result<()> {
    let mut attributes = terminal_attributes(fd)?;
    if on {
        attributes.c_iflag |= IUTF8;
    } else {
        attributes.c_iflag &= !IUTF8;
    }
    set_terminal_attributes(fd, terminal::TCSADRAIN, &attributes)
}

/// Replace one signal's action, restarting interrupted calls as signal(3)
/// does, and return the previous one. This is async-signal-safe, for use in
/// handlers and between fork and exec.
fn set_disposition(number: i32, handler: Handler) -> io::Result<signal::Sigaction> {
    let next = signal::Sigaction {
        handler,
        flags: signal::SA_RESTART,
        ..Default::default()
    };
    let mut old = signal::Sigaction::default();
    signal::sigaction(number, Some(&next), Some(&mut old))?;
    Ok(old)
}

/// Use the default SIGPIPE action so an output pipeline can stop its producer.
pub fn default_sigpipe() -> io::Result<()> {
    set_disposition(signal::SIGPIPE, signal::SIG_DFL).map(|_| ())
}

/// Let a filter parent handle EPIPE while its children retain normal SIGPIPE.
pub fn ignore_sigpipe() -> io::Result<()> {
    set_disposition(signal::SIGPIPE, signal::SIG_IGN).map(|_| ())
}

/// Restore waitable child exits even if the invoking shell ignored SIGCHLD.
pub fn default_sigchld() -> io::Result<()> {
    set_disposition(signal::SIGCHLD, signal::SIG_DFL).map(|_| ())
}

/// Write to fd 1 and propagate descriptor errors to the command.
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        extern "C" {
            fn write(fd: i32, buffer: *const u8, count: usize) -> isize;
        }
        const STDOUT_FILENO: i32 = 1;
        stdout_ready()?;
        // SAFETY: write(2) only reads bytes.len() bytes of the live slice.
        // Std's own handle scans and buffers each line, and hides EBADF.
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
    fn getgid() -> u32;
    fn getegid() -> u32;
}

/// The real and effective user IDs of the caller.
pub fn user_ids() -> (u32, u32) {
    // SAFETY: both calls only return an integer and cannot fail. Std does
    // not report the caller's IDs.
    unsafe { (getuid(), geteuid()) }
}

pub fn real_gid() -> u32 {
    // SAFETY: the call only returns an integer and cannot fail. Std does
    // not report the caller's IDs.
    unsafe { getgid() }
}

pub fn effective_gid() -> u32 {
    // SAFETY: the call only returns an integer and cannot fail. Std does
    // not report the caller's IDs.
    unsafe { getegid() }
}

/// Kill a process group created for a child by the caller.
pub fn kill_process_group(leader: u32) -> io::Result<()> {
    let group = i32::try_from(leader)
        .ok()
        .filter(|&id| id > 1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process group ID"))?;
    match signal::kill(-group, signal::SIGKILL) {
        // ESRCH means the group already exited.
        Err(error) if error.raw_os_error() == Some(os::ESRCH) => Ok(()),
        result => result,
    }
}

/// The fcntl(2) commands that exchange one flag word.
#[derive(Clone, Copy)]
enum FlagWord {
    GetDescriptor = os::F_GETFD as isize,
    #[cfg(not(target_os = "breenix"))]
    SetDescriptor = os::abi::F_SETFD as isize,
    GetStatus = os::F_GETFL as isize,
    SetStatus = os::F_SETFL as isize,
}

/// Read or replace a flag word of a descriptor, which may be closed.
fn flag_word(fd: i32, command: FlagWord, value: i32) -> io::Result<i32> {
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    // Our own C library reads the argument as a 64-bit word.
    #[cfg(target_os = "breenix")]
    let value = value as u64;
    // SAFETY: a FlagWord command takes an integer or ignores it, not a pointer,
    // and fcntl(2) checks the number. Std has no descriptor flags.
    let result = unsafe { fcntl(fd, command as i32, value) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

/// Make reads on a case's capture pipe nonblocking.
pub fn nonblocking(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const O_NONBLOCK: i32 = OpenFlags::NONBLOCK as i32;
    let fd = fd.as_raw_fd();
    let flags = flag_word(fd, FlagWord::GetStatus, 0)?;
    flag_word(fd, FlagWord::SetStatus, flags | O_NONBLOCK).map(|_| ())
}

/// Lock or unlock a numeric descriptor, which may be closed.
fn lock_descriptor(fd: i32, operation: i32) -> io::Result<()> {
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    // SAFETY: flock(2) takes two integers and checks both. Std locks only a
    // File it owns, and flock(1) gets a number from its caller.
    if unsafe { flock(fd, operation) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Acquire a nonblocking exclusive lock until the caller closes this file.
pub fn lock_exclusive(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    lock_descriptor(fd.as_raw_fd(), os::LOCK_EX | os::LOCK_NB)
}

/// Return the raw privilege check result without requesting a reboot.
#[cfg(target_os = "breenix")]
pub fn reboot_probe() -> i64 {
    #[cfg(target_arch = "x86_64")]
    let number = 169;
    #[cfg(target_arch = "aarch64")]
    let number = 142;
    // SAFETY: invalid magic words make this a privilege probe only. No
    // pointer is passed, and the kernel validates privilege before magic.
    (unsafe { libbreenix::syscall::raw::syscall3(number, 0, 0, 0) }) as i64
}

/// Set the watchdog timeout and return the negotiated value, or feed it
/// when no timeout is supplied. Neither request is exposed by std.
pub fn watchdog_ioctl(fd: std::os::fd::BorrowedFd<'_>, timeout: Option<i32>) -> io::Result<i32> {
    use std::os::fd::AsRawFd;
    let mut seconds = timeout.unwrap_or_default();
    let request: u64 = if timeout.is_some() { 0xc0045706 } else { 0x80045705 };
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::syscall::{nr, raw};
        // SAFETY: the descriptor is live, and both watchdog requests take
        // at most one writable int, retained until the syscall returns.
        let rc = unsafe {
            raw::syscall3(
                nr::IOCTL,
                fd.as_raw_fd() as u64,
                request,
                &mut seconds as *mut i32 as u64,
            )
        } as i64;
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc as i32));
        }
    }
    #[cfg(not(target_os = "breenix"))]
    {
        extern "C" {
            #[cfg(target_os = "linux")]
            fn ioctl(fd: i32, request: usize, ...) -> i32;
            #[cfg(not(target_os = "linux"))]
            fn ioctl(fd: i32, request: u64, ...) -> i32;
        }
        // SAFETY: the Linux watchdog API takes an int pointer. The file
        // and the pointed-to integer are live throughout the synchronous call.
        if unsafe { ioctl(fd.as_raw_fd(), request as _, &mut seconds as *mut i32) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(seconds)
}
