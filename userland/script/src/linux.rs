//! Linux recorder operations use the host terminal interfaces.
pub use bu_sys::terminal::pty_closed as hangup;
use bu_sys::terminal::{cfmakeraw, poll_terminal, Termios};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, BorrowedFd},
};

pub fn raw(t: &mut Termios) -> io::Result<()> {
    cfmakeraw(t);
    Ok(())
}

pub fn input(buf: &mut [u8]) -> io::Result<usize> {
    // Keep unread bytes visible to poll, outside the stdin buffer.
    File::from(io::stdin().as_fd().try_clone_to_owned()?).read(buf)
}

pub fn send(master: &mut File, bytes: &[u8], _eof: bool) -> io::Result<usize> {
    master.write(bytes)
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
    let stdin = io::stdin();
    poll_terminal(master, input.then(|| stdin.as_fd()), write, timeout)
}
