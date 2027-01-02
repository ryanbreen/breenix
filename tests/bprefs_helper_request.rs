//! bprefs-helper's request parser: the field counts, limits, and character
//! rules, so a malformed request is refused before anything privileged runs.
#[path = "../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;
#[path = "../userspace/programs/src/bprefs_helper/request.rs"]
mod request;
// The parser uses the value checks and the interface name rule; the file
// reads and rewrites are tested in bprefs_netconf.rs.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs_helper/netchange.rs"]
mod netchange;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
// The parser uses the time checks; the rewrites are in bprefs_timeconf.rs.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs_helper/timechange.rs"]
mod timechange;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
// The test uses the framing only, not the process half.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/helper_client.rs"]
mod helper_client;

use netchange::Change;
use netconf::Method;
use request::{op, parse, OPS};
use std::net::Ipv4Addr;
use timechange::TimeChange;
use wire::{Op, MAX_SECRET};

/// A request as Preferences writes it, so the parser is tested against the
/// app's own framing.
fn encode(fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    helper_client::frame(&mut out, fields).expect("a Vec takes every write");
    out
}

#[test]
fn operation_names_are_a_fixed_list() {
    for each in OPS {
        assert_eq!(op(each.name().as_bytes()), Some(each));
    }
    for name in [&b""[..], b"PASSWORD", b"password ", b"useradd", b"set-admin\0", b"\xff"] {
        assert_eq!(op(name), None, "{name:?}");
    }
    assert!(!Op::Password.needs_admin());
    assert!(OPS.iter().filter(|op| **op != Op::Password).all(|op| op.needs_admin()));
}

#[test]
fn each_operation_reads_its_fields() {
    // DEV-635(2)(a): a password change names the login it changes.
    let input = encode(&[b"old secret", b"samtoo", b"new secret"]);
    let r = parse(Op::Password, &input).unwrap();
    assert_eq!((r.password, r.new_password, r.login), (&b"old secret"[..], &b"new secret"[..], &b"samtoo"[..]));
    let input = encode(&[b"mine", b"ua", b"12345678"]);
    let r = parse(Op::SetPassword, &input).unwrap();
    assert_eq!((r.login, r.new_password), (&b"ua"[..], &b"12345678"[..]));
    let input = encode(&[b"", b"new_one", "Zoë Q. Public".as_bytes(), b"password1", b"1"]);
    let r = parse(Op::AddUser, &input).unwrap();
    assert_eq!((r.login, r.full_name, r.admin), (&b"new_one"[..], "Zoë Q. Public".as_bytes(), true));
    let input = encode(&[b"pw", b"gone"]);
    let r = parse(Op::RemoveUser, &input).unwrap();
    assert_eq!(r.login, b"gone");
    let input = encode(&[b"pw", b"ub", b"0"]);
    let r = parse(Op::SetAdmin, &input).unwrap();
    assert_eq!((r.login, r.admin), (&b"ub"[..], false));
}

#[test]
fn network_operations_carry_checked_values() {
    let input = encode(&[b"pw", b"eth0", b"static", b"10.0.2.20", b"255.255.255.0", b"10.0.2.2"]);
    let r = parse(Op::Interface, &input).unwrap();
    let method = Method::Static { address: Ipv4Addr::new(10, 0, 2, 20), prefix: 24, gateway: Some(Ipv4Addr::new(10, 0, 2, 2)) };
    assert_eq!(r.network, Some(Change::Interface { iface: "eth0".into(), method }));
    assert_eq!(r.target(), b"eth0");
    let input = encode(&[b"", b"eth0", b"dhcp", b"", b"", b""]);
    let r = parse(Op::Interface, &input).unwrap();
    assert_eq!(r.network, Some(Change::Interface { iface: "eth0".into(), method: Method::Dhcp }));
    let input = encode(&[b"pw", b"192.0.2.53"]);
    let r = parse(Op::Dns, &input).unwrap();
    assert_eq!(r.network, Some(Change::Nameservers(vec!["192.0.2.53".parse().unwrap()])));
    assert_eq!(r.target(), b"/etc/resolv.conf");
    let input = encode(&[b"pw", b"new-box"]);
    let r = parse(Op::Hostname, &input).unwrap();
    assert_eq!(r.network, Some(Change::Hostname("new-box".into())));
    assert_eq!(r.target(), b"new-box");
    // The account operations name the account, as before.
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw", b"ua"])).unwrap().target(), b"ua");
}

