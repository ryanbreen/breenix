pub use bu_sys::terminal::cfmakeraw as raw;
use bu_sys::terminal::poll_terminal;
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, BorrowedFd},
};

// macOS returns EOF on the master when the last slave closes. Propagate
// read errors instead of interpreting a foreign errno as a hangup.
pub fn hangup(_: &io::Error) -> bool {
    false
}

pub fn send(master: &mut File, bytes: &[u8], eof: bool) -> io::Result<usize> {
    use bu_sys::terminal::{lflag::ECHO, TCSANOW};
    use std::io::Write;
    if !eof {
        return master.write(bytes);
    }
    // Darwin echoes the synthetic VEOF as ^D and two backspaces. Silence
    // just that write. Preserve the shell's current settings on both paths.
    let saved = bu_sys::terminal_attributes(master.as_fd())?;
    if saved.c_lflag & ECHO == 0 {
        return master.write(bytes);
    }
    let mut quiet = saved;
    quiet.c_lflag &= !ECHO;
    bu_sys::set_terminal_attributes(master.as_fd(), TCSANOW, &quiet)?;
    let result = master.write(bytes);
    bu_sys::set_terminal_attributes(master.as_fd(), TCSANOW, &saved)?;
    result
}

pub fn input(buf: &mut [u8]) -> io::Result<usize> {
    // A buffered stdin reader could hold bytes the next poll cannot see.
    File::from(io::stdin().as_fd().try_clone_to_owned()?).read(buf)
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
