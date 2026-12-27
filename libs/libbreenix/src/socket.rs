//! Socket system call wrappers for Breenix
//!
//! Provides userspace API for UDP and TCP sockets.
//!
//! Also provides [`TcpStream`] and [`UdpSocket`] RAII wrappers with
//! automatic close-on-drop semantics.
//!
//! # Example
//!
//! This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
//!
//! ```rust,no_run
//! use libbreenix::socket::{socket, bind_inet, sendto, SockAddrIn, AF_INET, SOCK_DGRAM};
//!
//! // Create UDP socket
//! let fd = socket(AF_INET, SOCK_DGRAM, 0).expect("socket failed");
//!
//! // Bind to port 12345
//! let addr = SockAddrIn::new([0, 0, 0, 0], 12345);
//! bind_inet(fd, &addr).expect("bind failed");
//!
//! // Send data
//! let dest = SockAddrIn::new([10, 0, 2, 2], 1234);
//! sendto(fd, b"Hello UDP!", &dest).expect("sendto failed");
//! ```

use core::net::{SocketAddr, SocketAddrV6};

use crate::error::Error;
use crate::syscall::{nr, raw};

/// Breenix AF_UNIX receive-end policy, SOL_SOCKET boolean, settable by root.
/// A write/send to that endpoint checks its sender's current effective UID.
pub const SO_BREENIX_ROOT_ONLY: i32 = 0x4252_0001;

/// send(2): the last byte is urgent. recv(2): take the urgent byte.
pub const MSG_OOB: i32 = 0x1;
/// SOL_SOCKET boolean: the urgent byte stays in its place among the others.
pub const SO_OOBINLINE: i32 = 10;

// socket(7)'s ioctls, each with the address of an int. The owner is as F_SETOWN's.
pub const FIOSETOWN: u64 = 0x8901;
pub const SIOCSPGRP: u64 = 0x8902;
pub const FIOGETOWN: u64 = 0x8903;
pub const SIOCGPGRP: u64 = 0x8904;
pub const SIOCATMARK: u64 = 0x8905;

/// Whether the next byte to read from `fd` is the urgent one, or the byte that
/// follows it if it is kept apart (POSIX sockatmark).
pub fn at_mark(fd: Fd) -> Result<bool, Error> {
    let mut there = 0i32;
    // SAFETY: SIOCATMARK writes one int, which outlives the call.
    let ret = unsafe { raw::syscall3(nr::IOCTL, fd.raw(), SIOCATMARK, &mut there as *mut i32 as u64) };
    Error::from_syscall(ret as i64).map(|_| there != 0)
}
use crate::types::{Fd, OwnedFd};
use crate::Errno;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Absolute monotonic-milliseconds deadline for blocking receives; 0 = disarmed.
static RECV_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);
static RECV_TIMEOUT_MS: AtomicU64 = AtomicU64::new(0);
/// Sticky: set when a deadline actually expired, so callers can distinguish a
/// mid-stream stall from an ordinary error however the error was remapped by
/// the TLS/HTTP layers above.
static RECV_DEADLINE_FIRED: AtomicBool = AtomicBool::new(false);

/// Configure a receive budget to start after HTTP's TCP connection succeeds.
/// DNS and connect time do not spend this budget.
pub fn arm_recv_timeout(timeout_ms: u64) {
    RECV_DEADLINE_FIRED.store(false, Ordering::Release);
    RECV_DEADLINE_MS.store(0, Ordering::Release);
    RECV_TIMEOUT_MS.store(timeout_ms, Ordering::Release);
}

pub(crate) fn start_recv_deadline() -> Result<(), Error> {
    let timeout_ms = RECV_TIMEOUT_MS.load(Ordering::Acquire);
    if timeout_ms != 0 {
        let now = crate::time::now_monotonic()?;
        let now_ms = (now.tv_sec.max(0) as u64)
            .saturating_mul(1000)
            .saturating_add(now.tv_nsec.max(0) as u64 / 1_000_000);
        RECV_DEADLINE_MS.store(now_ms.saturating_add(timeout_ms), Ordering::Release);
    }
    Ok(())
}

/// Disarm the process-global connected-socket receive deadline.
pub fn disarm_recv_deadline() {
    RECV_TIMEOUT_MS.store(0, Ordering::Release);
    RECV_DEADLINE_MS.store(0, Ordering::Release);
}

