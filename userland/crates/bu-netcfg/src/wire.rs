//! netlink(7) acknowledgements and rtnetlink(7) IPv4 unicast requests.
use super::*;
pub(super) fn length(b: &[u8]) -> Result<usize> {
    let len = u32::from_ne_bytes(b.get(..4).ok_or_else(invalid)?.try_into().unwrap()) as usize;
    if !(16..=b.len()).contains(&len) {
        return Err(invalid());
    }
    Ok(len)
}
pub fn ack(b: &[u8]) -> Result<()> {
    if length(b)? < 36 || b[4..6] != 2u16.to_ne_bytes() || b[8..12] != 1u32.to_ne_bytes() {
        return Err(invalid());
    }
    match i32::from_ne_bytes(b[16..20].try_into().unwrap()) {
        0 => Ok(()),
        n @ -4095..=-1 => Err(io::Error::from_raw_os_error(-n)),
        _ => Err(invalid()),
    }
}
pub(super) fn route(
    add: bool,
    dest: Cidr,
    gw: Option<Ip>,
    index: Option<u32>,
    metric: Option<u32>,
) -> Result<Vec<u8>> {
    let std::net::IpAddr::V4(ip) = dest.address() else {
        return Err(invalid());
    };
    let mut b = vec![0; 16];
    b[4..6].copy_from_slice(&(if add { 24u16 } else { 25 }).to_ne_bytes());
    // REQUEST | ACK and, on add, CREATE | EXCL.
    b[6..8].copy_from_slice(&(if add { 0x605u16 } else { 5 }).to_ne_bytes());
    b[8..12].copy_from_slice(&1u32.to_ne_bytes());
    let scope = if !add {
        255
    } else if gw.is_some() {
        0
    } else {
        253
    };
    b.extend([
        2,
        dest.prefix_len(),
        0,
        0,
        254,
        if add { 3 } else { 0 },
        scope,
        1,
        0,
        0,
        0,
        0,
    ]);
    let mut attr = |k: u16, data: [u8; 4]| {
        b.extend(8u16.to_ne_bytes());
        b.extend(k.to_ne_bytes());
        b.extend(data);
    };
    if dest.prefix_len() != 0 {
        attr(1, ip.octets())
    }
    if let Some(i) = index {
        attr(4, i.to_ne_bytes())
    }
    if let Some(ip) = gw {
        attr(5, ip.octets())
    }
    if let Some(n) = metric {
        attr(6, n.to_ne_bytes())
    }
    let len = b.len() as u32;
    b[..4].copy_from_slice(&len.to_ne_bytes());
    Ok(b)
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub(super) fn ioctl(op: u32, buf: &mut [u8]) -> Result<()> {
    use std::os::fd::AsRawFd;
    let socket = std::net::UdpSocket::bind((Ip::UNSPECIFIED, 0))?;
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn ioctl(fd: i32, op: usize, ...) -> i32;
        }
        // SAFETY: private callers pair each operation with a writable ifreq
        // or arpreq and retain the buffer until the synchronous call returns.
        if unsafe { ioctl(socket.as_raw_fd(), op as usize, buf.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::{
            error::Error,
            syscall::{nr, raw},
        };
        // SAFETY: same buffer contract as the Linux call above.
        let rc = unsafe {
            raw::syscall3(
                nr::IOCTL,
                socket.as_raw_fd() as u64,
                op.into(),
                buf.as_mut_ptr() as u64,
            )
        };
        Error::from_syscall(rc as i64)
            .map(|_| ())
            .map_err(|Error::Os(e)| io::Error::from_raw_os_error(e as i32))
    }
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub(super) fn ioctl(_: u32, _: &mut [u8]) -> Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

// ioctl_list(2) names rtentry, route(8) defines the flags and metric.
// K16 is LP64. Keep the unused compatibility slots zero and store addresses
// as sockaddr_in. A zero metric means unspecified in the ioctl interface.
pub(super) fn route_entry(dst: Cidr, gw: Option<Ip>, metric: Option<u32>) -> Result<[u8; 120]> {
    let mut buf = [0; 120];
    for (i, ip) in [
        (8, dst.address()),
        (24, gw.unwrap_or(Ip::UNSPECIFIED).into()),
        (40, dst.netmask()),
    ] {
        let std::net::IpAddr::V4(a) = ip else {
            return Err(invalid());
        };
        buf[i..i + 2].copy_from_slice(&2u16.to_ne_bytes());
        buf[i + 4..i + 8].copy_from_slice(&a.octets());
    }
    let flags = 1u16 | (u16::from(gw.is_some()) << 1) | (u16::from(dst.prefix_len() == 32) << 2);
    buf[56..58].copy_from_slice(&flags.to_ne_bytes());
    if let Some(m) = metric {
        let value = i16::try_from(m)
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or_else(invalid)?;
        buf[80..82].copy_from_slice(&value.to_ne_bytes());
    }
    Ok(buf)
}
#[cfg(target_os = "linux")]
pub(super) fn change_route(req: &[u8]) -> Result<()> {
    use std::os::fd::{FromRawFd, OwnedFd};
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, proto: i32) -> i32;
        fn sendto(fd: i32, b: *const u8, n: usize, flags: i32, dst: *const u32, len: u32) -> isize;
        fn recvfrom(
            fd: i32,
            b: *mut u8,
            n: usize,
            flags: i32,
            src: *mut u32,
            len: *mut u32,
        ) -> isize;
    }
    // SAFETY: AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE.
    let fd = unsafe { socket(16, 0x80003, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: socket returned a new descriptor, owned here until the ACK.
    let _owner = unsafe { OwnedFd::from_raw_fd(fd) };
    let kernel = [16u32, 0, 0];
    // SAFETY: req and the 12-byte sockaddr_nl are readable for this call.
    if unsafe { sendto(fd, req.as_ptr(), req.len(), 0, kernel.as_ptr(), 12) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = [0; 512];
    let mut from = [0u32; 3];
    let mut len = 12;
    // SAFETY: both output arrays are writable for the specified sizes.
    let n = unsafe {
        recvfrom(
            fd,
            buf.as_mut_ptr(),
            buf.len(),
            0,
            from.as_mut_ptr(),
            &mut len,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if len != 12 || from != kernel {
        return Err(invalid());
    }
    ack(&buf[..n as usize])
}
#[cfg(not(target_os = "linux"))]
pub(super) fn change_route(_: &[u8]) -> Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
