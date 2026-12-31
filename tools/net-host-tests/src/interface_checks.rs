//! The interface table and its ioctl and /proc/net forms. The errnos, flags,
//! and rows expected here are what a Linux container returned for the same
//! requests, made with a Perl script that packs the structures by hand.
use super::{config_rows, counters};
use super::interface::{
    name, AddressRequest, Lease, Link, NetConfig, Present, RouteRequest, Table, Toward, Way, Wish, BY_HAND,
};
use super::interface::{Asker, IFF_NO_PI, IFF_TUN, RTF_GATEWAY, RTF_HOST, RTF_REJECT};
use super::netdevice::*;
use super::only;
use crate::syscall::errno::*;

const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const DEVICE: Devices = only(Device { mac: Some(MAC), carrier: true });
const LEASE: Lease = Lease {
    ip: [10, 0, 2, 15],
    mask: [255, 255, 255, 0],
    gateway: [10, 0, 2, 2],
    routes: [None; 4],
    mtu: None,
    expires_at: 1_000,
};

fn leased() -> Table {
    let mut table = Table::new();
    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    table
}

fn config(table: &Table) -> NetConfig {
    table.config(|| 0)
}

/// One `ifreq` request: `data` goes in after the name and comes back out.
fn ask(
    table: &mut Table,
    request: u64,
    label: &str,
    data: &[u8],
) -> Result<(Change, [u8; 16]), i32> {
    let mut ifreq = [0; IFREQ_SIZE];
    ifreq[..16].copy_from_slice(&name(label));
    ifreq[16..16 + data.len()].copy_from_slice(data);
    let change = interface_request(table, &DEVICE, request, &mut ifreq)?;
    Ok((change, ifreq[16..32].try_into().unwrap()))
}

fn set(table: &mut Table, request: u64, label: &str, ip: [u8; 4]) -> Result<Change, i32> {
    ask(table, request, label, &sockaddr(ip)).map(|(change, _)| change)
}

fn get(table: &mut Table, request: u64, label: &str) -> Result<[u8; 4], i32> {
    ask(table, request, label, &[]).map(|(_, data)| data[4..8].try_into().unwrap())
}

fn set_flags(table: &mut Table, label: &str, flags: u16) -> Result<Change, i32> {
    ask(table, SIOCSIFFLAGS, label, &flags.to_ne_bytes()).map(|(change, _)| change)
}

fn route(dst: [u8; 4], mask: [u8; 4]) -> RouteRequest {
    RouteRequest { dst, mask, link: Some(Link::Ethernet(0)), ..RouteRequest::default() }
}

fn via(dst: [u8; 4], mask: [u8; 4], gateway: [u8; 4]) -> RouteRequest {
    RouteRequest { dst, mask, gateway, flags: RTF_GATEWAY, ..RouteRequest::default() }
}

/// The neighbor that a packet to `dst` goes to.
fn next_hop(table: &Table, dst: [u8; 4]) -> Option<[u8; 4]> {
    flow(table, dst).map(|(_, next, _)| next)
}

/// The number at the start of an answer.
fn word(answer: Result<(Change, [u8; 16]), i32>) -> Result<i32, i32> {
    answer.map(|(_, data)| i32::from_ne_bytes(data[..4].try_into().unwrap()))
}

#[test]
fn interfaces_answer_the_netdevice_requests() {
    let table = &mut leased();
    let flags = |table: &mut Table, label: &str| {
        ask(table, SIOCGIFFLAGS, label, &[]).map(|(_, data)| u16::from_ne_bytes([data[0], data[1]]))
    };
    assert_eq!(flags(table, "lo"), Ok(0x49));
    assert_eq!(flags(table, "eth0"), Ok(0x1043));
    // An alias that has no address still answers for its device.
    assert_eq!(flags(table, "eth0:9"), Ok(0x1043));
    assert_eq!(get(table, SIOCGIFADDR, "eth0:9"), Err(EADDRNOTAVAIL));
    assert_eq!(flags(table, "eth7"), Err(ENODEV));
    assert_eq!(get(table, SIOCGIFADDR, "eth0"), Ok([10, 0, 2, 15]));
    assert_eq!(get(table, SIOCGIFBRDADDR, "eth0"), Ok([10, 0, 2, 255]));
    assert_eq!(get(table, SIOCGIFBRDADDR, "lo"), Ok([0; 4]));

    assert_eq!(word(ask(table, SIOCGIFMTU, "lo", &[])), Ok(65536));
    assert_eq!(word(ask(table, SIOCGIFMTU, "eth0", &[])), Ok(1500));
    assert_eq!(word(ask(table, SIOCGIFINDEX, "eth0", &[])), Ok(2));
    let hardware = ask(table, SIOCGIFHWADDR, "eth0", &[]).unwrap().1;
    assert_eq!((&hardware[..2], &hardware[2..8]), (&1u16.to_ne_bytes()[..], &MAC[..]));
    assert_eq!(ask(table, SIOCGIFHWADDR, "lo", &[]).unwrap().1[..2], 772u16.to_ne_bytes());

    let mut ifreq = [0; IFREQ_SIZE];
    ifreq[16] = 2;
    interface_request(table, &DEVICE, SIOCGIFNAME, &mut ifreq).unwrap();
    assert_eq!(ifreq[..16], name("eth0"));
    ifreq[16] = 9;
    assert_eq!(interface_request(table, &DEVICE, SIOCGIFNAME, &mut ifreq), Err(ENODEV));

    // Without a network device there is no eth0, by name or in the list.
    let absent = only(Device { mac: None, carrier: false });
    assert_eq!(link(table, &name("eth0"), &absent), Err(ENODEV));
    assert_eq!(configured(table, &absent).count(), 1);

    set(table, SIOCSIFADDR, "eth0:1", [198, 51, 100, 7]).unwrap();
    let rows: Vec<_> = configured(table, &DEVICE).map(ifconf_row).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2][..16], name("eth0:1"));
    assert_eq!(rows[2][16..32], sockaddr([198, 51, 100, 7]));
}

