//! Linux backend: ioctl(2) on a datagram socket, and a NETLINK_ROUTE socket
//! for each route change.
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    #[link_name = "ioctl"]
    fn c_ioctl(fd: i32, request: usize, ...) -> i32;
    fn sendto(fd: i32, buf: *const u8, len: usize, flags: i32, to: *const u32, tolen: u32)
        -> isize;
    fn recvfrom(
        fd: i32,
        buf: *mut u8,
        len: usize,
        flags: i32,
        from: *mut u32,
        fromlen: *mut u32,
    ) -> isize;
}

const AF_INET: i32 = 2;
const AF_NETLINK: i32 = 16;
const SOCK_DGRAM: i32 = 2;
const SOCK_RAW: i32 = 3;
const SOCK_CLOEXEC: i32 = 0x80000;
const NETLINK_ROUTE: i32 = 0;

fn open(domain: i32, kind: i32, protocol: i32) -> Result<OwnedFd> {
    // SAFETY: socket(2) takes scalar arguments only.
    let fd = unsafe { socket(domain, kind | SOCK_CLOEXEC, protocol) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: socket(2) returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The caller passes one of the requests that mod.rs admits, each of which
/// reads and writes at most the record it names: an ifreq, an arpreq, or an
/// rtentry whose device pointer mod.rs has set.
pub fn ioctl(request: u32, record: &mut [u8]) -> Result<()> {
    let socket = open(AF_INET, SOCK_DGRAM, 0)?;
    // SAFETY: the record is exclusive, writable, and at least as large as the
    // structure the request names, and it outlives this synchronous call.
    if unsafe { c_ioctl(socket.as_raw_fd(), request as usize, record.as_mut_ptr()) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

pub fn rtnetlink(request: &[u8]) -> Result<Vec<u8>> {
    let socket = open(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)?;
    let fd = socket.as_raw_fd();
    // struct sockaddr_nl on a little-endian host: family 16 and its padding,
    // port 0 (the kernel), and no groups.
    let kernel = [AF_NETLINK as u32, 0, 0];
    // SAFETY: the request and the 12-byte sockaddr_nl are readable for this call.
    if unsafe { sendto(fd, request.as_ptr(), request.len(), 0, kernel.as_ptr(), 12) } < 0 {
        return Err(Error::last_os_error());
    }
    let mut reply = vec![0; 512];
    let mut from = [0u32; 3];
    let mut length = 12;
    // SAFETY: the reply buffer and the sockaddr_nl are writable for the
    // sizes given, and length holds the latter's size.
    let n = unsafe {
        recvfrom(
            fd,
            reply.as_mut_ptr(),
            reply.len(),
            0,
            from.as_mut_ptr(),
            &mut length,
        )
    };
    if n < 0 {
        return Err(Error::last_os_error());
    }
    if length != 12 || from != kernel {
        return Err(ErrorKind::InvalidData.into());
    }
    reply.truncate(n as usize);
    Ok(reply)
}
