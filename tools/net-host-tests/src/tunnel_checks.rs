//! Tunnel devices in the interface table: names, rights, addresses with another
//! end, and what a program may write. The errnos, names, flags, and routes are what
//! a Linux container answered to the same requests, except where a comment says
//! that ours differ.
use super::interface::*;
use super::netdevice::*;
use crate::syscall::errno::*;

const DEVICE: Device = Device { mac: Some([2, 0, 0, 0, 0, 1]), carrier: true };
const MAC: [u8; 6] = [2, 0, 0, 0, 0, 9];
const TUN: u16 = IFF_TUN | IFF_NO_PI;
const TAP: u16 = IFF_TAP | IFF_NO_PI;

fn root() -> Asker<'static> {
    Asker { root: true, user: 0, in_group: &|_| false }
}

/// A user of the group 50.
fn user() -> Asker<'static> {
    Asker { root: false, user: 1000, in_group: &|group| group == 50 }
}

fn attach(table: &mut Table, wanted: &str, flags: u16) -> Result<(Link, bool), i32> {
    table.attach(&name(wanted), flags, MAC, &root())
}

fn named(table: &Table, link: Link) -> &str {
    table.names().text(link)
}

fn ask(table: &mut Table, request: u64, label: &str, data: &[u8]) -> Result<[u8; 16], i32> {
    let mut ifreq = [0; IFREQ_SIZE];
    ifreq[..16].copy_from_slice(&name(label));
    ifreq[16..16 + data.len()].copy_from_slice(data);
    interface_request(table, &DEVICE, request, &mut ifreq)?;
    Ok(ifreq[16..32].try_into().unwrap())
}

fn set(table: &mut Table, request: u64, label: &str, ip: [u8; 4]) {
    ask(table, request, label, &sockaddr(ip)).unwrap();
}

fn get(table: &mut Table, request: u64, label: &str) -> [u8; 4] {
    ask(table, request, label, &[]).unwrap()[4..8].try_into().unwrap()
}

fn routes(table: &Table, link: Link) -> Vec<([u8; 4], u32)> {
    let of_link = table.routes().iter().filter(|route| route.link == Some(link));
    of_link.map(|route| (route.dst, u32::from_be_bytes(route.mask).count_ones())).collect()
}

#[test]
fn a_new_device_gets_the_name_and_number_that_linux_gives() {
    let table = &mut Table::new();
    for (wanted, flags, given) in [
        ("", TUN, "tun0"),
        ("", TAP, "tap0"),
        ("tun%d", TUN, "tun1"),
        ("x%d", TUN, "x0"),
        ("x%dy", TUN, "x0y"),
        ("0123456789abc%d", TUN, "0123456789abc0"),
        ("q", IFF_TUN | IFF_TAP, "q"),
        ("0123456789abcdef", TUN, "0123456789abcde"),
    ] {
        // `name` cuts at 15 bytes as the kernel does; a field without a NUL is next.
        let (link, new) = attach(table, wanted, flags).unwrap();
        assert!(new && named(table, link) == given, "{wanted}: {}", named(table, link));
    }
    assert_eq!(attach(table, "one", TUN), Err(ENOBUFS), "MAX_TUNNELS is ours");
    let mut table = Table::new();
    for wanted in ["x%d%d", "x%s", "x%", "a%%b", "a b", "a\tb", "a/b", "a:b", ".", "..", "lo", "eth0", "all", "default", "0123456789abcd%d"] {
        assert_eq!(attach(&mut table, wanted, TUN), Err(EINVAL), "{wanted}");
    }
    for flags in [0, IFF_NO_PI, IFF_TUN | 0x20, IFF_TUN | 0x100, IFF_TUN | 0x4000] {
        assert_eq!(attach(&mut table, "q", flags), Err(EINVAL), "{flags:#x}");
    }
    let whole = *b"0123456789abcdef";
    let (link, _) = table.attach(&whole, TUN, MAC, &root()).unwrap();
    assert_eq!((named(&table, link), link.index()), ("0123456789abcde", 3));
    // An index is not given again while there are others.
    assert!(table.detach(link));
    assert_eq!(attach(&mut table, "", TUN).unwrap().0.index(), 4);
}