/// Return whether the most recently armed deadline expired during a receive.
pub fn recv_deadline_fired() -> bool {
    RECV_DEADLINE_FIRED.load(Ordering::Acquire)
}

/// Address family: Unix (local)
pub const AF_UNIX: i32 = 1;

/// Address family: Unix (alias)
pub const AF_LOCAL: i32 = 1;

/// Address family: IPv4
pub const AF_INET: i32 = 2;

/// Address family: IPv6
pub const AF_INET6: i32 = 10;

/// Socket type: Stream (TCP)
pub const SOCK_STREAM: i32 = 1;

/// Socket type: Datagram (UDP)
pub const SOCK_DGRAM: i32 = 2;

/// Socket flag: Non-blocking
pub const SOCK_NONBLOCK: i32 = 0x800;

/// Socket flag: Close-on-exec
pub const SOCK_CLOEXEC: i32 = 0x80000;

/// Shutdown how: Stop receiving
pub const SHUT_RD: i32 = 0;

/// Shutdown how: Stop sending
pub const SHUT_WR: i32 = 1;

/// Shutdown how: Stop both
pub const SHUT_RDWR: i32 = 2;

/// IPv4 socket address structure (matches kernel sockaddr_in)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SockAddrIn {
    /// Address family (AF_INET = 2)
    pub family: u16,
    /// Port number (network byte order - big endian)
    pub port: u16,
    /// IPv4 address
    pub addr: [u8; 4],
    /// Padding to match sockaddr size
    pub zero: [u8; 8],
}

/// Unix domain socket address structure (matches kernel sockaddr_un)
#[repr(C)]
#[derive(Clone)]
pub struct SockAddrUn {
    /// Address family (AF_UNIX = 1)
    pub family: u16,
    /// Socket path (null-terminated, up to 108 bytes)
    /// For abstract sockets, path[0] is '\0' and the name follows
    pub path: [u8; 108],
}

impl SockAddrUn {
    /// Maximum path length
    pub const PATH_MAX: usize = 108;

    /// Create a new abstract Unix socket address
    ///
    /// Abstract sockets start with '\0' followed by the name.
    /// They don't appear in the filesystem and are automatically
    /// cleaned up when the last reference is closed.
    pub fn abstract_socket(name: &[u8]) -> Self {
        let mut addr = SockAddrUn {
            family: AF_UNIX as u16,
            path: [0; 108],
        };
        // path[0] = 0 for abstract socket
        let copy_len = name.len().min(Self::PATH_MAX - 1);
        addr.path[1..1 + copy_len].copy_from_slice(&name[..copy_len]);
        addr
    }

    /// Create a new Unix socket address from a path
    ///
    /// For filesystem-based sockets (not currently supported).
    pub fn new(path: &[u8]) -> Self {
        let mut addr = SockAddrUn {
            family: AF_UNIX as u16,
            path: [0; 108],
        };
        let copy_len = path.len().min(Self::PATH_MAX);
        addr.path[..copy_len].copy_from_slice(&path[..copy_len]);
        addr
    }

    /// Get the effective length of this address structure for bind/connect
    ///
    /// For abstract sockets, includes family (2) + null byte (1) + name length
    pub fn len(&self) -> usize {
        if self.path[0] == 0 {
            // Abstract socket: find end of name after the leading null
            for i in 1..Self::PATH_MAX {
                if self.path[i] == 0 {
                    return 2 + i; // family (2) + path including leading null
                }
            }
            2 + Self::PATH_MAX
        } else {
            // Regular path: find null terminator
            for i in 0..Self::PATH_MAX {
                if self.path[i] == 0 {
                    return 2 + i + 1; // family (2) + path + null
                }
            }
            2 + Self::PATH_MAX
        }
    }
}

impl Default for SockAddrUn {
    fn default() -> Self {
        SockAddrUn {
            family: AF_UNIX as u16,
            path: [0; 108],
        }
    }
}

impl SockAddrIn {
    /// Create a new socket address
    ///
    /// Port is automatically converted to network byte order.
    pub fn new(addr: [u8; 4], port: u16) -> Self {
        SockAddrIn {
            family: AF_INET as u16,
            port: port.to_be(), // Convert to network byte order
            addr,
            zero: [0; 8],
        }
    }

    /// Get the port in host byte order
    pub fn port_host(&self) -> u16 {
        u16::from_be(self.port)
    }
}

