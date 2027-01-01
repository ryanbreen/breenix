//! Requests about the network configuration, from `syscall::net_ioctl`, and the
//! /proc/net files that show it. Each takes the interface table, ARP cache,
//! and TCP locks one at a time and releases them before it returns.

use alloc::string::String;
use core::sync::atomic::Ordering;

use super::interface::{self, Link, List, Name, Table, Tunnel, MAX_TUNNELS};
use super::netdevice::{self, Change, Device, Devices};
use super::proxies::Proxy;
use super::{forward, arp, bond, config_rows, counters, dhcp, inet6, ipv6, notices, ports, proxies, tcp, tunnel};
use crate::syscall::errno::{
    EINVAL, ENETDOWN, ENETUNREACH, ENODEV, ENOMEM, ENXIO, EOPNOTSUPP,
};

/// The ports of the machine's network cards as they are now.
pub fn devices() -> Devices {
    let device = |port: usize| {
        let link = Link::Ethernet(port as u8);
        Device { mac: super::link_mac(link), carrier: ports::linked(link) }
    };
    Devices(core::array::from_fn(device))
}

/// The interface a packet socket binds to, with the machine's ports as they are
/// now (`netdevice::bound_link`).
pub fn bound_link(index: i32) -> Result<Option<Link>, i32> {
    netdevice::bound_link(&names(), index, &devices())
}

/// The tunnel devices.
pub fn tunnels() -> List<Tunnel, MAX_TUNNELS> {
    let _guard = super::net_lock_guard();
    let tunnels = super::INTERFACES.lock().tunnel_list();
    tunnels
}

/// Change the interface table for an administrator. `change` also gives the port
/// whose own address is now replaced, or gone, by hand: that port's DHCP client
/// stops, and its lease is forgotten. One added beside that ends nothing.
pub fn by_hand<R>(change: impl FnOnce(&mut Table) -> Result<(R, Option<Link>), i32>) -> Result<R, i32> {
    let (result, own) = {
        let _guard = super::net_lock_guard();
        let mut table = super::INTERFACES.lock();
        let (result, own) = change(&mut table)?;
        // Under the table's lock, so that a lease arriving now finds the
        // address taken (`configure_lease`).
        if let Some(link) = own {
            dhcp::hold_static(link);
        }
        (result, own)
    };
    if let Some(link) = own {
        dhcp::forget_lease(link);
    }
    Ok(result)
}

/// Take the IPv4 addresses away whose time is over, and give when that of another is, in
/// monotonic milliseconds.
pub fn end_addresses() -> Option<u64> {
    let end = {
        let _guard = super::net_lock_guard();
        super::INTERFACES.lock().end_addresses(super::monotonic_ns())
    };
    (end != interface::NEVER).then(|| end.div_ceil(1_000_000))
}

/// Carry out an interface request (netdevice(7)).
pub fn interface(request: u64, ifreq: &mut [u8; netdevice::IFREQ_SIZE]) -> Result<(), i32> {
    let devices = devices();
    let change = by_hand(|table| {
        let change = netdevice::interface_request(table, &devices, request, ifreq)?;
        let own = match change {
            Change::Up(link) | Change::Down(link) => {
                ports::set_up(link, change == Change::Up(link));
                None
            }
            Change::OwnAddress(link) => Some(link),
            Change::None
            | Change::Mtu(..)
            | Change::LoopbackMtu(_)
            | Change::Multicast(_)
            | Change::Tunnel(_)
            | Change::TunnelDown(_) => None,
        };
        Ok((change, own))
    })?;
    match change {
        Change::Down(link) => {
            bond::look(link);
            super::wake_dhcp_worker(link);
            arp::flush(link);
            proxies::forget(link);
            inet6::forget_set(link);
            inet6::refresh();
        }
        Change::Mtu(link, mtu) => {
            {
                let _guard = super::net_lock_guard();
                let mut table = super::INTERFACES.lock();
                if table.bond() == Some(link) {
                    table.spread_mtu();
                }
            }
            tcp::limit_mss(link, mtu);
            inet6::refresh();
        }
        Change::LoopbackMtu(mtu) => tcp::limit_loopback_mss(mtu),
        Change::Tunnel(link) => {
            tcp::limit_mss(link, super::config().mtu_by(link));
            tunnel::changed(link, false);
            inet6::refresh();
        }
        Change::TunnelDown(link) => {
            arp::flush(link);
            proxies::forget(link);
            inet6::forget_set(link);
            tunnel::changed(link, true);
            inet6::refresh();
        }
        Change::Multicast(_) => super::apply_multicast_filter(),
        Change::Up(link) => {
            bond::look(link);
            super::wake_dhcp_worker(link);
            inet6::refresh();
        }
        Change::None | Change::OwnAddress(_) => {}
    }
    notices::changed();
    Ok(())
}

