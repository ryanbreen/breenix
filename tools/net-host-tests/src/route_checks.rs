//! What rtnetlink(7) gives an IPv4 route, an address, and a rule beyond their places, and
//! how each is obeyed: sources, MTUs, tables, rules, scopes, lifetimes, and the networks
//! of `lo`. The ways expected here are those that a Linux guest told for the same commands.
use super::interface::{
    name, AddressRequest, Link, NetConfig, Present, RouteRequest, Rule, Table, Toward, Way, WhichRule, Wish, MAIN,
    NEVER, RTF_GATEWAY, RTF_REJECT, SCOPE_GLOBAL, SCOPE_HOST, SCOPE_LINK,
};
use crate::syscall::errno::*;

const ETH0: Link = Link::Ethernet(0);
const ETH1: Link = Link::Ethernet(1);
const SLASH16: [u8; 4] = [255, 255, 0, 0];
const SLASH24: [u8; 4] = [255, 255, 255, 0];
const ANY: [u8; 4] = [0; 4];
const OWN: [u8; 4] = [10, 0, 2, 15];
const GATEWAY: [u8; 4] = [10, 0, 2, 2];
const FAR: [u8; 4] = [8, 8, 8, 8];

/// `eth0` with its network and a default route, and `eth1` with a network of its own.
fn table() -> Table {
    let mut table = Table::new();
    table.set_ports(2);
    [ETH0, ETH1].map(|link| table.set_linked(link, true));
    table.set_static(ETH0, OWN, SLASH24, GATEWAY).unwrap();
    table.add_address(&AddressRequest::new(ETH1, [10, 1, 0, 1], Some(SLASH24))).unwrap();
    table
}

fn by(link: Link, dst: [u8; 4], mask: [u8; 4]) -> RouteRequest {
    RouteRequest { dst, mask, link: Some(link), ..RouteRequest::default() }
}

fn via(gateway: [u8; 4], dst: [u8; 4], mask: [u8; 4]) -> RouteRequest {
    RouteRequest { dst, mask, gateway, flags: RTF_GATEWAY, ..RouteRequest::default() }
}

fn way(config: &NetConfig, src: [u8; 4], dst: [u8; 4], wish: Wish) -> Option<(Link, [u8; 4], [u8; 4])> {
    config.way(src, dst, wish).map(|way| parts(&way, dst))
}

fn parts(way: &Way, dst: [u8; 4]) -> (Link, [u8; 4], [u8; 4]) {
    match way.toward {
        Toward::Next(next) => (way.link, next, way.source),
        _ => (way.link, dst, way.source),
    }
}

/// The way of a new flow.
fn flow(table: &Table, dst: [u8; 4]) -> Option<(Link, [u8; 4], [u8; 4])> {
    way(&table.config(|| 0), ANY, dst, Wish::default())
}

fn whole(table: &Table, dst: [u8; 4]) -> Way {
    table.config(|| 0).way(ANY, dst, None).unwrap()
}

#[test]
fn a_route_says_the_source_and_the_longest_packet() {
    let table = &mut table();
    let second = [10, 0, 2, 16];
    table.add_address(&AddressRequest::new(ETH0, second, Some(SLASH24))).unwrap();
    let there = [10, 60, 0, 9];
    let route = RouteRequest { source: second, mtu: Some(1300), ..via(GATEWAY, [10, 60, 0, 0], SLASH16) };
    table.add_route(&route).unwrap();
    assert_eq!(flow(table, there), Some((ETH0, GATEWAY, second)));
    let config = table.config(|| 0);
    assert_eq!((config.mtu_of(&whole(table, there)), config.mtu_of(&whole(table, FAR))), (1300, 1500));
    // A sender's own address stays, and one that is not here is refused.
    assert_eq!(way(&config, OWN, there, Wish::default()), Some((ETH0, GATEWAY, OWN)));
    assert_eq!(table.add_route(&RouteRequest { source: [1, 2, 3, 4], ..by(ETH0, [10, 61, 0, 0], SLASH16) }), Err(EADDRNOTAVAIL));
    // The interface takes no longer one for a route that says so.
    table.add_route(&RouteRequest { mtu: Some(9000), ..by(ETH0, [10, 62, 0, 0], SLASH16) }).unwrap();
    assert_eq!(config.mtu_of(&whole(table, [10, 62, 0, 1])), 1500);
    // Beside one that differs in the source alone, it is another route, and to take one
    // away can say which.
    let other = RouteRequest { source: OWN, ..route };
    assert_eq!(table.set_route(&other, Present::Refused), Err(EEXIST));
    table.set_route(&other, Present::Joined).unwrap();
    assert_eq!(table.set_route(&other, Present::Joined), Err(EEXIST));
    assert_eq!(table.delete_route(&RouteRequest { mtu: Some(1200), ..route }), Err(ESRCH));
    table.delete_route(&RouteRequest { source: OWN, mtu: None, ..route }).unwrap();
    assert_eq!(flow(table, there), Some((ETH0, GATEWAY, second)));
    // With its source a route goes too.
    table.delete_address(&AddressRequest::new(ETH0, second, Some(SLASH24))).unwrap();
    assert_eq!((flow(table, there), flow(table, [10, 62, 0, 1]).is_some()), (Some((ETH0, GATEWAY, OWN)), true));
}