impl Default for SockAddrIn {
    fn default() -> Self {
        SockAddrIn {
            family: AF_INET as u16,
            port: 0,
            addr: [0; 4],
            zero: [0; 8],
        }
    }
}

/// Convert host to network byte order (16-bit)
#[inline]
pub fn htons(x: u16) -> u16 {
    x.to_be()
}

/// Convert network to host byte order (16-bit)
#[inline]
pub fn ntohs(x: u16) -> u16 {
    u16::from_be(x)
}

/// Convert host to network byte order (32-bit)
#[inline]
pub fn htonl(x: u32) -> u32 {
    x.to_be()
}

/// Convert network to host byte order (32-bit)
#[inline]
pub fn ntohl(x: u32) -> u32 {
    u32::from_be(x)
}

/// `struct sockaddr_in6`, which has room for a `struct sockaddr_in` too.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AnyAddress {
    family: u16,
    port: u16,
    /// The flow of IPv6, and the address of IPv4.
    first: [u8; 4],
    addr: [u8; 16],
    scope: u32,
}

impl AnyAddress {
    const NONE: Self = Self { family: 0, port: 0, first: [0; 4], addr: [0; 16], scope: 0 };

    /// The structure, and its length.
    pub fn of(addr: &SocketAddr) -> (Self, u64) {
        let (family, port) = (family(addr) as u16, addr.port().to_be());
        match addr {
            SocketAddr::V4(addr) => (Self { family, port, first: addr.ip().octets(), ..Self::NONE }, 16),
            SocketAddr::V6(addr) => {
                let first = addr.flowinfo().to_ne_bytes();
                (Self { family, port, first, addr: addr.ip().octets(), scope: addr.scope_id() }, 28)
            }
        }
    }

    fn get(&self) -> Option<SocketAddr> {
        let port = u16::from_be(self.port);
        match i32::from(self.family) {
            AF_INET => Some((self.first, port).into()),
            AF_INET6 => {
                let flow = u32::from_ne_bytes(self.first);
                Some(SocketAddrV6::new(self.addr.into(), port, flow, self.scope).into())
            }
            _ => None,
        }
    }
}

/// The address family of `addr`.
pub fn family(addr: &SocketAddr) -> i32 {
    if addr.is_ipv4() { AF_INET } else { AF_INET6 }
}

// ============================================================================
// Raw Socket Operations (Free Functions)
// ============================================================================

/// Create a socket
///
/// # Arguments
/// * `domain` - Address family (AF_INET for IPv4)
/// * `sock_type` - Socket type (SOCK_DGRAM for UDP)
/// * `protocol` - Protocol (0 for default)
///
/// # Returns
/// File descriptor on success, or Error on failure
pub fn socket(domain: i32, sock_type: i32, protocol: i32) -> Result<Fd, Error> {
    let ret = unsafe {
        raw::syscall3(nr::SOCKET, domain as u64, sock_type as u64, protocol as u64) as i64
    };
    Error::from_syscall(ret).map(Fd::from_raw)
}

