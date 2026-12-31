//! What the IPv6 sockets of each protocol do alike with an address: which one a
//! socket may be bound to, which one a packet is sent from, and which IP
//! version a socket of both speaks (ipv6(7)).
//!
//! A link-local address needs its link, so a send to one takes the link from
//! `sin6_scope_id`, IPV6_PKTINFO, SO_BINDTODEVICE, or the address the socket is
//! bound to. Where ipv6(7) leaves an errno open, it is the one Linux gave.

use super::addr::SockAddr;
use super::control::{Control6, PktInfo, PktInfo6};
use super::datagram::{scope_of, source_for as source_for_v4, wish_by};
use super::object::Socket;
use super::opts::MULTICAST_HOPS_DEFAULT;
use crate::net::inet6;
use crate::net::interface::{Link, NetConfig, Wish};
use crate::net::ip::Ip;
use crate::net::ipv4::is_multicast;
use crate::net::ipv6::{self, Addr, Marks, LOOPBACK, UNSPECIFIED};
use crate::syscall::errno::{
    EADDRNOTAVAIL, EAFNOSUPPORT, EINVAL, ENETUNREACH, ENODEV,
};

const AF_INET6: u16 = 10;
const LOCALHOST_V4: [u8; 4] = [127, 0, 0, 1];

/// An address given to an IP socket, as its family writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    pub addr: Ip,
    pub port: u16,
    /// `sin6_scope_id`, and 0 for an IPv4 socket.
    pub scope_id: u32,
}

impl Name {
    /// `addr` for a socket of `sk`'s family. EAFNOSUPPORT for one of another.
    pub fn of(sk: &Socket, addr: &SockAddr) -> Result<Self, i32> {
        match *addr {
            SockAddr::Inet { addr, port } | SockAddr::UnspecInet { addr, port }
                if sk.family != AF_INET6 =>
            {
                Ok(Self { addr: addr.into(), port, scope_id: 0 })
            }
            SockAddr::Inet6 { addr, port, scope_id } if sk.family == AF_INET6 => {
                Ok(Self { addr: addr.into(), port, scope_id })
            }
            _ => Err(EAFNOSUPPORT),
        }
    }

    /// The name of a peer that the socket already has, whose address is of the `zone`
    /// (`Way::zone`) if that tells it from another link's.
    pub fn kept(addr: Ip, port: u16, zone: Option<Link>) -> Self {
        let zone = zone.filter(|_| !addr.is_v4());
        Self { addr, port, scope_id: zone.map_or(0, |link| scope_of(&addr.as_v6(), link)) }
    }

    /// The host this names as a destination, for a socket at `local`: its
    /// version's loopback address for a wildcard.
    fn host(&self, local: Ip) -> Ip {
        if !self.addr.is_any() {
            self.addr
        } else if self.addr.is_v4() || local.is_v4() {
            LOCALHOST_V4.into()
        } else {
            LOOPBACK.into()
        }
    }
}

/// The one of `links` they agree on, if any names one; EINVAL when they
/// differ.
fn agreed(links: &[Option<Link>]) -> Result<Option<Link>, i32> {
    let mut named = links.iter().flatten();
    let first = named.next().copied();
    if named.any(|link| Some(*link) != first) {
        return Err(EINVAL);
    }
    Ok(first)
}

/// The link of a nonzero `sin6_scope_id`.
pub fn scoped(scope_id: u32) -> Option<Link> {
    i32::try_from(scope_id).ok().and_then(crate::net::link_of)
}

/// The link of a socket at `local` where its addresses need one: a link-local
/// address tells its own, and otherwise it is the first port that has IPv6. No IPv4
/// address needs one, so nothing is looked up for it.
pub fn link_by(local: Ip) -> Link {
    if local.is_v4() {
        return Link::FIRST;
    }
    inet6::link_of(&local.as_v6()).unwrap_or_else(inet6::usual)
}

/// Where a send goes from and to, and by which way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub src: Ip,
    pub dst: Ip,
    pub wish: Wish,
}

impl Way {
    /// The interface that `dst` is of, when another host can have that address on
    /// another one. A connected socket keeps it with its peer.
    pub fn zone(&self) -> Option<Link> {
        self.wish.by.filter(|link| !self.dst.is_v4() && scope_of(&self.dst.as_v6(), *link) != 0)
    }
}