/// The `struct ifreq` rows SIOCGIFCONF returns, and how many there are.
pub fn configured() -> ([[u8; netdevice::IFREQ_SIZE]; interface::MAX_ADDRESSES], usize) {
    let devices = devices();
    let mut rows = [[0; netdevice::IFREQ_SIZE]; interface::MAX_ADDRESSES];
    let mut count = 0;
    let _guard = super::net_lock_guard();
    let table = super::INTERFACES.lock();
    for (row, address) in rows.iter_mut().zip(netdevice::configured(&table, &devices)) {
        *row = netdevice::ifconf_row(address);
        count += 1;
    }
    (rows, count)
}

/// Add or delete a route (route(8)); `name` is what `rt_dev` points to.
pub fn route(
    add: bool,
    entry: &[u8; netdevice::RTENTRY_SIZE],
    name: Option<&Name>,
) -> Result<(), i32> {
    let devices = devices();
    let link = name.map(|name| link_named(name, &devices)).transpose()?;
    let request = netdevice::route_request(entry, link)?;
    let result = {
        let _guard = super::net_lock_guard();
        let mut table = super::INTERFACES.lock();
        if add { table.add_route(&request) } else { table.delete_route(&request) }
    };
    notices::changed();
    result
}

/// Read, set, or delete an ARP cache entry (arp(7)).
pub fn neighbor(request: u64, arpreq: &mut [u8; netdevice::ARPREQ_SIZE]) -> Result<(), i32> {
    let ask = netdevice::arp_request(arpreq)?;
    let named = !interface::text(&ask.device).is_empty();
    let link = if named {
        link_named(&ask.device, &devices())?
    } else {
        let way = super::config().way([0; 4], ask.ip, None);
        let way = way.filter(|way| matches!(way.toward, interface::Toward::Next(_)));
        way.map_or(Link::FIRST, |way| way.link)
    };
    let published = Proxy { ip: ask.ip.into(), link: named.then_some(link) };
    match request {
        netdevice::SIOCGARP => {
            if !named {
                return Err(ENODEV);
            }
            let entry = arp::entry(link, &ask.ip).ok_or(ENXIO)?;
            netdevice::arp_answer(arpreq, entry.mac.ok_or(ENXIO)?, entry.flags());
            Ok(())
        }
        netdevice::SIOCDARP if ask.flags & netdevice::ATF_PUBL != 0 => {
            proxies::remove(&published).map_err(|_| ENXIO)
        }
        netdevice::SIOCDARP => {
            if arp::remove(link, &ask.ip) {
                notices::changed();
                Ok(())
            } else {
                Err(ENXIO)
            }
        }
        _ => {
            // To answer for another host takes no hardware address but this one's.
            if ask.flags & netdevice::ATF_PUBL != 0 {
                return proxies::add(published);
            }
            if ask.flags & netdevice::ATF_COM == 0 || !ask.ethernet || link == Link::Loopback {
                return Err(EINVAL);
            }
            set_neighbor(link, &ask.ip, &ask.mac, ask.flags & netdevice::ATF_PERM != 0)
        }
    }
}

/// Set the hardware address of a host on `link`'s networks. EOPNOTSUPP on a device
/// without any.
pub fn set_neighbor(link: Link, ip: &[u8; 4], mac: &[u8; 6], permanent: bool) -> Result<(), i32> {
    let config = super::config();
    if config.points(link) {
        return Err(EOPNOTSUPP);
    }
    let way = config.way([0; 4], *ip, Some(link));
    if way.is_none_or(|way| way.toward != interface::Toward::Next(*ip)) {
        return Err(ENETUNREACH);
    }
    arp::set(link, ip, mac, permanent)?;
    notices::changed();
    super::flush_arp_pending_packets(link, ip, mac);
    Ok(())
}

/// The interface `name` names, by the table's current names.
fn link_named(name: &Name, devices: &Devices) -> Result<Link, i32> {
    let _guard = super::net_lock_guard();
    let table = super::INTERFACES.lock();
    netdevice::link(&table, name, devices)
}

