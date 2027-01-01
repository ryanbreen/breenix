//! The addresses of other hosts that this one answers for when a neighbor asks who has
//! them (RFC 1027, and RFC 4861 section 7.2.8), so that what is to them comes here to be
//! sent on. An administrator names each (ip-neighbour(8)'s `proxy`).
//!
//! Nothing is answered while this host sends no packets on. An IPv4 address is answered
//! for only if its way leads out by another interface than the one that the question came
//! by. An IPv6 one takes the setting `proxy_ndp` as well.

use core::sync::atomic::{AtomicUsize, Ordering};

use super::forward::{self, Place, Setting};
use super::interface::{Link, NetConfig, Wish};
use super::ip::Ip;
use super::{firewall, inet6, ipv6};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{ENOBUFS, ENOENT};

/// As many as there can be.
pub const MOST: usize = 32;

/// An address, and the interface whose neighbors are answered: each without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proxy {
    pub ip: Ip,
    pub link: Option<Link>,
}

static PROXIES: IrqSpinLock<[Option<Proxy>; MOST]> = IrqSpinLock::new([None; MOST]);
/// How many there are: without any, no question takes the lock.
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn change<R>(f: impl FnOnce(&mut [Option<Proxy>; MOST]) -> R) -> R {
    let mut list = PROXIES.lock();
    let result = f(&mut list);
    COUNT.store(list.iter().flatten().count(), Ordering::Release);
    result
}

/// The group that a neighbor asks for an IPv6 address, which this host has to be in.
fn group(proxy: &Proxy) -> Option<(Link, ipv6::Addr)> {
    proxy.link.filter(|_| !proxy.ip.is_v4()).map(|link| (link, ipv6::solicited_node(&proxy.ip.as_v6())))
}

/// Answer for `proxy` from now on. One that is there stays. ENOBUFS without room.
pub fn add(proxy: Proxy) -> Result<(), i32> {
    if let Some((link, group)) = group(&proxy) {
        inet6::join(link, &group)?;
    }
    let placed = change(|list| {
        if list.contains(&Some(proxy)) {
            return Ok(false);
        }
        *list.iter_mut().find(|slot| slot.is_none()).ok_or(ENOBUFS)? = Some(proxy);
        Ok(true)
    });
    if placed != Ok(true) {
        left(&proxy);
    }
    inet6::pump();
    placed.map(|_| ())
}

/// Answer for it no more. ENOENT unless it is there.
pub fn remove(proxy: &Proxy) -> Result<(), i32> {
    change(|list| list.iter_mut().find(|slot| slot.as_ref() == Some(proxy))?.take()).ok_or(ENOENT)?;
    left(proxy);
    inet6::pump();
    Ok(())
}

fn left(proxy: &Proxy) {
    if let Some((link, group)) = group(proxy) {
        inet6::leave(link, &group);
    }
}

/// The interface `link` is down or gone, and its proxies with it.
pub fn forget(link: Link) {
    if COUNT.load(Ordering::Acquire) != 0 {
        list().iter().flatten().filter(|proxy| proxy.link == Some(link)).for_each(|proxy| _ = remove(proxy));
    }
}

pub fn list() -> [Option<Proxy>; MOST] {
    if COUNT.load(Ordering::Acquire) == 0 { [None; MOST] } else { *PROXIES.lock() }
}

fn has(link: Link, ip: Ip) -> bool {
    COUNT.load(Ordering::Acquire) != 0
        && PROXIES.lock().iter().flatten().any(|proxy| proxy.ip == ip && proxy.link.is_none_or(|by| by == link))
}

/// Whether to answer the host `who`, which asked on `link` for `ip`: not one without an
/// address, which asks whether the one it wants is free (RFC 5227).
pub fn answers4(config: &NetConfig, link: Link, who: [u8; 4], ip: [u8; 4]) -> bool {
    let out = || config.way([0; 4], ip, Wish { came: Some((link, who)), ..Wish::default() });
    who != [0; 4] && firewall::forwards(false) && has(link, ip.into()) && out().is_some_and(|way| way.link != link)
}

/// The same for IPv6, whoever asked.
pub fn answers6(link: Link, ip: &ipv6::Addr) -> bool {
    firewall::forwards(true)
        && has(link, (*ip).into())
        && forward::get(Setting::ProxyNdp, Place::All).max(forward::get(Setting::ProxyNdp, Place::Ethernet)) != 0
}