/// What a send says about its way, beyond the destination.
#[derive(Clone, Copy, Default)]
pub struct Asked<'a> {
    pub flags: u32,
    pub info: Option<&'a PktInfo>,
    pub info6: Option<&'a PktInfo6>,
}

/// The way to `to` for a socket at `local` (its family's wildcard while
/// unbound). The version is the destination's: an IPv6 socket reaches an IPv4
/// host by its IPv4-mapped address, unless it is IPV6_V6ONLY or bound to an
/// IPv6 address (ENETUNREACH).
pub fn way(
    config: &NetConfig,
    sk: &Socket,
    to: &Name,
    local: Ip,
    asked: &Asked,
) -> Result<Way, i32> {
    let dst = to.host(local);
    let info6 = || asked.info6.copied().or_else(|| sk.common.with_opts(|o| o.sticky));
    let Some(v4) = dst.as_v4() else {
        if local.is_v4() {
            return Err(ENETUNREACH);
        }
        let (src, wish) = source_for(sk, &dst.as_v6(), to.scope_id, local.as_v6(), info6(), asked.flags)?;
        return Ok(Way { src: src.into(), dst, wish });
    };
    let mut over = asked.info.copied();
    let mut from = local.as_v4();
    if sk.family == AF_INET6 {
        if sk.common.with_opts(|o| o.v6only) || !(local.is_v4() || local.is_any()) {
            return Err(ENETUNREACH);
        }
        from = from.or(Some([0; 4]));
        if let Some(info) = info6() {
            over = Some(info.over_v4()?);
        }
    }
    let from = from.ok_or(ENETUNREACH)?;
    let (src, wish) = source_for_v4(config, sk, v4, from, asked.flags, over.as_ref())?;
    Ok(Way { src: src.into(), dst, wish })
}

/// The address to send from, and what the packet wishes of its way, to `dst`, whose
/// `sin6_scope_id` is `scope_id`, for a socket at `local` (`::` while unbound) and a send
/// with `flags` and IPV6_PKTINFO `info`.
pub fn source_for(
    sk: &Socket,
    dst: &Addr,
    scope_id: u32,
    local: Addr,
    info: Option<PktInfo6>,
    flags: u32,
) -> Result<(Addr, Wish), i32> {
    let group = ipv6::is_multicast(dst);
    if *dst == UNSPECIFIED {
        return Err(ENETUNREACH);
    }
    if ipv6::is_v4_mapped(dst) {
        return Err(EINVAL);
    }
    // RFC 3542 section 6.1: the source has to be on the interface named with
    // it.
    if let Some(source) = info.and_then(|info| info.source) {
        let at = match source {
            LOOPBACK => Link::Loopback,
            _ => inet6::link_of(&source).ok_or(EINVAL)?,
        };
        agreed(&[Some(at), info.and_then(|info| info.link)])?;
    }
    let source = info.and_then(|info| info.source).or((local != UNSPECIFIED).then_some(local));
    let named = agreed(&[sk.common.device(), info.and_then(|info| info.link)])?;
    if *dst == LOOPBACK {
        let source = match source {
            _ if named.is_some_and(|named| named != Link::Loopback) => Err(ENETUNREACH),
            // `lo` is down, or its MTU has no room for IPv6.
            None | Some(LOOPBACK) if !crate::net::config().loopback6 => Err(EADDRNOTAVAIL),
            None | Some(LOOPBACK) => Ok(LOOPBACK),
            // A link-local address does not leave its link.
            Some(source) if ipv6::is_link_local(&source) => Err(ENETUNREACH),
            Some(source) => Ok(source),
        };
        return Ok((source?, Wish::default()));
    }
    let named = named
        .or_else(|| group.then(|| sk.common.with_opts(|o| o.multicast_if)).flatten())
        .or_else(|| source.filter(ipv6::is_link_local).map(|source| link_by(source.into())));
    let link = if scope_of(dst, Link::FIRST) == 0 {
        named
    } else {
        Some(match (scoped(scope_id), named) {
            (None, None) if scope_id == 0 => return Err(EINVAL),
            (None, Some(named)) if scope_id == 0 => named,
            (scoped, named) if named.is_some() && scoped != named => return Err(EINVAL),
            (scoped, _) => scoped.ok_or(ENETUNREACH)?,
        })
    };
    let wish = wish_by(sk, link, flags);
    // Its own addresses are reached by `lo` too, but one of a link by that link.
    let own = inet6::here(source.as_ref(), dst, wish).is_some();
    let on = match link {
        Some(Link::Loopback) => own && !ipv6::is_link_local(dst),
        Some(link) => inet6::is_on(link),
        None if group => inet6::on(),
        None => true,
    };
    if !on || !own && !group && !inet6::reaches(source.as_ref(), dst, wish) {
        return Err(ENETUNREACH);
    }
    let source = match source {
        Some(LOOPBACK) if own => Ok(LOOPBACK),
        // `::1` stays on this host.
        Some(LOOPBACK) => Err(EINVAL),
        Some(source) if wish.foreign || inet6::is_own(&source) => Ok(source),
        Some(_) => Err(EADDRNOTAVAIL),
        None => inet6::source_to(dst, wish).ok_or(EADDRNOTAVAIL),
    };
    Ok((source?, wish))
}

