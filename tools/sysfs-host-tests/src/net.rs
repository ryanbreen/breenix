//! The network interfaces in sysfs (`sysfs_net.rs`): `lo`, a card, and two tunnel
//! devices. What is expected of `lo` and of the tunnels is what a Linux 7.0
//! container printed for the same settings.
use super::{list, lookup, machine, read};
use crate::sysfs_layout::{Bond, Interface, Tunnel};

type EachFile<'a> = &'a mut dyn FnMut(&str, std::fmt::Arguments<'_>);

const OTHER: Interface = Interface {
    index: 1,
    name: "lo",
    real: false,
    hardware: 772,
    addresses: Some(([0; 6], [0; 6])),
    flags: 0x49,
    mtu: 65536,
    queue: 0,
    carrier: Some(true),
    state: "unknown",
    statistics: [0; 18],
    tunnel: None,
    bond: None,
};

fn of_a_bond(each: EachFile<'_>) {
    each("active_slave", format_args!(""));
    each("mode", format_args!("802.3ad 4\n"));
}

fn of_its_port(each: EachFile<'_>) {
    each("state", format_args!("active\n"));
}

pub fn interfaces() -> [Interface<'static>; 6] {
    let mut statistics = [0; 18];
    (statistics[0], statistics[3], statistics[17]) = (7, 900, 3);
    [
        OTHER,
        Interface {
            index: 2,
            name: "eth0",
            real: true,
            hardware: 1,
            addresses: Some(([2, 0, 0xab, 0, 0, 1], [0xff; 6])),
            state: "up",
            statistics,
            ..OTHER
        },
        Interface {
            index: 37,
            name: "tn",
            hardware: 65534,
            addresses: None,
            flags: 0x1090,
            mtu: 1500,
            queue: 500,
            carrier: None,
            state: "down",
            tunnel: Some(Tunnel { flags: 0x1001, owner: None, group: None }),
            ..OTHER
        },
        Interface {
            index: 38,
            name: "tp",
            tunnel: Some(Tunnel { flags: 0x1802, owner: Some(1000), group: Some(0) }),
            ..OTHER
        },
        Interface {
            index: 3,
            name: "eth1",
            real: true,
            bond: Some(Bond { master: Some("bond0"), files: &of_its_port }),
            ..OTHER
        },
        Interface { index: 4, name: "bond0", bond: Some(Bond { master: None, files: &of_a_bond }), ..OTHER },
    ]
}

#[test]
fn an_interface_shows_what_linux_shows() {
    let facts = &machine();
    let home = |path: &str| format!("/sys/devices/{}net/{path}", if path.starts_with("eth0") { "" } else { "virtual/" });
    let file = |path: &str| read(&home(path), facts);
    for (name, text) in [
        ("addr_len", "0\n"),
        ("address", "\n"),
        ("broadcast", "\n"),
        ("dev_id", "0x0\n"),
        ("flags", "0x1090\n"),
        ("ifindex", "37\n"),
        ("iflink", "37\n"),
        ("mtu", "1500\n"),
        ("operstate", "down\n"),
        ("tx_queue_len", "500\n"),
        ("type", "65534\n"),
        ("uevent", "INTERFACE=tn\nIFINDEX=37\n"),
        ("tun_flags", "0x1001\n"),
        ("owner", "-1\n"),
        ("group", "-1\n"),
    ] {
        assert_eq!(file(&format!("tn/{name}")), text, "{name}");
    }
    assert_eq!((file("tp/owner"), file("tp/group")), ("1000\n".into(), "0\n".into()));
    assert_eq!(file("lo/address"), "00:00:00:00:00:00\n");
    assert_eq!(file("lo/carrier"), "1\n");
    assert_eq!(file("eth0/address"), "02:00:ab:00:00:01\n");
    let counts = ["rx_packets", "tx_bytes", "tx_carrier_errors", "rx_nohandler"];
    assert_eq!(counts.map(|name| file(&format!("eth0/statistics/{name}"))), ["7\n", "900\n", "3\n", "0\n"]);
    // read(2) of these is EINVAL there too.
    for name in ["tn/carrier", "tn/speed", "eth0/duplex"] {
        let node = lookup(&home(name), facts).unwrap();
        assert_eq!(node.read(facts, &mut String::new()), Err(-22), "{name}");
    }
    assert_eq!(lookup(&home("eth0/tun_flags"), facts), None);
    assert!(!list(&home("lo"), facts).contains(&"owner".into()));
}

#[test]
fn a_bond_and_its_port_show_their_settings() {
    let facts = &machine();
    let (bond, port) = ("/sys/devices/virtual/net/bond0", "/sys/devices/net/eth1");
    assert_eq!(list(&format!("{bond}/bonding"), facts), ["active_slave", "mode"]);
    assert_eq!(read(&format!("{bond}/bonding/active_slave"), facts), "");
    assert_eq!(read(&format!("{bond}/bonding/mode"), facts), "802.3ad 4\n");
    assert_eq!(read(&format!("{port}/bonding_slave/state"), facts), "active\n");
    assert_eq!(lookup(&format!("{port}/master"), facts).unwrap().target(facts).unwrap(), "../../virtual/net/bond0");
    for none in [format!("{bond}/master"), format!("{bond}/bonding_slave"), format!("{port}/bonding")] {
        assert_eq!(lookup(&none, facts), None, "{none}");
    }
}

/// Each link leads to the directory of its interface, and from there to the class.
#[test]
fn the_links_lead_to_one_directory_for_each() {
    let facts = &machine();
    assert_eq!(list("/sys/class/net", facts), ["lo", "eth0", "tn", "tp", "eth1", "bond0"]);
    assert_eq!(list("/sys/devices/net", facts), ["eth0", "eth1"]);
    assert_eq!(list("/sys/devices/virtual/net", facts), ["lo", "tn", "tp", "bond0"]);
    for name in list("/sys/class/net", facts) {
        let link = lookup(&format!("/sys/class/net/{name}"), facts).unwrap();
        let to = link.target(facts).unwrap();
        let home = format!("/sys/{}", to.strip_prefix("../../").unwrap());
        assert_eq!(home, format!("/sys/devices/{}net/{name}", if name.starts_with("eth") { "" } else { "virtual/" }));
        let up = home.matches('/').count() - 1;
        let subsystem = lookup(&format!("{home}/subsystem"), facts).unwrap();
        assert_eq!(subsystem.target(facts).unwrap(), format!("{}class/net", "../".repeat(up)));
        for name in list(&home, facts) {
            assert!(lookup(&format!("{home}/{name}"), facts).is_some(), "{home}/{name}");
        }
    }
}
