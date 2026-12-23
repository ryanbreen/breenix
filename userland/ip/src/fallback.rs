//! The kernel's answers where it has no netlink(7): each proc(5) table row
//! and netdevice(7) reply becomes the message rtnetlink(7) would send.
use crate::args::*;
use crate::link::{self, Changes};
use crate::{addr, neigh, route, Ip};
use bu_netcfg::kernel::{Message, Request};
use bu_netcfg::{lines, Device, Link, Neighbor, Result, Route};
use std::io;

const IFF_BROADCAST: u32 = 2;
const IFF_LOOPBACK: u32 = 8;
const IFF_RUNNING: u32 = 0x40;
const IFF_LOWER_UP: u32 = 0x10000;

fn link_message(d: &Device, l: &Link) -> Result<Message> {
    let loopback = l.flags & IFF_LOOPBACK != 0;
    let running = l.flags & IFF_RUNNING != 0;
    // The ioctl reports 16 flags. A link that runs has its carrier.
    let mut flags = l.flags | if running { IFF_LOWER_UP } else { 0 };
    // Without carrier information, an interface that is up is not called
    // NO-CARRIER.
    if flags & link::UP != 0 {
        flags |= IFF_RUNNING
    }
    let state = match (l.flags & link::UP != 0, loopback, running) {
        (false, ..) | (true, false, false) => 2,
        (true, true, _) => 0,
        (true, false, true) => 6,
    };
    let mut header = [0; link::HEADER];
    header[2..4].copy_from_slice(&if loopback { 772u16 } else { 1 }.to_ne_bytes());
    header[4..8].copy_from_slice(&l.index.to_ne_bytes());
    header[8..12].copy_from_slice(&flags.to_ne_bytes());
    let qdisc: &[u8] = if loopback || l.queue == 0 {
        b"noqueue"
    } else {
        b"fq_codel"
    };
    let mut r = Request::new(link::NEW, 0, &header);
    r.name(link::NAME, d.dev)
        .u32(link::MTU, l.mtu)
        .name(link::QDISC, qdisc)
        .attr(link::STATE, &[state])
        .attr(link::MODE, &[0])
        .u32(link::GROUP, 0)
        .u32(link::QUEUE, l.queue)
        .attr(link::ADDRESS, &hardware(&l.mac)?)
        .attr(link::BROADCAST, &[if loopback { 0 } else { 0xff }; 6]);
    // struct rtnl_link_stats64, from the columns of /proc/net/dev: bytes,
    // packets, errors, dropped, fifo, frame, compressed, and multicast in,
    // then bytes, packets, errors, dropped, fifo, collisions, and carrier out.
    let c = &d.counters;
    let mut stats = vec![
        c[1], c[9], c[0], c[8], c[2], c[10], c[3], c[11], c[7], c[13], 0, 0, 0, c[5], c[4], 0, 0,
        c[14], c[12],
    ];
    stats.resize(24, 0);
    let bytes: Vec<u8> = stats.iter().flat_map(|n| n.to_ne_bytes()).collect();
    r.attr(link::STATS, &bytes);
    Ok(r.message())
}