/// Bind a socket to a local IPv4 address
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `addr` - Local address to bind to
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn bind_inet(fd: Fd, addr: &SockAddrIn) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::BIND,
            fd.raw(),
            addr as *const SockAddrIn as u64,
            core::mem::size_of::<SockAddrIn>() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Bind a Unix domain socket to an address
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `addr` - Unix socket address to bind to
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn bind_unix(fd: Fd, addr: &SockAddrUn) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::BIND,
            fd.raw(),
            addr as *const SockAddrUn as u64,
            addr.len() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Send data to a destination address
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `buf` - Data to send
/// * `dest_addr` - Destination address
///
/// # Returns
/// Number of bytes sent on success, or Error on failure
pub fn sendto(fd: Fd, buf: &[u8], dest_addr: &SockAddrIn) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall6(
            nr::SENDTO,
            fd.raw(),
            buf.as_ptr() as u64,
            buf.len() as u64,
            0, // flags
            dest_addr as *const SockAddrIn as u64,
            core::mem::size_of::<SockAddrIn>() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Receive data from a socket
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `buf` - Buffer to receive into
/// * `src_addr` - Optional buffer to receive source address
///
/// # Returns
/// Number of bytes received on success, or Error on failure
pub fn recvfrom(fd: Fd, buf: &mut [u8], src_addr: Option<&mut SockAddrIn>) -> Result<usize, Error> {
    let mut addrlen = core::mem::size_of::<SockAddrIn>() as u32;
    let (addr_ptr, addrlen_ptr) = match src_addr {
        Some(addr) => (addr as *mut SockAddrIn as u64, &mut addrlen as *mut u32 as u64),
        None => (0, 0),
    };

    let ret = unsafe {
        raw::syscall6(
            nr::RECVFROM,
            fd.raw(),
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0, // flags
            addr_ptr,
            addrlen_ptr,
        ) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Connect a socket to a remote IPv4 address (TCP)
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `addr` - Remote address to connect to
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn connect_inet(fd: Fd, addr: &SockAddrIn) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::CONNECT,
            fd.raw(),
            addr as *const SockAddrIn as u64,
            core::mem::size_of::<SockAddrIn>() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Connect a socket to `addr`, of either version of IP.
pub fn connect(fd: Fd, addr: &SocketAddr) -> Result<(), Error> {
    let (addr, len) = AnyAddress::of(addr);
    // SAFETY: the kernel reads `len` bytes of `addr`, which has as many.
    let ret = unsafe { raw::syscall3(nr::CONNECT, fd.raw(), &addr as *const AnyAddress as u64, len) as i64 };
    Error::from_syscall(ret).map(|_| ())
}

/// The address a socket sends from (getsockname(2)), if it is one of IP.
pub fn local_address(fd: Fd) -> Result<SocketAddr, Error> {
    let mut addr = AnyAddress::NONE;
    let mut len = core::mem::size_of::<AnyAddress>() as u32;
    // SAFETY: the kernel writes at most `len` bytes to `addr`, which has as many.
    let ret = unsafe {
        let (addr, len) = (&mut addr as *mut AnyAddress as u64, &mut len as *mut u32 as u64);
        raw::syscall3(nr::GETSOCKNAME, fd.raw(), addr, len) as i64
    };
    Error::from_syscall(ret)?;
    addr.get().ok_or(Error::Os(crate::errno::Errno::EAFNOSUPPORT))
}

/// Send a datagram to `to`, of either version of IP.
pub fn send_to(fd: Fd, buf: &[u8], to: &SocketAddr) -> Result<usize, Error> {
    let (to, len) = AnyAddress::of(to);
    let (from, size) = (buf.as_ptr() as u64, buf.len() as u64);
    // SAFETY: the kernel reads `buf`, and `len` bytes of `to`, which has as many.
    let ret = unsafe {
        raw::syscall6(nr::SENDTO, fd.raw(), from, size, 0, &to as *const AnyAddress as u64, len) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Send to the peer of a connected socket. One that is gone is an error, and no
/// signal (send(2)'s MSG_NOSIGNAL).
pub fn send_quietly(fd: Fd, buf: &[u8]) -> Result<usize, Error> {
    const MSG_NOSIGNAL: u64 = 0x4000;
    let (from, size) = (buf.as_ptr() as u64, buf.len() as u64);
    // SAFETY: the kernel reads `buf`, and no address.
    let ret = unsafe { raw::syscall6(nr::SENDTO, fd.raw(), from, size, MSG_NOSIGNAL, 0, 0) as i64 };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Receive a datagram, and whose it is if that is an address of IP.
pub fn recv_from(fd: Fd, buf: &mut [u8]) -> Result<(usize, Option<SocketAddr>), Error> {
    let mut from = AnyAddress::NONE;
    let mut len = core::mem::size_of::<AnyAddress>() as u32;
    let (into, size) = (buf.as_mut_ptr() as u64, buf.len() as u64);
    // SAFETY: the kernel writes at most `size` bytes to `buf`, and `len` to `from`, which has as many.
    let ret = unsafe {
        let (from, len) = (&mut from as *mut AnyAddress as u64, &mut len as *mut u32 as u64);
        raw::syscall6(nr::RECVFROM, fd.raw(), into, size, 0, from, len) as i64
    };
    Error::from_syscall(ret).map(|n| (n as usize, from.get()))
}

/// Connect a Unix domain socket to a server
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `addr` - Unix socket address to connect to
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn connect_unix(fd: Fd, addr: &SockAddrUn) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::CONNECT,
            fd.raw(),
            addr as *const SockAddrUn as u64,
            addr.len() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Mark a socket as listening for connections (TCP)
///
/// # Arguments
/// * `fd` - Socket file descriptor (must be bound)
/// * `backlog` - Maximum pending connections (usually 128)
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn listen(fd: Fd, backlog: i32) -> Result<(), Error> {
    let ret = unsafe { raw::syscall2(nr::LISTEN, fd.raw(), backlog as u64) as i64 };
    Error::from_syscall(ret).map(|_| ())
}

/// Accept a connection on a listening socket (TCP)
///
/// # Arguments
/// * `fd` - Listening socket file descriptor
/// * `addr` - Optional buffer to receive client address
///
/// # Returns
/// New socket file descriptor for the connection on success, or Error on failure
pub fn accept(fd: Fd, addr: Option<&mut SockAddrIn>) -> Result<Fd, Error> {
    // The kernel reads the room for the address here, and writes the address's own length.
    let mut addrlen = core::mem::size_of::<SockAddrIn>() as u32;
    let (addr_ptr, addrlen_ptr) = match addr {
        Some(a) => (a as *mut SockAddrIn as u64, &raw mut addrlen as u64),
        None => (0u64, 0u64),
    };

    let ret = unsafe { raw::syscall3(nr::ACCEPT, fd.raw(), addr_ptr, addrlen_ptr) as i64 };
    Error::from_syscall(ret).map(Fd::from_raw)
}

/// Shutdown a socket connection (TCP)
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `how` - SHUT_RD (stop receiving), SHUT_WR (stop sending), or SHUT_RDWR (both)
///
/// # Returns
/// Ok(()) on success, or Error on failure
pub fn shutdown(fd: Fd, how: i32) -> Result<(), Error> {
    let ret = unsafe { raw::syscall2(nr::SHUTDOWN, fd.raw(), how as u64) as i64 };
    Error::from_syscall(ret).map(|_| ())
}

/// Create a pair of connected Unix domain sockets
///
/// # Arguments
/// * `domain` - Address family (must be AF_UNIX)
/// * `sock_type` - Socket type (SOCK_STREAM, optionally OR'd with SOCK_NONBLOCK, SOCK_CLOEXEC)
/// * `protocol` - Protocol (must be 0)
///
/// # Returns
/// Tuple of two file descriptors (sv[0], sv[1]) on success, or Error on failure
pub fn socketpair(domain: i32, sock_type: i32, protocol: i32) -> Result<(Fd, Fd), Error> {
    let mut sv: [i32; 2] = [0, 0];
    let ret = unsafe {
        raw::syscall4(
            nr::SOCKETPAIR,
            domain as u64,
            sock_type as u64,
            protocol as u64,
            sv.as_mut_ptr() as u64,
        ) as i64
    };
    Error::from_syscall(ret)?;
    Ok((Fd::from_raw(sv[0] as u64), Fd::from_raw(sv[1] as u64)))
}

/// Send data on a connected socket (TCP)
///
/// Uses the WRITE syscall for connected TCP sockets, since the kernel routes
/// FdKind::TcpConnection through WriteOperation::TcpConnection on WRITE.
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `buf` - Data to send
///
/// # Returns
/// Number of bytes sent on success, or Error on failure
pub fn send(fd: Fd, buf: &[u8]) -> Result<usize, Error> {
    let ret =
        unsafe { raw::syscall3(nr::WRITE, fd.raw(), buf.as_ptr() as u64, buf.len() as u64) as i64 };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Receive data from a connected socket (TCP)
///
/// Uses the READ syscall for connected TCP sockets, since the kernel routes
/// FdKind::TcpConnection through ReadOperation::TcpConnection on READ.
///
/// # Arguments
/// * `fd` - Socket file descriptor
/// * `buf` - Buffer to receive into
///
/// # Returns
/// Number of bytes received on success, or Error on failure
pub fn recv(fd: Fd, buf: &mut [u8]) -> Result<usize, Error> {
    let read_once = |buffer: &mut [u8]| {
        let ret = unsafe {
            raw::syscall3(
                nr::READ,
                fd.raw(),
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
            ) as i64
        };
        Error::from_syscall(ret).map(|n| n as usize)
    };

    let deadline_ms = RECV_DEADLINE_MS.load(Ordering::Acquire);
    if deadline_ms == 0 {
        return read_once(buf);
    }

    let original_flags = match crate::io::fcntl_getfl(fd) {
        Ok(flags) => flags,
        Err(_) => return read_once(buf),
    };
    if crate::io::fcntl_setfl(
        fd,
        original_flags as i32 | crate::io::status_flags::O_NONBLOCK,
    )
    .is_err()
    {
        // Without non-blocking mode the deadline cannot be enforced, so retain
        // the ordinary blocking-read behavior instead of failing the receive.
        return read_once(buf);
    }

    let result = loop {
        // Do not use poll() on a connected TCP fd: at the first TLS handshake
        // read, it wedges the whole guest; the boot stops with no scheduling
        // anywhere (issue #568). Enforce the deadline with O_NONBLOCK plus a
        // sleeping retry, using only paths the kernel already exercises.
        match read_once(buf) {
            Ok(read) => break Ok(read),
            Err(Error::Os(Errno::EAGAIN)) => {
                let remaining_ms = crate::time::now_monotonic().ok().and_then(|now| {
                    if now.tv_sec < 0 || now.tv_nsec < 0 {
                        return None;
                    }
                    let now_ms = (now.tv_sec as u64)
                        .saturating_mul(1000)
                        .saturating_add((now.tv_nsec as u64) / 1_000_000);
                    deadline_ms
                        .checked_sub(now_ms)
                        .filter(|remaining| *remaining != 0)
                });
                let Some(remaining_ms) = remaining_ms else {
                    RECV_DEADLINE_FIRED.store(true, Ordering::Release);
                    break Err(Error::Os(Errno::ETIMEDOUT));
                };
                if let Err(error) = crate::time::sleep_ms(remaining_ms.min(20)) {
                    break Err(error);
                }
            }
            Err(error) => break Err(error),
        }
    };

    let _ = crate::io::fcntl_setfl(fd, original_flags as i32);
    result
}

/// Close a socket file descriptor.
///
/// This is a convenience wrapper around the raw close syscall for sockets.
fn close_fd(fd: Fd) {
    unsafe {
        raw::syscall1(nr::CLOSE, fd.raw());
    }
}

// ============================================================================
// RAII Socket Wrappers
// ============================================================================

/// RAII TCP connection.
pub struct TcpStream(OwnedFd);

impl TcpStream {
    /// Connect to a remote address.
    pub fn connect(addr: &SocketAddr) -> Result<TcpStream, Error> {
        let fd = socket(family(addr), SOCK_STREAM, 0)?;
        // If connect fails, we need to close the fd
        if let Err(e) = connect(fd, addr) {
            close_fd(fd);
            return Err(e);
        }
        Ok(TcpStream(OwnedFd::new(fd)))
    }

    /// Get the underlying file descriptor (borrowed, not owned).
    pub fn fd(&self) -> Fd {
        self.0.fd()
    }

    /// Read data from the connection.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, Error> {
        recv(self.0.fd(), buf)
    }

    /// Write data to the connection.
    pub fn write(&self, buf: &[u8]) -> Result<usize, Error> {
        send(self.0.fd(), buf)
    }

    /// Release the fd without closing it.
    pub fn into_raw_fd(self) -> Fd {
        self.0.into_raw()
    }
}

/// RAII UDP socket.
pub struct UdpSocket(OwnedFd);

impl UdpSocket {
    /// Create and bind a UDP socket.
    pub fn bind(addr: &SockAddrIn) -> Result<UdpSocket, Error> {
        let fd = socket(AF_INET as i32, SOCK_DGRAM as i32, 0)?;
        if let Err(e) = bind_inet(fd, addr) {
            close_fd(fd);
            return Err(e);
        }
        Ok(UdpSocket(OwnedFd::new(fd)))
    }

    /// Create an unbound UDP socket.
    pub fn new() -> Result<UdpSocket, Error> {
        let fd = socket(AF_INET as i32, SOCK_DGRAM as i32, 0)?;
        Ok(UdpSocket(OwnedFd::new(fd)))
    }

    /// Get the underlying file descriptor (borrowed, not owned).
    pub fn fd(&self) -> Fd {
        self.0.fd()
    }

    /// Send data to a destination address.
    pub fn send_to(&self, buf: &[u8], addr: &SockAddrIn) -> Result<usize, Error> {
        sendto(self.0.fd(), buf, addr)
    }

    /// Receive data and the sender's address.
    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SockAddrIn), Error> {
        let mut src_addr = SockAddrIn::default();
        let n = recvfrom(self.0.fd(), buf, Some(&mut src_addr))?;
        Ok((n, src_addr))
    }

    /// Release the fd without closing it.
    pub fn into_raw_fd(self) -> Fd {
        self.0.into_raw()
    }
}
