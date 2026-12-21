//! Linux terminal interfaces for script and the replay supervisor.
use super::*;
use crate::launch::inherit;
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
    // SAFETY: tcgetattr(3) writes one record of the host's layout to the
    // exclusive local. Std has no terminal modes.
    checked(unsafe { get(fd.as_raw_fd(), &mut t) })?;
    Ok(t.into())
}

pub fn set_terminal_attributes(fd: BorrowedFd<'_>, action: i32, attrs: &Termios) -> io::Result<()> {
    set_number(fd.as_raw_fd(), action, attrs)
}

pub(crate) fn set_number(fd: i32, action: i32, attrs: &Termios) -> io::Result<()> {
    // SAFETY: tcsetattr(3) only reads the converted record, which lives until
    // the end of the statement. Std has no terminal modes.
    checked(unsafe { set(fd, action, &attrs.into()) })
}

pub fn cfmakeraw(t: &mut Termios) {
    let mut attrs = Attributes::from(&*t);
    // SAFETY: cfmakeraw(3) updates one initialized record of the host's
    // layout. Std has no terminal modes.
    unsafe { raw(&mut attrs) };
    *t = attrs.into();
}

pub fn window_size(fd: BorrowedFd<'_>) -> io::Result<Winsize> {
    let mut size: Size = [0; 4];
    // SAFETY: TIOCGWINSZ writes four 16-bit words to the exclusive array. Std
    // does not report a terminal's size.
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
    // SAFETY: TIOCSWINSZ only reads four 16-bit words of the live array. Std
    // cannot set a terminal's size.
    checked(unsafe { ioctl(fd.as_raw_fd(), TIOCSWINSZ, &size as *const Size) })
}

pub fn terminal_pair() -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty(3) writes two numbers to separate locals and reads one
    // live size. The null pointers omit the name and the modes. Std has no
    // terminals.
    checked(unsafe {
        openpty(
            &mut master,
            &mut slave,
            ptr::null_mut(),
            ptr::null(),
            &[24, 80, 0, 0],
        )
    })?;
    // SAFETY: the call succeeded, so both are new descriptors with no other
    // owner. Std takes ownership of a number only through this call.
    let pair = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    inherit(master, true)?;
    inherit(slave, true)?;
    Ok(pair)
}

pub fn start_session() -> io::Result<u64> {
    // SAFETY: setsid(2) only returns an integer. Std cannot start a session
    // in the running process.
    let id = unsafe { setsid() };
    checked(id)?;
    Ok(id as u64)
}

fn controlling(fd: i32, takeover: bool) -> io::Result<()> {
    // SAFETY: TIOCSCTTY(2const) takes an integer, not a pointer. Std cannot
    // set a controlling terminal.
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
    // SAFETY: the callback captures no state and makes one ioctl system call,
    // so it neither allocates nor takes a lock after the fork. Std cannot set a
    // child's terminal.
    unsafe { cmd.pre_exec(|| controlling(1, false)) };
}

// poll(2), tested by recorder_io on a pipe and a PTY.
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
    wait_ready(&mut fds, timeout_ms)?;
    Ok((
        fds[0].revents & !POLLOUT != 0,
        fds[0].revents & POLLOUT != 0,
        fds[1].revents != 0,
    ))
}

pub fn pty_closed(error: &io::Error) -> bool {
    error.raw_os_error() == Some(EIO)
}

/// Wait until a terminal accepts output. Typed input does not end the wait,
/// as it does in poll_terminal.
pub fn poll_output(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<bool> {
    let mut fds = [PollFd {
        fd: fd.as_raw_fd(),
        events: POLLOUT,
        revents: 0,
    }];
    wait_ready(&mut fds, timeout_ms)?;
    Ok(fds[0].revents & POLLOUT != 0)
}

/// Wait for input on any of a set of listening sockets.
pub fn poll_inputs(input: &[BorrowedFd<'_>], timeout_ms: i32) -> io::Result<Vec<bool>> {
    let mut fds: Vec<_> = input
        .iter()
        .map(|fd| PollFd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        })
        .collect();
    wait_ready(&mut fds, timeout_ms)?;
    Ok(fds.iter().map(|fd| fd.revents != 0).collect())
}

/// Wait until a reader has input, hangs up, or fails, or a writer accepts
/// output, or the timeout passes (no timeout when negative). A descriptor in both
/// lists is one poll(2) entry.
pub fn poll_any(
    readers: &[BorrowedFd<'_>],
    writers: &[BorrowedFd<'_>],
    timeout_ms: i32,
) -> io::Result<()> {
    let mut fds: Vec<PollFd> = Vec::new();
    let wanted = readers.iter().map(|fd| (fd, POLLIN));
    for (fd, events) in wanted.chain(writers.iter().map(|fd| (fd, POLLOUT))) {
        match fds.iter_mut().find(|entry| entry.fd == fd.as_raw_fd()) {
            Some(entry) => entry.events |= events,
            None => fds.push(PollFd {
                fd: fd.as_raw_fd(),
                events,
                revents: 0,
            }),
        }
    }
    wait_ready(&mut fds, timeout_ms)
}

pub(crate) fn poll_empty(timeout: i32) -> io::Result<()> {
    wait_ready(&mut [], timeout)
}

/// Wait for an event. poll(2) skips an entry with a negative descriptor.
fn wait_ready(fds: &mut [PollFd], timeout: i32) -> io::Result<()> {
    extern "C" {
        fn poll(fds: *mut PollFd, count: usize, timeout: i32) -> i32;
    }
    // SAFETY: poll(2) reads and updates fds.len() records of the exclusive
    // slice, and a signal handler cannot reach them. Std cannot wait for a
    // descriptor.
    checked(unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout) })
}

// ioctl_console(2), TIOCLINUX. These three operations take one byte.
pub fn console_blank(fd: BorrowedFd<'_>, action: &str) -> io::Result<i32> {
    let code: u8 = match action {
        "force" => 14,
        "poke" => 4,
        "" => 15,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    // SAFETY: the subcode is valid for the duration of this synchronous call.
    let result = unsafe { ioctl(fd.as_raw_fd(), 0x541c, &code as *const u8) };
    checked(result)?;
    Ok(result)
}