/// A device-private request (SIOCDEVPRIVATE and the three after it) on
/// `name`: a DHCP request on an interface, which takes `privileged()` first,
/// or a tunnel request (`netdevice::private_request`).
pub fn private_request(
    request: u64,
    name: &Name,
    root: bool,
    privileged: impl FnOnce() -> Result<(), i32>,
) -> Result<(), i32> {
    let private = {
        let _guard = super::net_lock_guard();
        let table = super::INTERFACES.lock();
        netdevice::private_request(table.names(), request, name, root)?
    };
    match private {
        netdevice::Private::Tunnel(errno) => Err(errno),
        netdevice::Private::Dhcp(link) => {
            privileged()?;
            netdevice::present(link, &devices())?;
            dhcp_request(request, link)
        }
    }
}

/// Ask the kernel's DHCP clients to release or renew `link`'s leases. The
/// port's worker carries out IPv4's; `/proc/breenix/dhcp` and `dhcp6` show the
/// results. It is one request for both, and works when either has a client:
/// `client: no` in `/proc/breenix/dhcp` says that IPv4 has none.
fn dhcp_request(request: u64, link: Link) -> Result<(), i32> {
    if !link.is_port() {
        return Err(EOPNOTSUPP);
    }
    let request = if request == netdevice::BREENIX_DHCP_RELEASE {
        dhcp::Request::Release
    } else if super::ethernet_up(link) {
        dhcp::Request::Renew
    } else {
        return Err(ENETDOWN);
    };
    // An interface given a fixed address at boot has no client of IPv4 to ask,
    // and one whose routers name no server has none of IPv6.
    let v4 = super::uses_dhcp(link);
    if v4 {
        dhcp::request(link, request);
    }
    if inet6::dhcp_request(link, request) || v4 { Ok(()) } else { Err(EOPNOTSUPP) }
}

fn text(content: &str) -> Result<String, i32> {
    let mut text = String::new();
    text.try_reserve(content.len()).map_err(|_| ENOMEM)?;
    text.push_str(content);
    Ok(text)
}

