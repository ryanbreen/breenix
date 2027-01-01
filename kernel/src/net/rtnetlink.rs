//! rtnetlink(7): the interfaces, their addresses, the routes, and the neighbors,
//! read and changed by messages (`netlink.rs`) instead of ioctls and /proc/net.
//!
//! A change takes the right that its ioctl does. The tables' locks are taken
//! one at a time and released before an answer is written.
//!
//! Not done, and refused in words: rules and other tables than the main one for IPv6, more
//! than one gateway for a route, a route's metrics but for its MTU, and links that are
//! made, but for one bond (`bond.rs`). Only that and a tunnel device can be removed.
//! `notices.rs` tells who listens of changes.

use alloc::vec::Vec;

use super::bonding::{self, Shown};
use super::interface::{self, Link, Names, Present, Rule, Table, Toward, Wish};
use super::link_layer::ARPHRD_ETHER;
use super::ip::Ip;
use super::ipv6;
use super::netdevice::{self, IFREQ_SIZE};
use super::netlink::*;
use super::own6::{self, Lifetimes, Manual, Mode};
use super::router6::{self, Hop};
use super::proxies::{self, Proxy};
use super::{arp, bond, control, inet6, ndisc, notices, ports, tcp, tunnel};
use crate::process::privilege::{require, Operation};
use crate::syscall::errno::{
    EADDRNOTAVAIL, EAFNOSUPPORT, EBUSY, EDOM, EEXIST, EHOSTUNREACH, EINVAL, ENETUNREACH, ENOBUFS, ENODEV, ENOENT, ENOMEM,
    EOPNOTSUPP,
};

/// The flag of a link whose carrier is there, which 16 bits do not hold.
const IFF_LOWER_UP: u32 = 0x1_0000;

/// Carry out the requests in `data` for the socket with `port`, and give the
/// datagrams that answer them. ENOBUFS when they have more than `limit` bytes
/// or the memory for them is not there; the requests before that are done.
pub fn answer(data: &[u8], port: u32, options: Options, limit: usize) -> Result<Vec<Vec<u8>>, i32> {
    let mut answer = Answer::new(port, limit);
    for request in requests(data) {
        let result = carry_out(&request, &mut answer);
        if !request.lists() {
            notices::changed();
        }
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    answer.finish()
}

fn carry_out(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    if !request.lists() {
        require(Operation::NetAdmin).map_err(|errno| errno as i32)?;
    }
    match request.kind {
        GET_LINK => links(request, answer),
        NEW_LINK | SET_LINK => set_link(request),
        DELETE_LINK => delete_link(request),
        GET_ADDRESS if request.dumps() => addresses(request, answer),
        NEW_ADDRESS => new_address(request),
        DELETE_ADDRESS => delete_address(request),
        GET_ROUTE if request.dumps() => routes(request, answer),
        GET_ROUTE => look_up(request, answer),
        NEW_ROUTE => new_route(request),
        DELETE_ROUTE => delete_route(request),
        GET_NEIGHBOR => neighbors(request, answer),
        NEW_NEIGHBOR => new_neighbor(request),
        DELETE_NEIGHBOR => delete_neighbor(request),
        GET_RULE if request.dumps() => rules(request, answer),
        NEW_RULE => new_rule(request),
        DELETE_RULE => delete_rule(request),
        GET_STATISTICS => statistics(request, answer),
        _ => Err(EOPNOTSUPP.into()),
    }
}

/// Read or change the interface table.
fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let _guard = super::net_lock_guard();
    let mut table = super::INTERFACES.lock();
    f(&mut table)
}

/// The machine's interface with this index.
fn link(index: i32) -> Result<Link, Refusal> {
    Ok(control::bound_link(index)?.ok_or(ENODEV)?)
}

/// The same, where neighbors and routes to other hosts are.
fn outward(index: i32) -> Result<Link, Refusal> {
    match link(index)? {
        Link::Loopback => Err(unsupported("The loopback interface has this host alone")),
        link => Ok(link),
    }
}

fn mode(flags: u16) -> Mode {
    let has = |flag: u16| flags & flag != 0;
    Mode { create: has(CREATE), exclusive: has(EXCLUSIVE), replace: has(REPLACE) }
}

fn six(ip: &Ip) -> Option<ipv6::Addr> {
    (!ip.is_v4()).then(|| ip.as_v6())
}

/// The seconds from `now` to `until`, both in milliseconds.
fn left(until: u64, now: u64) -> u32 {
    if until == own6::FOREVER {
        return FOREVER;
    }
    // The last second is one too, and the greatest number is no time.
    u32::try_from(until.saturating_sub(now).div_ceil(1_000)).unwrap_or(FOREVER).min(FOREVER - 1)
}

/// The addresses or the ways to other hosts are others now: have what follows from them
/// follow.
fn settle() {
    if with_table(|table| table.narrows()) {
        tcp::limit_to_ways();
    }
    inet6::pump();
}

/// `seconds` as milliseconds.
fn lasts(seconds: u32) -> u64 {
    if seconds == FOREVER { own6::FOREVER } else { u64::from(seconds) * 1_000 }
}

