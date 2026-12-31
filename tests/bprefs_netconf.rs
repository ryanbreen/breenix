//! The network settings bprefs-helper writes and Preferences checks: each
//! value's rule, the rewrites of /etc/network/interfaces and /etc/resolv.conf
//! that keep the lines they are not about, and the pane's parsers of `ip -j`
//! output, /proc/net/pnp, and /proc/breenix/dhcp.
#[path = "../userspace/programs/src/bprefs_helper/netchange.rs"]
mod netchange;
#[path = "../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
// The test uses the parsers, not the live read.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/network.rs"]
mod network;

use netconf::Method;
use network::Configured;
use std::net::{IpAddr, Ipv4Addr};

fn v4(text: &str) -> Ipv4Addr {
    text.parse().unwrap()
}

fn fixed(address: &str, prefix: u8, gateway: Option<&str>) -> Method {
    Method::Static { address: v4(address), prefix, gateway: gateway.map(v4) }
}

#[test]
fn interface_names_are_device_names_other_than_loopback() {
    assert_eq!(netchange::interface_name(b"eth0"), Ok("eth0"));
    assert_eq!(netchange::interface_name(b"enp0s1.10"), Ok("enp0s1.10"));
    assert_eq!(netchange::interface_name(b"lo"), Err("the loopback interface cannot be changed"));
    for bad in [&b""[..], b"-eth0", b"eth0:1", b"eth 0", b"eth0\n", b"a234567890123456", b"\xffeth", b"../x"] {
        assert_eq!(netchange::interface_name(bad), Err("malformed interface name"), "{bad:?}");
    }
    assert_eq!(netchange::interface_name(b"a23456789012345"), Ok("a23456789012345"), "15 characters fit");
}

/// An address that was set later is `static` as well, and a renewal goes back to DHCP from it.
#[test]
fn only_an_interface_without_a_client_is_refused_dhcp() {
    let both = b"interface: eth0\nclient: no\nstate: static\npending_request: none\n\ninterface: eth1\nclient: yes\nstate: static\n";
    assert!(netchange::lacks_dhcp_client(both, "eth0"));
    assert!(!netchange::lacks_dhcp_client(both, "eth1"));
    assert!(!netchange::lacks_dhcp_client(b"interface: eth0\nstate: static\n", "eth0"), "an older kernel");
    assert!(!netchange::lacks_dhcp_client(b"", "eth0"));
}

/// ifup must not run when nobody knows whether it would do anything.
#[test]
fn a_failed_question_is_not_an_interface_that_is_down() {
    assert_eq!(netchange::on_record(Some(0), b""), Some(true));
    assert_eq!(netchange::on_record(Some(1), b""), Some(false));
    let unread = b"ifquery: failed to open statefile /run/network/ifstate.eth0: Input/output error\n";
    assert_eq!(netchange::on_record(Some(1), unread), None);
    assert_eq!(netchange::on_record(Some(101), b""), None);
    assert_eq!(netchange::on_record(None, b""), None, "ended by a signal");
}

#[test]
fn a_netmask_is_a_prefix_length_or_a_contiguous_dotted_mask() {
    assert_eq!(netconf::netmask(b"24"), Ok(24));
    assert_eq!(netconf::netmask(b"32"), Ok(32));
    assert_eq!(netconf::netmask(b"1"), Ok(1));
    assert_eq!(netconf::netmask(b"255.255.255.0"), Ok(24));
    assert_eq!(netconf::netmask(b"255.255.255.252"), Ok(30));
    assert_eq!(netconf::netmask(b"255.255.255.255"), Ok(32));
    for bad in [&b""[..], b"0", b"33", b"024", b"+8", b"2 4", b"0.0.0.0", b"255.0.255.0", b"255.255.255.1", b"255.255.255", b"\xff"] {
        assert!(netconf::netmask(bad).is_err(), "{bad:?}");
    }
    assert_eq!(netconf::mask_of(24), v4("255.255.255.0"));
    assert_eq!(netconf::mask_of(32), v4("255.255.255.255"));
    assert_eq!(netconf::mask_of(1), v4("128.0.0.0"));
}

