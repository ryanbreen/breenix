//! The network interfaces in sysfs (`sysfs_net.rs`): `lo`, a card, and two tunnel
//! devices. What is expected of `lo` and of the tunnels is what a Linux 7.0
//! container printed for the same settings.
use super::{list, lookup, machine, read};
use crate::sysfs_layout::{Interface, Tunnel};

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
};

pub fn interfaces() -> [Interface<'static>; 4] {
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

/// Each link leads to the directory of its interface, and from there to the class.
#[test]
fn the_links_lead_to_one_directory_for_each() {
    let facts = &machine();
    assert_eq!(list("/sys/class/net", facts), ["lo", "eth0", "tn", "tp"]);
    assert_eq!(list("/sys/devices/net", facts), ["eth0"]);
    assert_eq!(list("/sys/devices/virtual/net", facts), ["lo", "tn", "tp"]);
    for name in list("/sys/class/net", facts) {
        let link = lookup(&format!("/sys/class/net/{name}"), facts).unwrap();
        let to = link.target(facts).unwrap();
        let home = format!("/sys/{}", to.strip_prefix("../../").unwrap());
        assert_eq!(home, format!("/sys/devices/{}net/{name}", if name == "eth0" { "" } else { "virtual/" }));
        let up = home.matches('/').count() - 1;
        let subsystem = lookup(&format!("{home}/subsystem"), facts).unwrap();
        assert_eq!(subsystem.target(facts).unwrap(), format!("{}class/net", "../".repeat(up)));
        for name in list(&home, facts) {
            assert!(lookup(&format!("{home}/{name}"), facts).is_some(), "{home}/{name}");
        }
    }
}
