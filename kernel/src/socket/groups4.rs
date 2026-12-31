//! The IPv4 groups a socket is in (ip(7) IP_ADD_MEMBERSHIP and
//! IP_DROP_MEMBERSHIP), and the interface that IP_MULTICAST_IF names. The host is
//! in a group while a socket is (`net::igmp`). A datagram to a group goes to each
//! socket bound to receive it, whichever of them joined, but for one with
//! IP_MULTICAST_ALL off. The errors are those Linux gave.

use alloc::vec::Vec;

use crate::net::igmp;
use crate::net::interface::Link;
use crate::net::ipv4::is_multicast;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EADDRINUSE, EADDRNOTAVAIL, EINVAL, ENOBUFS, ENODEV};

/// `struct ip_mreqn`: a group, an interface's address, and its index.
pub const REQUEST: usize = 12;
/// `struct ip_mreq`, which has no index.
const SHORT: usize = 8;
/// How many a socket may be in (ip(7) igmp_max_memberships).
const MOST: usize = 20;

type Address = [u8; 4];
const ANY: Address = [0; 4];

pub struct Groups4(IrqSpinLock<Vec<(Link, Address)>>);

fn word(data: &[u8], at: usize) -> Address {
    data.get(at..at + 4).and_then(|word| word.try_into().ok()).unwrap_or(ANY)
}

/// The interface with the index and the address of a request, either of which
/// may be left out. None when both are, or there is no such interface.
fn named(data: &[u8]) -> Option<Link> {
    let (addr, index) = (word(data, 4), i32::from_ne_bytes(word(data, 8)));
    if index != 0 {
        return crate::net::link_of(index);
    }
    match addr {
        ANY => None,
        [127, ..] => Some(Link::Loopback),
        _ => crate::net::config().link_of(addr),
    }
}

/// The interface and the group of a request to join or to leave. The error is
/// for one that names no interface there is.
fn wanted(data: &[u8], unknown: i32, no_group: i32) -> Result<(Link, Address), i32> {
    if data.len() < SHORT {
        return Err(EINVAL);
    }
    let group = word(data, 0);
    if !is_multicast(group) {
        return Err(no_group);
    }
    let routed = word(data, 4) == ANY && word(data, 8) == ANY;
    let link = if routed {
        crate::net::config().way(ANY, group, None).map(|way| way.link)
    } else {
        named(data)
    };
    Ok((link.ok_or(unknown)?, group))
}

/// IP_MULTICAST_IF's value: an address, or one of the requests above. The
/// interface and the address to send from, or None to have the route say.
pub fn interface(data: &[u8]) -> Result<Option<(Link, Address)>, i32> {
    let mut request = [0; REQUEST];
    match data.len() {
        0..4 => return Err(EINVAL),
        // The address alone, where a request has it.
        4..SHORT => request[4..8].copy_from_slice(&data[..4]),
        len => request[..len.min(REQUEST)].copy_from_slice(&data[..len.min(REQUEST)]),
    }
    if request[4..] == [0; 8] {
        return Ok(None);
    }
    let link = named(&request).ok_or(EADDRNOTAVAIL)?;
    Ok(Some((link, word(&request, 4))))
}

impl Groups4 {
    pub const fn new() -> Self {
        Self(IrqSpinLock::new(Vec::new()))
    }

    pub fn has(&self, link: Link, group: Address) -> bool {
        self.0.lock().contains(&(link, group))
    }

    /// The host is in the group before the list is let go: `leave` in another
    /// thread, or `leave_all`, finds the group in both or in neither.
    pub fn join(&self, request: &[u8]) -> Result<(), i32> {
        let wanted = wanted(request, ENODEV, EINVAL)?;
        let mut groups = self.0.lock();
        if groups.contains(&wanted) {
            return Err(EADDRINUSE);
        }
        if groups.len() >= MOST {
            return Err(ENOBUFS);
        }
        groups.try_reserve(1).map_err(|_| ENOBUFS)?;
        igmp::join(wanted.0, wanted.1)?;
        groups.push(wanted);
        drop(groups);
        igmp::tell();
        Ok(())
    }

    pub fn leave(&self, request: &[u8]) -> Result<(), i32> {
        let wanted = wanted(request, EADDRNOTAVAIL, EADDRNOTAVAIL)?;
        let mut groups = self.0.lock();
        let at = groups.iter().position(|group| *group == wanted).ok_or(EADDRNOTAVAIL)?;
        groups.swap_remove(at);
        igmp::leave(wanted.0, wanted.1);
        drop(groups);
        igmp::tell();
        Ok(())
    }

    /// The socket is gone. In thread context, as sending is.
    pub fn leave_all(&self) {
        let groups = core::mem::take(&mut *self.0.lock());
        if !groups.is_empty() {
            groups.iter().for_each(|(link, group)| igmp::leave(*link, *group));
            igmp::tell();
        }
    }
}
