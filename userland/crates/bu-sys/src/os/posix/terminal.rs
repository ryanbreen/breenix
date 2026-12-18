//! BSD terminal boundary. On macOS, the native speed and flag words are wider
//! than the public fields. Reject unrepresentable state before editing it.
use super::{abi, checked};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

pub use super::flags::*;
pub use abi::NATIVE_NCCS;
#[cfg(target_os = "macos")]
use std::{
    ffi::{c_char, CStr, OsStr},
    fs::File,
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
};

extern "C" {
    #[cfg(target_os = "macos")]
    fn posix_openpt(flags: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn grantpt(fd: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn unlockpt(fd: i32) -> i32;
    #[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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
        #[cfg(target_os = "macos")]
        let native = u64::from;
        #[cfg(target_os = "freebsd")]
        let native = std::convert::identity;
        let mut v = abi::Attributes {
            input: native(self.c_iflag),
            output: native(self.c_oflag),
            control: native(self.c_cflag),
            local: native(self.c_lflag),
            ispeed: native(self.c_ispeed),
            ospeed: native(self.c_ospeed),
            ..Default::default()
        };
        v.chars.copy_from_slice(&self.c_cc[..abi::NATIVE_NCCS]);
        v
    }
    fn from_native(v: abi::Attributes) -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        let word = |n: u64| u32::try_from(n).map_err(|_| io::ErrorKind::InvalidData);
        #[cfg(target_os = "freebsd")]
        let word = |n: u32| Ok::<_, io::Error>(n);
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
    // The PTY driver owns EXTPROC independently of tcsetattr. Do not
    // request a PTY-specific operation on ordinary mode updates.
    #[cfg(target_os = "macos")]
    let previous = terminal_attributes(fd)?;
    set_number(fd.as_raw_fd(), action, t)?;
    #[cfg(target_os = "macos")]
    if (previous.c_lflag ^ t.c_lflag) & abi::EXTPROC != 0 {
        let enabled = i32::from(t.c_lflag & abi::EXTPROC != 0);
        // SAFETY: the request reads one live int from the caller.
        checked(unsafe { ioctl(fd.as_raw_fd(), abi::TIOCEXT, &enabled) })?;
    }
    Ok(())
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

// poll(2) does not support some devices. On macOS 27.0.1 an idle
// /dev/tty returned revents 32 while its PTY slave returned 0. A read
// would block the pager before it could observe EOF on piped stdin.
#[cfg(target_os = "macos")]
pub(crate) fn poll_keys(fd: BorrowedFd<'_>, timeout: std::time::Duration) -> io::Result<bool> {
    use std::ptr;
    extern "C" {
        fn pselect(
            nfds: i32,
            read: *mut u32,
            write: *mut u32,
            except: *mut u32,
            timeout: *const abi::Time,
            mask: *const u32,
        ) -> i32;
    }
    // select(2) and pselect(2): fd_set is an array of integer bit fields.
    // controlling_terminal checks idle and readable fds across word boundaries.
    let n = fd.as_raw_fd();
    let nfds = n.checked_add(1).ok_or(io::ErrorKind::InvalidInput)?;
    let word = n as usize / u32::BITS as usize;
    let mut local = [0u32; 32];
    let mut large;
    let bits: &mut [u32] = if word < local.len() {
        &mut local
    } else {
        large = vec![0u32; word + 1];
        &mut large
    };
    bits[word] |= 1 << (n as u32 % u32::BITS);
    let time = abi::Time {
        sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
        nsec: timeout.subsec_nanos().into(),
    };
    // SAFETY: the writable set covers nfds bits. The timeout is live,
    // and null pointers omit the other sets and the signal mask.
    let ready = unsafe {
        pselect(
            nfds,
            bits.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            &time,
            ptr::null(),
        )
    };
    checked(ready)?;
    Ok(ready != 0)
}
