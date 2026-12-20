//! Breenix recorder calls.
use bu_sys::terminal::{cfmakeraw, iflag, Termios};
use libbreenix::{
    error::Error,
    io::{
        poll_events::{POLLIN, POLLOUT},
        poll_ns, PollFd,
    },
    Errno, Fd,
};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

pub fn send(master: &mut std::fs::File, bytes: &[u8], _eof: bool) -> io::Result<usize> {
    std::io::Write::write(master, bytes)
}

fn os(Error::Os(e): Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}
pub fn hangup(error: &io::Error) -> bool {
    error.raw_os_error() == Some(Errno::EIO as i32)
}
pub fn input(buf: &mut [u8]) -> io::Result<usize> {
    libbreenix::io::read(Fd::STDIN, buf).map_err(os)
}
pub fn raw(t: &mut Termios) -> io::Result<()> {
    cfmakeraw(t);
    // termios(3), remaining cfmakeraw bits per the bu-screen Raw profile.
    const IGNBRK_BRKINT_PARMRK: u32 = 1 | 2 | 8;
    const CSIZE_PARENB: u32 = 0x30 | 0x100;
    t.c_iflag &= !(IGNBRK_BRKINT_PARMRK | iflag::ISTRIP | iflag::INLCR | iflag::IGNCR);
    t.c_cflag = (t.c_cflag & !CSIZE_PARENB) | 0x30;
    Ok(())
}

pub fn poll(master: BorrowedFd<'_>, input: bool, write: bool) -> io::Result<(bool, bool, bool)> {
    poll_for(master, input, write, 100)
}

pub fn poll_for(
    master: BorrowedFd<'_>,
    input: bool,
    write: bool,
    timeout: i32,
) -> io::Result<(bool, bool, bool)> {
    let fd = Fd::from_raw(master.as_raw_fd() as u64);
    let events = if write { POLLIN | POLLOUT } else { POLLIN };
    let mut fds = [PollFd::new(fd, events), PollFd::new(Fd::STDIN, POLLIN)];
    let count = if input { 2 } else { 1 };
    poll_ns(&mut fds[..count], Some(timeout as u64 * 1_000_000)).map_err(os)?;
    Ok((
        fds[0].revents & !POLLOUT != 0,
        fds[0].revents & POLLOUT != 0,
        fds[1].revents != 0,
    ))
}