#[test]
fn an_alias_brings_and_takes_its_own_network() {
    let table = &mut leased();
    let alias = [198, 51, 100, 7];
    assert_eq!(set(table, SIOCSIFADDR, "eth0:1", alias), Ok(Change::None));
    assert_eq!(get(table, SIOCGIFNETMASK, "eth0:1"), Ok([255, 255, 255, 0]));
    assert_eq!(get(table, SIOCGIFBRDADDR, "eth0:1"), Ok([198, 51, 100, 255]));
    assert_eq!(next_hop(table, [198, 51, 100, 9]), Some([198, 51, 100, 9]));
    assert!(config(table).is_local(alias));
    assert!(config(table).is_broadcast([198, 51, 100, 255]));
    assert_eq!(config(table).source([198, 51, 100, 9]), alias);
    assert_eq!(config(table).source([8, 8, 8, 8]), LEASE.ip);
    assert_eq!(config(table).ip_addr, LEASE.ip);

    // A narrower mask moves the connected route and the computed broadcast.
    assert_eq!(set(table, SIOCSIFNETMASK, "eth0:1", [255, 255, 0, 255]), Err(EINVAL));
    set(table, SIOCSIFNETMASK, "eth0:1", [255, 255, 255, 240]).unwrap();
    assert_eq!(get(table, SIOCGIFBRDADDR, "eth0:1"), Ok([198, 51, 100, 15]));
    assert_eq!(next_hop(table, [198, 51, 100, 99]), Some(LEASE.gateway));
    assert_eq!(set(table, SIOCSIFNETMASK, "eth0:9", [255; 4]), Err(EADDRNOTAVAIL));

    assert_eq!(set(table, SIOCSIFADDR, "eth0:1", [224, 0, 0, 1]), Err(EINVAL));
    assert_eq!(ask(table, SIOCSIFADDR, "eth0:1", &[0; 16]), Err(EINVAL));

    // Taking the alias down removes it, and leaves the lease alone.
    assert_eq!(set_flags(table, "eth0:1", 0), Ok(Change::None));
    assert_eq!(get(table, SIOCGIFADDR, "eth0:1"), Err(EADDRNOTAVAIL));
    assert!(!config(table).is_local(alias));
    assert_eq!(next_hop(table, [198, 51, 100, 9]), Some(LEASE.gateway));
    assert_eq!(set_flags(table, "eth0:1", 0), Err(EADDRNOTAVAIL));
    assert_eq!(get(table, SIOCGIFADDR, "eth0"), Ok(LEASE.ip));
}

/// Which interface a packet leaves by, for SO_BINDTODEVICE and IP_PKTINFO.
#[test]
fn a_destination_names_the_interface_it_leaves_by() {
    let table = &mut leased();
    let link_to = |table: &Table, dst| config(table).way([0; 4], dst, None).map(|way| way.link);
    let own = table.config(|| 0).ip_addr;
    for (dst, link) in [
        ([127, 0, 0, 1], Link::Loopback),
        (own, Link::Loopback),
        ([255; 4], Link::Ethernet(0)),
        ([203, 0, 113, 1], Link::Ethernet(0)),
    ] {
        assert_eq!(link_to(table, dst), Some(link), "{dst:?}");
    }
    table.set_up(&name("eth0"), false).unwrap();
    assert_eq!(link_to(table, [255; 4]), None);
    assert_eq!(link_to(table, [203, 0, 113, 1]), None);
    table.set_up(&name("lo"), false).unwrap();
    assert_eq!(link_to(table, [127, 0, 0, 1]), None);
}

#[test]
fn routes_are_matched_longest_first_and_refused_as_linux_refuses_them() {
    let table = &mut leased();
    let net = [203, 0, 113, 0];
    let slash24 = [255, 255, 255, 0];
    table.add_route(&via(net, slash24, [10, 0, 2, 9])).unwrap();
    assert_eq!(next_hop(table, [203, 0, 113, 5]), Some([10, 0, 2, 9]));
    assert_eq!(table.add_route(&via(net, slash24, [10, 0, 2, 9])), Err(EEXIST));
    // Another gateway for the same network goes ahead of the older one.
    table.add_route(&via(net, slash24, [10, 0, 2, 10])).unwrap();
    assert_eq!(next_hop(table, [203, 0, 113, 5]), Some([10, 0, 2, 10]));
    let host = RouteRequest { flags: RTF_HOST, ..route([203, 0, 113, 5], [0; 4]) };
    table.add_route(&host).unwrap();
    assert_eq!(next_hop(table, [203, 0, 113, 5]), Some([203, 0, 113, 5]));

    let reject = RouteRequest { flags: RTF_REJECT, link: None, ..route([192, 0, 2, 0], slash24) };
    table.add_route(&reject).unwrap();
    assert_eq!(next_hop(table, [192, 0, 2, 1]), None);

    let unreachable = via([192, 88, 99, 0], slash24, [172, 31, 0, 1]);
    assert_eq!(table.add_route(&unreachable), Err(ENETUNREACH));
    // Unless the one who sets it says that the gateway is a neighbor.
    let on_link = RouteRequest { on_link: true, link: Some(Link::Ethernet(0)), ..unreachable };
    table.add_route(&on_link).unwrap();
    assert_eq!(next_hop(&table, [192, 88, 99, 9]), Some([172, 31, 0, 1]));
    table.delete_route(&on_link).unwrap();
    let no_gateway_flag = RouteRequest { flags: 0, ..unreachable };
    assert_eq!(table.add_route(&no_gateway_flag), Err(ENETUNREACH));
    assert_eq!(table.add_route(&route([203, 0, 113, 1], slash24)), Err(EINVAL));
    assert_eq!(table.add_route(&route(net, [255, 0, 255, 0])), Err(EINVAL));
    assert_eq!(table.add_route(&route([203, 0, 114, 0], [0; 4])), Err(EINVAL));
    assert_eq!(table.add_route(&via(net, slash24, [0; 4])), Err(EINVAL));
    let no_device = RouteRequest { link: None, ..route([203, 0, 114, 0], slash24) };
    assert_eq!(table.add_route(&no_device), Err(ENODEV));

    // A delete without a gateway takes the first match, and only that.
    table.delete_route(&route([203, 0, 113, 5], [255; 4])).unwrap();
    table.delete_route(&route(net, slash24)).unwrap();
    assert_eq!(next_hop(table, [203, 0, 113, 5]), Some([10, 0, 2, 9]));
    assert_eq!(table.delete_route(&via(net, slash24, [10, 0, 2, 10])), Err(ESRCH));
}