/// Whether an IPv6 socket may be bound to `addr`: `::`, `::1`, or one of an
/// interface's addresses, with its link named if it is link-local. With IPV6_TRANSPARENT
/// it is any address that is not link-local.
pub fn bindable(sk: &Socket, addr: &Addr, scope_id: u32) -> Result<(), i32> {
    if ipv6::is_multicast(addr) || ipv6::is_v4_mapped(addr) {
        return Err(EINVAL);
    }
    if *addr == UNSPECIFIED || *addr == LOOPBACK && crate::net::config().loops6() {
        return Ok(());
    }
    let link = if ipv6::is_link_local(addr) {
        let scoped = match scope_id {
            0 => None,
            index => Some(scoped(index).ok_or(ENODEV)?),
        };
        Some(agreed(&[scoped, sk.common.device()])?.ok_or(EINVAL)?)
    } else {
        sk.common.device()
    };
    if !ipv6::is_link_local(addr) && *addr != LOOPBACK && sk.common.with_opts(|o| o.transparent) {
        return Ok(());
    }
    let at = inet6::here(None, addr, link);
    if at.is_some() && link.is_none_or(|link| at == Some(link)) { Ok(()) } else { Err(EADDRNOTAVAIL) }
}

/// Whether a TCP or UDP socket may be bound to `name`. An IPV6_V6ONLY socket
/// takes no IPv4-mapped address (EINVAL).
pub fn check_bind(sk: &Socket, name: &Name) -> Result<(), i32> {
    let Some(v4) = name.addr.as_v4() else {
        return bindable(sk, &name.addr.as_v6(), name.scope_id);
    };
    if sk.family == AF_INET6 && sk.common.with_opts(|o| o.v6only) {
        return Err(EINVAL);
    }
    let config = crate::net::config();
    let many = is_multicast(v4) || crate::net::is_broadcast_addr_in(&config, v4);
    let known = name.addr.is_any()
        || crate::net::is_local_addr_in(&config, v4)
        || if many { sk.kind == SOCK_DGRAM } else { sk.common.with_opts(|o| o.transparent) };
    if known { Ok(()) } else { Err(EADDRNOTAVAIL) }
}

const SOCK_DGRAM: u16 = 2;

/// The hop limit and the traffic class of a packet that goes `way`: what the send asked
/// for, and otherwise what the socket's options say. An IPv4 packet has a time to live
/// and a type of service in their place.
pub fn marks(sk: &Socket, way: &Way, control: &Control6) -> Marks {
    let &Way { src, dst, wish } = way;
    sk.common.with_opts(|o| {
        if dst.is_v4() {
            let ttl = if is_multicast(dst.v4_part()) { o.multicast_ttl4 } else { o.ttl };
            return Marks {
                hop_limit: control.ttl.unwrap_or(ttl),
                traffic_class: control.tos.unwrap_or(o.tos),
                wish,
            };
        }
        let group = ipv6::is_multicast(&dst.as_v6());
        let hops = if group { Some(o.multicast_hops) } else { o.hops };
        let link = || inet6::way(Some(&src.as_v6()), &dst.as_v6(), wish);
        let default = || if group { MULTICAST_HOPS_DEFAULT } else { inet6::hop_limit(link()) };
        Marks {
            hop_limit: control.hop_limit.unwrap_or(hops).unwrap_or_else(default),
            traffic_class: control.traffic_class.unwrap_or(Some(o.traffic_class)).unwrap_or(0),
            wish,
        }
    })
}
