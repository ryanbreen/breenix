//! Linux terminal interfaces for script and the replay supervisor.
use super::*;
use crate::terminal::{Termios, Winsize};
use std::{
    fs::File,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd},
    ptr,
};

// termios(3), Linux LP64. terminal_modes uses stty on the same slave
// before and after cfmakeraw. Zero-initialize the unused control slots.
#[repr(C)]
#[derive(Default)]
struct Attributes {
    input: u32,
    output: u32,
    control: u32,
    local: u32,
    line: u8,
    chars: [u8; NCCS],
    ispeed: u32,
    ospeed: u32,
}

impl From<&Termios> for Attributes {
    fn from(t: &Termios) -> Self {
        Self {
            input: t.c_iflag,
            output: t.c_oflag,
            control: t.c_cflag,
            local: t.c_lflag,
            line: t.c_line,
            chars: t.c_cc,
            ispeed: t.c_ispeed,
            ospeed: t.c_ospeed,
        }
    }
}
impl From<Attributes> for Termios {
    fn from(t: Attributes) -> Self {
        Self {
            c_iflag: t.input,
            c_oflag: t.output,
            c_cflag: t.control,
            c_lflag: t.local,
            c_line: t.line,
            c_cc: t.chars,
            c_ispeed: t.ispeed,
            c_ospeed: t.ospeed,
        }
    }
}

// TIOCGWINSZ(2const), four unsigned shorts, tested by terminal_modes.
type Size = [u16; 4];
extern "C" {
    #[link_name = "tcgetattr"]
    fn get(fd: i32, attrs: *mut Attributes) -> i32;
    #[link_name = "tcsetattr"]
    fn set(fd: i32, action: i32, attrs: *const Attributes) -> i32;
    #[link_name = "cfmakeraw"]
    fn raw(attrs: *mut Attributes);
    fn ioctl(fd: i32, request: usize, ...) -> i32;
    fn openpty(
        master: *mut i32,
        slave: *mut i32,
        name: *mut std::ffi::c_char,
        attrs: *const Attributes,
        size: *const Size,
    ) -> i32;
    fn setsid() -> i32;
}

pub fn terminal_attributes(fd: BorrowedFd<'_>) -> io::Result<Termios> {
    let mut t = Attributes::default();
    // SAFETY: get writes only to the live native record.
    checked(unsafe { get(fd.as_raw_fd(), &mut t) })?;
    Ok(t.into())
}

pub fn set_terminal_attributes(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> io::Result<()> {
    set_number(fd.as_raw_fd(), action, attrs)
}

pub(crate) fn set_number(fd: i32, action: i32, attrs: &Termios) -> io::Result<()> {
    // SAFETY: the converted record lives through the call.
    checked(unsafe { set(fd, action, &attrs.into()) })
}

pub fn cfmakeraw(t: &mut Termios) {
    let mut attrs = Attributes::from(&*t);
    // SAFETY: only the private copy is mutated.
    unsafe { raw(&mut attrs) };
    *t = attrs.into();
}

pub fn window_size(fd: BorrowedFd<'_>) -> io::Result<Winsize> {
    let mut size: Size = [0; 4];
    // SAFETY: the ioctl writes one size into the live array.
    checked(unsafe { ioctl(fd.as_raw_fd(), TIOCGWINSZ, &mut size as *mut Size) })?;
    let [ws_row, ws_col, ws_xpixel, ws_ypixel] = size;
    Ok(Winsize {
        ws_row,
        ws_col,
        ws_xpixel,
        ws_ypixel,
    })
}
pub fn set_window_size(fd: BorrowedFd<'_>, w: &Winsize) -> io::Result<()> {
    let size = [w.ws_row, w.ws_col, w.ws_xpixel, w.ws_ypixel];
    // SAFETY: the ioctl reads one size from the live array.
    checked(unsafe { ioctl(fd.as_raw_fd(), TIOCSWINSZ, &size as *const Size) })
}

pub fn terminal_pair() -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty(3) returns two fresh descriptors. No name buffer.
    let pair = unsafe {
        checked(openpty(
            &mut master,
            &mut slave,
            ptr::null_mut(),
            ptr::null(),
            &[24, 80, 0, 0],
        ))?;
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    inherit(master, true)?;
    inherit(slave, true)?;
    Ok(pair)
}

pub fn inherit(fd: i32, close: bool) -> io::Result<()> {
    // SAFETY: fcntl(2) validates fd. Preserve unrelated descriptor flags.
    unsafe {
        let flags = crate::fcntl(fd, F_GETFD);
        checked(flags)?;
        let next = if close {
            flags | FD_CLOEXEC
        } else {
            flags & !FD_CLOEXEC
        };
        checked(crate::fcntl(fd, F_SETFD, next))
    }
}

pub fn start_session() -> io::Result<u64> {
    // SAFETY: setsid(2) takes no arguments.
    let id = unsafe { setsid() };
    checked(id)?;
    Ok(id as u64)
}

fn controlling(fd: i32, takeover: bool) -> io::Result<()> {
    // SAFETY: TIOCSCTTY(2const) takes a scalar, no pointer.
    checked(unsafe { ioctl(fd, TIOCSCTTY, i32::from(takeover)) })
}
pub fn session(ctty: bool) -> io::Result<()> {
    start_session()?;
    if ctty {
        controlling(0, true)?;
    }
    Ok(())
}
pub fn controlling_stdout(cmd: &mut Command) {
    // SAFETY: only ioctl and raw error conversion after fork.
    unsafe {
        cmd.pre_exec(|| controlling(1, false));
    }
}

// poll(2), tested by recorder_io on a pipe and a PTY.
extern "C" {
    fn poll(fds: *mut PollFd, count: usize, timeout: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

/// Return master activity, master write readiness, and input activity.
/// A hangup or error also wakes the reader to observe EOF or the error.
pub fn poll_terminal(
    master: BorrowedFd<'_>,
    input: Option<BorrowedFd<'_>>,
    writing: bool,
    timeout_ms: i32,
) -> io::Result<(bool, bool, bool)> {
    let mut fds = [
        PollFd {
            fd: master.as_raw_fd(),
            events: if writing { POLLIN | POLLOUT } else { POLLIN },
            revents: 0,
        },
        PollFd {
            fd: input.map_or(-1, |fd| fd.as_raw_fd()),
            events: POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: the slice and its borrowed descriptors live through poll.
    checked(unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout_ms) })?;
    Ok((
        fds[0].revents & !POLLOUT != 0,
        fds[0].revents & POLLOUT != 0,
        fds[1].revents != 0,
    ))
}

pub fn pty_closed(error: &io::Error) -> bool {
    error.raw_os_error() == Some(EIO)
}

pub(crate) fn poll_empty(timeout: i32) -> io::Result<()> {
    // SAFETY: poll(2) accepts a null array when nfds is 0.
    checked(unsafe { poll(std::ptr::null_mut(), 0, timeout) })
}
