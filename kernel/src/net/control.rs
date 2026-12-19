//! Requests about the network configuration, from `syscall::net_ioctl`, and the
//! /proc/net files that show it. Each takes the interface table, ARP cache,
//! and TCP locks one at a time and releases them before it returns.

use alloc::string::String;
use core::sync::atomic::Ordering;

use super::interface::{self, Link, Name};
use super::netdevice::{self, Change, Device};
use super::{arp, config_rows, counters, dhcp, tcp};
use crate::syscall::errno::{
    EINVAL, ENETDOWN, ENETUNREACH, ENODEV, ENOMEM, ENXIO, EOPNOTSUPP,
};

fn device() -> Device {
    Device { mac: super::get_mac_address(), carrier: dhcp::carrier() }
}

/// Carry out an interface request (netdevice(7)).
pub fn interface(request: u64, ifreq: &mut [u8; netdevice::IFREQ_SIZE]) -> Result<(), i32> {
    let device = device();
    let change = {
        let _guard = super::net_lock_guard();
        let mut table = super::INTERFACES.lock();
        let change = netdevice::interface_request(&mut table, &device, request, ifreq)?;
        match change {
            Change::Up => super::ETHERNET_UP.store(true, Ordering::Release),
            Change::Down => super::ETHERNET_UP.store(false, Ordering::Release),
            // Under the table's lock, so that a lease arriving now finds the
            // address taken (`configure_lease`).
            Change::OwnAddress => dhcp::hold_static(),
            Change::None | Change::Mtu(_) => {}
        }
        change
    };
    match change {
        Change::Down => arp::flush(),
        Change::OwnAddress => dhcp::forget_lease(),
        Change::Mtu(mtu) => tcp::limit_mss(mtu),
        Change::None | Change::Up => {}
    }
    Ok(())
}