#[test]
fn administrative_changes_always_leave_room_for_a_lease() {
    let table = &mut Table::new();
    for at in 0..12 {
        let _ = set(table, SIOCSIFADDR, &format!("eth0:{at}"), [198, 51, 100 + at, 7]);
    }
    assert_eq!(set(table, SIOCSIFADDR, "eth0:99", [192, 0, 2, 7]), Err(ENOBUFS));
    let mut refused = Ok(());
    for at in 0..32 {
        refused = refused.and(table.add_route(&route([203, 0, at, 0], [255, 255, 255, 0])));
    }
    assert_eq!(refused, Err(ENOBUFS));
    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    assert_eq!(config(table).ip_addr, LEASE.ip);
    assert_eq!(next_hop(table, [10, 0, 2, 9]), Some([10, 0, 2, 9]));
    assert_eq!(next_hop(table, [8, 8, 8, 8]), Some(LEASE.gateway));
}

#[test]
fn aliases_leave_a_lease_its_route_slots_too() {
    let table = &mut Table::new();
    let slash24 = [255, 255, 255, 0];
    for at in 0..14 {
        table.add_route(&route([203, 0, at, 0], slash24)).unwrap();
    }
    let alias = [198, 51, 100, 1];
    assert_eq!(set(table, SIOCSIFADDR, "eth0:1", alias), Err(ENOBUFS));
    table.delete_route(&route([203, 0, 0, 0], slash24)).unwrap();
    set(table, SIOCSIFADDR, "eth0:1", alias).unwrap();
    // The alias takes its one route along to another mask.
    set(table, SIOCSIFNETMASK, "eth0:1", [255, 255, 255, 240]).unwrap();
    assert_eq!(table.add_route(&route([203, 0, 0, 0], slash24)), Err(ENOBUFS));

    // Down, the routes are gone, but the alias's slot is kept for its return.
    set_flags(table, "eth0", 0).unwrap();
    let reject = |at| RouteRequest { flags: RTF_REJECT, ..route([203, 0, at, 0], slash24) };
    for at in 0..13 {
        table.add_route(&reject(at)).unwrap();
    }
    assert_eq!(table.add_route(&reject(13)), Err(ENOBUFS));
    set_flags(table, "eth0", IFF_UP).unwrap();
    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    assert_eq!(next_hop(table, [198, 51, 100, 9]), Some([198, 51, 100, 9]));
    assert_eq!(next_hop(table, [10, 0, 2, 9]), Some([10, 0, 2, 9]));
    assert_eq!(next_hop(table, [8, 8, 8, 8]), Some(LEASE.gateway));
}

#[test]
fn a_loopback_alias_leaves_the_ethernet_route_to_its_network() {
    let table = &mut leased();
    set(table, SIOCSIFADDR, "lo:1", [10, 0, 2, 5]).unwrap();
    set(table, SIOCSIFNETMASK, "lo:1", LEASE.mask).unwrap();
    set_flags(table, "lo:1", 0).unwrap();
    assert_eq!(next_hop(table, [10, 0, 2, 42]), Some([10, 0, 2, 42]));
}

#[test]
fn down_drops_the_routes_and_up_restores_the_connected_and_leased_ones() {
    let table = &mut leased();
    let reject = RouteRequest { flags: RTF_REJECT, ..route([192, 0, 2, 0], [255, 255, 255, 0]) };
    table.add_route(&reject).unwrap();
    assert_eq!(set_flags(table, "eth0", 0), Ok(Change::Down(Link::Ethernet(0))));
    assert_eq!(set_flags(table, "eth0", 0), Ok(Change::None));
    assert!(!config(table).is_up(Link::FIRST));
    assert_eq!(get(table, SIOCGIFADDR, "eth0"), Ok(LEASE.ip));
    assert_eq!(table.routes().len(), 1);
    assert_eq!(table.add_route(&route([203, 0, 113, 0], [255, 255, 255, 0])), Err(ENETDOWN));

    assert_eq!(set_flags(table, "eth0", IFF_UP), Ok(Change::Up(Link::Ethernet(0))));
    assert_eq!(next_hop(table, [10, 0, 2, 9]), Some([10, 0, 2, 9]));
    assert_eq!(next_hop(table, [8, 8, 8, 8]), Some(LEASE.gateway));
    assert_eq!(next_hop(table, [192, 0, 2, 1]), None);
    assert_eq!(set_flags(table, "eth0", IFF_UP | IFF_PROMISC), Err(EOPNOTSUPP));
}

#[test]
fn a_lease_expires_renews_and_yields_to_a_static_address() {
    let table = &mut leased();
    set(table, SIOCSIFADDR, "eth0:1", [198, 51, 100, 7]).unwrap();
    // Past its expiry the address is gone from the packet paths at once.
    let expired = table.config(|| LEASE.expires_at);
    assert!(!expired.is_local(LEASE.ip) && expired.is_local([198, 51, 100, 7]));
    assert_eq!(expired.way([0; 4], [8, 8, 8, 8], None), None);

    // A renewal leaves a default route the administrator deleted deleted.
    table.delete_route(&via([0; 4], [0; 4], LEASE.gateway)).unwrap();
    table.set_lease(Link::Ethernet(0), Lease { expires_at: 2_000, ..LEASE }, false).unwrap();
    assert_eq!(next_hop(table, [8, 8, 8, 8]), None);
    assert!(table.config(|| LEASE.expires_at).is_local(LEASE.ip));

    table.clear_lease(Link::Ethernet(0));
    assert!(!config(table).is_local(LEASE.ip));
    assert_eq!(config(table).source([8, 8, 8, 8]), [198, 51, 100, 7]);

    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    assert_eq!(set(table, SIOCSIFADDR, "eth0", [192, 0, 2, 1]), Ok(Change::OwnAddress(Link::Ethernet(0))));
    table.clear_lease(Link::Ethernet(0));
    assert_eq!(config(table).ip_addr, [192, 0, 2, 1]);
}

