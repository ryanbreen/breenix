//! Packet sockets (packet(7)): an AF_PACKET datagram socket that sends and
//! receives one link-layer protocol's payloads, as arping(8) does with ARP.
//!
//! Linux and Breenix take the same numbers and `struct sockaddr_ll`, from
//! packet(7) and the rust-lang libc crate. Other hosts have no packet
//! sockets, so opening one there is unsupported.
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

/// A link-layer address as `struct sockaddr_ll` gives it: the interface's
/// index, the protocol (host order), the hardware type, the packet type a
/// received frame had (`PACKET_HOST` is 0, `PACKET_BROADCAST` 1), and the
/// hardware address.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinkAddress {
    pub ifindex: i32,
    pub protocol: u16,
    pub hatype: u16,
    pub pkttype: u8,
    pub address: Vec<u8>,
}

/// packet(7): sll_family, sll_protocol (network order), sll_ifindex,
/// sll_hatype, sll_pkttype, sll_halen, and eight bytes of sll_addr.
const SOCKADDR_LL: usize = 20;
/// AF_PACKET and SOCK_DGRAM (the libc crate's Linux values).
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const AF_PACKET: i32 = 17;
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const SOCK_DGRAM: i32 = 2;
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const SOCK_CLOEXEC: i32 = 0x80000;
/// recv(2)'s MSG_DONTWAIT.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const MSG_DONTWAIT: i32 = 0x40;

#[cfg_attr(not(any(target_os = "linux", target_os = "breenix")), allow(dead_code))]
impl LinkAddress {
    fn encode(&self) -> io::Result<[u8; SOCKADDR_LL]> {
        if self.address.len() > 8 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut raw = [0u8; SOCKADDR_LL];
        raw[0..2].copy_from_slice(&17u16.to_ne_bytes());
        raw[2..4].copy_from_slice(&self.protocol.to_be_bytes());
        raw[4..8].copy_from_slice(&self.ifindex.to_ne_bytes());
        raw[8..10].copy_from_slice(&self.hatype.to_ne_bytes());
        raw[10] = self.pkttype;
        raw[11] = self.address.len() as u8;
        raw[12..12 + self.address.len()].copy_from_slice(&self.address);
        Ok(raw)
    }

    fn decode(raw: &[u8; SOCKADDR_LL]) -> Self {
        let length = usize::from(raw[11]).min(8);
        Self {
            protocol: u16::from_be_bytes([raw[2], raw[3]]),
            ifindex: i32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]),
            hatype: u16::from_ne_bytes([raw[8], raw[9]]),
            pkttype: raw[10],
            address: raw[12..12 + length].to_vec(),
        }
    }
}

/// An AF_PACKET datagram socket.
pub struct PacketSocket {
    fd: OwnedFd,
}

impl AsFd for PacketSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod c {
    // SAFETY: the signatures follow socket(2), bind(2), sendto(2), and
    // recvfrom(2), with the address passed as bytes.
    unsafe extern "C" {
        pub fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        pub fn bind(fd: i32, addr: *const u8, len: u32) -> i32;
        pub fn sendto(fd: i32, buf: *const u8, len: usize, flags: i32, to: *const u32, tolen: u32)
            -> isize;
        pub fn recvfrom(
            fd: i32,
            buf: *mut u8,
            len: usize,
            flags: i32,
            from: *mut u32,
            fromlen: *mut u32,
        ) -> isize;
    }
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
impl PacketSocket {
    /// socket(AF_PACKET, SOCK_DGRAM, protocol), which packet(7) gives only
    /// to a privileged process (CAP_NET_RAW).
    pub fn open(protocol: u16) -> io::Result<Self> {
        use std::os::fd::FromRawFd;
        let wire = i32::from(protocol.to_be());
        // SAFETY: socket(2) takes three integers and returns a descriptor.
        let fd = unsafe { c::socket(AF_PACKET, SOCK_DGRAM | SOCK_CLOEXEC, wire) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is new, and nothing else owns it.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }

    /// Take only `to`'s protocol on its interface (bind(2)).
    pub fn bind(&self, to: &LinkAddress) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let raw = to.encode()?;
        // SAFETY: the 20-byte sockaddr_ll is readable for this call.
        if unsafe { c::bind(self.fd.as_raw_fd(), raw.as_ptr(), SOCKADDR_LL as u32) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send one payload to `to`, behind the header the kernel builds.
    pub fn send_to(&self, payload: &[u8], to: &LinkAddress) -> io::Result<usize> {
        use std::os::fd::AsRawFd;
        let raw = to.encode()?;
        // SAFETY: the payload and the 20-byte sockaddr_ll are readable for
        // this call; sendto(2) writes neither.
        let n = unsafe {
            c::sendto(
                self.fd.as_raw_fd(),
                payload.as_ptr(),
                payload.len(),
                0,
                raw.as_ptr().cast(),
                SOCKADDR_LL as u32,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }

    /// Receive one waiting payload and who sent it, without blocking; the
    /// error is WouldBlock when none waits.
    pub fn receive(&self, buffer: &mut [u8]) -> io::Result<(usize, LinkAddress)> {
        use std::os::fd::AsRawFd;
        let mut raw = [0u8; SOCKADDR_LL];
        let mut length = SOCKADDR_LL as u32;
        // SAFETY: the buffer and the sockaddr_ll are writable for the sizes
        // given, and length holds the latter's size.
        let n = unsafe {
            c::recvfrom(
                self.fd.as_raw_fd(),
                buffer.as_mut_ptr(),
                buffer.len(),
                MSG_DONTWAIT,
                raw.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if (length as usize) < 12 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(((n as usize).min(buffer.len()), LinkAddress::decode(&raw)))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
impl PacketSocket {
    pub fn open(_: u16) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn bind(&self, _: &LinkAddress) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn send_to(&self, _: &[u8], _: &LinkAddress) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn receive(&self, _: &mut [u8]) -> io::Result<(usize, LinkAddress)> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_address_round_trips_through_sockaddr_ll() {
        let address = LinkAddress {
            ifindex: 2,
            protocol: 0x0806,
            hatype: 1,
            pkttype: 1,
            address: vec![0xff; 6],
        };
        let raw = address.encode().unwrap();
        assert_eq!(&raw[2..4], &[0x08, 0x06]);
        assert_eq!(raw[11], 6);
        assert_eq!(LinkAddress::decode(&raw), address);
        let long = LinkAddress { address: vec![0; 9], ..address };
        assert!(long.encode().is_err());
    }
}