#[test]
fn rules_say_which_table_is_asked() {
    let table = &mut table();
    let other = [10, 1, 0, 9];
    let (near, there) = ([10, 0, 2, 7], [10, 90, 0, 1]);
    let rule = |table: u32| Rule { table: Some(table), ..Rule::ALL };
    table.add_route(&RouteRequest { table: 100, ..via(other, ANY, ANY) }).unwrap();
    let by_other = Some((ETH1, other, [10, 1, 0, 1]));
    let by_main = Some((ETH0, GATEWAY, OWN));
    // A table that no rule names is asked by nobody, and has no part in the main one.
    assert_eq!((flow(table, there), table.main_routes().len(), table.routes().len()), (by_main, 3, 4));

    // Without a priority it goes ahead of the others but the first, which is this host's
    // own addresses.
    table.add_rule(&Rule { to: ([10, 90, 0, 0], 16), ..rule(100) }, None, true).unwrap();
    assert_eq!(table.rule_list().as_slice()[0].priority, 32765);
    assert_eq!((flow(table, there), flow(table, FAR), flow(table, near)), (by_other, by_main, Some((ETH0, near, OWN))));
    assert_eq!((whole(table, there).table, whole(table, FAR).table), (100, MAIN));
    assert_eq!(table.add_rule(&Rule { to: ([10, 90, 0, 0], 16), ..rule(100) }, Some(32765), true), Err(EEXIST));

    // By the address, the mark, the interface of a sender, and the one that a packet came
    // by.
    let (marked, bound) = (Wish { mark: 0x15, ..Wish::default() }, Wish { by: Some(ETH1), ..Wish::default() });
    let came = |config: &NetConfig| config.way_on((ETH1, FAR), FAR).map(|way| parts(&way, FAR));
    let all = WhichRule::default();
    for (rule, src, wish) in [
        (Rule { from: ([10, 1, 0, 0], 24), ..rule(100) }, [10, 1, 0, 1], Some(Wish::default())),
        (Rule { mark: 0x10, mask: 0xf0, ..rule(100) }, ANY, Some(marked)),
        (Rule { leaves: Some(name("eth1")), ..rule(100) }, ANY, Some(bound)),
        (Rule { came: Some(name("eth1")), ..rule(100) }, ANY, None),
    ] {
        // Without a wish it is another host's packet.
        let taken = |config: &NetConfig| wish.map_or_else(|| came(config), |wish| way(config, src, FAR, wish)).map(|way| way.0);
        table.add_rule(&rule, Some(5), true).unwrap();
        let config = table.config(|| 0);
        assert_eq!(taken(&config), Some(ETH1), "{rule:?}");
        assert_eq!(way(&config, ANY, FAR, Wish::default()), by_main, "{rule:?}");
        table.delete_rule(&WhichRule { priority: Some(5), ..all }).unwrap();
        // The same but for what it names.
        table.add_rule(&Rule { not: true, ..rule }, Some(5), true).unwrap();
        let config = table.config(|| 0);
        assert_eq!(way(&config, ANY, FAR, Wish::default()), by_other, "{rule:?}");
        // The main table leads there by the first port alone.
        let expected = if wish.is_some_and(|wish| wish.by.is_some()) { None } else { Some(ETH0) };
        assert_eq!(taken(&config), expected, "{rule:?}");
        table.delete_rule(&WhichRule { priority: Some(5), ..all }).unwrap();
    }
    // One of an interface that is not there takes nothing, and what this host sends came
    // by `lo`.
    table.add_rule(&Rule { came: Some(name("gone0")), ..rule(100) }, Some(5), true).unwrap();
    assert_eq!(flow(table, FAR), by_main);
    table.add_rule(&Rule { came: Some(name("lo")), ..rule(100) }, Some(6), true).unwrap();
    assert_eq!(flow(table, FAR), by_other);
    assert_eq!(came(&table.config(|| 0)), by_main);
    table.delete_rule(&WhichRule { priority: Some(6), ..all }).unwrap();

    // The main table without its default route, and then another one: what a tunnel for
    // all packets sets.
    table.add_rule(&Rule { suppress: Some(0), ..Rule::ALL }, Some(7), true).unwrap();
    table.add_rule(&rule(100), Some(8), true).unwrap();
    assert_eq!((flow(table, FAR), flow(table, near)), (by_other, Some((ETH0, near, OWN))));

    // A refusal ends the search, and no rule goes ahead of this host's own addresses.
    table.add_rule(&Rule { table: None, ..Rule::ALL }, Some(0), true).unwrap();
    assert_eq!((flow(table, FAR), flow(table, OWN)), (None, Some((Link::Loopback, OWN, OWN))));
    let own = WhichRule { priority: Some(0), table: Some(Some(super::interface::LOCAL)), ..all };
    assert_eq!(table.delete_rule(&own), Err(EOPNOTSUPP));
    table.delete_rule(&WhichRule { table: Some(None), ..all }).unwrap();
    assert_eq!(table.delete_rule(&WhichRule { table: Some(None), ..all }), Err(ENOENT));

    // Without any rule there is no way but to this host itself.
    while table.delete_rule(&WhichRule { not: false, ..WhichRule { table: Some(Some(100)), ..all } }).is_ok() {}
    while table.delete_rule(&WhichRule { table: Some(Some(MAIN)), ..all }).is_ok() {}
    assert_eq!((flow(table, FAR), flow(table, OWN).is_some()), (None, true));
    table.add_rule(&Rule::ALL, Some(32766), true).unwrap();
    assert_eq!(flow(table, FAR), by_main);
}