/// The links, the addresses, the routes, and the neighbors with a hardware
/// address, for `notices.rs` to compare: their times are in seconds from the
/// start of the clock. ENOBUFS without memory for them.
pub fn everything() -> Result<Vec<Row>, i32> {
    let mut rows = Vec::new();
    let mut failed = false;
    let mut add = |row: Row| {
        failed |= rows.try_reserve(1).is_err();
        if !failed {
            rows.push(row);
        }
    };
    list_links(false, &mut |row| add(Row::Link(row)));
    list_addresses(0, 0, 0, &mut |row| add(Row::Address(row)));
    list_routes(0, 0, &mut |row| add(Row::Route(row)))?;
    list_neighbors(0, &mut |row| if row.mac.is_some() { add(Row::Neighbor(row)) })?;
    list_rules(&mut |row| add(Row::Rule(row)));
    if failed { Err(ENOBUFS) } else { Ok(rows) }
}

// ---------------------------------------------------------------------------
// Links

fn links(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let ask = LinkRequest::read(request)?;
    let one = match (request.dumps(), ask.index, ask.name) {
        (true, ..) => None,
        (false, 0, None) => return Err(EINVAL.into()),
        (false, 0, Some(name)) => Some(netdevice::present(control::names().exactly(&name)?, &control::devices())?),
        (false, index, _) => Some(link(index)?),
    };
    list_links(ask.statistics, &mut |row| {
        if one.map_or_else(|| ask.wants(&row), |one| one.index() == row.index) {
            row.write(answer, request);
        }
    });
    Ok(())
}

/// Each link of this machine, as rtnetlink and /sys/class/net list it.
pub(crate) fn list_links(statistics: bool, each: &mut dyn FnMut(LinkRow)) {
    let devices = control::devices();
    let names = control::names();
    let master = with_table(|table| table.bond()).map_or(0, |bond| bond.index());
    for link in names.links().filter(|link| netdevice::present(*link, &devices).is_ok()) {
        let device = devices.of(link);
        let (flags, mtu, tunnel) =
            with_table(|table| (netdevice::flags(table, link, &devices), table.mtu(link), table.tunnel(link).copied()));
        if tunnel.is_none() && matches!(link, Link::Tunnel(_)) {
            continue;
        }
        let flags = u32::from(flags);
        let loopback = link == Link::Loopback;
        let is_up = flags & u32::from(netdevice::IFF_UP) != 0;
        let carrier = loopback || tunnel.map_or(device.carrier, |tunnel| tunnel.attached());
        let bond = if link.index() == master || flags & u32::from(netdevice::IFF_SLAVE) != 0 {
            bond::shown(link)
        } else {
            None
        };
        each(LinkRow {
            index: link.index(),
            name: *names.get(link),
            loopback,
            tunnel,
            bond,
            master: if matches!(bond, Some(Shown::Port { .. })) { master } else { 0 },
            flags: flags | if is_up && carrier { IFF_LOWER_UP } else { 0 },
            mtu,
            mtu_range: match tunnel {
                // No bounds of its own, as Linux tells of `lo`.
                None if loopback => (0, 0),
                None => (interface::MIN_MTU, interface::MAX_MTU),
                Some(tunnel) => (interface::MIN_MTU, tunnel.kind.most()),
            },
            mac: tunnel.map(|tunnel| tunnel.mac).or(device.mac).unwrap_or([0; 6]),
            permanent: ports::own_mac(link),
            carrier: is_up && carrier,
            // Nothing says whether `lo` or a program's end works, as on Linux.
            state: match (is_up && carrier, loopback || tunnel.is_some()) {
                (true, true) => OPERATIONAL_UNKNOWN,
                (true, false) => OPERATIONAL_UP,
                _ => OPERATIONAL_DOWN,
            },
            statistics: statistics.then(|| control::traffic(link).as_link_stats()),
        });
    }
}

/// The link that `ask` is about, by its index or its name.
fn asked_link(ask: &LinkRequest) -> Result<Link, Refusal> {
    let named = |names: &Names| ask.name.and_then(|name| names.exactly(&name).ok());
    if ask.index == 0 { named(&control::names()).ok_or(ENODEV.into()) } else { link(ask.index) }
}

/// Take away the bond or a tunnel device, with its addresses and its routes. The program
/// that has a tunnel device keeps its descriptor, which has no device then.
fn delete_link(request: &Request) -> Result<(), Refusal> {
    let link = asked_link(&LinkRequest::read(request)?)?;
    if with_table(|table| table.bond()) == Some(link) {
        return bond::remove(link).map_err(refusal);
    }
    if !matches!(link, Link::Tunnel(_)) {
        return Err(unsupported("Only a bond and a tunnel device can be removed here"));
    }
    Ok(tunnel::remove(link)?)
}

fn refusal((errno, why): bonding::Refused) -> Refusal {
    Refusal { errno, why }
}

/// The options that `ask` has for a bond, in its order.
fn bond_options(ask: &LinkRequest) -> Result<Vec<bonding::Change>, i32> {
    let options = ask.options.iter().flatten().copied();
    let mut list = Vec::new();
    list.try_reserve_exact(options.clone().count()).map_err(|_| ENOMEM)?;
    list.extend(options);
    Ok(list)
}

/// Make the bond that `ask` describes, and set what else it asks for.
fn make_bond(ask: &LinkRequest) -> Result<(), Refusal> {
    let name = ask.name.unwrap_or([0; interface::IFNAMSIZ]);
    let link = bond::make(&name, &bond_options(ask)?).map_err(refusal)?;
    // There is none that is half as it was asked for.
    set(&LinkRequest { index: link.index(), name: None, sort: Sort::Any, ..*ask }, link).inspect_err(|_| {
        let _ = bond::remove(link);
    })
}

