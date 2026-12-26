//! Nonblocking TCP transport for collaboration sessions.
use crate::queue::OutputQueues;
pub use crate::queue::{SendError, Transport};
use alloc::{collections::BTreeMap, vec::Vec};
use libbreenix::{
    errno::Errno,
    error::Error,
    io::{self, poll_events, PollFd},
    raw,
    socket::{self, SockAddrIn},
    syscall::nr,
    types::{Fd, OwnedFd},
};

/// Let `fd` have its port while connections of an earlier socket on it still wait out their last
/// minute: SO_REUSEADDR, which both sockets need, so a server sets it before each bind. A port that
/// somebody listens on stays taken.
fn reuse_address(fd: Fd) -> Result<(), Error> {
    const SO_REUSEADDR: u64 = 2;
    set_option(fd, SOL_SOCKET, SO_REUSEADDR, 1)
}

/// Have the kernel ask a silent peer whether it is still there. One that vanished without a word, as a
/// machine does that lost its network or its power, ends the connection within a minute.
fn keep_alive(fd: Fd) -> Result<(), Error> {
    const SO_KEEPALIVE: u64 = 9;
    const IPPROTO_TCP: u64 = 6;
    const TCP_KEEPIDLE: u64 = 4;
    const TCP_KEEPINTVL: u64 = 5;
    const TCP_KEEPCNT: u64 = 6;
    set_option(fd, IPPROTO_TCP, TCP_KEEPIDLE, 30)?;
    set_option(fd, IPPROTO_TCP, TCP_KEEPINTVL, 5)?;
    set_option(fd, IPPROTO_TCP, TCP_KEEPCNT, 5)?;
    set_option(fd, SOL_SOCKET, SO_KEEPALIVE, 1)
}

const SOL_SOCKET: u64 = 1;
fn set_option(fd: Fd, level: u64, name: u64, value: i32) -> Result<(), Error> {
    // SAFETY: the kernel reads the four bytes of `value`, which outlives the call.
    let ret = unsafe { raw::syscall5(nr::SETSOCKOPT, fd.raw(), level, name, &value as *const i32 as u64, size_of_val(&value) as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub struct TcpTransport {
    listener: Option<OwnedFd>,
    connections: BTreeMap<u32, OwnedFd>,
    next: u32,
}
impl TcpTransport {
    pub fn bind(address: [u8; 4], port: u16) -> Result<Self, Error> {
        let listener = OwnedFd::new(socket::socket(
            socket::AF_INET,
            socket::SOCK_STREAM | socket::SOCK_NONBLOCK,
            0,
        )?);
        // A session that ended a moment ago leaves connections that wait on this port.
        reuse_address(listener.fd())?;
        socket::bind_inet(listener.fd(), &SockAddrIn::new(address, port))?;
        socket::listen(listener.fd(), 16)?;
        Ok(Self {
            listener: Some(listener),
            connections: BTreeMap::new(),
            next: 1,
        })
    }
    pub fn client() -> Self {
        Self {
            listener: None,
            connections: BTreeMap::new(),
            next: 1,
        }
    }
    pub fn connect(&mut self, address: [u8; 4], port: u16) -> Result<u32, Error> {
        let fd = OwnedFd::new(socket::socket(
            socket::AF_INET,
            socket::SOCK_STREAM | socket::SOCK_NONBLOCK,
            0,
        )?);
        keep_alive(fd.fd())?;
        match socket::connect_inet(fd.fd(), &SockAddrIn::new(address, port)) {
            Ok(()) | Err(Error::Os(Errno::EINPROGRESS)) => {}
            Err(error) => return Err(error),
        }
        let id = self.next;
        self.next = self.next.checked_add(1).ok_or(Error::Os(Errno::EMFILE))?;
        self.connections.insert(id, fd);
        Ok(id)
    }
    /// Take the next connection, and with it the address that it comes from.
    pub fn accept(&mut self) -> Result<(u32, [u8; 4]), Error> {
        let mut from = SockAddrIn::new([0; 4], 0);
        let fd = OwnedFd::new(socket::accept(
            self.listener.as_ref().ok_or(Error::Os(Errno::EBADF))?.fd(),
            Some(&mut from),
        )?);
        let flags = io::fcntl_getfl(fd.fd())?;
        io::fcntl_setfl(fd.fd(), flags as i32 | io::status_flags::O_NONBLOCK)?;
        keep_alive(fd.fd())?;
        Ok((self.adopt(fd)?, from.addr))
    }
    /// Go on with a connection that another transport took.
    pub fn adopt(&mut self, fd: OwnedFd) -> Result<u32, Error> {
        let id = self.next;
        self.next = self.next.checked_add(1).ok_or(Error::Os(Errno::EMFILE))?;
        self.connections.insert(id, fd);
        Ok(id)
    }
    /// Give a connection away, for another transport to `adopt`.
    pub fn take(&mut self, conn: u32) -> Option<OwnedFd> { self.connections.remove(&conn) }
    pub fn close(&mut self, conn: u32) {
        self.connections.remove(&conn);
    }
    pub fn recv(&self, conn: u32, bytes: &mut [u8]) -> Result<usize, Error> {
        socket::recv(
            self.connections
                .get(&conn)
                .ok_or(Error::Os(Errno::EBADF))?
                .fd(),
            bytes,
        )
    }
    pub fn poll_fds(&self, queues: &OutputQueues) -> Vec<(Option<u32>, PollFd)> {
        let mut fds = Vec::new();
        if let Some(listener) = &self.listener {
            fds.push((None, PollFd::new(listener.fd(), poll_events::POLLIN)));
        }
        for (&id, fd) in &self.connections {
            let mut events = poll_events::POLLIN;
            if queues.wants_write(id) {
                events |= poll_events::POLLOUT;
            }
            fds.push((Some(id), PollFd::new(fd.fd(), events)));
        }
        fds
    }
}
impl Transport for TcpTransport {
    type Error = Error;
    fn send(&mut self, conn: u32, bytes: &[u8]) -> Result<usize, SendError<Error>> {
        let fd = self
            .connections
            .get(&conn)
            .ok_or(SendError::Other(Error::Os(Errno::EBADF)))?;
        socket::send(fd.fd(), bytes).map_err(|e| match e {
            Error::Os(Errno::EAGAIN) => SendError::WouldBlock,
            e => SendError::Other(e),
        })
    }
}