#[test]
fn mtu_bounds_and_private_requests() {
    let table = &mut leased();
    let mut mtu = |mtu: i32| ask(table, SIOCSIFMTU, "eth0", &mtu.to_ne_bytes()).map(|a| a.0);
    assert_eq!((mtu(60), mtu(70_000), mtu(-1)), (Err(EINVAL), Err(EINVAL), Err(EINVAL)));
    assert_eq!(mtu(1400), Ok(Change::Mtu(Link::Ethernet(0), 1400)));
    assert_eq!(config(table).mtu_by(Link::FIRST), 1400);
    assert!(privileged(SIOCSIFMTU));
    // A device-private request is DHCP on an interface's name, which the ioctl
    // layer then requires root for, and a tunnel request on any other.
    let names = super::interface::Names::DEFAULT;
    let dhcp = private_request(&names, BREENIX_DHCP_RELEASE, &name("eth0"), false);
    assert_eq!(dhcp, Ok(Private::Dhcp(Link::Ethernet(0))));
    assert!(!privileged(SIOCGIFMTU) && !privileged(SIOCGARP));
    assert!(inet_only(SIOCGIFADDR) && !inet_only(SIOCGIFFLAGS));
}

/// What Linux 7.0 did with `lo`: a small MTU takes the addresses it has no room
/// for, and they come back when `lo` goes down and up.
#[test]
fn loopback_takes_any_mtu_and_loses_the_addresses_without_room() {
    let table = &mut leased();
    let set_mtu = |table: &mut Table, mtu: i32| {
        ask(table, SIOCSIFMTU, "lo", &mtu.to_ne_bytes()).map(|a| a.0)
    };
    let addresses = |table: &Table| {
        let v4 = table.addresses().iter().filter(|address| address.link == Link::Loopback).count();
        (v4, config(table).loops(), config(table).loops6())
    };
    let down_and_up = |table: &mut Table| {
        set_flags(table, "lo", 0).unwrap();
        set_flags(table, "lo", IFF_UP).unwrap();
    };
    assert_eq!((set_mtu(table, -1), addresses(table)), (Err(EINVAL), (1, true, true)));
    for mtu in [1280, 100_000, i32::MAX, 1500] {
        assert_eq!(set_mtu(table, mtu), Ok(Change::LoopbackMtu(mtu as u32)));
        assert_eq!(word(ask(table, SIOCGIFMTU, "lo", &[])), Ok(mtu));
        assert_eq!(addresses(table), (1, true, true));
    }
    assert_eq!((config(table).looped_mtu(), config(table).mtu_by(Link::FIRST)), (1500, 1500));
    set_mtu(table, 1279).unwrap();
    set_mtu(table, 65536).unwrap();
    assert_eq!((config(table).looped_mtu(), addresses(table)), (u16::MAX, (1, true, false)));
    down_and_up(table);
    assert_eq!(addresses(table), (1, true, true));
    set(table, SIOCSIFADDR, "lo:1", [192, 0, 2, 5]).unwrap();
    set_mtu(table, 67).unwrap();
    assert_eq!(addresses(table), (0, false, false));
    down_and_up(table);
    assert_eq!(addresses(table), (0, false, false));
    set_mtu(table, 68).unwrap();
    down_and_up(table);
    assert_eq!(addresses(table), (1, true, false));
    // `eth0` keeps what it has.
    assert_eq!(get(table, SIOCGIFADDR, "eth0"), Ok(LEASE.ip));
}

/// The address that `lo` gets back leaves `eth0`'s slot free, as every other does.
#[test]
fn the_return_of_loopback_leaves_room_for_a_lease() {
    let table = &mut Table::new();
    let set_mtu = |table: &mut Table, mtu: i32| ask(table, SIOCSIFMTU, "lo", &mtu.to_ne_bytes()).unwrap();
    let there = |table: &Table| table.addresses().iter().any(|address| address.ip == [127, 0, 0, 1]);
    set_mtu(table, 67);
    for at in 1..8 {
        set(table, SIOCSIFADDR, &format!("eth0:{at}"), [198, 51, 100, at]).unwrap();
    }
    assert_eq!(set(table, SIOCSIFADDR, "eth0:8", [198, 51, 100, 8]), Err(ENOBUFS));
    set_mtu(table, 65536);
    set_flags(table, "lo", 0).unwrap();
    assert_eq!(set_flags(table, "lo", IFF_UP), Err(ENOBUFS));
    assert!(!there(table) && !table.is_up(Link::Loopback));
    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    assert_eq!((get(table, SIOCGIFADDR, "eth0"), table.addresses().len()), (Ok(LEASE.ip), 8));
    // It comes back once another has gone.
    assert_eq!(set_flags(table, "lo", IFF_UP), Err(ENOBUFS));
    set(table, SIOCSIFADDR, "eth0:7", [0; 4]).unwrap();
    set_flags(table, "lo", IFF_UP).unwrap();
    assert!(there(table) && config(table).loops());
}

/// rtnetlink(7) adds addresses with the interface's own name beside the
/// lease's, which stays DHCP's.
#[test]
fn addresses_are_added_beside_the_lease() {
    let table = &mut leased();
    let ask = |ip, mask: [u8; 4]| AddressRequest { link: Link::Ethernet(0), ip, mask: Some(mask), peer: None, broadcast: None, label: None };
    let slash24 = [255, 255, 255, 0];
    let first = ask([192, 0, 2, 7], slash24);
    table.add_address(&first).unwrap();
    assert_eq!(table.add_address(&first), Err(EEXIST));
    assert_eq!(table.add_address(&ask([224, 0, 0, 1], slash24)), Err(EINVAL));
    let config = table.config(|| 0);
    assert_eq!((config.ip_addr, config.source([192, 0, 2, 9])), (LEASE.ip, first.ip));
    assert!(config.is_local(first.ip) && config.is_broadcast([192, 0, 2, 255]));
    // Replaced, it has another broadcast address, and keeps what is left out.
    let other = AddressRequest { broadcast: Some([192, 0, 2, 127]), ..first };
    table.replace_address(&other).unwrap();
    table.replace_address(&first).unwrap();
    let config = table.config(|| 0);
    assert!(config.is_broadcast([192, 0, 2, 127]) && !config.is_broadcast([192, 0, 2, 255]));
    assert_eq!(table.replace_address(&AddressRequest { label: Some(name("eth0:1")), ..first }), Err(EOPNOTSUPP));
    // Another lease takes the old one's place, and nothing else's; and one for
    // an address that was added has it.
    table.set_lease(Link::Ethernet(0), Lease { ip: [10, 0, 2, 77], ..LEASE }, false).unwrap();
    assert_eq!(table.addresses().iter().map(|a| a.ip).collect::<Vec<_>>(), [[127, 0, 0, 1], [10, 0, 2, 77], first.ip]);
    table.set_lease(Link::Ethernet(0), Lease { ip: first.ip, mask: slash24, gateway: [192, 0, 2, 1], ..LEASE }, false).unwrap();
    assert_eq!(table.addresses().len(), 2);
    // A slot is left for the lease.
    table.clear_lease(Link::Ethernet(0));
    let more = (1..20).take_while(|&n| table.add_address(&ask([198, 51, n, 1], slash24)).is_ok()).count();
    assert_eq!((more, table.addresses().len()), (6, 7));
    table.set_lease(Link::Ethernet(0), LEASE, false).unwrap();
    let any = AddressRequest { mask: None, ..ask([198, 51, 1, 1], slash24) };
    assert_eq!(table.delete_address(&any), Ok(false));
    assert_eq!(table.delete_address(&any), Err(EADDRNOTAVAIL));
    assert_eq!(table.delete_address(&ask(LEASE.ip, [255, 0, 0, 0])), Err(EADDRNOTAVAIL));
    assert_eq!(table.delete_address(&ask(LEASE.ip, LEASE.mask)), Ok(true));
    let own = AddressRequest { link: Link::Loopback, mask: None, ..ask([127, 0, 0, 1], slash24) };
    assert_eq!(table.delete_address(&own), Err(EOPNOTSUPP));
}