#[test]
fn dhcp_takes_no_values_and_static_takes_a_host_address() {
    assert_eq!(netconf::method(b"dhcp", b"", b"", b""), Ok(Method::Dhcp));
    assert_eq!(netconf::method(b"dhcp", b"10.0.0.2", b"", b""), Err("DHCP takes no address, netmask, or gateway"));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"24", b"10.0.2.2"), Ok(fixed("10.0.2.20", 24, Some("10.0.2.2"))));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"255.255.255.0", b""), Ok(fixed("10.0.2.20", 24, None)));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"32", b""), Ok(fixed("10.0.2.20", 32, None)));
    assert_eq!(netconf::method(b"Static", b"10.0.2.20", b"24", b""), Err("the method must be dhcp or static"));
    assert_eq!(netconf::method(b"manual", b"", b"", b""), Err("the method must be dhcp or static"));
    for address in [&b""[..], b"0.0.0.0", b"127.0.0.2", b"224.0.0.1", b"255.255.255.255", b"240.0.0.1", b"10.0.2", b"10.0.2.20\n", b" 10.0.2.20", b"::1"] {
        assert_eq!(netconf::method(b"static", address, b"24", b""), Err("the address must be a unicast IPv4 address"), "{address:?}");
    }
    assert_eq!(netconf::method(b"static", b"10.0.2.0", b"24", b""), Err("the address is its network's network or broadcast address"));
    assert_eq!(netconf::method(b"static", b"10.0.2.255", b"24", b""), Err("the address is its network's network or broadcast address"));
    assert!(netconf::method(b"static", b"10.0.2.0", b"31", b"").is_ok(), "a /31 has no network or broadcast address");
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"24", b"10.0.3.2"), Err("the gateway must be on the address's network"));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"24", b"10.0.2.20"), Err("the gateway cannot be the interface's own address"));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"24", b"gateway"), Err("the gateway must be a unicast IPv4 address"));
    assert_eq!(netconf::method(b"static", b"10.0.2.20", b"24", b"255.255.255.255"), Err("the gateway must be a unicast IPv4 address"));
}

#[test]
fn host_names_are_dotted_labels() {
    assert_eq!(netconf::hostname(b"breenix"), Ok("breenix"));
    assert_eq!(netconf::hostname(b"box-1.example"), Ok("box-1.example"));
    let longest = "a".repeat(64);
    assert_eq!(netconf::hostname(longest.as_bytes()), Ok(longest.as_str()));
    for bad in [&b""[..], b"-box", b"box-", b"a..b", b".box", b"box.", b"box name", b"box_1", b"box\n", b"b\xc3\xa9", b"box;reboot"] {
        assert!(netconf::hostname(bad).is_err(), "{bad:?}");
    }
    assert!(netconf::hostname("a".repeat(65).as_bytes()).is_err());
}

#[test]
fn name_servers_are_up_to_three_distinct_unicast_addresses() {
    let ip = |t: &str| t.parse::<IpAddr>().unwrap();
    assert_eq!(netconf::nameservers(b""), Ok(vec![]));
    assert_eq!(netconf::nameservers(b"192.0.2.53, 2001:db8::1"), Ok(vec![ip("192.0.2.53"), ip("2001:db8::1")]));
    assert_eq!(netconf::nameservers(b" 1.1.1.1\t8.8.8.8,9.9.9.9 "), Ok(vec![ip("1.1.1.1"), ip("8.8.8.8"), ip("9.9.9.9")]));
    assert_eq!(netconf::nameservers(b"1.1.1.1 2.2.2.2 3.3.3.3 4.4.4.4"), Err("at most three name servers"));
    assert_eq!(netconf::nameservers(b"1.1.1.1 1.1.1.1"), Err("a name server is listed twice"));
    assert_eq!(netconf::nameservers(b"0.0.0.0"), Err("a name server must be a unicast address"));
    assert_eq!(netconf::nameservers(b"ff02::1"), Err("a name server must be a unicast address"));
    assert_eq!(netconf::nameservers(b"dns.example"), Err("a name server must be an IP address"));
    assert_eq!(netconf::nameservers(b"1.1.1.1\nnameserver 6.6.6.6"), Err("a name server must be an IP address"));
    assert_eq!(netconf::nameservers(b"\xff"), Err("a name server must be an IP address"));
    assert_eq!(netconf::nameservers(" ".repeat(netconf::MAX_SERVERS_FIELD + 1).as_bytes()), Err("too many name servers"));
}