#[test]
fn a_device_is_taken_by_one_program_that_may() {
    let table = &mut Table::new();
    assert_eq!(table.attach(&name("vpn"), TUN, MAC, &user()), Err(EPERM));
    let (link, _) = attach(table, "vpn", TUN).unwrap();
    assert_eq!(attach(table, "vpn", TUN), Err(EBUSY));
    table.change_tunnel(link, |tunnel| tunnel.persists = true).unwrap();
    assert!(!table.detach(link));
    assert_eq!(attach(table, "vpn", TAP), Err(EINVAL));
    assert_eq!(attach(table, "vpn", TUN | IFF_TUN_EXCL), Err(EBUSY));
    // Ours: Linux gives one without an owner and a group to anyone.
    let try_as_user = |table: &mut Table, owner, group| {
        table.change_tunnel(link, |tunnel| (tunnel.owner, tunnel.group) = (owner, group)).unwrap();
        let taken = table.attach(&name("vpn"), TUN, MAC, &user());
        table.detach(link);
        taken
    };
    for (owner, group, taken) in [
        (None, None, false),
        (Some(1000), None, true),
        (Some(1001), None, false),
        (None, Some(50), true),
        (None, Some(51), false),
        (Some(1000), Some(51), false),
        (Some(1001), Some(50), false),
        (Some(1000), Some(50), true),
    ] {
        let expected = if taken { Ok((link, false)) } else { Err(EPERM) };
        assert_eq!(try_as_user(table, owner, group), expected, "{owner:?} {group:?}");
    }
    assert_eq!(attach(table, "vpn", TUN), Ok((link, false)));
}

#[test]
fn an_address_with_another_end_brings_the_route_to_it() {
    let table = &mut Table::new();
    table.set_static([10, 0, 2, 15], [255, 255, 255, 0], [10, 0, 2, 2]).unwrap();
    let (link, _) = attach(table, "tn", TUN).unwrap();
    let flags = |table: &mut Table| {
        let data = ask(table, SIOCGIFFLAGS, "tn", &[]).unwrap();
        u16::from_ne_bytes([data[0], data[1]])
    };
    assert_eq!(flags(table), 0x1090);
    set(table, SIOCSIFADDR, "tn", [10, 9, 0, 1]);
    assert_eq!(get(table, SIOCGIFNETMASK, "tn"), [255; 4]);
    assert_eq!(get(table, SIOCGIFDSTADDR, "tn"), [10, 9, 0, 1]);
    assert_eq!(routes(table, link), []);
    ask(table, SIOCSIFFLAGS, "tn", &1u16.to_ne_bytes()).unwrap();
    assert_eq!(flags(table), 0x10d1);
    set(table, SIOCSIFDSTADDR, "tn", [10, 9, 0, 2]);
    assert_eq!(routes(table, link), [([10, 9, 0, 2], 32)]);
    set(table, SIOCSIFNETMASK, "tn", [255, 255, 255, 0]);
    assert_eq!(routes(table, link), [([10, 9, 0, 0], 24)]);
    assert_eq!(get(table, SIOCGIFBRDADDR, "tn"), [0; 4]);
    let config = table.config(|| 0);
    assert!(config.is_broadcast([10, 9, 0, 255]), "taken though not shown");
    assert_eq!((config.link_to([10, 9, 0, 7]), config.source([10, 9, 0, 7])), (Some(link), [10, 9, 0, 1]));
    assert_eq!(config.source([8, 8, 8, 8]), [10, 0, 2, 15]);
    set(table, SIOCSIFDSTADDR, "tn", [0; 4]);
    assert_eq!(routes(table, link), []);

    // rtnetlink tells addresses apart by their other end too.
    let request = |peer| AddressRequest { link, ip: [10, 6, 0, 1], peer: Some(peer), mask: Some([255, 255, 255, 0]), broadcast: None, label: None };
    for peer in [[10, 7, 0, 2], [10, 7, 1, 2], [10, 6, 0, 1]] {
        table.add_address(&request(peer)).unwrap();
        assert_eq!(table.add_address(&request(peer)), Err(EEXIST));
    }
    table.delete_address(&request([10, 7, 0, 2])).unwrap();
    assert_eq!(routes(table, link), [([10, 6, 0, 0], 24), ([10, 7, 1, 0], 24)]);
    assert_eq!(table.config(|| 0).source([10, 7, 1, 9]), [10, 6, 0, 1]);

    for (mtu, taken) in [(67, false), (68, true), (65_535, true), (65_536, false)] {
        assert_eq!(table.set_mtu(&name("tn"), mtu).is_ok(), taken, "{mtu}");
    }
    assert_eq!(table.config(|| 0).mtu_by(link), 65_535);
    ask(table, SIOCSIFFLAGS, "tn", &0u16.to_ne_bytes()).unwrap();
    assert_eq!((routes(table, link), table.config(|| 0).mtu_by(link)), (vec![], 0));
    assert!(table.detach(link));
    assert!(table.addresses().iter().all(|address| address.link != link) && table.names().exactly(&name("tn")).is_err());
}

