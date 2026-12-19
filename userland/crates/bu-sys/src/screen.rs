//! Unbuffered terminal input and foreground cleanup for screen programs.
use crate::Termios;
use std::{io, os::fd::BorrowedFd, time::Duration};

#[cfg(target_os = "breenix")]
mod backend {
    use super::*;
    use crate::{
        descriptor, os_error,
        terminal::{cfmakeraw, iflag, TCSANOW},
    };
    use libbreenix::{
        io::{poll_events::POLLIN, PollFd},
        process, termios, Fd,
    };

    pub use crate::terminal::{
        cc::{VLNEXT, VMIN, VSTART, VSTOP, VTIME},
        iflag::ICRNL,
        lflag::{ECHO, ECHOE, ECHOK, ECHONL, ICANON, ISIG},
        oflag::{ONLCR, OPOST},
    };
    // Breenix TCGETS profiles from the editor and pager captures.
    pub const BRKINT: u32 = 2;
    pub const ECHOCTL: u32 = 512;
    pub const EXPAND_TABS: u32 = 0x1800;
    pub const VDISCARD: usize = 13;
    pub const DISABLED: u8 = 0;

    pub fn raw(t: &mut Termios) -> io::Result<()> {
        cfmakeraw(t);
        t.c_iflag &= !(1 | BRKINT | 8 | iflag::ISTRIP | iflag::INLCR | iflag::IGNCR);
        t.c_cflag = (t.c_cflag & !(0x30 | 0x100)) | 0x30;
        Ok(())
    }

    pub fn signal_mask() -> io::Result<u64> {
        Ok(u64::MAX)
    }

    pub(crate) fn restore_foreground(number: i32, attrs: &Termios) {
        let fd = Fd::from_raw(number as u64);
        let Ok(group) = process::getpgrp() else {
            return;
        };
        if termios::tcgetpgrp(fd).ok() == Some(group.raw() as i32) {
            let _ = termios::tcsetattr(fd, TCSANOW, &crate::os::native_attributes(attrs));
        }
    }

    pub(crate) fn reraise(sig: i32) {
        if let Ok(pid) = process::getpid() {
            let _ = crate::signal::kill(pid.raw() as i32, sig);
        }
    }

    pub fn discard_input(fd: BorrowedFd<'_>) -> io::Result<()> {
        termios::tcflush(descriptor(fd), termios::TCIFLUSH).map_err(os_error)
    }

    pub fn read_input(fd: BorrowedFd<'_>, buf: &mut [u8]) -> io::Result<usize> {
        libbreenix::io::read(descriptor(fd), buf).map_err(os_error)
    }

    pub fn poll_input(fd: Option<BorrowedFd<'_>>, timeout: Duration) -> io::Result<bool> {
        let mut fds = [PollFd::new(fd.map_or(Fd::STDIN, descriptor), POLLIN)];
        let active = &mut fds[..usize::from(fd.is_some())];
        libbreenix::io::poll_ns(active, Some(timeout.as_nanos() as u64))
            .map(|n| n != 0)
            .map_err(os_error)
    }

    pub fn pager_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
        match libbreenix::io::poll(&mut [PollFd::new(descriptor(fd), POLLIN)], 0) {
            Ok(n) => Ok(n != 0),
            Err(libbreenix::error::Error::Os(libbreenix::Errno::EINTR)) => Ok(false),
            Err(e) => Err(io::Error::other(e.to_string())),
        }
    }
}

#[cfg(not(target_os = "breenix"))]
mod backend {
    use super::*;
    use crate::os::{
        abi,
        posix::{
            checked,
            jobs::{foreground_group, own_group},
        },
    };
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    use crate::terminal as tty;
    #[cfg(target_os = "linux")]
    use abi::tty;
    pub use abi::{
        BRKINT, DISABLED, ECHO, ECHOCTL, ECHOE, ECHOK, ECHONL, EXPAND_TABS, ICANON, ICRNL, ISIG,
        ONLCR, OPOST, VDISCARD, VLNEXT, VMIN, VSTART, VSTOP, VTIME,
    };
    use std::{fs::File, io::Read, os::fd::AsRawFd};

    #[cfg(not(target_os = "macos"))]
    pub use abi::signals::signal_mask;
    #[cfg(target_os = "macos")]
    pub fn signal_mask() -> io::Result<u64> {
        // The same 31 signals representable by notifications::native.
        Ok(i32::MAX as u64)
    }

    pub fn raw(t: &mut Termios) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        tty::cfmakeraw(t);
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        tty::cfmakeraw(t)?;
        t.c_cc[VMIN] = 1;
        t.c_cc[VTIME] = 0;
        Ok(())
    }

    /// Called from a signal handler or atexit. A numeric snapshot must
    /// still refer to our foreground terminal before we change its modes.
    pub(crate) fn restore_foreground(fd: i32, attrs: &Termios) {
        if foreground_group(fd) == own_group() {
            let _ = tty::set_number(fd, abi::TCSANOW, attrs);
        }
    }

    pub(crate) fn reraise(sig: i32) {
        let _ = crate::signal::kill(std::process::id() as i32, sig);
    }

    pub fn discard_input(fd: BorrowedFd<'_>) -> io::Result<()> {
        extern "C" {
            fn tcflush(fd: i32, selector: i32) -> i32;
        }
        // SAFETY: tcflush(3) takes the number of a live descriptor and a
        // selector. Std cannot discard terminal input.
        checked(unsafe { tcflush(fd.as_raw_fd(), abi::TCIFLUSH) })
    }

    /// A buffered stdin read could hide the next keystroke from poll.
    pub fn read_input(fd: BorrowedFd<'_>, buf: &mut [u8]) -> io::Result<usize> {
        File::from(fd.try_clone_to_owned()?).read(buf)
    }

    pub fn poll_input(fd: Option<BorrowedFd<'_>>, timeout: Duration) -> io::Result<bool> {
        // Round up so a sub-millisecond remainder cannot turn into a busy poll.
        let ms = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
        match fd {
            #[cfg(target_os = "macos")]
            Some(fd) if crate::isatty(fd) => tty::poll_keys(fd, timeout),
            Some(fd) => tty::poll_terminal(fd, None, false, ms).map(|r| r.0),
            None => tty::poll_empty(ms).map(|()| false),
        }
    }

    pub fn pager_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
        match poll_input(Some(fd), Duration::ZERO) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
            result => result,
        }
    }
}
pub use backend::*;