#[test]
fn a_route_is_refused_or_replaced_where_one_is() {
    let table = &mut leased();
    let slash24 = [255, 255, 255, 0];
    let to = |gateway| via([203, 0, 113, 0], slash24, gateway);
    let (first, second) = (to([10, 0, 2, 9]), to([10, 0, 2, 10]));
    assert_eq!(table.set_route(&first, Present::Replaced { or_added: false }), Err(ENOENT));
    table.set_route(&first, Present::Refused).unwrap();
    assert_eq!(table.set_route(&second, Present::Refused), Err(EEXIST));
    table.set_route(&second, Present::Replaced { or_added: true }).unwrap();
    let there: Vec<_> = table.routes().iter().filter(|route| route.dst == [203, 0, 113, 0]).collect();
    assert_eq!((there.len(), there[0].gateway, there[0].protocol), (1, second.gateway, BY_HAND));
    // One to delete can say who set it.
    assert_eq!(table.delete_route(&RouteRequest { protocol: 4, ..second }), Err(ESRCH));
    table.delete_route(&RouteRequest { protocol: BY_HAND, ..second }).unwrap();
}

#[test]
fn structures_decode_at_their_published_offsets() {
    let mut entry = [0; RTENTRY_SIZE];
    entry[8..24].copy_from_slice(&sockaddr([203, 0, 113, 0]));
    entry[24..40].copy_from_slice(&sockaddr([10, 0, 2, 9]));
    entry[56..58].copy_from_slice(&(RTF_GATEWAY | 1).to_ne_bytes());
    entry[80..82].copy_from_slice(&6i16.to_ne_bytes());
    // A mask left out reads as 0.0.0.0, which only a host or default route may be.
    let request = route_request(&entry, None).unwrap();
    assert_eq!((request.mask, request.gateway), ([0; 4], [10, 0, 2, 9]));
    assert_eq!(leased().add_route(&request), Err(EINVAL));
    entry[40..56].copy_from_slice(&sockaddr([255, 255, 255, 0]));
    let table = &mut leased();
    table.add_route(&route_request(&entry, None).unwrap()).unwrap();
    let added = table.routes().iter().find(|route| route.dst == [203, 0, 113, 0]).unwrap();
    assert_eq!((added.metric, added.flags()), (5, 0x3));

    let mut arpreq = [0; ARPREQ_SIZE];
    arpreq[..16].copy_from_slice(&sockaddr([10, 0, 2, 9]));
    arpreq[52..68].copy_from_slice(&name("eth0"));
    arp_answer(&mut arpreq, MAC, ATF_COM | ATF_PERM);
    let decoded = arp_request(&arpreq).unwrap();
    assert_eq!((decoded.ip, decoded.mac, decoded.flags), ([10, 0, 2, 9], MAC, 6));
    assert_eq!(decoded.device, name("eth0"));
}

/// The names and their order are those of the observed file.
#[test]
fn snmp_pairs_each_observed_name_with_its_count() {
    counters::count(counters::Mib::UdpNoPorts);
    counters::icmp_received(8);
    counters::add(counters::Mib::TcpSegmentsSent, 10);
    let tcp = counters::Tcp {
        rto_min_ms: 1000,
        rto_max_ms: 120_000,
        established: 2,
        retransmitted: 3,
    };
    let mut text = String::new();
    counters::snmp(&mut text, 64, false, &tcp).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 10);
    assert_eq!(lines[0], "Ip: Forwarding DefaultTTL InReceives InHdrErrors InAddrErrors ForwDatagrams InUnknownProtos InDiscards InDelivers OutRequests OutDiscards OutNoRoutes ReasmTimeout ReasmReqds ReasmOKs ReasmFails FragOKs FragFails FragCreates OutTransmits");
    assert_eq!(lines[2], "Icmp: InMsgs InErrors InCsumErrors InDestUnreachs InTimeExcds InParmProbs InSrcQuenchs InRedirects InEchos InEchoReps InTimestamps InTimestampReps InAddrMasks InAddrMaskReps OutMsgs OutErrors OutRateLimitGlobal OutRateLimitHost OutDestUnreachs OutTimeExcds OutParmProbs OutSrcQuenchs OutRedirects OutEchos OutEchoReps OutTimestamps OutTimestampReps OutAddrMasks OutAddrMaskReps");
    assert_eq!(lines[4], "Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab InSegs OutSegs RetransSegs InErrs OutRsts InCsumErrors");
    assert_eq!(lines[5], "Tcp: 1 1000 120000 -1 0 0 0 0 2 0 7 3 0 0 0");
    assert_eq!(lines[6], "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors InCsumErrors IgnoredMulti MemErrors");
    assert_eq!(lines[7], "Udp: 0 1 0 0 0 0 0 0 0");
    for pair in lines.chunks(2) {
        assert_eq!(pair[0].split(' ').count(), pair[1].split(' ').count());
    }
}