#[test]
fn a_tap_is_as_a_card() {
    let table = &mut Table::new();
    let (link, _) = attach(table, "tp", TAP).unwrap();
    set(table, SIOCSIFADDR, "tp", [10, 9, 0, 1]);
    assert_eq!(get(table, SIOCGIFNETMASK, "tp"), [255, 0, 0, 0]);
    assert_eq!(get(table, SIOCGIFBRDADDR, "tp"), [10, 255, 255, 255]);
    ask(table, SIOCSIFFLAGS, "tp", &1u16.to_ne_bytes()).unwrap();
    let hardware = ask(table, SIOCGIFHWADDR, "tp", &[]).unwrap();
    assert_eq!((&hardware[..2], &hardware[2..8]), (&1u16.to_ne_bytes()[..], &MAC[..]));
    let new = [1, 0, 2, 0, 0, 0, 0, 5];
    ask(table, SIOCSIFHWADDR, "tp", &new).unwrap();
    assert_eq!(table.tunnel(link).unwrap().mac, [2, 0, 0, 0, 0, 5]);
    assert_eq!(ask(table, SIOCSIFHWADDR, "tp", &[1, 0, 3, 0, 0, 0, 0, 5]), Err(EADDRNOTAVAIL));
    assert_eq!(ask(table, SIOCSIFHWADDR, "tp", &[0xfe, 0xff, 2, 0, 0, 0, 0, 5]), Err(EINVAL));
    assert_eq!(ask(table, SIOCSIFHWADDR, "eth0", &new), Err(EOPNOTSUPP));
}

/// What waits for the program, and the device's addresses of IPv6, are lost when it
/// goes down, and not when it is changed or set as it is.
#[test]
fn only_going_down_is_told_as_that() {
    let table = &mut Table::new();
    let (link, _) = attach(table, "t0", TUN).unwrap();
    let mut change = |request, value: i32| {
        let mut ifreq = [0; IFREQ_SIZE];
        ifreq[..16].copy_from_slice(&name("t0"));
        ifreq[16..20].copy_from_slice(&value.to_ne_bytes());
        interface_request(table, &DEVICE, request, &mut ifreq).unwrap()
    };
    assert_eq!(change(SIOCSIFMTU, 1400), Change::Tunnel(link));
    assert_eq!(change(SIOCSIFFLAGS, 0), Change::None);
    assert_eq!(change(SIOCSIFFLAGS, 1), Change::Tunnel(link));
    assert_eq!(change(SIOCSIFFLAGS, 1), Change::None);
    assert_eq!(change(SIOCSIFMTU, 1300), Change::Tunnel(link));
    assert_eq!(change(SIOCSIFFLAGS, 0), Change::TunnelDown(link));
}

#[test]
fn what_a_program_writes_is_measured_before_it_is_read() {
    // Every length and first byte: nothing reads past the end.
    for kind in [Kind::Tun, Kind::Tap] {
        for informs in [false, true] {
            for len in 0..40 {
                for first in 0..=255 {
                    let mut packet = vec![0; len];
                    packet.iter_mut().for_each(|byte| *byte = first);
                    if let Ok((_, start)) = written(kind, informs, &packet) {
                        assert!(start <= len && (kind == Kind::Tun || len >= start + 14));
                    }
                }
            }
        }
    }
    assert_eq!(written(Kind::Tun, false, &[]), Err(EINVAL));
    assert_eq!(written(Kind::Tun, false, &[0x55]), Err(EINVAL));
    assert_eq!(written(Kind::Tun, false, &[0x45]), Ok((0x0800, 0)));
    assert_eq!(written(Kind::Tun, false, &[0x60]), Ok((0x86dd, 0)));
    assert_eq!(written(Kind::Tun, true, &[0, 0, 8]), Err(EINVAL));
    assert_eq!(written(Kind::Tun, true, &[0, 0, 8, 0]), Ok((0x0800, 4)));
    assert_eq!(written(Kind::Tap, false, &[0; 13]), Err(EINVAL));
    assert_eq!(written(Kind::Tap, true, &[0; 17]), Err(EINVAL));
    assert_eq!(information(true, 0x86dd), [1, 0, 0x86, 0xdd]);
}
