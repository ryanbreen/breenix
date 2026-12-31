//! The IPv6 groups a socket is in (IPV6_JOIN_GROUP and IPV6_LEAVE_GROUP, RFC
//! 3493 section 5.2), each on one interface. The host is in a group while a
//! socket is. As ip(7) describes for IPv4, a datagram to a group goes to each
//! socket bound to receive it, whichever of them joined.

use alloc::vec::Vec;

use crate::net::inet6;
use crate::net::interface::Link;
use crate::net::ipv6::{self, Addr};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EADDRINUSE, EADDRNOTAVAIL, EINVAL, ENOBUFS, ENODEV};

/// RFC 3493's struct ipv6_mreq: an address and an interface index.
pub const REQUEST: usize = 20;

pub struct Groups6(IrqSpinLock<Vec<(Link, Addr)>>);

/// The group a struct ipv6_mreq names, and its interface. An index of 0 leaves that to
/// this host, and `lo` has no groups to join.
fn group(request: &[u8]) -> Result<(Option<Link>, Addr), i32> {
    let (addr, rest) = request.split_first_chunk::<16>().ok_or(EINVAL)?;
    let index = i32::from_ne_bytes(*rest.first_chunk().ok_or(EINVAL)?);
    if !ipv6::is_multicast(addr) {
        return Err(EINVAL);
    }
    let link = match index {
        0 => None,
        index => Some(crate::net::link_of(index).filter(|link| *link != Link::Loopback).ok_or(ENODEV)?),
    };
    Ok((link, *addr))
}

impl Groups6 {
    pub const fn new() -> Self {
        Self(IrqSpinLock::new(Vec::new()))
    }

    /// EADDRINUSE for a group the socket is in, and ENOBUFS when the host has
    /// no room for another. Lock order: the socket's list, then neighbor
    /// discovery.
    pub fn join(&self, request: &[u8]) -> Result<(), i32> {
        let (link, addr) = group(request)?;
        let link = link.unwrap_or_else(inet6::usual);
        let mut groups = self.0.lock();
        if groups.contains(&(link, addr)) {
            return Err(EADDRINUSE);
        }
        groups.try_reserve(1).map_err(|_| ENOBUFS)?;
        inet6::join(link, &addr)?;
        groups.push((link, addr));
        drop(groups);
        inet6::pump();
        Ok(())
    }

    pub fn leave(&self, request: &[u8]) -> Result<(), i32> {
        let (link, addr) = group(request)?;
        let mut groups = self.0.lock();
        let wanted = |(at, group): &(Link, Addr)| *group == addr && link.is_none_or(|link| link == *at);
        let at = groups.iter().position(wanted).ok_or(EADDRNOTAVAIL)?;
        let (link, _) = groups.swap_remove(at);
        inet6::leave(link, &addr);
        drop(groups);
        inet6::pump();
        Ok(())
    }

    /// The socket is gone. In thread context, as sending is.
    pub fn leave_all(&self) {
        let groups = core::mem::take(&mut *self.0.lock());
        if !groups.is_empty() {
            groups.iter().for_each(|(link, addr)| inet6::leave(*link, addr));
            inet6::pump();
        }
    }
}