#[test]
fn snmp6_has_a_line_for_each_count() {
    counters::count6(counters::Mib::UdpNoPorts);
    counters::icmp6_received(135);
    counters::icmp6_sent(136);
    let mut text = String::new();
    counters::snmp6(&mut text).unwrap();
    assert_eq!(text.lines().next(), Some("Ip6InReceives                   \t0"));
    let counted: Vec<_> = text.lines().filter(|line| !line.ends_with("\t0")).collect();
    assert_eq!(counted, [
        "Icmp6InMsgs                     \t1",
        "Icmp6OutMsgs                    \t1",
        "Icmp6InNeighborSolicits         \t1",
        "Icmp6OutNeighborAdvertisements  \t1",
        "Udp6NoPorts                     \t1",
    ]);
}

#[test]
fn proc_rows_match_the_observed_bytes() {
    let mut route6 = String::new();
    let loopback = config_rows::Route6 {
        dst: core::array::from_fn(|at| u8::from(at == 15)),
        len: 128,
        via: [0; 16],
        metric: 0,
        flags: config_rows::RTF6_UP | config_rows::RTF6_LOCAL | config_rows::RTF6_NONEXTHOP,
    };
    config_rows::ipv6_route_row(&mut route6, &loopback, "lo").unwrap();
    assert_eq!(route6, "00000000000000000000000000000001 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000001 00000000 80200001       lo\n");

    let mut dev = String::from(config_rows::DEV);
    config_rows::dev_row(&mut dev, "lo", &config_rows::Traffic::default()).unwrap();
    let zeros = "    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0";
    assert_eq!(dev.lines().nth(2), Some(zeros));

    let table = &mut leased();
    let reject = RouteRequest { flags: RTF_REJECT, ..route([192, 0, 2, 0], [255, 255, 255, 0]) };
    table.add_route(&reject).unwrap();
    let mut text = String::new();
    config_rows::routes(&mut text, table.routes(), table.names(), |_| true).unwrap();
    assert!(text.lines().all(|line| line.len() == 127), "{text}");
    let rows: Vec<_> = text.lines().map(str::trim_end).collect();
    assert_eq!(
        rows,
        [
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT",
            "eth0\t00000000\t0202000A\t0003\t0\t0\t0\t00000000\t0\t0\t0",
            "eth0\t0002000A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0",
            "*\t000200C0\t00000000\t0201\t0\t0\t0\t00FFFFFF\t0\t0\t0",
        ]
    );

    let mut arp = String::new();
    config_rows::arp_row(&mut arp, [198, 51, 100, 1], MAC, 6, "eth0").unwrap();
    assert_eq!(
        arp,
        "198.51.100.1     0x1         0x6         02:00:00:00:00:01     *        eth0\n"
    );
}

const FIRST: Link = Link::Ethernet(0);
const SECOND: Link = Link::Ethernet(1);

/// Two ports with a link, of which `leases` configure each named one in turn.
fn two_ports(leases: [(Link, Lease); 2]) -> Table {
    let mut table = Table::new();
    table.set_ports(2);
    for (link, lease) in leases {
        table.set_linked(link, true);
        table.set_lease(link, lease, false).unwrap();
    }
    table
}

/// The interface, next hop, and own address of a new flow to `dst`.
fn flow(table: &Table, dst: [u8; 4]) -> Option<(Link, [u8; 4], [u8; 4])> {
    leads(table, [0; 4], dst, None)
}

/// The same of a packet from `src`, by `by`.
fn leads(table: &Table, src: [u8; 4], dst: [u8; 4], by: impl Into<Wish>) -> Option<(Link, [u8; 4], [u8; 4])> {
    match config(table).way(src, dst, by)? {
        Way { link, source, toward: Toward::Next(next) } => Some((link, next, source)),
        Way { link, source, .. } => Some((link, dst, source)),
    }
}

/// Each port's default route: its metric.
fn defaults(table: &Table) -> Vec<(Option<Link>, u32)> {
    table.routes().iter().filter(|route| route.mask == [0; 4]).map(|route| (route.link, route.metric)).collect()
}

/// Each port of one machine in one network: what is said to one address is answered
/// from it, by its port, and the first default route stays.
#[test]
fn two_ports_in_one_network_keep_their_addresses_apart() {
    let (far, near) = ([8, 8, 8, 8], [10, 0, 2, 77]);
    let (one, two) = (LEASE.ip, [10, 0, 2, 16]);
    let table = &mut two_ports([(FIRST, LEASE), (SECOND, Lease { ip: two, ..LEASE })]);
    let gateway = LEASE.gateway;
    assert_eq!((flow(table, far), flow(table, near)), (Some((FIRST, gateway, one)), Some((FIRST, near, one))));
    assert_eq!(defaults(table), [(Some(FIRST), 0), (Some(SECOND), 100)]);

    let everybody = [255; 4];
    for (link, own, other) in [(FIRST, one, two), (SECOND, two, one)] {
        for (dst, next) in [(near, near), (far, gateway), ([10, 0, 2, 255], [10, 0, 2, 255]), (everybody, everybody)] {
            // What is from a port's address goes by the port, and what a sender has go by
            // a port is from its address.
            assert_eq!(leads(table, own, dst, None), Some((link, next, own)), "{dst:?}");
            assert_eq!(leads(table, [0; 4], dst, Some(link)), Some((link, next, own)), "{dst:?}");
        }
        assert!(config(table).answers_for(link, own) && !config(table).answers_for(link, other));
        assert_eq!(config(table).asks_from(link, near), own);
    }
    // The router is a neighbor on each port.
    let more = |at: u8, link| RouteRequest { link: Some(link), ..via([203, 0, at, 0], [255, 255, 255, 0], gateway) };
    for (at, link) in [(1, FIRST), (2, SECOND)] {
        table.add_route(&more(at, link)).unwrap();
        assert_eq!(flow(table, [203, 0, at, 9]).unwrap().0, link);
    }

    // A renewal leaves the order as it is.
    table.set_lease(SECOND, Lease { ip: two, expires_at: 2_000, ..LEASE }, true).unwrap();
    table.set_lease(FIRST, Lease { expires_at: 1_500, ..LEASE }, true).unwrap();
    assert_eq!(flow(table, far), Some((FIRST, gateway, one)));
    // The first lease ends, and the second one's port does its work.
    assert_eq!(table.config(|| 1_600).way([0; 4], far, None).map(|way| way.link), Some(SECOND));
}

