//! ICMPv6 sockets (RFC 4443 and RFC 3542) for ping's IPv6 form.
//!
//! The kernel fills in and checks the ICMPv6 checksum, and it hands over a
//! message without its IPv6 header. Linux keeps the errors of a socket's own
//! packets in a queue of their own (ipv6(7), IPV6_RECVERR). macOS and FreeBSD
//! have no such queue, so an error is one more message to read.
use crate::tcp::{Address, IPV6};
use std::{
    io,
    net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd},
    time::{Duration, SystemTime},
};

// SAFETY: the signatures follow socket(2), bind(2), setsockopt(2), and
// recvmsg(2), with the address and the option passed as bytes.
unsafe extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn bind(fd: i32, addr: *const u8, len: u32) -> i32;
    fn setsockopt(fd: i32, level: i32, option: i32, value: *const std::ffi::c_void, len: u32) -> i32;
    pub(crate) fn recvmsg(fd: i32, message: *mut Header, flags: i32) -> isize;
}

const IPPROTO_IPV6: i32 = 41;
const IPPROTO_ICMPV6: i32 = 58;
/// MSG_CTRUNC, the flag that says control data was cut off.
const CONTROL_CUT: i32 = if cfg!(any(target_os = "linux", target_os = "breenix")) { 8 } else { 0x20 };