/// The `struct ifreq` rows SIOCGIFCONF returns, and how many there are.
pub fn configured() -> ([[u8; netdevice::IFREQ_SIZE]; interface::MAX_ADDRESSES], usize) {
    let device = device();
    let mut rows = [[0; netdevice::IFREQ_SIZE]; interface::MAX_ADDRESSES];
    let mut count = 0;
    let _guard = super::net_lock_guard();
    let table = super::INTERFACES.lock();
    for (row, address) in rows.iter_mut().zip(netdevice::configured(&table, &device)) {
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
    let device = device();
    let link = name.map(|name| netdevice::link(name, &device)).transpose()?;
    let request = netdevice::route_request(entry, link)?;
    let _guard = super::net_lock_guard();
    let mut table = super::INTERFACES.lock();
    if add {
        table.add_route(&request)
    } else {
        table.delete_route(&request)
    }
}

/// Read, set, or delete an ARP cache entry (arp(7)).
pub fn neighbor(request: u64, arpreq: &mut [u8; netdevice::ARPREQ_SIZE]) -> Result<(), i32> {
    let ask = netdevice::arp_request(arpreq)?;
    let named = !interface::text(&ask.device).is_empty();
    let on_ethernet = !named || netdevice::link(&ask.device, &device())? == Link::Ethernet;
    match request {
        netdevice::SIOCGARP => {
            if !named {
                return Err(ENODEV);
            }
            let entry = arp::entry(&ask.ip).filter(|_| on_ethernet).ok_or(ENXIO)?;
            netdevice::arp_answer(arpreq, entry.mac, entry.flags());
            Ok(())
        }
        netdevice::SIOCDARP => {
            if on_ethernet && arp::remove(&ask.ip) {
                Ok(())
            } else {
                Err(ENXIO)
            }
        }
        _ => {
            // This host does not answer for another host's address.
            if ask.flags & netdevice::ATF_PUBL != 0 {
                return Err(EOPNOTSUPP);
            }
            if ask.flags & netdevice::ATF_COM == 0 || !ask.ethernet || !on_ethernet {
                return Err(EINVAL);
            }
            let config = super::config();
            let neighbor = config
                .route(ask.ip)
                .is_some_and(|hop| hop.on_link() && hop.link == Some(Link::Ethernet));
            if !neighbor || config.is_local(ask.ip) {
                return Err(ENETUNREACH);
            }
            arp::set(&ask.ip, &ask.mac, ask.flags & netdevice::ATF_PERM != 0)?;
            super::flush_arp_pending_packets(&ask.ip, &ask.mac);
            Ok(())
        }
    }
}

/// Ask the kernel's DHCP client to release or renew `name`'s lease. The
/// network worker carries it out; `/proc/breenix/dhcp` shows the result.
pub fn dhcp_request(request: u64, name: &Name) -> Result<(), i32> {
    // An interface given a fixed address at boot has no client to ask.
    if netdevice::link(name, &device())? != Link::Ethernet || !super::uses_dhcp() {
        return Err(EOPNOTSUPP);
    }
    if request == netdevice::BREENIX_DHCP_RELEASE {
        dhcp::request(dhcp::Request::Release);
        return Ok(());
    }
    if !super::ethernet_up() {
        return Err(ENETDOWN);
    }
    dhcp::request(dhcp::Request::Renew);
    Ok(())
}

fn text(content: &str) -> Result<String, i32> {
    let mut text = String::new();
    text.try_reserve(content.len()).map_err(|_| ENOMEM)?;
    text.push_str(content);
    Ok(text)
}

/// Frames the driver lost between the wire and the stack, by its own counters.
fn add_driver_drops(traffic: &mut config_rows::Traffic) {
    #[cfg(target_arch = "x86_64")]
    if let Some(port) = crate::drivers::bcm5720::receive_counters() {
        traffic.rx_dropped += u64::from(port.in_discards);
        traffic.rx_fifo += u64::from(port.no_rx_bd);
        traffic.rx_errors += u64::from(port.in_errors) + u64::from(port.bad_completions);
    }
    #[cfg(target_arch = "aarch64")]
    {
        traffic.rx_dropped += crate::drivers::virtio::net_mmio::rx_dropped()
            + super::RX_LINEARIZE_DROPS.load(Ordering::Relaxed);
    }
}

/// /proc/net/dev.
pub fn proc_net_dev() -> Result<String, i32> {
    let mut out = text(config_rows::DEV)?;
    for link in Link::ALL {
        if netdevice::present(link, &device()).is_err() {
            continue;
        }
        let counted = match link {
            Link::Loopback => &counters::LOOPBACK,
            Link::Ethernet => &counters::ETHERNET,
        };
        let mut traffic = config_rows::Traffic {
            rx_bytes: counted.rx_bytes.load(Ordering::Relaxed),
            rx_packets: counted.rx_packets.load(Ordering::Relaxed),
            multicast: counted.rx_multicast.load(Ordering::Relaxed),
            tx_bytes: counted.tx_bytes.load(Ordering::Relaxed),
            tx_packets: counted.tx_packets.load(Ordering::Relaxed),
            tx_dropped: counted.tx_dropped.load(Ordering::Relaxed),
            ..config_rows::Traffic::default()
        };
        if link == Link::Ethernet {
            add_driver_drops(&mut traffic);
        }
        config_rows::dev_row(&mut out, link.name(), &traffic)?;
    }
    Ok(out)
}

/// /proc/net/route.
pub fn proc_net_route() -> Result<String, i32> {
    let routes = {
        let _guard = super::net_lock_guard();
        let routes = super::INTERFACES.lock().route_list();
        routes
    };
    let shown = if device().mac.is_some() { routes.as_slice() } else { &[] };
    let mut out = String::new();
    config_rows::routes(&mut out, shown)?;
    Ok(out)
}

/// /proc/net/arp.
pub fn proc_net_arp() -> Result<String, i32> {
    let mut out = text(config_rows::ARP)?;
    for entry in arp::entries().iter().flatten() {
        config_rows::arp_row(&mut out, entry.ip, entry.mac, entry.flags(), Link::Ethernet.name())?;
    }
    Ok(out)
}

/// /proc/net/snmp.
pub fn proc_net_snmp() -> Result<String, i32> {
    let mut out = String::new();
    counters::snmp(&mut out, super::ipv4::DEFAULT_TTL, &tcp::snmp_counters())?;
    Ok(out)
}