/// Each wish of a sender with one, two, and three ports, of which the first two are in
/// one network: it is met by the port that it names, or not at all.
#[test]
fn a_wish_is_met_by_its_own_port_or_not_at_all() {
    let (far, near, apart) = ([8, 8, 8, 8], [10, 0, 2, 77], [192, 0, 2, 77]);
    let third = Link::Ethernet(2);
    let leases = [
        (FIRST, LEASE),
        (SECOND, Lease { ip: [10, 0, 2, 16], ..LEASE }),
        (third, Lease { ip: [192, 0, 2, 9], gateway: [192, 0, 2, 1], ..LEASE }),
    ];
    let any = [0; 4];
    let only_near = |by| Wish { by, near: true, foreign: false };
    for ports in 1..=3 {
        let mut table = Table::new();
        table.set_ports(ports);
        for (link, lease) in &leases[..ports] {
            table.set_linked(*link, true);
            table.set_lease(*link, *lease, false).unwrap();
        }
        let table = &table;
        for (link, lease) in &leases[..ports] {
            let (link, own, gateway) = (*link, lease.ip, lease.gateway);
            // By a port: with its address, by its router, and to what is on its wire.
            assert_eq!(leads(table, any, far, link), Some((link, gateway, own)), "{ports}");
            for dst in [[255; 4], [224, 0, 0, 251]] {
                assert_eq!(leads(table, any, dst, link), Some((link, dst, own)), "{ports}");
            }
            // Only to neighbors: no router will do, whichever port or source is named.
            for (src, by) in [(any, None), (own, None), (any, Some(link)), (own, Some(link))] {
                assert_eq!(leads(table, src, far, only_near(by)), None, "{ports} {src:?} {by:?}");
            }
            let neighbor = if link == third { apart } else { near };
            assert_eq!(leads(table, any, neighbor, only_near(Some(link))), Some((link, neighbor, own)));
            assert_eq!(leads(table, own, neighbor, only_near(None)), Some((link, neighbor, own)));
            // A neighbor of another port is one only by a router.
            let theirs = if link == third { near } else { apart };
            assert_eq!(leads(table, any, theirs, link), Some((link, gateway, own)));
            assert_eq!(leads(table, any, theirs, only_near(Some(link))), None);
        }
        // There is no such port.
        let missing = Link::Ethernet(ports as u8);
        for dst in [far, near, apart, [255; 4]] {
            assert_eq!(leads(table, any, dst, missing), None, "{ports}");
        }
        // With nothing named, the first port's way, and for a neighbor of the third its own.
        assert_eq!(leads(table, any, near, only_near(None)), Some((FIRST, near, LEASE.ip)));
        let own_way = Some((third, apart, [192, 0, 2, 9]));
        assert_eq!(leads(table, any, apart, only_near(None)), own_way.filter(|_| ports == 3));
    }
}

/// Without its cable a port gives way to another port, and to no tunnel device: what
/// leaves by that would be the tunnel's own packets too.
#[test]
fn only_a_port_stands_in_for_one_without_a_link() {
    let far = [8, 8, 8, 8];
    let mut table = Table::new();
    table.set_ports(2);
    table.set_lease(FIRST, LEASE, false).unwrap();
    let asker = Asker { file: 1, root: true, user: 0, in_group: &|_| false };
    let (tunnel, _) = table.attach(&name("tn"), IFF_TUN | IFF_NO_PI, MAC, &asker).unwrap();
    let address = AddressRequest { link: tunnel, ip: [10, 9, 0, 1], mask: Some([255, 255, 255, 0]), peer: None, broadcast: None, label: None };
    table.add_address(&address).unwrap();
    set_flags(&mut table, "tn", IFF_UP).unwrap();
    table.add_route(&RouteRequest { link: Some(tunnel), metric: Some(500), ..route([0; 4], [0; 4]) }).unwrap();
    table.set_linked(FIRST, false);
    table.set_linked(SECOND, true);
    assert_eq!(flow(&table, far).unwrap().0, FIRST);
    table.set_lease(SECOND, Lease { ip: [10, 0, 2, 16], ..LEASE }, false).unwrap();
    assert_eq!(flow(&table, far).unwrap().0, SECOND);
}

/// A port without a link gives way to one that has one, and gets its place back.
#[test]
fn a_flow_leaves_by_the_port_that_has_a_link() {
    let (far, near) = ([8, 8, 8, 8], [10, 0, 2, 77]);
    let two = [10, 0, 2, 16];
    let table = &mut two_ports([(FIRST, LEASE), (SECOND, Lease { ip: two, ..LEASE })]);
    table.set_linked(FIRST, false);
    assert_eq!((flow(table, far).unwrap().0, flow(table, near)), (SECOND, Some((SECOND, near, two))));
    assert_eq!(flow(table, [255; 4]), Some((SECOND, [255; 4], two)));
    // What began from the first port's address goes on, and the port that is there
    // does not answer for it.
    assert_eq!(leads(table, LEASE.ip, far, None).unwrap().0, SECOND);
    assert!(!config(table).answers_for(SECOND, LEASE.ip));
    // A sender that names the first port waits for its cable.
    assert_eq!(leads(table, [0; 4], far, Some(FIRST)).unwrap().0, FIRST);
    table.set_linked(FIRST, true);
    assert_eq!(flow(table, far).unwrap().0, FIRST);
    // With both cables out nothing has changed for a sender.
    table.set_linked(FIRST, false);
    table.set_linked(SECOND, false);
    assert_eq!(flow(table, far).unwrap().0, FIRST);
}