/// The options a caller can set, each to an integer.
#[derive(Clone, Copy)]
pub enum Setting {
    /// SO_DEBUG
    Debug,
    /// SO_DONTROUTE
    DontRoute,
    /// SO_SNDBUF
    SendBuffer,
    /// SO_RCVBUF
    ReceiveBuffer,
    /// SO_MARK
    Mark,
    UnicastHops,
    MulticastHops,
    /// An interface's index.
    MulticastInterface,
    MulticastLoop,
    TrafficClass,
    /// The path MTU discovery of ipv6(7): 0 is dont, 1 want, 2 do, and 3 probe.
    Discovery,
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod host {
    use super::{Setting, IPPROTO_IPV6};
    pub const TIMESTAMP: (i32, i32) = (1, 29);
    pub const TIMESTAMP_DATA: i32 = 29;
    pub const RECEIVE_HOPS: (i32, i32) = (IPPROTO_IPV6, 51);
    pub const HOPS_DATA: i32 = 52;
    /// IPV6_RECVERR, which is also the type of its control message.
    pub const ERRORS: i32 = 25;
    /// CMSG_ALIGN's unit, and the length of a cmsghdr with its padding.
    pub const ALIGN: usize = 8;
    pub const CONTROL_HEADER: usize = 16;

    pub fn option(setting: Setting) -> Option<(i32, i32)> {
        Some(match setting {
            Setting::Debug => (1, 1),
            Setting::DontRoute => (1, 5),
            Setting::SendBuffer => (1, 7),
            Setting::ReceiveBuffer => (1, 8),
            Setting::Mark => (1, 36),
            Setting::UnicastHops => (IPPROTO_IPV6, 16),
            Setting::MulticastInterface => (IPPROTO_IPV6, 17),
            Setting::MulticastHops => (IPPROTO_IPV6, 18),
            Setting::MulticastLoop => (IPPROTO_IPV6, 19),
            Setting::Discovery => (IPPROTO_IPV6, 23),
            Setting::TrafficClass => (IPPROTO_IPV6, 67),
        })
    }
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod host {
    use super::{Setting, IPPROTO_IPV6};
    pub const TIMESTAMP: (i32, i32) = (0xffff, 0x400);
    pub const TIMESTAMP_DATA: i32 = 2;
    pub const RECEIVE_HOPS: (i32, i32) = (IPPROTO_IPV6, 37);
    pub const HOPS_DATA: i32 = 47;
    pub const ALIGN: usize = if cfg!(target_os = "macos") { 4 } else { 8 };
    pub const CONTROL_HEADER: usize = 12usize.next_multiple_of(ALIGN);

    pub fn option(setting: Setting) -> Option<(i32, i32)> {
        Some(match setting {
            Setting::Debug => (0xffff, 1),
            Setting::DontRoute => (0xffff, 0x10),
            Setting::SendBuffer => (0xffff, 0x1001),
            Setting::ReceiveBuffer => (0xffff, 0x1002),
            Setting::UnicastHops => (IPPROTO_IPV6, 4),
            Setting::MulticastInterface => (IPPROTO_IPV6, 9),
            Setting::MulticastHops => (IPPROTO_IPV6, 10),
            Setting::MulticastLoop => (IPPROTO_IPV6, 11),
            Setting::TrafficClass => (IPPROTO_IPV6, if cfg!(target_os = "macos") { 36 } else { 61 }),
            Setting::Mark | Setting::Discovery => return None,
        })
    }
}

/// msghdr and cmsghdr count in a size_t on Linux, and in 32 bits on the BSDs.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
type Length = usize;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
type Length = u32;

#[repr(C)]
pub(crate) struct Vector {
    pub base: *mut u8,
    pub len: usize,
}
#[repr(C)]
pub(crate) struct Header {
    pub name: *mut u8,
    pub name_len: u32,
    pub vectors: *mut Vector,
    pub vectors_len: Length,
    pub control: *mut u64,
    pub control_len: Length,
    pub flags: i32,
}

fn checked(status: i32) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// An ICMPv6 error about a packet this socket sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trouble {
    /// Where the packet was going.
    pub target: Ipv6Addr,
    /// The ICMPv6 type and code.
    pub kind: u8,
    pub code: u8,
    /// The MTU of a packet that is too big, or the place of a bad parameter.
    pub info: u32,
}

pub struct Message {
    /// Who sent the message, or None for an error the local kernel found.
    pub from: Option<SocketAddrV6>,
    pub size: usize,
    pub hops: Option<u8>,
    pub time: Option<SystemTime>,
    /// Set for a message from the error queue. The data is then the packet
    /// the error is about.
    pub trouble: Option<Trouble>,
}

pub struct Socket {
    socket: UdpSocket,
    /// A raw socket sees every ICMPv6 message, and it keeps the identifier
    /// the caller writes. The other kind, on Linux, sees only replies to its
    /// own requests, whose identifier the kernel fills in.
    pub raw: bool,
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl Socket {
    /// Open an echo socket, or a raw one where the system does not let this
    /// user have the first (ping_group_range) or the caller asks for it. The
    /// error comes with the kind that was refused last: true for raw.
    pub fn open(raw: bool) -> Result<Self, (io::Error, bool)> {
        let create = |raw: bool| {
            // SAFETY: socket takes three integers.
            let fd = unsafe { socket(IPV6.into(), if raw { 3 } else { 2 }, IPPROTO_ICMPV6) };
            if fd < 0 {
                return Err((io::Error::last_os_error(), raw));
            }
            // SAFETY: the descriptor is fresh, and it takes datagram calls.
            let socket = unsafe { UdpSocket::from_raw_fd(fd) };
            socket.set_nonblocking(true).map_err(|error| (error, raw))?;
            Ok(Self { socket, raw })
        };
        if raw {
            return create(true);
        }
        match create(false) {
            // EPROTONOSUPPORT is a kernel without echo sockets.
            Err((error, _))
                if error.kind() == io::ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(43 | 93)) =>
            {
                create(true)
            }
            result => result,
        }
    }

    fn write_option(&self, (level, option): (i32, i32), value: &[u8]) -> io::Result<()> {
        // SAFETY: the option reads value.len() live bytes during this call.
        checked(unsafe {
            setsockopt(self.socket.as_raw_fd(), level, option, value.as_ptr().cast(), value.len() as u32)
        })
    }

    pub fn set(&self, setting: Setting, value: i32) -> io::Result<()> {
        let option = host::option(setting).ok_or(io::ErrorKind::Unsupported)?;
        self.write_option(option, &value.to_ne_bytes())
    }

    /// Ask for the hop limit and the arrival time of each message, and for
    /// the error queue. A kernel without one of them only leaves it out of
    /// the messages.
    pub fn request_details(&self) {
        let on = 1i32.to_ne_bytes();
        let _ = self.write_option(host::RECEIVE_HOPS, &on);
        let _ = self.write_option(host::TIMESTAMP, &on);
        #[cfg(any(target_os = "linux", target_os = "breenix"))]
        let _ = self.write_option((IPPROTO_IPV6, host::ERRORS), &on);
    }