/// Change a link, or make the bond.
fn set_link(request: &Request) -> Result<(), Refusal> {
    let ask = LinkRequest::read(request)?;
    let unnamed = ask.index == 0 && ask.name.is_none();
    match asked_link(&ask) {
        Err(_) if request.flags & CREATE != 0 && (ask.name.is_some() || unnamed) => match ask.sort {
            Sort::Bond => make_bond(&ask),
            _ => Err(unsupported("Only a bond can be made here")),
        },
        Ok(_) if request.flags & (CREATE | EXCLUSIVE) == CREATE | EXCLUSIVE => Err(EEXIST.into()),
        found => set(&ask, found?),
    }
}

/// Set an interface's MTU, its name, its address, and whether it is up, as the
/// requests of netdevice(7) do, the bond that it is a port of, and a bond's options.
fn set(ask: &LinkRequest, link: Link) -> Result<(), Refusal> {
    match ask.sort {
        Sort::Any => {}
        Sort::Bond => bond::change(link, &bond_options(ask)?).map_err(refusal)?,
        _ => return Err(unsupported("Only a bond's options can be set here")),
    }
    let devices = control::devices();
    let ioctl = |request: u64, data: &[u8]| {
        let mut ifreq = [0; IFREQ_SIZE];
        let (name, value) = ifreq.split_at_mut(interface::IFNAMSIZ);
        name.copy_from_slice(control::names().get(link));
        value[..data.len()].copy_from_slice(data);
        control::interface(request, &mut ifreq)
    };
    let flags = u32::from(with_table(|table| netdevice::flags(table, link, &devices)));
    let up = u32::from(netdevice::IFF_UP);
    if (ask.flags ^ flags) & ask.change & !up != 0 {
        return Err(unsupported("Only whether a link is up can be set here"));
    }
    if let Some(mtu) = ask.mtu {
        ioctl(netdevice::SIOCSIFMTU, &mtu.to_ne_bytes())?;
    }
    if let Some([a, b, c, d, e, f]) = ask.mac {
        let [kind, more] = ARPHRD_ETHER.to_ne_bytes();
        ioctl(netdevice::SIOCSIFHWADDR, &[kind, more, a, b, c, d, e, f])?;
    }
    if let Some(name) = ask.name.filter(|_| ask.index != 0) {
        ioctl(netdevice::SIOCSIFNAME, &name)?;
    }
    let set_up = |to: u32| ioctl(netdevice::SIOCSIFFLAGS, &((ask.flags & to) as u16).to_ne_bytes());
    // A link joins a bond while it is down.
    let first = ask.flags & up == 0;
    if ask.change & up != 0 && first {
        set_up(up)?;
    }
    if let Some(master) = ask.master {
        let master = if master == 0 { None } else { Some(self::link(master as i32)?) };
        bond::set_master(link, master).map_err(refusal)?;
    }
    if ask.change & up != 0 && !first {
        set_up(up)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Addresses

const IFA_F_SECONDARY: u32 = 0x01;
const IFA_F_DEPRECATED: u32 = 0x20;
const IFA_F_PERMANENT: u32 = 0x80;

fn scope6(ip: &ipv6::Addr) -> u8 {
    match ip {
        ip if *ip == ipv6::LOOPBACK => SCOPE_HOST,
        ip if ipv6::is_link_local(ip) => SCOPE_LINK,
        ip if own6::is_site_local(ip) => SCOPE_SITE,
        _ => SCOPE_GLOBAL,
    }
}

fn addresses(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let (family, index) = (family(request), address_index(request));
    list_addresses(family, index, inet6::now_ms(), &mut |row| row.write(answer, request));
    Ok(())
}

/// The addresses of `family` that `index` has, 0 for each, with their times in
/// seconds from `now`.
fn list_addresses(family: u8, index: i32, now: u64, each: &mut dyn FnMut(AddressRow)) {
    let wanted = |of: u8, link: Link| (family == 0 || family == of) && (index == 0 || index == link.index());
    let devices = control::devices();
    let ends = |at: u64| if at == interface::NEVER { own6::FOREVER } else { at / 1_000_000 };
    let present = inet6::now_ms();
    let (list, leases) = with_table(|table| {
        let lease = |port: usize| table.lease(Link::Ethernet(port as u8));
        (table.address_list(), core::array::from_fn::<_, { interface::MAX_PORTS }, _>(lease))
    });
    let table = list.as_slice();
    for (at, address) in table.iter().enumerate() {
        if !wanted(AF_INET, address.link) || netdevice::present(address.link, &devices).is_err() {
            continue;
        }
        let lease = address.link.port().filter(|_| address.leased()).and_then(|port| leases[port]);
        let leased = lease.map_or(interface::NEVER, |lease| lease.expires_at);
        let [preferred, valid] = [address.preferred_until, address.valid_until].map(|until| ends(until.min(leased)));
        let network = address.network();
        let second = network.is_some() && table[..at].iter().any(|before| before.network() == network);
        each(AddressRow {
            index: address.link.index(),
            ip: address.ip.into(),
            peer: address.peer.into(),
            prefix: u32::from_be_bytes(address.mask).count_ones() as u8,
            scope: address.scope,
            flags: if valid == own6::FOREVER { IFA_F_PERMANENT } else { 0 }
                | if preferred <= present { IFA_F_DEPRECATED } else { 0 }
                | if second { IFA_F_SECONDARY } else { 0 },
            label: Some(address.label),
            broadcast: Some(Ip::from(address.broadcast)).filter(|broadcast| !broadcast.is_any()),
            preferred: left(preferred, now),
            valid: left(valid, now),
        });
    }
    let six = |(ip, peer): (ipv6::Addr, Option<ipv6::Addr>), link: Link, prefix, flags, preferred, valid| AddressRow {
        index: link.index(),
        ip: ip.into(),
        peer: peer.unwrap_or(ip).into(),
        prefix,
        scope: scope6(&ip),
        flags,
        label: None,
        broadcast: None,
        preferred,
        valid,
    };
    if wanted(AF_INET6, Link::Loopback) && super::config().loops6() {
        each(six((ipv6::LOOPBACK, None), Link::Loopback, 128, IFA_F_PERMANENT, FOREVER, FOREVER));
    }
    for link in control::names().links().filter(|link| wanted(AF_INET6, *link)) {
        let own = inet6::own(link);
        // The widest scope first.
        for own in own[1..].iter().chain(&own[..1]).flatten() {
            let (flags, times) = (inet6::address_flags(own, present), [own.preferred_until, own.valid_until]);
            let [preferred, valid] = times.map(|until| left(until, now));
            each(six((own.addr, own.peer), link, own.prefix, flags, preferred, valid));
        }
    }
}

fn netmask(prefix: u8) -> [u8; 4] {
    u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0).to_be_bytes()
}

/// The request to the interface table about an IPv4 address.
fn address4(ask: &AddressRequest, link: Link, ip: [u8; 4]) -> interface::AddressRequest {
    interface::AddressRequest {
        link,
        ip,
        peer: ask.peer.and_then(|peer| peer.as_v4()),
        mask: ask.prefix.map(netmask),
        broadcast: ask.broadcast.and_then(|ip| ip.as_v4()),
        label: ask.label,
        scope: Some(ask.scope),
        preferred_until: until(ask.preferred),
        valid_until: until(ask.valid),
    }
}

/// The monotonic nanosecond that is so many seconds from now: none for no time.
fn until(seconds: u32) -> u64 {
    match seconds {
        0 => 0,
        FOREVER => interface::NEVER,
        seconds => super::monotonic_ns() + u64::from(seconds) * 1_000_000_000,
    }
}

fn new_address(request: &Request) -> Result<(), Refusal> {
    let ask = AddressRequest::read(request)?;
    let (link, mode) = (link(ask.index)?, mode(request.flags));
    if let Some(ip) = ask.ip.as_v4() {
        if ask.flags & IFA_F_NOPREFIXROUTE != 0 {
            return Err(unsupported("An IPv4 address has the route to its network here"));
        }
        if ask.valid == 0 || ask.preferred > ask.valid {
            return Err(Refusal { errno: EINVAL, why: "An address is valid for a time, and preferred for no longer" });
        }
        let address = address4(&ask, link, ip);
        let result = with_table(|table| match table.add_address(&address) {
            Err(EEXIST) if mode.replace && !mode.exclusive => table.replace_address(&address),
            result => result,
        });
        settle();
        return result.map_err(|errno| match errno {
            EOPNOTSUPP => unsupported("An address keeps its label here"),
            EBUSY => unsupported("DHCP says how long this address is valid"),
            EDOM => Refusal { errno: EINVAL, why: "An address of the same network has another scope" },
            errno => already(errno, "The address is there already"),
        });
    }
    let alone = ask.prefix.is_none_or(|prefix| prefix == 128) && ask.peer.is_none_or(|peer| peer == ask.ip);
    if link == Link::Loopback && (!alone || ipv6::is_link_local(&ask.ip.as_v6())) {
        return Err(unsupported("An IPv6 address of the loopback interface is one host's, and not its link's alone, here"));
    }
    let new = Manual {
        addr: ask.ip.as_v6(),
        prefix: ask.prefix.unwrap_or(128),
        peer: ask.peer.filter(|peer| *peer != ask.ip).map(|peer| peer.as_v6()),
        connects: ask.flags & IFA_F_NOPREFIXROUTE == 0,
        checked: ask.flags & IFA_F_NODAD == 0,
        lifetimes: Lifetimes { preferred: lasts(ask.preferred), valid: lasts(ask.valid) },
    };
    inet6::set_address(link, &new, mode).map_err(|errno| already(errno, "The address is there already"))
}

/// `why` for something that is there already.
fn already(errno: i32, why: &'static str) -> Refusal {
    Refusal { errno, why: if errno == EEXIST { why } else { "" } }
}

fn delete_address(request: &Request) -> Result<(), Refusal> {
    let ask = AddressRequest::read(request)?;
    let link = link(ask.index)?;
    let kept = |errno: i32| match errno {
        EOPNOTSUPP => unsupported("The interface keeps this address while it is up"),
        errno => errno.into(),
    };
    let Some(ip) = ask.ip.as_v4() else {
        if ask.ip.as_v6() == ipv6::LOOPBACK {
            return Err(kept(EOPNOTSUPP));
        }
        return inet6::remove_address(link, &ask.ip.as_v6(), ask.prefix.unwrap_or(128)).map_err(kept);
    };
    let address = address4(&ask, link, ip);
    control::by_hand(|table| Ok(((), table.delete_address(&address)?.then_some(link)))).map_err(kept)
}

// ---------------------------------------------------------------------------
// Routes

fn routes(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let (family, table) = (family(request), route_table(request)?);
    if !matches!(family, 0 | AF_INET | AF_INET6) {
        return Err(unsupported("The address family has no routes here"));
    }
    let there = |table: u32| family != AF_INET6 && with_table(|all| all.has_table(table));
    if !matches!(table, 0 | TABLE_MAIN | TABLE_LOCAL) && !there(table) {
        return Err(Refusal { errno: ENOENT, why: "There is no such routing table" });
    }
    if wants_cached(request) {
        return Ok(());
    }
    let write = &mut |row: RouteRow| {
        if table == 0 || table == row.table {
            row.write(answer, request);
        }
    };
    Ok(list_routes(family, inet6::now_ms(), write)?)
}

/// The routes of `family`, 0 for each, with their times in seconds from `now`.
fn list_routes(family: u8, now: u64, each: &mut dyn FnMut(RouteRow)) -> Result<(), i32> {
    if family != AF_INET6 {
        routes4(each);
    }
    if family != AF_INET {
        for listed in inet6::list_routes(super::config().loops6())? {
            each(row6(&listed, now));
        }
    }
    Ok(())
}

fn routes4(write: &mut dyn FnMut(RouteRow)) {
    let (routes, list) = with_table(|table| (table.route_list(), table.address_list()));
    let addresses = list.as_slice();
    // Without a card nothing goes by one.
    let devices = control::devices();
    let there = |link: Option<Link>| link.is_none_or(|link| netdevice::present(link, &devices).is_ok());
    let row = |to: [u8; 4], len: u8| RouteRow {
        to: to.into(),
        len,
        kind: RTN_UNICAST,
        table: TABLE_MAIN,
        protocol: interface::BY_KERNEL,
        scope: SCOPE_LINK,
        gateway: None,
        index: None,
        metric: None,
        source: None,
        mtu: 0,
        expires: None,
        preference: None,
        on_link: false,
        looked_up: false,
    };
    for route in routes.as_slice().iter().filter(|route| there(route.link)) {
        let len = u32::from_be_bytes(route.mask).count_ones() as u8;
        let gateway = Some(Ip::from(route.gateway)).filter(|gateway| !gateway.is_any());
        // The route to an address's own network has that address.
        let connects = |address: &&interface::Address| {
            address.network().is_some_and(|(link, dst, mask)| (Some(link), dst, mask) == (route.link, route.dst, route.mask))
        };
        let source = addresses.iter().find(connects).filter(|_| route.protocol == interface::BY_KERNEL);
        let source = Some(route.source).filter(|source| *source != [0; 4]).or(source.map(|address| address.ip));
        write(RouteRow {
            kind: if route.link.is_some() { RTN_UNICAST } else { RTN_UNREACHABLE },
            table: route.table,
            mtu: route.mtu,
            protocol: route.protocol,
            scope: if gateway.is_none() && route.link.is_some() { SCOPE_LINK } else { SCOPE_GLOBAL },
            gateway,
            index: route.link.map(Link::index),
            metric: Some(route.metric).filter(|metric| *metric != 0),
            source: source.map(Ip::from),
            on_link: route.on_link,
            ..row(route.dst, len)
        });
    }
    for address in addresses.iter().filter(|address| there(Some(address.link))) {
        let (index, source) = (Some(address.link.index()), Some(address.ip.into()));
        let own = RouteRow { table: TABLE_LOCAL, kind: RTN_LOCAL, scope: SCOPE_HOST, index, source, ..row(address.ip, 32) };
        // `lo` has each address of its networks, and of 127.0.0.0/8 whatever it is set to.
        let mask = if address.ip[0] == 127 { [255, 0, 0, 0] } else { address.mask };
        if address.link == Link::Loopback && mask != [255; 4] {
            let (ip, mask) = (u32::from_be_bytes(address.ip), u32::from_be_bytes(mask));
            write(RouteRow { to: (ip & mask).to_be_bytes().into(), len: mask.count_ones() as u8, ..own });
        }
        write(own);
        let broadcast = Ip::from(address.broadcast);
        if !broadcast.is_any() {
            write(RouteRow { to: broadcast, kind: RTN_BROADCAST, scope: SCOPE_LINK, ..own });
        }
    }
}

fn row6(listed: &inet6::ListedRoute, now: u64) -> RouteRow {
    let route = &listed.route;
    let (table, kind) = match listed.kind {
        inet6::Kind::Local => (TABLE_LOCAL, RTN_LOCAL),
        inet6::Kind::Multicast => (TABLE_LOCAL, RTN_MULTICAST),
        inet6::Kind::Unicast if route.to == Hop::Refused => (TABLE_MAIN, RTN_UNREACHABLE),
        inet6::Kind::Unicast => (TABLE_MAIN, RTN_UNICAST),
    };
    let ends = Some(route.until).filter(|until| *until != own6::FOREVER);
    RouteRow {
        to: route.dst.into(),
        len: route.len,
        kind,
        table,
        protocol: route.protocol,
        scope: SCOPE_GLOBAL,
        gateway: if let Hop::Via(via) = route.to { Some(via.into()) } else { None },
        index: Some(listed.link.index()),
        metric: Some(route.metric),
        source: route.source.map(Ip::from),
        mtu: route.mtu.into(),
        expires: ends.map(|until| left(until, now)),
        preference: Some(listed.preference),
        on_link: route.on_link,
        looked_up: false,
    }
}

/// Where a packet to one destination goes, and from which address.
fn look_up(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let ask = RouteRequest::read(request)?;
    if ask.len != bits(&ask.to) || ask.to.is_any() {
        return Err(Refusal { errno: EINVAL, why: "One destination is looked up, not a prefix" });
    }
    let by = ask.index.filter(|index| *index != 0).map(link).transpose()?;
    let wish = Wish { mark: ask.mark, ..by.into() };
    let ours = |ip: &Ip| match ip.as_v4() {
        Some(ip) => super::config().is_local(ip),
        None => inet6::here(ask.source.map(|source| source.as_v6()).as_ref(), &ip.as_v6(), by).is_some(),
    };
    if ask.source.is_some_and(|source| !ours(&source)) {
        return Err(Refusal { errno: EINVAL, why: "The source is no address of this host's" });
    }
    let (mut table, mut mtu) = (TABLE_MAIN, 0);
    let (kind, link, hop, source) = match ask.to.as_v4() {
        Some(to) => {
            let from = ask.source.map_or([0; 4], |source| source.v4_part());
            let way = super::config().way(from, to, wish).ok_or(ENETUNREACH)?;
            (table, mtu) = (way.table, way.mtu);
            let (kind, hop) = match way.toward {
                Toward::Here => (RTN_LOCAL, to),
                Toward::All => (RTN_BROADCAST, to),
                Toward::Group => (RTN_MULTICAST, to),
                Toward::Next(hop) => (RTN_UNICAST, hop),
            };
            (kind, way.link, Ip::from(hop), Ip::from(way.source))
        }
        None if ours(&ask.to) => (RTN_LOCAL, Link::Loopback, ask.to, ask.to),
        None => {
            let (to, from) = (ask.to.as_v6(), ask.source.map(|source| source.as_v6()));
            let link = inet6::way(from.as_ref(), &to, by);
            let source = from.or_else(|| inet6::source_to(&to, by)).ok_or(ENETUNREACH)?;
            if ipv6::is_multicast(&to) {
                (RTN_MULTICAST, link, ask.to, source.into())
            } else {
                let (link, hop) = inet6::next_hop(&to, Some(link)).ok_or(ENETUNREACH)?;
                mtu = inet6::route_mtu(link, &to);
                (RTN_UNICAST, link, hop.into(), source.into())
            }
        }
    };
    if by.is_some_and(|by| by != link) {
        return Err(ENETUNREACH.into());
    }
    RouteRow {
        to: ask.to,
        len: ask.len,
        kind,
        table: if matches!(kind, RTN_LOCAL | RTN_BROADCAST) { TABLE_LOCAL } else { table },
        protocol: 0,
        scope: SCOPE_GLOBAL,
        gateway: Some(hop).filter(|hop| *hop != ask.to),
        index: Some(link.index()),
        metric: None,
        source: Some(ask.source.unwrap_or(source)),
        mtu: mtu.into(),
        expires: None,
        preference: None,
        on_link: false,
        looked_up: true,
    }
    .write(answer, request);
    Ok(())
}

/// The request to the interface table about an IPv4 route.
fn route4(ask: &RouteRequest, to: [u8; 4]) -> Result<interface::RouteRequest, Refusal> {
    let gateway = ask.gateway.and_then(|ip| ip.as_v4());
    let refuses = if ask.refuses == Some(true) { interface::RTF_REJECT } else { 0 };
    Ok(interface::RouteRequest {
        dst: to,
        mask: netmask(ask.len),
        gateway: gateway.unwrap_or([0; 4]),
        flags: refuses | if gateway.is_some() { interface::RTF_GATEWAY } else { 0 },
        metric: ask.metric,
        link: ask.index.map(link).transpose()?,
        protocol: ask.protocol,
        on_link: ask.on_link,
        table: ask.table,
        source: ask.source.map_or([0; 4], |source| source.v4_part()),
        mtu: ask.mtu,
    })
}

/// IPv6 has the main table alone, and the routes to this host come with its addresses.
fn settable(ask: &RouteRequest) -> Result<(), Refusal> {
    match ask.table {
        0 | TABLE_MAIN => Ok(()),
        TABLE_LOCAL => Err(unsupported("The routes of the local table come with the addresses here")),
        _ if ask.to.is_v4() => Ok(()),
        _ => Err(unsupported("IPv6 has the main routing table alone here")),
    }
}

/// The refusal of a route from an address of another host's.
const NOT_OURS: Refusal = Refusal { errno: EINVAL, why: "The source is no address of this host's" };

fn new_route(request: &Request) -> Result<(), Refusal> {
    let ask = RouteRequest::read(request)?;
    settable(&ask)?;
    let mode = mode(request.flags);
    let explain = |errno: i32| match errno {
        EHOSTUNREACH => Refusal { errno, why: "The gateway is no neighbor" },
        EADDRNOTAVAIL => NOT_OURS,
        errno => already(errno, "There is a route to the destination with this metric"),
    };
    if let Some(to) = ask.to.as_v4() {
        if ask.expires.is_some() {
            return Err(unsupported("An IPv4 route has no end here"));
        }
        let present = match mode {
            Mode { exclusive: true, .. } => Present::Refused,
            Mode { replace: true, create, .. } => Present::Replaced { or_added: create },
            Mode { create: true, .. } => Present::Joined,
            _ => return Err(ENOENT.into()),
        };
        let request = route4(&ask, to)?;
        let result = with_table(|table| table.set_route(&request, present)).map_err(explain);
        settle();
        return result;
    }
    let source = ask.source.as_ref().and_then(six);
    if source.as_ref().is_some_and(|source| !inet6::is_own(source)) {
        return Err(NOT_OURS);
    }
    if ask.on_link && ask.index.is_none() {
        return Err(Refusal { errno: ENODEV, why: "A gateway without a route to it needs a device" });
    }
    let to = match (ask.refuses, ask.gateway.as_ref().and_then(six), ask.index) {
        (Some(true), ..) => Hop::Refused,
        (_, Some(via), _) => Hop::Via(via),
        (_, None, None) => return Err(Refusal { errno: ENODEV, why: "A route needs a gateway or a device" }),
        (_, None, Some(_)) => Hop::Link,
    };
    let link = match (ask.index.filter(|_| to != Hop::Refused), to) {
        (Some(index), _) => outward(index)?,
        // A gateway tells its link, if it is a neighbor on one.
        (None, Hop::Via(via)) => {
            let way = inet6::next_hop(&via, None).filter(|(_, hop)| *hop == via);
            way.map_or_else(inet6::usual, |(link, _)| link)
        }
        _ => Link::FIRST,
    };
    let route = router6::Route {
        dst: ask.to.as_v6(),
        len: ask.len,
        to,
        metric: ask.metric.filter(|metric| *metric != 0).unwrap_or(router6::ROUTER_METRIC),
        protocol: if ask.protocol == 0 { interface::BY_HAND } else { ask.protocol },
        until: ask.expires.map_or(own6::FOREVER, |seconds| inet6::now_ms() + lasts(seconds)),
        on_link: ask.on_link,
        source,
        mtu: ask.mtu.map_or(0, |mtu| u16::try_from(mtu).unwrap_or(u16::MAX)),
    };
    inet6::set_route(link, route, mode).map_err(explain)?;
    if route.mtu != 0 {
        tcp::limit_to_ways();
    }
    Ok(())
}

fn delete_route(request: &Request) -> Result<(), Refusal> {
    let ask = RouteRequest::read(request)?;
    settable(&ask)?;
    if let Some(to) = ask.to.as_v4() {
        let request = route4(&ask, to)?;
        with_table(|table| table.delete_route(&request))?;
        settle();
        return Ok(());
    }
    let to = match (ask.refuses, ask.gateway.as_ref().and_then(six)) {
        (Some(true), _) => Some(Hop::Refused),
        (_, Some(via)) => Some(Hop::Via(via)),
        _ => None,
    };
    let link = ask.index.filter(|_| to != Some(Hop::Refused)).map(outward).transpose()?;
    let which = router6::Which {
        dst: ask.to.as_v6(),
        len: ask.len,
        to,
        metric: ask.metric.filter(|metric| *metric != 0),
        protocol: Some(ask.protocol).filter(|protocol| *protocol != 0),
        source: ask.source.as_ref().and_then(six),
        mtu: ask.mtu.map(|mtu| u16::try_from(mtu).unwrap_or(u16::MAX)),
    };
    Ok(inet6::remove_route(link, &which)?)
}

// ---------------------------------------------------------------------------
// Rules

fn rules(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let family = family(request);
    if !matches!(family, 0 | AF_INET | AF_INET6) {
        return Err(EAFNOSUPPORT.into());
    }
    list_rules(&mut |row| {
        if family == 0 || row.v6 == (family == AF_INET6) {
            row.write(answer, request);
        }
    });
    Ok(())
}

/// The rules, with the first ones, which nobody changes: IPv6 has only such.
fn list_rules(each: &mut dyn FnMut(RuleRow)) {
    let (list, names) = with_table(|table| (table.rule_list(), *table.names()));
    let own = Rule { table: Some(TABLE_LOCAL), protocol: interface::BY_KERNEL, ..Rule::ALL };
    let main = Rule { table: Some(TABLE_MAIN), priority: 32766, ..own };
    let there = |name: Option<interface::Name>| name.is_none_or(|name| names.exactly(&name).is_ok());
    let row = |v6: bool, rule: Rule| RuleRow { v6, rule, comes: there(rule.came), leaves: there(rule.leaves) };
    each(row(false, own));
    list.as_slice().iter().for_each(|rule| each(row(false, *rule)));
    each(row(true, own));
    each(row(true, main));
}

fn new_rule(request: &Request) -> Result<(), Refusal> {
    let ask = rule(request)?;
    let new = Rule {
        priority: 0,
        not: ask.not,
        from: ask.from.unwrap_or(Rule::ALL.from),
        to: ask.to.unwrap_or(Rule::ALL.to),
        came: ask.came,
        leaves: ask.leaves,
        mark: ask.mark.unwrap_or(0),
        mask: ask.mask.unwrap_or(0),
        table: ask.table.ok_or(Refusal { errno: EINVAL, why: "A rule has to name a table" })?,
        suppress: ask.suppress,
        protocol: ask.protocol,
    };
    let once = mode(request.flags).exclusive;
    with_table(|table| table.add_rule(&new, ask.priority, once)).map_err(|errno| already(errno, "The rule is there already"))?;
    settle();
    Ok(())
}

fn delete_rule(request: &Request) -> Result<(), Refusal> {
    let which = rule(request)?;
    with_table(|table| table.delete_rule(&which)).map_err(|errno| match errno {
        EOPNOTSUPP => unsupported("The rule for this host's own addresses stays here"),
        errno => errno.into(),
    })?;
    settle();
    Ok(())
}

// ---------------------------------------------------------------------------
// Counters

fn statistics(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let (index, mask) = super::netlink::statistics(request)?;
    let one = match index {
        _ if request.dumps() => None,
        0 => return Err(Refusal { errno: EINVAL, why: "The request names no link" }),
        index => Some(link(index)?),
    };
    list_links(true, &mut |row| {
        if one.is_none_or(|one| one.index() == row.index) {
            row.write_statistics(answer, request, mask);
        }
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Neighbors

fn neighbors(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    if request.dumps() {
        let (family, write) = (family(request), &mut |row: NeighborRow| row.write(answer, request));
        if wants_proxies(request) {
            let wanted = |proxy: &Proxy| family == 0 || proxy.ip.is_v4() == (family == AF_INET);
            proxies::list().into_iter().flatten().filter(wanted).map(NeighborRow::from).for_each(write);
        } else {
            list_neighbors(family, write)?;
        }
        return Ok(());
    }
    let ask = NeighborRequest::read(request)?;
    if ask.proxy {
        let asked = proxy(&ask)?;
        let found = proxies::list().into_iter().flatten().find(|proxy| *proxy == asked).ok_or(ENOENT)?;
        NeighborRow::from(found).write(answer, request);
        return Ok(());
    }
    let link = link(ask.index)?;
    let found = match ask.ip.as_v4() {
        Some(ip) => arp::entry(link, &ip).map(NeighborRow::from),
        None => inet6::neighbor(link, &ask.ip.as_v6()).map(|entry| listed6(link, entry)),
    };
    found.ok_or(ENOENT)?.write(answer, request);
    Ok(())
}

impl From<arp::Entry> for NeighborRow {
    fn from(entry: arp::Entry) -> Self {
        let state = ndisc::nud(entry.state);
        Self { index: entry.link.index(), ip: entry.ip.into(), mac: entry.mac, state, router: false, proxy: false }
    }
}

impl From<Proxy> for NeighborRow {
    fn from(Proxy { ip, link }: Proxy) -> Self {
        Self { index: link.map_or(0, Link::index), ip, mac: None, state: 0, router: false, proxy: true }
    }
}

/// The one that `ask` is about, on each link without one. What asks for an IPv6 address is a
/// group's message, and a link has its own groups.
fn proxy(ask: &NeighborRequest) -> Result<Proxy, Refusal> {
    let link = if ask.index == 0 { None } else { Some(outward(ask.index)?) };
    if link.is_none() && !ask.ip.is_v4() {
        return Err(Refusal { errno: EINVAL, why: "A proxy for an IPv6 address needs a device" });
    }
    Ok(Proxy { ip: ask.ip, link })
}

/// `entry`, a neighbor of `link`'s.
fn listed6(link: Link, entry: ndisc::Listed) -> NeighborRow {
    let ndisc::Listed { addr, mac, state, router } = entry;
    NeighborRow { index: link.index(), ip: addr.into(), mac, state, router, proxy: false }
}

/// The neighbors of `family`, 0 for each.
fn list_neighbors(family: u8, each: &mut dyn FnMut(NeighborRow)) -> Result<(), i32> {
    for link in control::names().links().filter(|_| family != AF_INET6) {
        arp::entries(link)?.into_iter().map(NeighborRow::from).for_each(&mut *each);
    }
    for link in control::names().links().filter(|link| family != AF_INET && *link != Link::Loopback) {
        inet6::neighbors(link)?.into_iter().map(|entry| listed6(link, entry)).for_each(&mut *each);
    }
    Ok(())
}

fn new_neighbor(request: &Request) -> Result<(), Refusal> {
    let ask = NeighborRequest::read(request)?;
    let points = |link: Link| super::config().points(link);
    const POINTS: &str = "The device has one other end, and no neighbors";
    if ask.proxy {
        let proxy = proxy(&ask)?;
        let host = ask.ip.as_v4().map_or_else(|| router6::is_host(&ask.ip.as_v6()), |ip| (1..224).contains(&ip[0]));
        return match proxy.link {
            _ if !host => Err(Refusal { errno: EINVAL, why: "The address is no other host's" }),
            Some(link) if points(link) => Err(unsupported(POINTS)),
            _ => Ok(proxies::add(proxy)?),
        };
    }
    let link = outward(ask.index)?;
    if points(link) {
        return Err(unsupported(POINTS));
    }
    let mac = ask.mac.ok_or(Refusal { errno: EINVAL, why: "A neighbor needs a hardware address" })?;
    let mode = mode(request.flags);
    let explain = |errno: i32| already(errno, "The neighbor is there already");
    let Some(ip) = ask.ip.as_v4() else {
        return inet6::set_neighbor(link, &ask.ip.as_v6(), mac, ask.state, mode).map_err(explain);
    };
    match arp::entry(link, &ip) {
        Some(_) if mode.exclusive || !mode.replace => return Err(explain(EEXIST)),
        None if !mode.create => return Err(ENOENT.into()),
        _ => {}
    }
    let permanent = match ask.state {
        ndisc::NUD_PERMANENT => true,
        ndisc::NUD_REACHABLE | ndisc::NUD_STALE | ndisc::NUD_DELAY | ndisc::NUD_PROBE => false,
        _ => return Err(unsupported("A neighbor is permanent, reachable, or stale here")),
    };
    Ok(control::set_neighbor(link, &ip, &mac, permanent)?)
}

fn delete_neighbor(request: &Request) -> Result<(), Refusal> {
    let ask = NeighborRequest::read(request)?;
    if ask.proxy {
        return Ok(proxies::remove(&proxy(&ask)?)?);
    }
    let link = outward(ask.index)?;
    match ask.ip.as_v4() {
        Some(ip) if arp::remove(link, &ip) => Ok(()),
        Some(_) => Err(ENOENT.into()),
        None => Ok(inet6::remove_neighbor(link, &ask.ip.as_v6())?),
    }
}
