//! Terminal state is copied by field. The kernel's shorter ioctl record stays private.
#[cfg(target_os = "linux")]
pub use crate::os::abi::tty::{
    cfmakeraw, console_blank, poll_any, poll_inputs, poll_output, poll_terminal, pty_closed,
    set_window_size, window_size,
};
#[cfg(target_os = "linux")]
pub use crate::os::posix::flags::*;
#[cfg(target_os = "breenix")]
use crate::{
    descriptor,
    os::{self, tty},
    os_error,
};
#[cfg(target_os = "breenix")]
pub use libbreenix::pty::O_NOCTTY;
#[cfg(target_os = "breenix")]
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

#[cfg(target_os = "breenix")]
pub use tty::{cc, iflag, lflag, oflag, TCSADRAIN, TCSAFLUSH, TCSANOW};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Termios {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; cc::NCCS],
    pub c_ispeed: u32,
    pub c_ospeed: u32,
}

#[cfg(target_os = "breenix")]
pub fn cfmakeraw(t: &mut Termios) {
    let mut native = os::native_attributes(t);
    tty::cfmakeraw(&mut native);
    *t = os::attributes(native);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Winsize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

#[cfg(target_os = "breenix")]
pub fn window_size(fd: BorrowedFd<'_>) -> io::Result<Winsize> {
    let w = tty::get_winsize(descriptor(fd)).map_err(os_error)?;
    Ok(Winsize {
        ws_row: w.ws_row,
        ws_col: w.ws_col,
        ws_xpixel: w.ws_xpixel,
        ws_ypixel: w.ws_ypixel,
    })
}
#[cfg(target_os = "breenix")]
pub fn set_window_size(fd: BorrowedFd<'_>, w: &Winsize) -> io::Result<()> {
    tty::set_winsize(
        descriptor(fd),
        &tty::Winsize {
            ws_row: w.ws_row,
            ws_col: w.ws_col,
            ws_xpixel: w.ws_xpixel,
            ws_ypixel: w.ws_ypixel,
        },
    )
    .map_err(os_error)
}

/// Wait until a reader has input, hangs up, or fails, or a writer accepts
/// output, or the timeout passes (no timeout when negative). A descriptor in both
/// lists is one poll entry.
#[cfg(target_os = "breenix")]
pub fn poll_any(
    readers: &[BorrowedFd<'_>],
    writers: &[BorrowedFd<'_>],
    timeout_ms: i32,
) -> io::Result<()> {
    use libbreenix::io::{
        poll_events::{POLLIN, POLLOUT},
        PollFd,
    };
    let mut fds: Vec<PollFd> = Vec::new();
    let wanted = readers.iter().map(|&fd| (fd, POLLIN));
    for (fd, events) in wanted.chain(writers.iter().map(|&fd| (fd, POLLOUT))) {
        match fds.iter_mut().find(|entry| entry.fd == fd.as_raw_fd()) {
            Some(entry) => entry.events |= events,
            None => fds.push(PollFd::new(descriptor(fd), events)),
        }
    }
    libbreenix::io::poll_ns(
        &mut fds,
        u64::try_from(timeout_ms).ok().map(|ms| ms * 1_000_000),
    )
    .map(drop)
    .map_err(os_error)
}

/// Wait for input on any of a set of listening sockets.
#[cfg(target_os = "breenix")]
pub fn poll_inputs(input: &[BorrowedFd<'_>], timeout_ms: i32) -> io::Result<Vec<bool>> {
    use libbreenix::io::{poll_events::POLLIN, PollFd};
    let mut fds: Vec<_> = input
        .iter()
        .map(|&fd| PollFd::new(descriptor(fd), POLLIN))
        .collect();
    libbreenix::io::poll_ns(
        &mut fds,
        u64::try_from(timeout_ms).ok().map(|ms| ms * 1_000_000),
    )
    .map_err(os_error)?;
    Ok(fds.iter().map(|fd| fd.revents != 0).collect())
}
