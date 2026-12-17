//! Virtual terminals, ioctl_vt(2) and docs/console/contract.md §4.
use std::{fs::File, io, os::unix::fs::OpenOptionsExt, path::Path};

pub fn open(path: &Path) -> io::Result<File> {
    File::options()
        .write(true)
        .custom_flags(libbreenix::pty::O_NOCTTY | libbreenix::fs::O_NONBLOCK as i32)
        .open(path)
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn ioctl(fd: &File, request: u64, arg: u64) -> io::Result<()> {
    use libbreenix::{
        error::Error,
        syscall::{nr, raw},
    };
    use std::os::fd::AsRawFd;
    // SAFETY: private callers supply either the scalar VT number or a
    // writable buffer of the exact request layout, alive through the call.
    let rc = unsafe { raw::syscall3(nr::IOCTL, fd.as_raw_fd() as u64, request, arg) };
    Error::from_syscall(rc as i64)
        .map(|_| ())
        .map_err(super::os_error)
}

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn ioctl(_: &File, _: u64, _: u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn active(fd: &File) -> io::Result<u16> {
    let mut state = [0u16; 3];
    ioctl(fd, 0x5603, state.as_mut_ptr() as u64)?; // VT_GETSTATE
    Ok(state[0])
}

pub fn next_available(fd: &File) -> io::Result<Option<i32>> {
    let mut next = -1i32;
    ioctl(fd, 0x5600, std::ptr::addr_of_mut!(next) as u64)?; // VT_OPENQRY
    Ok((next > 0).then_some(next))
}

pub fn switch(fd: &File, number: u64) -> io::Result<()> {
    ioctl(fd, 0x5606, number)?; // VT_ACTIVATE
    ioctl(fd, 0x5607, number) // VT_WAITACTIVE
}
