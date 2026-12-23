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

pub mod packet;

/// Whether this host's kernel takes these requests and publishes the
/// proc(5) network tables the commands read.
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "breenix"))
}