    /// Send and receive on this interface only.
    pub fn bind_device(&self, name: &[u8], index: u32) -> io::Result<()> {
        bind_device(&self.socket, name, index)
    }

    /// Bind the source address. The port is the echo identifier that an echo
    /// socket is to use, or 0 for one that the kernel picks.
    pub fn bind(&self, local: SocketAddrV6) -> io::Result<()> {
        let address = Address::of(SocketAddr::V6(local));
        // SAFETY: bind reads the 28 live bytes of the socket address.
        checked(unsafe { bind(self.socket.as_raw_fd(), address.0.as_ptr(), 28) })
    }

    pub fn connect(&self, target: SocketAddrV6) -> io::Result<()> {
        self.socket.connect(target)
    }

    pub fn send(&self, data: &[u8], target: Option<SocketAddrV6>) -> io::Result<usize> {
        match target {
            Some(target) => self.socket.send_to(data, target),
            None => self.socket.send(data),
        }
    }

    /// The echo identifier the kernel gave an echo socket on Linux.
    pub fn identifier(&self) -> Option<u16> {
        let own = cfg!(any(target_os = "linux", target_os = "breenix")) && !self.raw;
        own.then(|| self.socket.local_addr().ok().map(|a| a.port())).flatten()
    }

    /// Take the next error about this socket's packets, if one waits.
    pub fn error(&self, data: &mut [u8]) -> io::Result<Option<Message>> {
        #[cfg(any(target_os = "linux", target_os = "breenix"))]
        return match self.read(data, 0x2000) {
            Ok(message) => Ok(Some(message)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        };
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        {
            let _ = data;
            Ok(None)
        }
    }

    /// Take the next message. WouldBlock says that none waits.
    pub fn receive(&self, data: &mut [u8]) -> io::Result<Message> {
        self.read(data, 0)
    }

    fn read(&self, data: &mut [u8], flags: i32) -> io::Result<Message> {
        let mut name = Address([0; 28]);
        let mut control = [0u64; 64];
        let mut vector = Vector { base: data.as_mut_ptr(), len: data.len() };
        let mut header = Header {
            name: name.0.as_mut_ptr(),
            name_len: 28,
            vectors: &mut vector,
            vectors_len: 1,
            control: control.as_mut_ptr(),
            control_len: size_of_val(&control) as Length,
            flags: 0,
        };
        // SAFETY: the name, the vector, the data, and the control buffer are
        // distinct live buffers of the lengths given. The socket does not block.
        let size = unsafe { recvmsg(self.socket.as_raw_fd(), &mut header, flags) };
        if size < 0 {
            return Err(io::Error::last_os_error());
        }
        let size = (size as usize).min(data.len());
        let bytes: Vec<u8> = control.into_iter().flat_map(u64::to_ne_bytes).collect();
        let length = if header.flags & CONTROL_CUT != 0 { 0 } else { bytes.len().min(header.control_len as usize) };
        let mut message = details(&bytes[..length]);
        message.size = size;
        // The name in an error is where the packet was going.
        let name = address(&name.0[..28.min(header.name_len as usize)]);
        match (&mut message.trouble, name) {
            (Some(trouble), Some(name)) => trouble.target = *name.ip(),
            (None, name) if flags == 0 => message.from = name,
            _ => {}
        }
        Ok(message)
    }
}

/// Read a sockaddr_in6.
fn address(bytes: &[u8]) -> Option<SocketAddrV6> {
    let bytes: &[u8; 28] = bytes.try_into().ok()?;
    let family = if cfg!(any(target_os = "linux", target_os = "breenix")) {
        u16::from_ne_bytes([bytes[0], bytes[1]])
    } else {
        bytes[1].into()
    };
    if family != IPV6.into() {
        return None;
    }
    let ip: [u8; 16] = bytes[8..24].try_into().ok()?;
    let word = |at: usize| [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
    Some(SocketAddrV6::new(
        Ipv6Addr::from(ip),
        u16::from_be_bytes([bytes[2], bytes[3]]),
        u32::from_be_bytes(word(4)),
        u32::from_ne_bytes(word(24)),
    ))
}

/// Read the control messages: a run of cmsghdr records.
fn details(mut control: &[u8]) -> Message {
    let mut message = Message { from: None, size: 0, hops: None, time: None, trouble: None };
    while let Some((length, level, kind)) = control_header(control) {
        let Some(data) = control.get(host::CONTROL_HEADER..length) else {
            break;
        };
        let word = |at: usize| data.get(at..at + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
        if (level, kind) == (host::TIMESTAMP.0, host::TIMESTAMP_DATA) {
            // A timeval: 64-bit seconds, then microseconds in 32 or 64 bits.
            let seconds = data.first_chunk::<8>().map(|b| u64::from_ne_bytes(*b));
            if let (Some(seconds), Some(micros @ 0..1_000_000)) = (seconds, word(8)) {
                message.time = SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, micros * 1000));
            }
        } else if (level, kind) == (IPPROTO_IPV6, host::HOPS_DATA) {
            message.hops = word(0).and_then(|hops| u8::try_from(hops).ok());
        }
        // The sock_extended_err of recvmsg(2), then who reported the error.
        // Origin 3 is ICMPv6. Origin 1 is the local kernel, which the failed
        // send has already reported.
        #[cfg(any(target_os = "linux", target_os = "breenix"))]
        if (level, kind) == (IPPROTO_IPV6, host::ERRORS) && data.len() >= 16 && data[4] == 3 {
            message.trouble = 
                Some(Trouble { target: Ipv6Addr::UNSPECIFIED, kind: data[5], code: data[6], info: word(8).unwrap_or(0) });
            message.from = data.get(16..44).and_then(address);
        }
        control = control.get(length.next_multiple_of(host::ALIGN)..).unwrap_or_default();
    }
    message
}

/// The length, level, and type of the first cmsghdr.
fn control_header(control: &[u8]) -> Option<(usize, i32, i32)> {
    let width = size_of::<Length>();
    let length = control.get(..width)?.iter().rev().fold(0usize, |n, b| n << 8 | usize::from(*b));
    let word = |at: usize| control.get(at..at + 4).map(|b| i32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
    (length >= host::CONTROL_HEADER).then_some((length, word(width)?, word(width + 4)?))
}

/// SO_BINDTODEVICE takes the interface's name. macOS has IPV6_BOUND_IF, which
/// takes its index. FreeBSD has neither.
fn bind_device(socket: &UdpSocket, name: &[u8], index: u32) -> io::Result<()> {
    let (level, option, value) = if cfg!(any(target_os = "linux", target_os = "breenix")) {
        (1, 25, name.to_vec())
    } else if cfg!(target_os = "macos") {
        (IPPROTO_IPV6, 125, index.to_ne_bytes().to_vec())
    } else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    // SAFETY: the option reads value.len() live bytes during this call.
    checked(unsafe { setsockopt(socket.as_raw_fd(), level, option, value.as_ptr().cast(), value.len() as u32) })
}

/// The address this host would send from to reach the target, found by
/// connecting a datagram socket, which sends nothing. The device is an
/// interface's name and index.
pub fn source(target: SocketAddrV6, device: Option<(&[u8], u32)>) -> io::Result<SocketAddrV6> {
    #[cfg(not(target_os = "breenix"))]
    let probe = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
    // Breenix has no UDP over IPv6, only echo sockets.
    #[cfg(target_os = "breenix")]
    let probe = Socket::open(false).map_err(|(error, _)| error)?.socket;
    if let Some((name, index)) = device {
        // Without the right to bind, the routing table's choice has to do.
        let _ = bind_device(&probe, name, index);
    }
    // The port is discard's. Port 0 is not a destination that macOS takes.
    probe.connect(SocketAddrV6::new(*target.ip(), 9, target.flowinfo(), target.scope_id()))?;
    match probe.local_addr()? {
        SocketAddr::V6(local) => Ok(local),
        SocketAddr::V4(_) => Err(io::ErrorKind::AddrNotAvailable.into()),
    }
}

/// The index of a network interface.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub fn interface_index(name: &[u8]) -> io::Result<u32> {
    let mut request = [0; crate::netcfg::IFREQ];
    // The name's field is 16 bytes, and the last of them ends it.
    if name.is_empty() || name.len() > 15 || name.contains(&0) {
        return Err(io::ErrorKind::NotFound.into());
    }
    request[..name.len()].copy_from_slice(name);
    crate::netcfg::interface(0x8933, &mut request)?;
    Ok(u32::from_ne_bytes([request[16], request[17], request[18], request[19]]))
}

/// The name of the interface with this index.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub fn interface_name(index: u32) -> Option<Vec<u8>> {
    let mut request = [0; crate::netcfg::IFREQ];
    request[16..20].copy_from_slice(&index.to_ne_bytes());
    crate::netcfg::interface(0x8910, &mut request).ok()?;
    request[..16].split(|b| *b == 0).next().filter(|name| !name.is_empty()).map(Vec::from)
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn interface_index(name: &[u8]) -> io::Result<u32> {
    // SAFETY: if_nametoindex(3) reads a terminated name.
    unsafe extern "C" {
        fn if_nametoindex(name: *const std::ffi::c_char) -> u32;
    }
    let name = std::ffi::CString::new(name)?;
    // SAFETY: the terminated name outlives the call.
    match unsafe { if_nametoindex(name.as_ptr()) } {
        0 => Err(io::Error::last_os_error()),
        index => Ok(index),
    }
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn interface_name(index: u32) -> Option<Vec<u8>> {
    // SAFETY: if_indextoname(3) writes at most IF_NAMESIZE (16) bytes.
    unsafe extern "C" {
        fn if_indextoname(index: u32, name: *mut u8) -> *mut u8;
    }
    let mut name = [0u8; 16];
    // SAFETY: the buffer holds the 16 bytes the call may write.
    if unsafe { if_indextoname(index, name.as_mut_ptr()) }.is_null() {
        return None;
    }
    name.split(|b| *b == 0).next().map(Vec::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(level: i32, kind: i32, data: &[u8]) -> Vec<u8> {
        let length = host::CONTROL_HEADER + data.len();
        let mut record = (length as Length).to_ne_bytes().to_vec();
        record.extend(level.to_ne_bytes());
        record.extend(kind.to_ne_bytes());
        record.resize(host::CONTROL_HEADER, 0);
        record.extend(data);
        record.resize(length.next_multiple_of(host::ALIGN), 0);
        record
    }

    #[test]
    fn hops_and_time_come_from_the_control_messages() {
        let mut time = 1_700_000_000u64.to_ne_bytes().to_vec();
        time.extend(250_000u64.to_ne_bytes());
        let mut control = record(IPPROTO_IPV6, host::HOPS_DATA, &64u32.to_ne_bytes());
        control.extend(record(host::TIMESTAMP.0, host::TIMESTAMP_DATA, &time));
        let message = details(&control);
        assert_eq!(message.hops, Some(64));
        assert_eq!(message.time, Some(SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_250)));
        // A record that claims more than there is ends the list.
        let message = details(&control[..control.len() - 8]);
        assert_eq!((message.hops, message.time), (Some(64), None));
    }

    /// The reporter is the router in the control message, and an error the
    /// kernel itself found is not one from the network.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_error_names_the_router_that_reported_it() {
        let mut data = vec![113, 0, 0, 0, 3, 1, 3, 0];
        data.extend(1300u32.to_ne_bytes());
        data.extend([0; 4]);
        data.extend(Address::of(SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 7))).0);
        let message = details(&record(IPPROTO_IPV6, host::ERRORS, &data));
        assert_eq!(message.trouble, Some(Trouble { target: Ipv6Addr::UNSPECIFIED, kind: 1, code: 3, info: 1300 }));
        assert_eq!(message.from, Some(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 7)));
        data[4] = 1;
        assert_eq!(details(&record(IPPROTO_IPV6, host::ERRORS, &data)).trouble, None);
    }
}
