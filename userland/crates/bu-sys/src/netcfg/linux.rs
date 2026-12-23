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
    fn setsockopt(
        fd: i32,
        level: i32,
        name: i32,
        value: *const std::ffi::c_void,
        length: u32,
    ) -> i32;
}

const AF_INET: i32 = 2;
const AF_NETLINK: i32 = 16;
const SOCK_DGRAM: i32 = 2;
const SOCK_RAW: i32 = 3;
const SOCK_CLOEXEC: i32 = 0x80000;
const NETLINK_ROUTE: i32 = 0;
const SOL_NETLINK: i32 = 270;
const NETLINK_CAP_ACK: i32 = 10;
const NETLINK_EXT_ACK: i32 = 11;
const NETLINK_GET_STRICT_CHK: i32 = 12;
const MSG_TRUNC: i32 = 0x20;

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

/// Hands each datagram of an answer on, and returns whether it was the last.
type Take<'a> = &'a mut dyn FnMut(&[u8]) -> Result<bool>;

pub fn netlink(protocol: i32, request: &[u8], take: Take) -> Result<()> {
    let socket = open(AF_NETLINK, SOCK_RAW, protocol)?;
    let fd = socket.as_raw_fd();
    // Ask for the kernel's own words with an error, and for no copy of the
    // request, and for a dump that heeds the filter in its request. A kernel
    // without any of them still answers.
    let on = 1i32;
    for option in [NETLINK_EXT_ACK, NETLINK_CAP_ACK, NETLINK_GET_STRICT_CHK] {
        // SAFETY: the option value is one readable int for this call.
        unsafe { setsockopt(fd, SOL_NETLINK, option, (&raw const on).cast(), 4) };
    }
    // struct sockaddr_nl, as in rtnetlink above.
    let kernel = [AF_NETLINK as u32, 0, 0];
    // SAFETY: the request and the 12-byte sockaddr_nl are readable for this call.
    if unsafe { sendto(fd, request.as_ptr(), request.len(), 0, kernel.as_ptr(), 12) } < 0 {
        return Err(Error::last_os_error());
    }
    let mut datagram = vec![0; 1 << 18];
    loop {
        let mut from = [0u32; 3];
        let mut length = 12;
        // SAFETY: the buffer and the sockaddr_nl are writable for the sizes
        // given, and length holds the latter's size. With MSG_TRUNC the
        // kernel still writes no more than the buffer's size.
        let n = unsafe {
            recvfrom(
                fd,
                datagram.as_mut_ptr(),
                datagram.len(),
                MSG_TRUNC,
                from.as_mut_ptr(),
                &mut length,
            )
        };
        if n < 0 {
            let error = Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if length != 12 || from[0] != kernel[0] {
            return Err(ErrorKind::InvalidData.into());
        }
        // Another process may write to this socket's port: only port 0 is
        // the kernel.
        if from[1] != 0 {
            continue;
        }
        let received = datagram.get(..n as usize).ok_or(ErrorKind::InvalidData)?;
        if received.is_empty() || take(received)? {
            return Ok(());
        }
    }
}
