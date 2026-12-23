//! bind(2) before connect(2) for nc's source port. The standard library
//! can take ownership of a connected stream but cannot select its local port.
use std::{
    io,
    net::{SocketAddr, TcpStream},
    os::fd::FromRawFd,
    time::Duration,
};

#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub(crate) const IPV6: u8 = 10;
#[cfg(target_os = "macos")]
pub(crate) const IPV6: u8 = 30;
#[cfg(target_os = "freebsd")]
pub(crate) const IPV6: u8 = 28;

#[repr(align(4))]
pub(crate) struct Address(pub(crate) [u8; 28]);
impl Address {
    pub(crate) fn of(address: SocketAddr) -> Self {
        Self::pair(address, 0).1
    }
    fn pair(dest: SocketAddr, port: u16) -> (Self, Self, u32) {
        let mut local = Self([0; 28]);
        let (family, len) = if dest.is_ipv4() { (2, 16) } else { (IPV6, 28) };
        #[cfg(any(target_os = "linux", target_os = "breenix"))]
        local.0[..2].copy_from_slice(&u16::from(family).to_ne_bytes());
        #[cfg(any(target_os = "freebsd", target_os = "macos"))]
        local.0[..2].copy_from_slice(&[len as u8, family]);
        local.0[2..4].copy_from_slice(&port.to_be_bytes());
        let mut remote = Self(local.0);
        remote.0[2..4].copy_from_slice(&dest.port().to_be_bytes());
        match dest {
            SocketAddr::V4(a) => remote.0[4..8].copy_from_slice(&a.ip().octets()),
            SocketAddr::V6(a) => {
                remote.0[4..8].copy_from_slice(&a.flowinfo().to_be_bytes());
                remote.0[8..24].copy_from_slice(&a.ip().octets());
                remote.0[24..].copy_from_slice(&a.scope_id().to_ne_bytes());
            }
        }
        (local, remote, len)
    }
}
pub fn connect_bound(
    dest: SocketAddr,
    port: u16,
    timeout: Option<Duration>,
) -> io::Result<TcpStream> {
    // SAFETY: the signatures follow socket(2), bind(2), and connect(2), with
    // the address passed as bytes.
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, addr: *const u8, len: u32) -> i32;
        fn connect(fd: i32, addr: *const u8, len: u32) -> i32;
    }
    let (local, remote, len) = Address::pair(dest, port);
    let family = if dest.is_ipv4() { 2 } else { i32::from(IPV6) };
    // SAFETY: socket takes scalar arguments and returns a new descriptor.
    let fd = unsafe { socket(family, 1, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the fresh stream socket has no other owner.
    let s = unsafe { TcpStream::from_raw_fd(fd) };
    // SAFETY: both address buffers are aligned, initialized, and live for the calls.
    if unsafe { bind(fd, local.0.as_ptr(), len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    s.set_nonblocking(timeout.is_some())?;
    // SAFETY: the remote address uses the same family and length as the bound socket.
    if unsafe { connect(fd, remote.0.as_ptr(), len) } != 0 {
        let error = io::Error::last_os_error();
        let Some(limit) = timeout else {
            return Err(error);
        };
        let pending = if cfg!(any(target_os = "linux", target_os = "breenix")) {
            115
        } else {
            36
        };
        if error.raw_os_error() != Some(pending) {
            return Err(error);
        }
        wait(&s, limit)?;
        if let Some(error) = s.take_error()? {
            return Err(error);
        }
    }
    s.set_nonblocking(false)?;
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}
#[cfg(not(target_os = "breenix"))]
fn wait(s: &TcpStream, t: Duration) -> io::Result<()> {
    use std::os::fd::AsFd;
    let (r, w, _) = crate::terminal::poll_terminal(
        s.as_fd(),
        None,
        true,
        t.as_millis().min(i32::MAX as u128) as i32,
    )?;
    if !r && !w {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}
#[cfg(target_os = "breenix")]
fn wait(s: &TcpStream, t: Duration) -> io::Result<()> {
    use libbreenix::{
        io::{poll_events::POLLOUT, poll_ns, PollFd},
        Fd,
    };
    use std::os::fd::AsRawFd;
    let mut fds = [PollFd::new(Fd::from_raw(s.as_raw_fd() as u64), POLLOUT)];
    if poll_ns(&mut fds, Some(t.as_nanos().min(u64::MAX as u128) as u64))
        .map_err(crate::os_error)?
        == 0
    {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}
