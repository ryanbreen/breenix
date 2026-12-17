//! Terminal state is copied by field. The kernel's shorter ioctl record stays private.
#[cfg(target_os = "linux")]
pub use crate::os::abi::{
    tty::{cfmakeraw, poll_recorder, pty_closed, set_window_size, window_size},
    TCSANOW,
};
#[cfg(target_os = "linux")]
// The remaining stty flags and slots move with PU3-C2.
pub use crate::os::tty::{iflag, oflag, TCSADRAIN, TCSAFLUSH};
#[cfg(target_os = "linux")]
pub mod cc {
    pub use crate::os::abi::{NCCS, VEOF, VERASE};
    pub use crate::os::tty::cc::*;
}
#[cfg(target_os = "linux")]
pub mod lflag {
    pub use crate::os::abi::ECHO;
    pub use crate::os::tty::lflag::*;
}
#[cfg(target_os = "breenix")]
use crate::{
    descriptor,
    os::{self, tty},
    os_error,
};
#[cfg(target_os = "breenix")]
use std::{io, os::fd::BorrowedFd};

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