impl Ip<'_> {
    /// Every link, or the one with this name when there is one.
    pub fn fallback_links(&mut self, name: Option<&[u8]>) -> Result<Vec<Message>> {
        let mut list = vec![];
        for row in lines(&self.net.table("dev")?).skip(2) {
            let d = Device::parse(row)?;
            if name.is_some_and(|n| n != d.dev) {
                continue;
            }
            list.push(link_message(&d, &self.net.link(d.dev)?)?)
        }
        for m in &list {
            self.remember(m)?
        }
        Ok(list)
    }
    pub fn fallback_set(&mut self, c: &Changes) -> Result<()> {
        let Some(dev) = c.dev.filter(|_| c.simple()) else {
            return Err(unsupported());
        };
        if let Some(mtu) = c.mtu {
            self.net.mtu(dev, mtu)?
        }
        if c.mask & link::UP != 0 {
            self.net.up(dev, c.flags & link::UP != 0)?
        }
        Ok(())
    }
    pub fn fallback_addresses(&mut self, family: u8) -> Result<Vec<Message>> {
        const PERMANENT: u8 = 0x80;
        let mut list = vec![];
        for row in lines(&self.net.table("dev")?).skip(2) {
            let dev = Device::parse(row)?.dev;
            let l = self.net.link(dev)?;
            let mut add = |ip, len: u32, scope: u8, broadcast: Option<std::net::Ipv4Addr>| {
                let bytes = octets(ip);
                let family = if bytes.len() == 4 { INET } else { INET6 };
                let mut header = vec![family, len as u8, PERMANENT, scope];
                header.extend(l.index.to_ne_bytes());
                let mut r = Request::new(addr::NEW, 0, &header);
                r.attr(addr::ADDRESS, &bytes);
                if let Some(b) = broadcast {
                    r.attr(addr::BROADCAST, &b.octets());
                }
                if family == INET {
                    r.name(addr::LABEL, dev);
                }
                let forever = [u32::MAX, u32::MAX, 0, 0].map(u32::to_ne_bytes).concat();
                r.attr(addr::LIFETIMES, &forever);
                list.push(r.message())
            };
            if let Some(c) = l.address.filter(|_| family != INET6) {
                let scope = if l.flags & IFF_LOOPBACK != 0 { 254 } else { 0 };
                let broadcast = c.broadcast().filter(|_| l.flags & IFF_BROADCAST != 0);
                add(c.address(), c.prefix_len().into(), scope, broadcast)
            }
            if family != INET {
                for (ip, len, scope) in self.net.v6(dev)? {
                    // The kernel's IPv6 scopes, ipv6 in the rust-lang libc
                    // crate, as the scopes of ip-address(8).
                    let scope = match scope {
                        0x10 => 254,
                        0x20 => 253,
                        0x40 => 200,
                        _ => 0,
                    };
                    add(ip.into(), len, scope, None)
                }
            }
        }
        Ok(list)
    }
    pub fn fallback_routes(&mut self) -> Result<Vec<Message>> {
        const REJECT: u32 = 0x200;
        let mut list = vec![];
        for row in lines(&self.net.table("route")?).skip(1) {
            let r = Route::parse(row)?;
            let l = self.net.link(r.dev)?;
            self.links.insert(l.index, (r.dev.into(), l.flags));
            // proc lacks provenance. Infer a connected route only on an exact
            // subnet match.
            let source = l.address.filter(|a| {
                r.gateway.is_unspecified()
                    && r.dest.prefix_len() != 0
                    && a.network() == r.dest.address()
                    && a.prefix_len() == r.dest.prefix_len()
            });
            let (protocol, scope) = if source.is_some() { (2, 253) } else { (3, 0) };
            let kind = if r.flags & REJECT != 0 { 7 } else { 1 };
            let mut header = vec![INET, r.dest.prefix_len(), 0, 0, 254, protocol, scope, kind];
            header.extend([0; 4]);
            let mut m = Request::new(route::NEW, 0, &header);
            if r.dest.prefix_len() != 0 {
                m.attr(route::TO, &octets(r.dest.address()));
            }
            if !r.gateway.is_unspecified() {
                m.attr(route::GATEWAY, &r.gateway.octets());
            }
            m.u32(route::DEVICE, l.index);
            if let Some(a) = source {
                m.attr(route::SOURCE, &octets(a.address()));
            }
            if r.metric != 0 {
                m.u32(route::METRIC, r.metric);
            }
            list.push(m.message())
        }
        Ok(list)
    }
    pub fn fallback_neighbours(&mut self) -> Result<Vec<Message>> {
        const COMPLETE: u32 = 2;
        const PERMANENT: u32 = 4;
        let mut list = vec![];
        for row in lines(&self.net.table("arp")?).skip(1) {
            let r = Neighbor::parse(row)?;
            // One that went away after the table was read has no number: give
            // it one that no interface has.
            let index = self
                .net
                .link(r.dev)
                .map_or(u32::MAX - list.len() as u32, |l| l.index);
            self.links.insert(index, (r.dev.into(), 0));
            let state: u16 = if r.flags & PERMANENT != 0 {
                0x80
            } else if r.flags & COMPLETE != 0 {
                2
            } else {
                1
            };
            let mut header = vec![INET, 0, 0, 0];
            header.extend(index.to_ne_bytes());
            header.extend(state.to_ne_bytes());
            header.extend([0, 1]);
            let mut m = Request::new(neigh::NEW, 0, &header);
            m.attr(neigh::TO, &r.ip.octets());
            if r.flags & COMPLETE != 0 {
                m.attr(neigh::HARDWARE, &hardware(r.mac)?);
            }
            list.push(m.message())
        }
        Ok(list)
    }
    /// Add or delete an IPv4 unicast route through the rtentry ioctl.
    pub fn fallback_route(
        &mut self,
        add: bool,
        to: &Prefix,
        via: Option<&Prefix>,
        dev: Option<&[u8]>,
        metric: Option<u32>,
    ) -> Result<()> {
        let four = |p: &Prefix| -> Result<std::net::Ipv4Addr> {
            let b: [u8; 4] = p.bytes[..].try_into().map_err(|_| unsupported())?;
            Ok(b.into())
        };
        let cidr = bu_inet::Cidr::new(four(to)?.into(), to.len)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let gateway = via.map(four).transpose()?;
        self.net.route(add, cidr, gateway, dev, metric)
    }
}
