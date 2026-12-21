//! AF_INET datagram descriptors and Linux recvmsg(2) ancillary data.
//! The caller owns the packet storage. No pointers escape a syscall.
use std::{io, net::UdpSocket, os::fd::FromRawFd};

// SAFETY: setsockopt(2) takes a descriptor, a level, an option name, and a
// pointer to the option's len bytes, which it only reads.
unsafe extern "C" {
    fn setsockopt(fd: i32, level: i32, opt: i32, ptr: *const std::ffi::c_void, len: u32) -> i32;
}

/// Timestamp messages require a raw IPv4 ICMP socket.
pub fn timestamp_socket(options: &[u8]) -> io::Result<UdpSocket> {
    use std::os::fd::AsRawFd;
    // SAFETY: socket(2) takes three integers.
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    }
    // SAFETY: AF_INET, SOCK_RAW, and IPPROTO_ICMP are integer arguments.
    let fd = unsafe { socket(2, 3, 1) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the fresh descriptor has one owner and supports datagrams.
    let sock = unsafe { UdpSocket::from_raw_fd(fd) };
    if !options.is_empty() {
        let opt = if cfg!(any(target_os = "linux", target_os = "breenix")) {
            4
        } else {
            1
        };
        let len = u32::try_from(options.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: IP_OPTIONS reads at most len live bytes during this call.
        if unsafe { setsockopt(sock.as_raw_fd(), 0, opt, options.as_ptr().cast(), len) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(sock)
}

/// Prefer an echo-only socket. A privileged caller can still use ICMP
/// when the system has disabled echo sockets via ping_group_range.
pub fn open() -> io::Result<(UdpSocket, bool)> {
    // SAFETY: socket(2) takes three integers.
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    }
    let create = |kind| {
        // SAFETY: AF_INET and IPPROTO_ICMP, with no pointer arguments.
        let fd = unsafe { socket(2, kind, 1) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is fresh and supports datagram operations.
        Ok(unsafe { UdpSocket::from_raw_fd(fd) })
    };
    match create(2) {
        Ok(s) => Ok((s, false)),
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                || matches!(e.raw_os_error(), Some(43 | 93)) =>
        {
            create(3).map(|s| (s, true))
        }
        Err(e) => Err(e),
    }
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
pub mod queue {
    use std::{
        io,
        net::{Ipv4Addr, SocketAddrV4, UdpSocket},
        os::fd::AsRawFd,
    };

    #[repr(C)]
    struct IoVec {
        base: *mut u8,
        len: usize,
    }
    #[repr(C)]
    struct Header {
        name: *mut u32,
        namelen: u32,
        iov: *mut IoVec,
        iovlen: usize,
        control: *mut u64,
        controllen: usize,
        flags: i32,
    }
    // SAFETY: Linux and Breenix use these socket(2) signatures and msghdr layout.
    unsafe extern "C" {
        fn recvmsg(fd: i32, msg: *mut Header, flags: i32) -> isize;
    }
    pub fn enable(socket: &UdpSocket) -> io::Result<()> {
        // IP_RECVERR, IP_RECVTTL, and SO_TIMESTAMP.
        for (level, option) in [(0, 11), (0, 12), (1, 29)] {
            // SAFETY: the option reads one initialized integer for this call.
            if unsafe {
                super::setsockopt(
                    socket.as_raw_fd(),
                    level,
                    option,
                    std::ptr::from_ref(&1i32).cast(),
                    4,
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub struct Message {
        pub from: SocketAddrV4,
        pub size: usize,
        pub control: Vec<u8>,
    }
    pub fn receive(socket: &UdpSocket, data: &mut [u8], errors: bool) -> io::Result<Message> {
        let mut name = [0u32; 4];
        let mut ancillary = [0u64; 32];
        let mut iov = IoVec {
            base: data.as_mut_ptr(),
            len: data.len(),
        };
        let mut msg = Header {
            name: name.as_mut_ptr(),
            namelen: 16,
            iov: &mut iov,
            iovlen: 1,
            control: ancillary.as_mut_ptr(),
            controllen: size_of_val(&ancillary),
            flags: 0,
        };
        let flags = 0x40 | if errors { 0x2000 } else { 0 }; // MSG_DONTWAIT | MSG_ERRQUEUE
                                                            // SAFETY: name, iovec, data, and control are distinct live writable buffers.
        let n = unsafe { recvmsg(socket.as_raw_fd(), &mut msg, flags) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if msg.flags & (8 | 32) != 0
            || msg.namelen != 16
            || n as usize > data.len()
            || msg.controllen > size_of_val(&ancillary)
            || name[0] as u16 != 2
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete IPv4 message",
            ));
        }
        let from = SocketAddrV4::new(
            Ipv4Addr::from(name[1].to_ne_bytes()),
            u16::from_be((name[0] >> 16) as u16),
        );
        let control = ancillary
            .into_iter()
            .flat_map(u64::to_ne_bytes)
            .take(msg.controllen)
            .collect();
        Ok(Message {
            from,
            size: n as usize,
            control,
        })
    }
}