#[test]
fn malformed_network_values_are_refused_whole() {
    let iface = |fields: [&[u8]; 5]| parse(Op::Interface, &encode(&[b"", fields[0], fields[1], fields[2], fields[3], fields[4]])).err();
    assert_eq!(iface([b"lo", b"dhcp", b"", b"", b""]), Some("the loopback interface cannot be changed"));
    assert_eq!(iface([b"-a", b"dhcp", b"", b"", b""]), Some("malformed interface name"));
    assert_eq!(iface([b"eth0", b"dhcp", b"10.0.0.1", b"", b""]), Some("DHCP takes no address, netmask, or gateway"));
    assert_eq!(iface([b"eth0", b"static", b"10.0.2.20\n", b"24", b""]), Some("the address must be a unicast IPv4 address"));
    assert_eq!(iface([b"eth0", b"static", b"10.0.2.20", b"24", b"192.168.0.1"]), Some("the gateway must be on the address's network"));
    assert_eq!(iface([b"eth0", b"static", b"10.0.2.20", b"", b""]), Some("the netmask must be a prefix length from 1 to 32 or a dotted mask"));
    assert_eq!(parse(Op::Interface, &encode(&[b"", b"eth0", b"dhcp"])).err(), Some("too few fields"));
    assert_eq!(parse(Op::Dns, &encode(&[b"", b"1.1.1.1\nnameserver 6.6.6.6"])).err(), Some("a name server must be an IP address"));
    assert_eq!(parse(Op::Hostname, &encode(&[b"", b"box\nsecond"])).err(), Some("a host name is letters, digits, and hyphens in dot-separated labels, at most 64 characters"));
    assert_eq!(parse(Op::Hostname, &encode(&[b"p\nw", b"box"])).err(), Some("password holds a line break or NUL"));
}

#[test]
fn passwords_keep_their_bytes() {
    let odd = b"\xff\xfe pass:word \x80";
    let input = encode(&[odd, b"sam", odd]);
    let r = parse(Op::Password, &input).unwrap();
    assert_eq!((r.password, r.new_password), (&odd[..], &odd[..]));
    let longest = vec![b'p'; MAX_SECRET];
    assert!(parse(Op::Password, &encode(&[&longest, b"sam", &longest])).is_ok());
}

#[test]
fn field_framing_must_be_exact() {
    let good = encode(&[b"pw", b"ua"]);
    assert!(parse(Op::RemoveUser, &good).is_ok());
    assert_eq!(parse(Op::RemoveUser, &good[..good.len() - 1]), Err("truncated field"));
    assert_eq!(parse(Op::RemoveUser, &good[..3]), Err("truncated field length"));
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw"])), Err("too few fields"));
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw", b"ua", b""])), Err("too many fields"));
    assert_eq!(parse(Op::RemoveUser, b""), Err("too few fields"));
    let mut trailing = good.clone();
    trailing.push(0);
    assert_eq!(parse(Op::RemoveUser, &trailing), Err("too many fields"));
    let mut huge = u32::MAX.to_le_bytes().to_vec();
    huge.extend_from_slice(b"pw");
    assert_eq!(parse(Op::RemoveUser, &huge), Err("truncated field"));
    assert_eq!(parse(Op::RemoveUser, &vec![0; request::MAX_REQUEST + 1]), Err("request too large"));
}

#[test]
fn secrets_are_bounded_and_single_line() {
    let long = vec![b'p'; MAX_SECRET + 1];
    assert_eq!(parse(Op::Password, &encode(&[&long, b"sam", b"newsecret"])), Err("password too long"));
    assert_eq!(parse(Op::Password, &encode(&[b"pw", b"sam", &long])), Err("password too long"));
    assert_eq!(parse(Op::Password, &encode(&[b"pw", b"sam", b"short12"])), Err("new password too short"));
    for bad in [&b"newsecret\n"[..], b"new\rsecret", b"new\0secret"] {
        assert_eq!(parse(Op::SetPassword, &encode(&[b"pw", b"ua", bad])), Err("password holds a line break or NUL"));
    }
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"p\nw", b"ua"])), Err("password holds a line break or NUL"));
}

#[test]
fn account_names_are_never_options_or_paths() {
    for bad in [&b""[..], b"-r", b"--help", b"a/b", b"a b", b"a:b", b"\xffname", b"sam\n", &[b'a'; 33][..]] {
        assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw", bad])), Err("malformed account name"), "{bad:?}");
    }
    for good in [&b"a"[..], b"_svc", b"first.last", b"user-2", &[b'a'; 32][..]] {
        assert!(parse(Op::RemoveUser, &encode(&[b"pw", good])).is_ok(), "{good:?}");
    }
}

#[test]
fn full_names_and_flags_are_checked() {
    // The refusal, or no refusal when the request parses.
    let add = |name: &[u8], flag: &[u8]| parse(Op::AddUser, &encode(&[b"", b"x", name, b"password1", flag])).err();
    assert_eq!(add(b"", b"0"), None);
    assert_eq!(add(b"A:B", b"0"), Some("malformed full name"));
    assert_eq!(add(b"A\tB", b"0"), Some("malformed full name"));
    assert_eq!(add(b"\xff", b"0"), Some("full name is not UTF-8"));
    assert_eq!(add(&[b'n'; 257], b"0"), Some("malformed full name"));
    for flag in [&b""[..], b"2", b"yes", b"01", b"1 "] {
        assert_eq!(add(b"Name", flag), Some("malformed administrator flag"));
    }
}