/// As many rules as there is room for, and tables that come and go.
#[test]
fn a_full_list_refuses_and_an_empty_table_stays() {
    let table = &mut table();
    let taken = (1..100).take_while(|&at| table.add_rule(&Rule::ALL, Some(at), true).is_ok()).count();
    assert_eq!((taken, table.add_rule(&Rule::ALL, Some(0), true)), (10, Err(ENOBUFS)));
    assert_eq!(flow(table, FAR), Some((ETH0, GATEWAY, OWN)));
    assert!(!table.has_table(100));
    for at in 100..200 {
        let route = RouteRequest { table: at, ..by(ETH0, [10, 77, 0, 0], SLASH16) };
        table.add_route(&route).unwrap();
        table.delete_route(&route).unwrap();
        assert!(table.has_table(at));
    }
}

#[test]
fn a_scope_keeps_an_address_from_being_a_source_further_away() {
    let table = &mut table();
    let add = |table: &mut Table, last: u8, scope: Option<u8>| {
        table.add_address(&AddressRequest { scope, ..AddressRequest::new(ETH1, [10, 1, last, 1], Some(SLASH24)) })
    };
    table.delete_address(&AddressRequest::new(ETH1, [10, 1, 0, 1], None)).unwrap();
    add(table, 1, Some(SCOPE_HOST)).unwrap();
    add(table, 2, Some(SCOPE_LINK)).unwrap();
    let route = |to: u8, gateway: u8| via([10, 1, gateway, 9], [10, to, 0, 0], SLASH16);
    table.add_route(&route(91, 1)).unwrap();
    table.add_route(&by(ETH1, [10, 92, 0, 0], SLASH16)).unwrap();
    let source = |table: &Table, dst| flow(table, dst).unwrap().2;
    // In its own network each is one; to the hosts of the link the second; and by a router
    // another interface's.
    assert_eq!((source(table, [10, 1, 1, 7]), source(table, [10, 1, 2, 7])), ([10, 1, 1, 1], [10, 1, 2, 1]));
    assert_eq!((source(table, [10, 92, 0, 1]), source(table, [10, 91, 0, 1])), ([10, 1, 2, 1], OWN));
    add(table, 3, None).unwrap();
    assert_eq!(table.addresses().last().unwrap().scope, SCOPE_GLOBAL);
    assert_eq!(source(table, [10, 91, 0, 1]), [10, 1, 3, 1]);
    // Two of one network have one scope.
    let beside = AddressRequest::new(ETH1, [10, 1, 1, 2], Some(SLASH24));
    assert_eq!(table.add_address(&beside), Err(EDOM));
    table.add_address(&AddressRequest { scope: Some(SCOPE_HOST), ..beside }).unwrap();
}

