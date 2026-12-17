//! macOS terminal boundary. The native speed and flag words are wider
//! than the public fields. Reject unrepresentable state before editing it.
use super::{abi, checked};
use std::{
    ffi::{c_char, CStr, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
};

pub use abi::{TCSADRAIN, TCSAFLUSH, TCSANOW};
pub mod lflag {
    pub use super::abi::{ECHO, ECHOE, ECHOK, ICANON};
}
pub mod iflag {
    pub use super::abi::IGNBRK;
}
pub mod cc {
    // Capacity of the owned Termios, including the unused tail.
    pub const NCCS: usize = 32;
    pub use super::abi::VEOF;
}

extern "C" {
    fn posix_openpt(flags: i32) -> i32;
    fn grantpt(fd: i32) -> i32;
    fn unlockpt(fd: i32) -> i32;
    fn ptsname_r(fd: i32, buf: *mut c_char, len: usize) -> i32;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn poll(fds: *mut abi::PollFd, count: u32, timeout: i32) -> i32;
    #[link_name = "tcgetattr"]
    fn get(fd: i32, attrs: *mut abi::Attributes) -> i32;
    #[link_name = "tcsetattr"]
    fn set(fd: i32, action: i32, attrs: *const abi::Attributes) -> i32;
    #[link_name = "cfmakeraw"]
    fn raw(attrs: *mut abi::Attributes);
}

pub fn terminal_pair() -> io::Result<(File, File)> {
    let mut name = [0u8; 1024];
    // SAFETY: grantpt(3). Own the master before any fallible setup and use
    // the reentrant name function with the exact buffer capacity.
    let master = unsafe {
        let fd = posix_openpt(abi::O_RDWR | abi::O_NOCTTY);
        checked(fd)?;
        let file = File::from_raw_fd(fd);
        checked(grantpt(fd))?;
        checked(unlockpt(fd))?;
        checked(ptsname_r(fd, name.as_mut_ptr().cast(), name.len()))?;
        file
    };
    let path = CStr::from_bytes_until_nul(&name).map_err(|_| io::ErrorKind::InvalidData)?;
    let slave = File::options()
        .read(true)
        .write(true)
        .custom_flags(abi::O_NOCTTY)
        .open(OsStr::from_bytes(path.to_bytes()))?;
    // posix_openpt documents only RDWR and NOCTTY. Duplicate through
    // std so neither endpoint survives exec of the recorded command.
    Ok((master.try_clone()?, slave))
}

pub(super) fn controlling(fd: i32) -> io::Result<()> {
    // SAFETY: tty(4) TIOCSCTTY takes no argument.
    checked(unsafe { ioctl(fd, abi::TIOCSCTTY, 0i32) })
}

// tty(4), session_size checks both ends and stty's row and column order.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Winsize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}
pub fn window_size(fd: BorrowedFd<'_>) -> io::Result<Winsize> {
    let mut w = Winsize::default();
    // SAFETY: the request writes one live winsize.
    checked(unsafe { ioctl(fd.as_raw_fd(), abi::TIOCGWINSZ, &mut w) })?;
    Ok(w)
}
pub fn set_window_size(fd: BorrowedFd<'_>, w: &Winsize) -> io::Result<()> {
    // SAFETY: the request reads one live winsize.
    checked(unsafe { ioctl(fd.as_raw_fd(), abi::TIOCSWINSZ, w) })
}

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
impl Termios {
    fn native(&self) -> abi::Attributes {
        let mut v = abi::Attributes {
            input: self.c_iflag.into(),
            output: self.c_oflag.into(),
            control: self.c_cflag.into(),
            local: self.c_lflag.into(),
            ispeed: self.c_ispeed.into(),
            ospeed: self.c_ospeed.into(),
            ..Default::default()
        };
        v.chars.copy_from_slice(&self.c_cc[..20]);
        v
    }
    fn from_native(v: abi::Attributes) -> io::Result<Self> {
        let word = |n: u64| u32::try_from(n).map_err(|_| io::ErrorKind::InvalidData);
        let mut t = Self {
            c_iflag: word(v.input)?,
            c_oflag: word(v.output)?,
            c_cflag: word(v.control)?,
            c_lflag: word(v.local)?,
            c_ispeed: word(v.ispeed)?,
            c_ospeed: word(v.ospeed)?,
            ..Default::default()
        };
        t.c_cc[..v.chars.len()].copy_from_slice(&v.chars);
        Ok(t)
    }
}
pub fn terminal_attributes(fd: BorrowedFd<'_>) -> io::Result<Termios> {
    let mut v = abi::Attributes::default();
    // SAFETY: tcgetattr(3) writes one native record.
    checked(unsafe { get(fd.as_raw_fd(), &mut v) })?;
    Termios::from_native(v)
}
pub fn set_terminal_attributes(fd: BorrowedFd<'_>, action: i32, t: &Termios) -> io::Result<()> {
    set_number(fd.as_raw_fd(), action, t)
}

pub(crate) fn set_number(fd: i32, action: i32, t: &Termios) -> io::Result<()> {
    // SAFETY: the converted record lives through tcsetattr(3).
    checked(unsafe { set(fd, action, &t.native()) })?;
    // termios(4) PENDIN. Switching back to canonical input on this host
    // leaves reprocessing pending until the next readiness check. Let the
    // line discipline process it without reading or flushing queued bytes.
    if t.c_lflag & abi::ICANON != 0 {
        let mut p = abi::PollFd {
            fd,
            events: abi::POLLIN,
            revents: 0,
        };
        // SAFETY: one live descriptor record, with no wait.
        checked(unsafe { poll(&mut p, 1, 0) })?;
    }
    Ok(())
}
pub fn cfmakeraw(t: &mut Termios) -> io::Result<()> {
    let mut v = t.native();
    // SAFETY: cfmakeraw(3) mutates only the local record.
    unsafe { raw(&mut v) };
    let mut modes = Termios::from_native(v)?;
    // Darwin also enables IGNBRK and clears the erase and kill echo
    // preferences. Match the recorder's raw profile across hosts.
    modes.c_iflag &= !abi::IGNBRK;
    modes.c_lflag |= t.c_lflag & (abi::ECHOE | abi::ECHOK);
    *t = modes;
    Ok(())
}

/// Return master activity, master writability, and input activity. Hangup
/// counts as activity so the reader can drain the last bytes and see EOF.
pub fn poll_terminal(
    master: BorrowedFd<'_>,
    input: Option<BorrowedFd<'_>>,
    write: bool,
    timeout_ms: i32,
) -> io::Result<(bool, bool, bool)> {
    use abi::{PollFd, POLLIN, POLLOUT};
    let mut fds = [
        PollFd {
            fd: master.as_raw_fd(),
            events: POLLIN | if write { POLLOUT } else { 0 },
            revents: 0,
        },
        PollFd {
            fd: input.map_or(-1, |f| f.as_raw_fd()),
            events: POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: poll(2) has two live records and ignores negative fds.
    checked(unsafe { poll(fds.as_mut_ptr(), 2, timeout_ms) })?;
    Ok((
        fds[0].revents & !POLLOUT != 0,
        fds[0].revents & POLLOUT != 0,
        fds[1].revents != 0,
    ))
}

pub(crate) fn poll_empty(timeout: i32) -> io::Result<()> {
    // SAFETY: poll(2) accepts a null array when nfds is 0.
    checked(unsafe { poll(std::ptr::null_mut(), 0, timeout) })
}
