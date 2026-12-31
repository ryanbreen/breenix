//! Tunnel devices in the interface table: names, rights, addresses with another
//! end, and what a program may write. The errnos, names, flags, and routes are what
//! a Linux container answered to the same requests, except where a comment says
//! that ours differ.
use super::interface::*;
use super::netdevice::*;
use super::only;
use crate::syscall::errno::*;

const DEVICE: Devices = only(Device { mac: Some([2, 0, 0, 0, 0, 1]), carrier: true });
const MAC: [u8; 6] = [2, 0, 0, 0, 0, 9];
const TUN: u16 = IFF_TUN | IFF_NO_PI;
const TAP: u16 = IFF_TAP | IFF_NO_PI;

/// The next open file, of root's.
fn root() -> Asker<'static> {
    static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Asker { file: OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed), root: true, user: 0, in_group: &|_| false }
}

/// The next open file, of a user's of the group 50.
fn user() -> Asker<'static> {
    Asker { root: false, user: 1000, in_group: &|group| group == 50, ..root() }
}

/// The file that has `link` is closed. Returns whether the device is gone with it.
fn close(table: &mut Table, link: Link) -> bool {
    let file = table.tunnel(link).unwrap().holder.unwrap();
    let (closed, gone) = table.detach(file).unwrap();
    assert_eq!(closed, link);
    gone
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
    // 3 is the number of a bond, which can come later.
    assert_eq!((named(&table, link), link.index()), ("0123456789abcde", 4));
    // An index is not given again while there are others.
    assert!(close(&mut table, link));
    assert_eq!(attach(&mut table, "", TUN).unwrap().0.index(), 5);
}

#[test]
fn a_device_is_taken_by_one_program_that_may() {
    let table = &mut Table::new();
    assert_eq!(table.attach(&name("vpn"), TUN, MAC, &user()), Err(EPERM));
    let (link, _) = attach(table, "vpn", TUN).unwrap();
    assert_eq!(attach(table, "vpn", TUN), Err(EBUSY));
    table.change_tunnel(link, |tunnel| tunnel.persists = true).unwrap();
    assert!(!close(table, link));
    assert_eq!(attach(table, "vpn", TAP), Err(EINVAL));
    assert_eq!(attach(table, "vpn", TUN | IFF_TUN_EXCL), Err(EBUSY));
    // Ours: Linux gives one without an owner and a group to anyone.
    let try_as_user = |table: &mut Table, owner, group| {
        table.change_tunnel(link, |tunnel| (tunnel.owner, tunnel.group) = (owner, group)).unwrap();
        let taken = table.attach(&name("vpn"), TUN, MAC, &user());
        if taken.is_ok() {
            close(table, link);
        }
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

/// A file is no more than the one it was, whatever its device's number and name are given to.
#[test]
fn the_file_of_a_device_that_is_gone_can_do_nothing_to_the_next() {
    let table = &mut Table::new();
    let (old, new) = (root(), root());
    let (link, _) = table.attach(&name("vpn"), TUN, MAC, &old).unwrap();
    table.remove_tunnel(link).unwrap();
    // Until the indexes start over, and the next one gets the same again.
    let same = (0..100_000).any(|_| {
        let (next, _) = table.attach(&name("vpn"), TUN, MAC, &new).unwrap();
        next == link || table.remove_tunnel(next).is_err()
    });
    assert!(same);
    table.change_held(new.file, true, |tunnel| tunnel.persists = true).unwrap();
    assert!(table.held(old.file).is_none());
    assert_eq!(table.change_held(old.file, true, |tunnel| tunnel.persists = false), Err(EBADFD));
    // Its close comes late, and the device stays the other's.
    assert_eq!(table.detach(old.file), None);
    assert_eq!(table.tunnel(link).unwrap().holder, Some(new.file));
    assert_eq!(table.detach(new.file), Some((link, false)));
    // Closed twice, it lets go of nothing that another took meanwhile.
    let third = root();
    table.attach(&name("vpn"), TUN, MAC, &third).unwrap();
    assert_eq!((table.detach(new.file), table.held(third.file).is_some()), (None, true));
    // One file has one device: the second TUNSETIFF, whatever it asks for.
    assert_eq!(table.attach(&name("other"), TUN, MAC, &third), Err(EEXIST));
    assert_eq!(table.attach(&name("vpn"), 0, MAC, &third), Err(EEXIST));
}

/// Who was lent a device does not say who has it next.
#[test]
fn only_who_may_make_a_device_changes_its_owner_group_and_stay() {
    let table = &mut Table::new();
    let (owner, borrower) = (root(), user());
    let (link, _) = table.attach(&name("vpn"), TUN, MAC, &owner).unwrap();
    let lend = |tunnel: &mut Tunnel| (tunnel.persists, tunnel.owner) = (true, Some(1000));
    table.change_held(owner.file, true, lend).unwrap();
    table.detach(owner.file);
    table.attach(&name("vpn"), TUN, MAC, &borrower).unwrap();
    let settings = *table.tunnel(link).unwrap();
    let changes: [fn(&mut Tunnel); 4] = [
        |tunnel| tunnel.persists = false,
        |tunnel| tunnel.owner = Some(1001),
        |tunnel| tunnel.group = Some(50),
        |tunnel| tunnel.owner = None,
    ];
    for change in changes {
        assert_eq!(table.change_held(borrower.file, false, change), Err(EPERM));
        assert_eq!(*table.tunnel(link).unwrap(), settings);
    }
    table.change_held(borrower.file, false, lend).unwrap();
    table.change_held(borrower.file, true, changes[1]).unwrap();
    assert_eq!(table.tunnel(link).unwrap().owner, Some(1001));
}

#[test]
fn an_address_with_another_end_brings_the_route_to_it() {
    let table = &mut Table::new();
    table.set_static(Link::Ethernet(0), [10, 0, 2, 15], [255, 255, 255, 0], [10, 0, 2, 2]).unwrap();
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
    let way = config.way([0; 4], [10, 9, 0, 7], None).unwrap();
    assert_eq!((way.link, way.source), (link, [10, 9, 0, 1]));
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
    assert!(close(table, link));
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
