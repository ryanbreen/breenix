//! Breenix backend: the K16 ioctl(2) on a datagram socket. Breenix changes
//! routes through the rtentry ioctl and has no rtnetlink.
use libbreenix::{
    error::Error as OsError,
    syscall::{nr, raw},
};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::AsRawFd;

pub fn ioctl(request: u32, record: &mut [u8]) -> Result<()> {
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
    // SAFETY: the record is exclusive, writable, and at least as large as the
    // structure the request names (mod.rs admits only those requests), and
    // it outlives this synchronous call.
    let rc = unsafe {
        raw::syscall3(
            nr::IOCTL,
            socket.as_raw_fd() as u64,
            request.into(),
            record.as_mut_ptr() as u64,
        )
    };
    OsError::from_syscall(rc as i64)
        .map(drop)
        .map_err(|OsError::Os(e)| Error::from_raw_os_error(e as i32))
}

pub fn rtnetlink(_: &[u8]) -> Result<Vec<u8>> {
    Err(ErrorKind::Unsupported.into())
}

/// Hands each datagram of an answer on, and returns whether it was the last.
type Take<'a> = &'a mut dyn FnMut(&[u8]) -> Result<bool>;

pub fn netlink(_: i32, _: &[u8], _: Take) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}
