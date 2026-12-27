//! The IPv6 groups a socket is in (IPV6_JOIN_GROUP and IPV6_LEAVE_GROUP, RFC
//! 3493 section 5.2), all of them on `eth0`. The host is in a group while a
//! socket is. As ip(7) describes for IPv4, a datagram to a group goes to each
//! socket bound to receive it, whichever of them joined.

use alloc::vec::Vec;

use crate::net::inet6;
use crate::net::interface::Link;
use crate::net::ipv6::{self, Addr};
use crate::syscall::errno::{EADDRINUSE, EADDRNOTAVAIL, EINVAL, ENOBUFS, ENODEV};

/// RFC 3493's struct ipv6_mreq: an address and an interface index.
pub const REQUEST: usize = 20;

pub struct Groups6(spin::Mutex<Vec<Addr>>);

/// The group a struct ipv6_mreq names. An index of 0 leaves the interface to
/// this host, and `lo` has no groups to join.
fn group(request: &[u8]) -> Result<Addr, i32> {
    let (addr, rest) = request.split_first_chunk::<16>().ok_or(EINVAL)?;
    let index = i32::from_ne_bytes(*rest.first_chunk().ok_or(EINVAL)?);
    if !ipv6::is_multicast(addr) {
        return Err(EINVAL);
    }
    if index != 0 && Link::from_index(index) != Some(Link::Ethernet) {
        return Err(ENODEV);
    }
    Ok(*addr)
}

impl Groups6 {
    pub const fn new() -> Self {
        Self(spin::Mutex::new(Vec::new()))
    }

    /// Lock order: the socket's list, then neighbor discovery.
    fn with<R>(&self, f: impl FnOnce(&mut Vec<Addr>) -> R) -> R {
        crate::arch_without_interrupts(|| f(&mut self.0.lock()))
    }

    /// EADDRINUSE for a group the socket is in, and ENOBUFS when the host has
    /// no room for another.
    pub fn join(&self, request: &[u8]) -> Result<(), i32> {
        let addr = group(request)?;
        self.with(|groups| {
            if groups.contains(&addr) {
                return Err(EADDRINUSE);
            }
            groups.try_reserve(1).map_err(|_| ENOBUFS)?;
            inet6::join(&addr)?;
            groups.push(addr);
            Ok(())
        })?;
        inet6::pump();
        Ok(())
    }

    pub fn leave(&self, request: &[u8]) -> Result<(), i32> {
        let addr = group(request)?;
        let left = self.with(|groups| {
            let at = groups.iter().position(|group| *group == addr)?;
            groups.swap_remove(at);
            inet6::leave(&addr);
            Some(())
        });
        inet6::pump();
        left.ok_or(EADDRNOTAVAIL)
    }

    /// The socket is gone. In thread context, as sending is.
    pub fn leave_all(&self) {
        let groups = self.with(core::mem::take);
        if !groups.is_empty() {
            groups.iter().for_each(inet6::leave);
            inet6::pump();
        }
    }
}