/// The way of a port without a link does not count, however narrow it is or low its
/// metric, whether DHCP or somebody set it.
#[test]
fn a_port_without_a_link_gives_way_in_another_network_too() {
    let (far, near) = ([8, 8, 8, 8], [10, 0, 2, 77]);
    let (ip, gateway, mask) = ([192, 0, 2, 9], [192, 0, 2, 1], [255, 255, 255, 0]);
    for by_hand in [false, true] {
        let mut table = Table::new();
        table.set_ports(2);
        if by_hand {
            table.set_static(FIRST, LEASE.ip, LEASE.mask, LEASE.gateway).unwrap();
            table.set_static(SECOND, ip, mask, gateway).unwrap();
        } else {
            table.set_lease(FIRST, LEASE, false).unwrap();
            table.set_lease(SECOND, Lease { ip, gateway, ..LEASE }, false).unwrap();
        }
        assert_eq!(defaults(&table), [(Some(FIRST), 0), (Some(SECOND), 100)]);
        assert_eq!((flow(&table, near).unwrap().0, flow(&table, far).unwrap().0), (FIRST, FIRST));
        table.set_linked(FIRST, false);
        let by_second = Some((SECOND, gateway, ip));
        assert_eq!((flow(&table, near), flow(&table, far)), (by_second, by_second), "{by_hand}");
        // A router on the first port is a neighbor all the same, and can be set.
        table.add_route(&via([203, 0, 113, 0], mask, LEASE.gateway)).unwrap();
        assert_eq!(flow(&table, [203, 0, 113, 1]), by_second);
        // Nothing goes around a refusal, and a tunnel is no port.
        table.add_route(&RouteRequest { flags: RTF_REJECT, link: None, ..route([10, 0, 0, 0], [255, 0, 0, 0]) }).unwrap();
        assert_eq!(flow(&table, near), None);
        table.set_linked(FIRST, true);
        assert_eq!(flow(&table, near), Some((FIRST, near, LEASE.ip)));
        assert_eq!(flow(&table, [203, 0, 113, 1]), Some((FIRST, LEASE.gateway, LEASE.ip)));
    }
}

/// Two networks: each is reached by its port, and the port that got its lease first
/// has the default route, whatever its number is.
#[test]
fn the_first_lease_keeps_the_default_route() {
    let other = Lease { ip: [192, 0, 2, 9], gateway: [192, 0, 2, 1], ..LEASE };
    let table = &mut two_ports([(SECOND, other), (FIRST, LEASE)]);
    let far = [8, 8, 8, 8];
    assert_eq!(flow(table, far), Some((SECOND, other.gateway, other.ip)));
    assert_eq!(flow(table, [10, 0, 2, 7]), Some((FIRST, [10, 0, 2, 7], LEASE.ip)));
    assert_eq!(flow(table, [192, 0, 2, 7]), Some((SECOND, [192, 0, 2, 7], other.ip)));
    assert_eq!(leads(table, LEASE.ip, far, None), Some((FIRST, LEASE.gateway, LEASE.ip)));
    // To the hosts of the other port's network by a port that has no part in it.
    assert_eq!(leads(table, [0; 4], [10, 0, 2, 255], Some(SECOND)).unwrap().0, SECOND);
}

/// A port's metric is its own while there is the port: it does not take another's
/// place, nor lose its own, when its lease ends or changes.
#[test]
fn a_port_keeps_its_metric() {
    let other = Lease { ip: [192, 0, 2, 9], gateway: [192, 0, 2, 1], ..LEASE };
    let table = &mut two_ports([(FIRST, LEASE), (SECOND, other)]);
    let both = [(Some(FIRST), 0), (Some(SECOND), 100)];
    // The second port's server names another router while the first has no lease.
    table.clear_lease(FIRST);
    table.set_lease(SECOND, Lease { gateway: [192, 0, 2, 2], ..other }, false).unwrap();
    assert_eq!(defaults(table), [(Some(SECOND), 100)]);
    table.set_lease(FIRST, Lease { ip: [10, 0, 2, 40], ..LEASE }, false).unwrap();
    assert_eq!(defaults(table), both);
    // Its server names no router for a while.
    table.set_lease(FIRST, Lease { gateway: [0; 4], ..LEASE }, false).unwrap();
    table.set_lease(SECOND, other, true).unwrap();
    table.set_lease(FIRST, LEASE, false).unwrap();
    assert_eq!(defaults(table), both);
    // An address by hand keeps it as well.
    table.clear_lease(FIRST);
    table.set_static(FIRST, LEASE.ip, LEASE.mask, LEASE.gateway).unwrap();
    assert_eq!(defaults(table), both);
}

#[test]
fn each_port_is_an_interface_of_its_own() {
    let table = &mut two_ports([(FIRST, LEASE), (SECOND, Lease { ip: [192, 0, 2, 9], ..LEASE })]);
    let mac = |last| Some([2, 0, 0, 0, 0, last]);
    let mut devices = only(Device { mac: mac(1), carrier: true });
    devices.0[1] = Device { mac: mac(2), carrier: false };
    let mut ask = |request: u64, label: &str, data: &[u8]| {
        let mut ifreq = [0; IFREQ_SIZE];
        ifreq[..16].copy_from_slice(&name(label));
        ifreq[16..16 + data.len()].copy_from_slice(data);
        interface_request(table, &devices, request, &mut ifreq).map(|change| (change, ifreq))
    };
    let hardware = ask(SIOCGIFHWADDR, "eth1", &[]).unwrap().1;
    assert_eq!(hardware[18..24], [2, 0, 0, 0, 0, 2]);
    assert_eq!(ask(SIOCGIFINDEX, "eth1", &[]).unwrap().1[16], 3);
    let flags = |ifreq: [u8; IFREQ_SIZE]| u16::from_ne_bytes([ifreq[16], ifreq[17]]);
    // Up, and without a cable not running.
    assert_eq!(flags(ask(SIOCGIFFLAGS, "eth1", &[]).unwrap().1), 0x1003);
    assert_eq!(ask(SIOCSIFMTU, "eth1", &1400u32.to_ne_bytes()).unwrap().0, Change::Mtu(SECOND, 1400));
    assert_eq!(ask(SIOCSIFFLAGS, "eth1", &[0; 2]).unwrap().0, Change::Down(SECOND));
    assert_eq!(ask(SIOCGIFFLAGS, "eth2", &[]).map(drop), Err(ENODEV));
    let now = config(table);
    assert_eq!((now.mtu_by(FIRST), now.mtu_by(SECOND)), (1500, 1400));
    assert_eq!((now.is_up(FIRST), now.is_up(SECOND)), (true, false));
}
