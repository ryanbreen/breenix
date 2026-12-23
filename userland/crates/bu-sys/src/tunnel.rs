//! IPv4 tunnel devices, for iptunnel: the four private requests (ioctl(2)) of
//! the ipip, gre, and sit drivers.
//!
//! The request numbers are the first four of the SIOCDEVPRIVATE range, and
//! the record is the tunnel drivers' struct ip_tunnel_parm, as net-tools
//! 2.10's iptunnel passes it, observed as a black box (`strace -X raw
//! iptunnel ...`). An interface that is no tunnel gives those numbers other
//! meanings, so the caller must name a tunnel, or a tunnel driver's base
//! device. Breenix has no tunnel drivers: there a change gets EOPNOTSUPP, and
//! a name it does not know ENODEV. macOS and FreeBSD answer ENOSYS.
use crate::calls::{call, ioctl, number};
use std::{
    io,
    net::Ipv4Addr,
    os::fd::{AsFd, FromRawFd, OwnedFd},
};

/// GRE header flags, in host byte order: a checksum, a key, and a sequence
/// number (RFC 2890).
pub const CHECKSUM: u16 = 0x8000;
pub const KEY: u16 = 0x2000;
pub const SEQUENCE: u16 = 0x1000;

/// The parameters of a tunnel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub name: String,
    /// The index of the device the tunnel is bound to, or 0.
    pub link: u32,
    pub in_flags: u16,
    pub out_flags: u16,
    pub in_key: u32,
    pub out_key: u32,
    pub tos: u8,
    pub ttl: u8,
    /// Set the outer header's don't-fragment bit.
    pub dont_fragment: bool,
    /// The IP protocol number of the driver: 4 for ipip, 47 for gre, and 41
    /// for sit.
    pub protocol: u8,
    pub local: Ipv4Addr,
    pub remote: Ipv4Addr,
}

const LEN: usize = 52;

impl Tunnel {
    /// A tunnel of this protocol with no other parameter set.
    pub fn new(name: &str, protocol: u8) -> Self {
        Self {
            name: name.into(),
            link: 0,
            in_flags: 0,
            out_flags: 0,
            in_key: 0,
            out_key: 0,
            tos: 0,
            ttl: 0,
            dont_fragment: false,
            protocol,
            local: Ipv4Addr::UNSPECIFIED,
            remote: Ipv4Addr::UNSPECIFIED,
        }
    }

    /// struct ip_tunnel_parm: a 16-byte name, the link, two flag words, two
    /// keys, and an IPv4 header (RFC 791), with the flags, keys, and header
    /// in network byte order.
    fn encode(&self) -> io::Result<[u8; LEN]> {
        let mut record = [0; LEN];
        record[..16].copy_from_slice(&interface(&self.name)?);
        record[16..20].copy_from_slice(&self.link.to_ne_bytes());
        record[20..22].copy_from_slice(&self.in_flags.to_be_bytes());
        record[22..24].copy_from_slice(&self.out_flags.to_be_bytes());
        record[24..28].copy_from_slice(&self.in_key.to_be_bytes());
        record[28..32].copy_from_slice(&self.out_key.to_be_bytes());
        // Version 4 and a header of five words.
        record[32] = 0x45;
        record[33] = self.tos;
        if self.dont_fragment {
            record[38..40].copy_from_slice(&DONT_FRAGMENT.to_be_bytes());
        }
        record[40] = self.ttl;
        record[41] = self.protocol;
        record[44..48].copy_from_slice(&self.local.octets());
        record[48..52].copy_from_slice(&self.remote.octets());
        Ok(record)
    }

    fn decode(record: &[u8; LEN]) -> Self {
        let half = |at: usize| u16::from_be_bytes([record[at], record[at + 1]]);
        let quad = |at: usize| [record[at], record[at + 1], record[at + 2], record[at + 3]];
        let end = record[..16].iter().position(|&b| b == 0).unwrap_or(16);
        Self {
            name: String::from_utf8_lossy(&record[..end]).into_owned(),
            link: u32::from_ne_bytes(quad(16)),
            in_flags: half(20),
            out_flags: half(22),
            in_key: u32::from_be_bytes(quad(24)),
            out_key: u32::from_be_bytes(quad(28)),
            tos: record[33],
            ttl: record[40],
            dont_fragment: half(38) & DONT_FRAGMENT != 0,
            protocol: record[41],
            local: quad(44).into(),
            remote: quad(48).into(),
        }
    }
}

const DONT_FRAGMENT: u16 = 0x4000;

/// An interface name as ifreq holds it, NUL-terminated.
fn interface(name: &str) -> io::Result<[u8; 16]> {
    let mut field = [0; 16];
    if name.len() > 15 || name.contains('\0') {
        return Err(io::Error::from_raw_os_error(crate::errno::ENODEV));
    }
    field[..name.len()].copy_from_slice(name.as_bytes());
    Ok(field)
}

/// What to do with a tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Add = 0x89f1,
    Delete = 0x89f2,
    Change = 0x89f3,
}
const GET: usize = 0x89f0;

/// Send a request about `tunnel` to the interface `device`.
fn request(device: &str, tunnel: &Tunnel, request: usize) -> io::Result<Tunnel> {
    /// struct ifreq with a pointer member: 40 bytes on LP64.
    #[repr(C)]
    struct Request {
        name: [u8; 16],
        data: *mut [u8; LEN],
        rest: [u64; 2],
    }
    let name = interface(device)?;
    let mut record = tunnel.encode()?;
    // AF_INET, SOCK_DGRAM, and SOCK_CLOEXEC of the libc crate.
    // SAFETY: socket(2) takes three integers.
    let fd = unsafe { call(number::SOCKET, [2, 2 | 0x80000, 0, 0, 0, 0]) }?;
    // SAFETY: the call returned this new descriptor, so nothing else owns it.
    let socket = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let mut ifreq = Request { name, data: &mut record, rest: [0; 2] };
    // SAFETY: a tunnel driver reads and writes the 52-byte record that the
    // live ifreq points to, and the kernel writes at most the 40 bytes of the
    // ifreq. The numbers are among the four above.
    unsafe { ioctl(socket.as_fd(), request, &mut ifreq as *mut Request as usize) }?;
    Ok(Tunnel::decode(&record))
}

/// The parameters of the tunnel `device`.
pub fn get(device: &str) -> io::Result<Tunnel> {
    request(device, &Tunnel::new("", 0), GET)
}

/// Add, change, or delete `tunnel` through the interface `device`: the tunnel
/// itself, or for a new one its driver's base device.
pub fn change(device: &str, tunnel: &Tunnel, change: Change) -> io::Result<()> {
    request(device, tunnel, change as usize).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_keeps_every_parameter() {
        let tunnel = Tunnel {
            link: 3,
            in_flags: KEY,
            out_flags: KEY | SEQUENCE,
            in_key: 7,
            out_key: 9,
            tos: 0x10,
            ttl: 64,
            dont_fragment: true,
            local: Ipv4Addr::new(127, 0, 0, 1),
            remote: Ipv4Addr::new(127, 0, 0, 2),
            ..Tunnel::new("g1", 47)
        };
        let record = tunnel.encode().unwrap();
        assert_eq!(&record[20..32], [0x20, 0, 0x30, 0, 0, 0, 0, 7, 0, 0, 0, 9]);
        assert_eq!(&record[32..42], [0x45, 0x10, 0, 0, 0, 0, 0x40, 0, 64, 47]);
        assert_eq!(Tunnel::decode(&record), tunnel);
        assert!(Tunnel::new("a-name-with-16-ch", 4).encode().is_err());
    }
}
