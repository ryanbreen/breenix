//! Network configuration: the interface, neighbour, and route requests of
//! netdevice(7), arp(7), and route(8), and rtnetlink(7) route changes.
//!
//! Each request names one of the operations below, so the kernel never reads
//! or writes past the fixed record it is given. Linux and Breenix take the
//! Linux numbers. Other hosts refuse every request as unsupported.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
mod macos;

#[cfg(target_os = "breenix")]
use breenix as backend;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
use macos as backend;

use std::io::{ErrorKind, Result};

/// The size of struct ifreq on LP64 hosts.
pub const IFREQ: usize = 40;
/// The size of struct arpreq.
pub const ARPREQ: usize = 68;
/// The size of struct rtentry on LP64 hosts.
pub const RTENTRY: usize = 120;
/// Where struct rtentry holds its device-name pointer.
const RT_DEV: std::ops::Range<usize> = 88..96;

/// The ifreq operations of netdevice(7) that the network commands use.
/// SIOCSIFNAME reads ifr_newname, and SIOCADDMULTI and SIOCDELMULTI read
/// ifr_hwaddr, and SIOCGIFNAME reads ifr_ifindex and writes ifr_name, each
/// within the ifreq.
const INTERFACE: [u32; 15] = [
    0x8910, // SIOCGIFNAME
    0x8913, // SIOCGIFFLAGS
    0x8914, // SIOCSIFFLAGS
    0x8915, // SIOCGIFADDR
    0x8916, // SIOCSIFADDR
    0x891b, // SIOCGIFNETMASK
    0x891c, // SIOCSIFNETMASK
    0x8921, // SIOCGIFMTU
    0x8922, // SIOCSIFMTU
    0x8923, // SIOCSIFNAME
    0x8927, // SIOCGIFHWADDR
    0x8931, // SIOCADDMULTI
    0x8932, // SIOCDELMULTI
    0x8933, // SIOCGIFINDEX
    0x8942, // SIOCGIFTXQLEN
];
/// Breenix's device-private DHCP requests (K33): start and renew. Their
/// numbers are in SIOCDEVPRIVATE's range, which means something else to
/// every other kernel's drivers.
const DHCP: [u32; 2] = [0x89f0, 0x89f1];
const SIOCDARP: u32 = 0x8953;
const SIOCADDRT: u32 = 0x890b;
const SIOCDELRT: u32 = 0x890c;

/// Run one netdevice(7) request on an ifreq.
pub fn interface(request: u32, ifreq: &mut [u8; IFREQ]) -> Result<()> {
    let private = cfg!(target_os = "breenix") && DHCP.contains(&request);
    if !INTERFACE.contains(&request) && !private {
        return Err(ErrorKind::InvalidInput.into());
    }
    backend::ioctl(request, ifreq)
}

/// Delete one entry from the neighbour cache (arp(7), SIOCDARP).
pub fn delete_neighbor(arpreq: &mut [u8; ARPREQ]) -> Result<()> {
    backend::ioctl(SIOCDARP, arpreq)
}

/// Add or delete one route through the rtentry ioctl. The record's device
/// pointer is set here, to a terminated copy of `device` that outlives the
/// call; any pointer the caller left there is replaced.
pub fn route(add: bool, rtentry: &mut [u8; RTENTRY], device: Option<&[u8]>) -> Result<()> {
    let mut name = [0u8; 16];
    let pointer = match device {
        Some(d) if d.is_empty() || d.len() >= name.len() || d.contains(&0) => {
            return Err(ErrorKind::InvalidInput.into())
        }
        Some(d) => {
            name[..d.len()].copy_from_slice(d);
            name.as_ptr() as u64
        }
        None => 0,
    };
    rtentry[RT_DEV].copy_from_slice(&pointer.to_ne_bytes());
    backend::ioctl(if add { SIOCADDRT } else { SIOCDELRT }, rtentry)
}

/// Send one rtnetlink(7) request to the kernel and return its first reply,
/// which must come from the kernel (port 0).
pub fn rtnetlink(request: &[u8]) -> Result<Vec<u8>> {
    if request.len() < 16 {
        return Err(ErrorKind::InvalidInput.into());
    }
    backend::rtnetlink(request)
}

/// The netlink(7) protocols the network commands use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Netlink {
    /// NETLINK_ROUTE: links, addresses, routes, neighbours, and rules.
    Route = 0,
    /// NETLINK_SOCK_DIAG: sockets, sock_diag(7).
    SockDiag = 4,
}

/// The most a kernel may answer one request with.
const ANSWER: usize = 64 << 20;

/// Send one netlink(7) request and return every message of the kernel's
/// answer. A request asks for a dump or for an acknowledgement, so the
/// answer ends with an NLMSG_DONE or NLMSG_ERROR message.
pub fn netlink(protocol: Netlink, request: &[u8]) -> Result<Vec<u8>> {
    const ACK_OR_DUMP: u16 = 0x4 | 0x300;
    if request.len() < 16 || u16::from_ne_bytes([request[6], request[7]]) & ACK_OR_DUMP == 0 {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut answer = Vec::new();
    backend::netlink(protocol as i32, request, &mut |datagram| {
        if answer.len() + datagram.len() > ANSWER {
            return Err(ErrorKind::OutOfMemory.into());
        }
        answer.extend_from_slice(datagram);
        ends(datagram)
    })?;
    Ok(answer)
}

/// Whether a datagram of netlink(7) messages holds the answer's last one.
fn ends(mut datagram: &[u8]) -> Result<bool> {
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    while !datagram.is_empty() {
        let header = datagram.get(..16).ok_or(ErrorKind::InvalidData)?;
        let length = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = u16::from_ne_bytes([header[4], header[5]]);
        if length < 16 || length > datagram.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        if matches!(kind, NLMSG_ERROR | NLMSG_DONE) {
            return Ok(true);
        }
        datagram = &datagram[length.next_multiple_of(4).min(datagram.len())..];
    }
    Ok(false)
}

pub mod packet;

/// Whether this host's kernel takes these requests and publishes the
/// proc(5) network tables the commands read.
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "breenix"))
}