/// Frames the driver of `link` lost between the wire and the stack, by its own
/// counters.
fn add_driver_drops(link: Link, traffic: &mut config_rows::Traffic) {
    #[cfg(target_arch = "x86_64")]
    if let Some(ports::Card::Bcm5720(slot)) = ports::card(link) {
        if let Some(port) = crate::drivers::bcm5720::receive_counters(slot.into()) {
            traffic.rx_dropped += u64::from(port.in_discards);
            traffic.rx_fifo += u64::from(port.no_rx_bd);
            traffic.rx_errors += u64::from(port.in_errors) + u64::from(port.bad_completions);
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(ports::Card::VirtioMmio(unit)) = ports::card(link) {
        traffic.rx_dropped += crate::drivers::virtio::net_mmio::rx_dropped(unit.into());
    }
}

/// What `link` has carried and lost.
pub fn traffic(link: Link) -> config_rows::Traffic {
    match link {
        Link::Loopback => carried(&counters::LOOPBACK),
        Link::Ethernet(_) => {
            let mut traffic = ports::traffic(link).map(carried).unwrap_or_default();
            add_driver_drops(link, &mut traffic);
            traffic
        }
        Link::Tunnel(_) => tunnel::counted(link, carried).unwrap_or_default(),
    }
}

fn carried(counted: &counters::Interface) -> config_rows::Traffic {
    config_rows::Traffic {
        rx_bytes: counted.rx_bytes.load(Ordering::Relaxed),
        rx_packets: counted.rx_packets.load(Ordering::Relaxed),
        multicast: counted.rx_multicast.load(Ordering::Relaxed),
        tx_bytes: counted.tx_bytes.load(Ordering::Relaxed),
        tx_packets: counted.tx_packets.load(Ordering::Relaxed),
        rx_dropped: counted.rx_dropped.load(Ordering::Relaxed),
        tx_dropped: counted.tx_dropped.load(Ordering::Relaxed),
        ..config_rows::Traffic::default()
    }
}

/// /proc/net/dev.
pub fn proc_net_dev() -> Result<String, i32> {
    let mut out = text(config_rows::DEV)?;
    let (names, devices) = (names(), devices());
    for link in names.links() {
        if netdevice::present(link, &devices).is_err() {
            continue;
        }
        config_rows::dev_row(&mut out, names.text(link), &traffic(link))?;
    }
    Ok(out)
}

/// /proc/net/route.
pub fn proc_net_route() -> Result<String, i32> {
    let (routes, names) = {
        let _guard = super::net_lock_guard();
        let table = super::INTERFACES.lock();
        let routes = (table.route_list(), *table.names());
        routes
    };
    // Without a card nothing goes by one.
    let devices = devices();
    let mut out = String::new();
    // The main table's are the first.
    let main = routes.as_slice().iter().take_while(|route| route.table == interface::MAIN).count();
    let there = |link| netdevice::present(link, &devices).is_ok();
    config_rows::routes(&mut out, &routes.as_slice()[..main], &names, there)?;
    Ok(out)
}

/// /proc/net/arp.
pub fn proc_net_arp() -> Result<String, i32> {
    let mut out = text(config_rows::ARP)?;
    let names = names();
    for link in names.links() {
        for entry in arp::entries(link)? {
            let flags = entry.flags();
            config_rows::arp_row(&mut out, entry.ip, entry.mac.unwrap_or_default(), flags, Some(names.text(link)))?;
        }
    }
    for proxy in proxies::list().iter().flatten() {
        if let Some(ip) = proxy.ip.as_v4() {
            let flags = netdevice::ATF_PERM | netdevice::ATF_PUBL;
            config_rows::arp_row(&mut out, ip, [0; 6], flags, proxy.link.map(|link| names.text(link)))?;
        }
    }
    Ok(out)
}

/// /proc/net/snmp.
pub fn proc_net_snmp() -> Result<String, i32> {
    let mut out = String::new();
    let forwards = forward::get(forward::Setting::Forwards4, forward::Place::All) != 0;
    counters::snmp(&mut out, super::ipv4::DEFAULT_TTL, forwards, &tcp::snmp_counters())?;
    Ok(out)
}

/// /proc/net/snmp6.
pub fn proc_net_snmp6() -> Result<String, i32> {
    let mut out = String::new();
    counters::snmp6(&mut out)?;
    Ok(out)
}

/// The interfaces' current names.
pub fn names() -> interface::Names {
    let _guard = super::net_lock_guard();
    let names = *super::INTERFACES.lock().names();
    names
}

/// /proc/net/dev_mcast: the link-layer multicast list of each port (proc_pid_net(5)):
/// SIOCADDMULTI's addresses, and the groups it receives for IPv4 and IPv6.
pub fn proc_net_dev_mcast() -> Result<String, i32> {
    let mut out = String::new();
    for link in ports::links() {
        let (list, names) = {
            let _guard = super::net_lock_guard();
            let table = super::INTERFACES.lock();
            let mut list = [[0u8; 6]; interface::MAX_MULTICAST];
            let count = table.multicast(link).len();
            list[..count].copy_from_slice(table.multicast(link));
            ((list, count), *table.names())
        };
        let added = &list.0[..list.1];
        let mut joined = alloc::vec::Vec::new();
        let groups = super::igmp::groups(link)?;
        joined.try_reserve_exact(inet6::GROUPS + groups.len()).map_err(|_| ENOMEM)?;
        let macs = inet6::groups(link).map(|(addr, _)| ipv6::group_mac(&addr));
        for mac in macs.chain(groups.iter().map(|(addr, _)| super::igmp::group_mac(*addr))) {
            // Two groups can share an address.
            if !added.contains(&mac) && !joined.contains(&mac) {
                joined.push(mac);
            }
        }
        for &mac in added.iter().chain(&joined) {
            let users = (added.contains(&mac), inet6::listens(link, &mac) || super::igmp::listens(link, &mac));
            config_rows::dev_mcast_row(&mut out, link.index(), names.text(link), mac, users)?;
        }
    }
    Ok(out)
}

/// /proc/net/if_inet6: the interfaces' IPv6 addresses (proc_pid_net(5)).
pub fn proc_net_if_inet6() -> Result<String, i32> {
    inet6::if_inet6(&names(), super::config().loops6())
}

/// /proc/net/ipv6_route: IPv6's routes.
pub fn proc_net_ipv6_route() -> Result<String, i32> {
    inet6::ipv6_route(&names(), super::config().loops6())
}

/// /proc/net/igmp6: the groups that the interfaces receive for IPv6.
pub fn proc_net_igmp6() -> Result<String, i32> {
    inet6::igmp6(&names())
}

/// /proc/net/igmp: the IPv4 groups of the interfaces that are up.
pub fn proc_net_igmp() -> Result<String, i32> {
    let config = super::config();
    let (names, devices) = (names(), devices());
    let up = names.links().filter(|link| config.is_up(*link) && netdevice::present(*link, &devices).is_ok());
    super::igmp::proc_net_igmp(&names, up)
}