#[test]
fn a_new_stanza_is_marked_auto_and_appended() {
    let out = netchange::set_interface(b"", "eth0", &Method::Dhcp);
    assert_eq!(out, b"auto eth0\niface eth0 inet dhcp\n");
    let file = b"# loopback\nauto lo\niface lo inet loopback\n";
    let out = netchange::set_interface(file, "eth0", &fixed("10.0.2.20", 24, Some("10.0.2.2")));
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "# loopback\nauto lo\niface lo inet loopback\n\nauto eth0\niface eth0 inet static\n    address 10.0.2.20\n    netmask 255.255.255.0\n    gateway 10.0.2.2\n"
    );
    // A file without a final line end gains one before the new stanza.
    let out = netchange::set_interface(b"auto lo", "eth0", &Method::Dhcp);
    assert_eq!(out, b"auto lo\n\nauto eth0\niface eth0 inet dhcp\n");
}

#[test]
fn a_stanza_is_replaced_where_it_stands_and_other_lines_keep_their_bytes() {
    let file = b"auto lo eth0\niface lo inet loopback\n\n# the wired link\niface eth0 inet static\n\taddress 192.168.1.5\n\tnetmask 24\n\tup echo hi \xff\n\niface eth0 inet6 auto\n    privext 2\niface eth1 inet dhcp\n";
    let out = netchange::set_interface(file, "eth0", &Method::Dhcp);
    assert_eq!(out, b"auto lo eth0\niface lo inet loopback\n\n# the wired link\niface eth0 inet dhcp\n\niface eth0 inet6 auto\n    privext 2\niface eth1 inet dhcp\n");
    // Writing the same change again gives the same bytes.
    assert_eq!(netchange::set_interface(&out, "eth0", &Method::Dhcp), out);
    // A later duplicate stanza goes, so the file names one method.
    let file = b"iface eth0 inet dhcp\nauto eth1\niface eth0 inet static\n    address 10.0.0.9\n    netmask 8\n";
    let out = netchange::set_interface(file, "eth0", &fixed("10.0.2.20", 24, None));
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "auto eth0\niface eth0 inet static\n    address 10.0.2.20\n    netmask 255.255.255.0\nauto eth1\n"
    );
    // An `allow-auto` mark counts; a name that merely starts the same does not.
    let out = netchange::set_interface(b"allow-auto eth0\niface eth0 inet dhcp\n", "eth0", &fixed("10.0.2.20", 24, None));
    assert!(out.starts_with(b"allow-auto eth0\niface eth0 inet static\n"));
    let out = netchange::set_interface(b"auto eth00\niface eth00 inet dhcp\n", "eth0", &Method::Dhcp);
    assert_eq!(out, b"auto eth00\niface eth00 inet dhcp\n\nauto eth0\niface eth0 inet dhcp\n");
}

#[test]
fn configured_reads_back_what_set_interface_wrote() {
    let file = netchange::set_interface(b"iface lo inet loopback\n", "eth0", &fixed("10.0.2.20", 24, Some("10.0.2.2")));
    let want = Configured {
        method: "static".into(),
        address: Some("10.0.2.20".into()),
        netmask: Some("255.255.255.0".into()),
        gateway: Some("10.0.2.2".into()),
        auto: true,
    };
    assert_eq!(network::configured(&file, "eth0"), Some(want));
    assert_eq!(network::configured(&file, "eth1"), None);
    let file = b"iface eth0 inet dhcp\n# comment\niface eth0 inet6 auto\n    address 2001:db8::2\n";
    assert_eq!(network::configured(file, "eth0"), Some(Configured { method: "dhcp".into(), ..Configured::default() }));
}

#[test]
fn name_servers_replace_only_the_nameserver_lines() {
    let ip = |t: &str| t.parse::<IpAddr>().unwrap();
    let file = b"# from the lease\nsearch example\nnameserver 10.0.2.3\noptions ndots:2\nnameserver 10.0.2.4\n";
    let out = netchange::set_nameservers(file, &[ip("192.0.2.53"), ip("2001:db8::1")]);
    assert_eq!(out, b"# from the lease\nsearch example\nnameserver 192.0.2.53\nnameserver 2001:db8::1\noptions ndots:2\n");
    assert_eq!(network::nameservers_in(&out), ["192.0.2.53", "2001:db8::1"]);
    assert_eq!(netchange::set_nameservers(b"search example", &[ip("192.0.2.53")]), b"search example\nnameserver 192.0.2.53\n");
    assert_eq!(netchange::set_nameservers(file, &[]), b"# from the lease\nsearch example\noptions ndots:2\n");
    assert!(network::nameservers_in(b"# nameserver 1.1.1.1\n").is_empty());
}