#[test]
fn an_address_is_old_and_then_gone() {
    let table = &mut table();
    let (first, second) = ([10, 5, 0, 1], [10, 5, 0, 2]);
    let ends = |ip, preferred_until, valid_until| AddressRequest {
        preferred_until,
        valid_until,
        ..AddressRequest::new(ETH1, ip, Some(SLASH24))
    };
    table.add_address(&ends(first, 100, 200)).unwrap();
    table.add_address(&ends(second, NEVER, NEVER)).unwrap();
    table.add_route(&RouteRequest { source: first, ..by(ETH1, [10, 93, 0, 0], SLASH16) }).unwrap();
    let source = |table: &Table, now| table.config(|| now).way(ANY, [10, 5, 0, 9], None).unwrap().source;
    assert_eq!((table.end_addresses(50), source(table, 50)), (100, first));
    // Also where nobody took the time away yet.
    assert_eq!(table.config(|| 200).is_local(first), false);
    // An old one is this host's, and no new flow's.
    assert_eq!((table.end_addresses(100), source(table, 100)), (200, second));
    assert!(table.config(|| 100).is_local(first));
    assert_eq!((table.end_addresses(200), table.addresses().iter().any(|address| address.ip == first)), (NEVER, false));
    assert!(!table.routes().iter().any(|route| route.source == first));
    // Its network stays while the other one has it, and times can be given and taken.
    assert_eq!(flow(table, [10, 5, 0, 9]), Some((ETH1, [10, 5, 0, 9], second)));
    table.replace_address(&ends(second, 300, 400)).unwrap();
    assert_eq!(table.end_addresses(300), 400);
    table.replace_address(&ends(second, NEVER, NEVER)).unwrap();
    assert_eq!((table.end_addresses(500), source(table, 500)), (NEVER, second));
    // The only one is still a source when it is old.
    table.replace_address(&ends(second, 0, 900)).unwrap();
    assert_eq!(source(table, 600), second);
}

#[test]
fn a_network_of_lo_is_this_host_whole() {
    let table = &mut table();
    let lo = |ip, mask| AddressRequest::new(Link::Loopback, ip, Some(mask));
    table.add_address(&lo([10, 98, 0, 1], SLASH24)).unwrap();
    table.add_address(&lo([10, 99, 0, 1], [255; 4])).unwrap();
    let config = table.config(|| 0);
    assert_eq!(flow(table, [10, 98, 0, 7]), Some((Link::Loopback, [10, 98, 0, 7], [10, 98, 0, 1])));
    assert!(config.is_local([10, 98, 0, 7]) && config.is_local([10, 99, 0, 1]) && !config.is_local([10, 99, 0, 2]));
    // Neighbors on each port find it, and a packet may be from it.
    assert!(config.answers_for(ETH0, [10, 98, 0, 7]) && config.answers_for(ETH1, [10, 99, 0, 1]));
    assert_eq!(way(&config, [10, 99, 0, 1], FAR, Wish::default()), Some((ETH0, GATEWAY, [10, 99, 0, 1])));
    // A port without an address sends from it.
    table.delete_address(&AddressRequest::new(ETH0, OWN, None)).unwrap();
    table.delete_address(&AddressRequest::new(ETH1, [10, 1, 0, 1], None)).unwrap();
    table.add_route(&by(ETH1, [10, 1, 0, 0], SLASH24)).unwrap();
    assert_eq!(flow(table, [10, 1, 0, 9]), Some((ETH1, [10, 1, 0, 9], [10, 98, 0, 1])));
    table.delete_address(&lo([10, 98, 0, 1], SLASH24)).unwrap();
    assert!(!table.config(|| 0).is_local([10, 98, 0, 7]));
}

#[test]
fn a_refused_destination_is_refused_in_its_table() {
    let table = &mut table();
    let refused = RouteRequest { flags: RTF_REJECT, link: None, table: 100, ..by(ETH0, [10, 94, 0, 0], SLASH16) };
    table.add_route(&refused).unwrap();
    assert!(flow(table, [10, 94, 0, 1]).is_some());
    table.add_rule(&Rule { table: Some(100), ..Rule::ALL }, None, true).unwrap();
    assert_eq!((flow(table, [10, 94, 0, 1]), flow(table, FAR).is_some()), (None, true));
}