fn time_change(op: Op, fields: &[&[u8]]) -> (Option<TimeChange>, Vec<u8>) {
    let input = encode(fields);
    let r = parse(op, &input).unwrap();
    assert!(r.network.is_none() && r.login.is_empty() && r.full_name.is_empty());
    let target = r.target();
    (r.time, target)
}

#[test]
fn time_operations_carry_checked_values() {
    let zone = |name: &str| (Some(TimeChange::Zone(name.into())), name.as_bytes().to_vec());
    assert_eq!(time_change(Op::Zone, &[b"pw", b"Europe/Paris"]), zone("Europe/Paris"));
    assert_eq!(time_change(Op::Zone, &[b"", b"UTC"]), zone("UTC"));
    let servers = vec!["time.example".to_string(), "192.0.2.123".to_string()];
    assert_eq!(
        time_change(Op::NetworkTime, &[b"pw", b"on", b"time.example 192.0.2.123"]),
        (Some(TimeChange::NetworkTime { on: true, servers }), b"on".to_vec())
    );
    assert_eq!(
        time_change(Op::NetworkTime, &[b"pw", b"on", b""]).0,
        Some(TimeChange::NetworkTime { on: true, servers: vec![] }),
        "no servers: the ones DHCP gives"
    );
    assert_eq!(
        time_change(Op::NetworkTime, &[b"pw", b"off", b""]),
        (Some(TimeChange::NetworkTime { on: false, servers: vec![] }), b"off".to_vec())
    );
    // A date and time is written back whole, and names one word in the log.
    assert_eq!(
        time_change(Op::Time, &[b"pw", b"2031-05-06 07:08"]),
        (Some(TimeChange::Time("2031-05-06 07:08:00".into())), b"2031-05-06T07:08:00".to_vec())
    );
    assert_eq!(time_change(Op::Hours, &[b"", b"24"]), (Some(TimeChange::Hours24(true)), b"24".to_vec()));
    assert_eq!(parse(Op::Hours, &encode(&[b"", b"13"])).err(), Some("times have 12 or 24 hours"));
    assert!(Op::Hours.needs_admin() && !Op::Hours.needs_password(), "one press, by an administrator");
    assert_eq!(time_change(Op::Appearance, &[b"", b"light"]), (Some(TimeChange::Light(true)), b"light".to_vec()));
    assert_eq!(parse(Op::Appearance, &encode(&[b"", b"grey"])).err(), Some("the desktop is light or dark"));
    assert!(Op::Appearance.needs_admin());
    assert!(OPS.iter().all(|&op| op.needs_password() || matches!(op, Op::Hours | Op::Appearance)));
    let light = timechange::with_appearance("# mine\nclock.visible=false", true);
    assert_eq!(light, "# mine\nclock.visible=false\nappearance=light\n");
    assert_eq!(timechange::with_appearance(&light, false), "# mine\nclock.visible=false\nappearance=dark\n");
}

#[test]
fn malformed_time_values_are_refused_whole() {
    let zone = "a time zone is a name under /usr/share/zoneinfo, such as Europe/Paris, or UTC";
    for bad in [&b""[..], b"/etc/shadow", b"../etc/shadow", b"Europe/../../etc/shadow", b"Europe//Paris", b".hidden", b"-r", b"Europe/Paris\n", b"Zone\xff"] {
        assert_eq!(parse(Op::Zone, &encode(&[b"pw", bad])).err(), Some(zone), "{bad:?}");
    }
    assert_eq!(parse(Op::NetworkTime, &encode(&[b"pw", b"ON", b""])).err(), Some("network time is on or off"));
    assert_eq!(parse(Op::NetworkTime, &encode(&[b"pw", b"off", b"time.example"])).err(), Some("turning network time off takes no servers"));
    assert_eq!(parse(Op::NetworkTime, &encode(&[b"pw", b"on", b"-time.example"])).err(), Some("a time server is a host name or an IPv4 address"));
    assert_eq!(parse(Op::NetworkTime, &encode(&[b"pw", b"on", b"time_server.example"])).err(), Some("a time server is a host name or an IPv4 address"));
    let time = "enter the date and time as YYYY-MM-DD HH:MM:SS, in the years 2000 to 2099";
    for bad in [&b""[..], b"@1900000000", b"2031-02-29 00:00", b"1999-12-31 23:59:59", b"2031-05-06 24:00", b"2031-5-6 07:08", b"2031-05-06;07:08", b"2031-05-06 07:08:09 -s"] {
        assert_eq!(parse(Op::Time, &encode(&[b"pw", bad])).err(), Some(time), "{bad:?}");
    }
    // A server list over its bound, beside a password at its own, reaches
    // the server rule: the request bound holds the largest network-time request.
    let servers = vec![b'a'; timeconf::MAX_SERVERS_TEXT + 1];
    assert_eq!(parse(Op::NetworkTime, &encode(&[&[b'p'; MAX_SECRET], b"on", &servers])).err(), Some("at most four time servers"));
}