#[test]
fn devices_are_the_names_proc_net_dev_lists() {
    let dev = b"Inter-|   Receive |  Transmit\n face |bytes packets|bytes packets\n    lo: 0 0 0 0\n  eth0: 10 1 20 2\n";
    assert_eq!(netchange::devices(dev), [&b"lo"[..], b"eth0"]);
    // A name that is not UTF-8 keeps its bytes.
    assert_eq!(netchange::devices(b"h\nh\n e\xfft: 0\n"), [&b"e\xfft"[..]]);
    assert_eq!(netchange::hostname_file("box"), b"box\n");
}

#[test]
fn each_change_names_its_target_for_the_log() {
    use netchange::Change;
    assert_eq!(Change::Interface { iface: "eth0".into(), method: Method::Dhcp }.target(), "eth0");
    assert_eq!(Change::Nameservers(vec![]).target(), netconf::RESOLV_CONF);
    assert_eq!(Change::Hostname("box".into()).target(), "box");
    assert_eq!([netconf::INTERFACES, netconf::RESOLV_CONF, netchange::HOSTNAME], ["/etc/network/interfaces", "/etc/resolv.conf", "/etc/hostname"]);
}

#[test]
fn the_pane_reads_ip_json_and_the_kernels_files() {
    let addr = br#"[{"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP"],"addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
        {"ifindex":2,"ifname":"eth0","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"addr_info":[{"family":"inet","local":"10.0.2.15","prefixlen":24,"label":"eth0"}]},
        {"ifindex":3,"ifname":"eth1","flags":["BROADCAST"],"addr_info":[]}]"#;
    let ifaces = network::parse_addresses(addr).unwrap();
    assert_eq!(ifaces.len(), 2);
    assert_eq!((ifaces[0].name.as_str(), ifaces[0].up, ifaces[0].addresses.clone()), ("eth0", true, vec!["10.0.2.15/24".to_string()]));
    assert_eq!((ifaces[1].name.as_str(), ifaces[1].up, ifaces[1].addresses.len()), ("eth1", false, 0));
    assert!(network::parse_addresses(b"{}").is_err());
    assert!(network::parse_addresses(b"not json").is_err());

    let route = br#"[{"dst":"10.0.2.0/24","dev":"eth0"},{"dst":"default","gateway":"10.0.2.2","dev":"eth0"}]"#;
    assert_eq!(network::parse_default_route(route).unwrap(), Some(("10.0.2.2".into(), "eth0".into())));
    assert_eq!(network::parse_default_route(b"[]").unwrap(), None);

    let pnp = network::parse_pnp("#PROTO: DHCP\nnameserver 10.0.2.3\nbootserver 10.0.2.2\n").unwrap();
    assert!(pnp.dhcp);
    assert_eq!(pnp.nameservers, ["10.0.2.3"]);
    assert!(!network::parse_pnp("#MANUAL\n").unwrap().dhcp);
    assert!(network::parse_pnp("").is_err());

    let two = "interface: eth0\nstate: BOUND\naddress: 10.0.2.15\npending_request: none\nlast_result: acquired\n\n\
               interface: eth1\nstate: INIT\npending_request: none\nlast_result: none\n";
    assert_eq!(network::parse_client(two, Some("eth1")).address, None);
    assert_eq!(network::parse_client(two, None), network::parse_client(two, Some("eth0")));
    let client = network::parse_client(two, Some("tun0"));
    assert_eq!((client.state.as_str(), client.address.as_deref(), client.last_result.as_str()), ("BOUND", Some("10.0.2.15"), "acquired"));
    assert!(!client.working());
    assert!(network::parse_client("state: REQUESTING\npending_request: none\n", None).working());
    assert!(network::parse_client("state: static\npending_request: renew\n", Some("eth0")).working());

    let joined = network::assemble(ifaces, b"auto eth0\niface eth0 inet dhcp\n");
    assert_eq!(joined[0].configured.as_ref().map(|c| (c.method.as_str(), c.auto)), Some(("dhcp", true)));
    assert_eq!(joined[1].configured, None);
}
