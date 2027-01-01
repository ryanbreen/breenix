//! Global IPv6 addresses through the kernel's own files: router discovery (RFC
//! 4861, RFC 4191, RFC 7559), the addresses made from prefixes (RFC 4862, RFC
//! 7217), the choice of one to send from (RFC 6724), and DNS servers (RFC 8106).
use super::inet6_checks::*;
use super::tests::serial;
use super::udp6_checks::{at, bound, send_with};
use crate::net::interface::{Link, Names, Wish};
use crate::net::ipv6::{self, Addr, Marks};
use crate::errno::{EADDRNOTAVAIL, EEXIST, EHOSTUNREACH, EINVAL, ENOENT, EOPNOTSUPP, ESRCH};
use crate::net::ndisc::{self, Status, Temporary};
use crate::net::own6::{Addresses, Lifetimes, Maker, Manual, Mode, Origin, Own, FOREVER};
use crate::net::router6::{Hop, Route, Which};
use crate::net::{inet6, FRAMES, NOW_MS, OFFLINE};
use std::sync::atomic::Ordering;

pub(super) const ROUTER: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const SECOND: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
const ROUTER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x11];
const SECOND_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x22];
const PREFIX: Addr = [0x20, 1, 0x0d, 0xb8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const FAR: Addr = [0x20, 1, 0x0d, 0xb8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];
const ON_LINK: u8 = 0x80;
const AUTONOMOUS: u8 = 0x40;
const HOUR: u32 = 3600;
pub(super) const NEAR: Wish = Wish { by: None, near: true, foreign: false, mark: 0, came: None };

/// `prefix` with `last` as its last byte.
fn host(prefix: Addr, last: u8) -> Addr {
    let mut addr = prefix;
    addr[15] = last;
    addr
}

fn prefix(addr: Addr, len: u8, flags: u8, valid: u32, preferred: u32) -> Vec<u8> {
    let mut option = vec![3, 4, len, flags];
    option.extend_from_slice(&valid.to_be_bytes());
    option.extend_from_slice(&preferred.to_be_bytes());
    option.extend_from_slice(&[0; 4]);
    option.extend_from_slice(&addr);
    option
}

pub(super) fn dns(lifetime: u32, servers: &[Addr]) -> Vec<u8> {
    let mut option = vec![25, 1 + 2 * servers.len() as u8, 0, 0];
    option.extend_from_slice(&lifetime.to_be_bytes());
    servers.iter().for_each(|server| option.extend_from_slice(server));
    option
}

/// A search list option (type 31) of `domains`, as DNS writes them.
pub(super) fn search(lifetime: u32, domains: &[u8]) -> Vec<u8> {
    let units = 1 + domains.len().div_ceil(8);
    let mut option = vec![31, units as u8, 0, 0];
    option.extend_from_slice(&lifetime.to_be_bytes());
    option.extend_from_slice(domains);
    option.resize(8 * units, 0);
    option
}

/// An advertisement that names a hop limit, flags, and the router's lifetime in
/// seconds.
pub(super) fn advert(hops: u8, flags: u8, lifetime: u16, options: &[&[u8]]) -> Vec<u8> {
    let mut message = vec![134, 0, 0, 0, hops, flags];
    message.extend_from_slice(&lifetime.to_be_bytes());
    message.extend_from_slice(&[0; 8]);
    options.iter().for_each(|option| message.extend_from_slice(option));
    message
}

pub(super) fn hear(router: Addr, message: Vec<u8>) {
    arrive_icmp(router, ipv6::ALL_NODES, 255, message);
}

/// The router with one prefix, on the link and for addresses.
fn usual() {
    let own = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, 24 * HOUR, 4 * HOUR);
    hear(ROUTER, advert(0, 0, 1800, &[&link_option(1, ROUTER_MAC), &own]));
}

/// The addresses made from prefixes.
fn made() -> Vec<Own> {
    inet6::own(Link::Ethernet(0)).into_iter().flatten().skip(1).collect()
}

/// Send a UDP segment from the address chosen for `dst`, and say from which,
/// and where the frame went.
fn sent_to(dst: Addr) -> Option<(Addr, [u8; 6])> {
    let src = inet6::source_to(&dst, None)?;
    frames();
    let sender = inet6::Sender::Socket { loop_back: false, fit: inet6::Fit::CUT };
    inet6::output(&src, &dst, ipv6::UDP, Marks::from(64), &[0; 8], sender).ok()?;
    let sent = frames();
    assert_eq!(sent.len(), 1);
    Some((src, sent[0].0))
}

/// /proc/net/ipv6_route, as net-tools and Wonderland's ip read it.
#[test]
fn the_routes_are_listed() {
    let _serial = serial();
    inet6::set_key([7; 16]);
    fresh();
    usual();
    after(1000);
    after(1000);
    let own: String = made()[0].addr.iter().map(|byte| format!("{byte:02x}")).collect();
    let (any, link_local) = ("0".repeat(32), "505400fffe123456");
    let row = |dst: &str, len: u8, via: &str, metric: u32, flags: u32, device: &str| {
        format!("{dst:0<32} {len:02x} {any} 00 {via} {metric:08x} 00000001 00000000 {flags:08x} {device:>8}\n")
    };
    let router = "fe80000000000000".to_owned() + "0000000000000001";
    assert_eq!(inet6::ipv6_route(&Names::DEFAULT, true).unwrap(), [
        row(&format!("{:0>32}", 1), 128, &any, 0, 0x8020_0001, "lo"),
        row("20010db80001", 64, &any, 256, 0x0044_0001, "eth0"),
        row("fe80", 64, &any, 256, 1, "eth0"),
        row("", 0, &router, 1024, 0x0045_0003, "eth0"),
        row(&format!("fe80000000000000{link_local}"), 128, &any, 0, 0x8020_0001, "eth0"),
        row(&own, 128, &any, 0, 0x8020_0001, "eth0"),
        row("ff", 8, &any, 256, 1, "eth0"),
    ].concat());
}

/// RFC 8981, behind the setting `use_tempaddr`: an address made at random
/// beside the lasting one, for a day, with the next made before it is over.
#[test]
fn temporary_addresses_follow_one_another() {
    let _serial = serial();
    let set = |temporary| inet6::set_temporary(temporary);
    let temporary = || made().into_iter().filter(|own| matches!(own.origin, Origin::Temporary { .. })).collect::<Vec<_>>();
    let now = || NOW_MS.load(Ordering::Relaxed);
    let days = |days: u32| {
        let own = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, days * 24 * HOUR, days * 24 * HOUR);
        hear(ROUTER, advert(0, 0, 9000, &[&own]));
    };
    fresh();
    days(30);
    (0..3).for_each(|_| after(1000));
    assert!(temporary().is_empty(), "off until it is asked for");
    let lasting = made()[0].addr;
    set(Temporary::Made);
    (0..3).for_each(|_| after(1000));
    let first = temporary()[0];
    assert_eq!((temporary().len(), &first.addr[..8], first.status), (1, &PREFIX[..8], Status::Valid));
    assert!(first.addr[8..] != lasting[8..] && first.valid_until <= now() + 48 * 3_600_000);
    assert_eq!(inet6::source_to(&FAR, None), Some(lasting));
    set(Temporary::Preferred);
    assert_eq!(inet6::source_to(&FAR, None), Some(first.addr));
    // The router cannot make it last, and the next one comes before its end.
    days(30);
    assert_eq!(temporary()[0].preferred_until, first.preferred_until);
    assert_eq!(temporary()[0].valid_until, first.valid_until);
    after(first.preferred_until - now() - 5_000);
    (0..3).for_each(|_| after(1000));
    let both = temporary();
    assert_eq!((both.len(), both[0].addr, both[1].status), (2, first.addr, Status::Valid));
    after(3000);
    assert!(both[0].deprecated(now()) && inet6::source_to(&FAR, None) == Some(both[1].addr));
    // Turned off, they stay for their time, and none follows.
    set(Temporary::Off);
    after(first.valid_until - now());
    assert!(temporary().iter().all(|own| own.addr == both[1].addr));
    after(both[1].valid_until.saturating_sub(now()));
    assert!(temporary().is_empty() && made()[0].addr == lasting);
}

/// RFC 8981 section 3.4: a temporary address ends with its prefix, by the rule
/// that the lasting one has.
#[test]
fn a_temporary_address_ends_when_its_prefix_does() {
    let _serial = serial();
    let now = || NOW_MS.load(Ordering::Relaxed);
    let say = |valid: u32| {
        hear(ROUTER, advert(0, 0, 9000, &[&prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, valid, valid.min(HOUR))]));
        let left: Vec<_> = made().iter().map(|own| own.valid_until - now()).collect();
        assert_eq!(made().len(), 2);
        [left[0], left[1]]
    };
    fresh();
    usual();
    inet6::set_temporary(Temporary::Made);
    (0..4).for_each(|_| after(1000));
    let hours = |hours: u64| hours * 3_600_000;
    assert_eq!(say(3 * HOUR), [hours(3); 2]);
    assert_eq!(say(40 * HOUR), [hours(40); 2], "and grows with it");
    assert_eq!(say(60), [hours(2); 2], "not under two hours at once");
    let [lasting, brief] = say(300 * HOUR);
    assert!(lasting == hours(300) && brief < hours(48));
    inet6::set_temporary(Temporary::Off);
}

/// networking/ip-sysctl's accept_ra and autoconf, which ifup(8) sets.
#[test]
fn a_host_can_pass_over_routers() {
    let _serial = serial();
    fresh();
    inet6::set_trust(|trust| trust.accept_ra = 0);
    usual();
    assert!(made().is_empty() && !inet6::reaches(None, &FAR, None));
    let asked = || {
        let frames = core::mem::take(&mut *FRAMES.lock().unwrap());
        frames.iter().any(|(_, packet)| packet[6] == ipv6::ICMPV6 && packet[40] == 133)
    };
    asked();
    (0..5).for_each(|_| after(5_000));
    assert!(!asked(), "nor does it ask for one");
    inet6::set_trust(|trust| (trust.accept_ra, trust.autoconf) = (1, false));
    after(1_000);
    assert!(asked());
    usual();
    assert!(made().is_empty() && inet6::reaches(None, &host(PREFIX, 9), NEAR), "a router, and no address");
    inet6::set_trust(|trust| trust.autoconf = true);
    usual();
    assert_eq!(made().len(), 1);
}

const ADD: Mode = Mode { create: true, exclusive: true, replace: false };
const REPLACE: Mode = Mode { create: true, exclusive: false, replace: true };
const CHANGE: Mode = Mode { create: false, exclusive: false, replace: true };

fn manual(addr: Addr, prefix: u8) -> Manual {
    let lifetimes = Lifetimes { preferred: FOREVER, valid: FOREVER };
    Manual { addr, prefix, peer: None, connects: true, checked: true, lifetimes }
}

fn way(dst: Addr, len: u8, to: Hop, metric: u32) -> Route {
    Route { dst, len, to, metric, protocol: 3, until: FOREVER, on_link: false, source: None, mtu: 0 }
}

/// An address set by hand is checked, makes neighbors of its prefix, outlives
/// the link's routers, and goes when the interface is taken down.
#[test]
fn addresses_are_set_and_removed_by_hand() {
    let _serial = serial();
    fresh();
    let addr = host(PREFIX, 0x99);
    let near = host(PREFIX, 9);
    inet6::set_address(Link::Ethernet(0), &manual(addr, 64), ADD).unwrap();
    assert!(!inet6::is_own(&addr), "until it is checked");
    (0..2).for_each(|_| after(1000));
    assert!(inet6::is_own(&addr) && inet6::reaches(None, &near, NEAR) && !inet6::reaches(None, &FAR, None));
    assert_eq!(inet6::set_address(Link::Ethernet(0), &manual(addr, 64), ADD), Err(EEXIST));
    assert_eq!(inet6::set_address(Link::Ethernet(0), &manual(host(PREFIX, 1), 64), CHANGE), Err(ENOENT));
    for (bad, len, errno) in [(ipv6::ALL_NODES, 64, EADDRNOTAVAIL), (ipv6::LOOPBACK, 128, EADDRNOTAVAIL), (near, 129, EADDRNOTAVAIL)] {
        assert_eq!(inet6::set_address(Link::Ethernet(0), &manual(bad, len), ADD), Err(errno));
    }
    let brief = Manual { lifetimes: Lifetimes { preferred: 0, valid: 60_000 }, connects: false, ..manual(addr, 64) };
    inet6::set_address(Link::Ethernet(0), &brief, REPLACE).unwrap();
    assert!(!inet6::reaches(None, &near, None), "noprefixroute");
    after(60_000);
    assert!(made().is_empty());
    // Of another node's: it is not used.
    inet6::set_address(Link::Ethernet(0), &manual(addr, 64), ADD).unwrap();
    arrive_icmp(PEER, ipv6::ALL_NODES, 255, neighbor(136, 0x20, addr, &link_option(2, PEER_MAC)));
    assert_eq!(made()[0].status, Status::Duplicate);
    assert_eq!(inet6::remove_address(Link::Ethernet(0), &addr, 63), Err(EADDRNOTAVAIL));
    inet6::remove_address(Link::Ethernet(0), &addr, 64).unwrap();
    assert_eq!(inet6::remove_address(Link::Ethernet(0), &addr, 64), Err(EADDRNOTAVAIL));
    assert_eq!(inet6::remove_address(Link::Ethernet(0), &OWN, 64), Err(EOPNOTSUPP));
    // It outlives the link, and a router's prefix does not take its place.
    let quiet = Manual { checked: false, ..manual(addr, 64) };
    inet6::set_address(Link::Ethernet(0), &quiet, ADD).unwrap();
    assert!(inet6::is_own(&addr));
    usual();
    fresh();
    assert_eq!((made().len(), made()[0].addr, made()[0].status), (1, addr, Status::Valid));
    inet6::forget_set(Link::Ethernet(0));
    fresh();
    assert!(made().is_empty());
}

/// Two addresses with the same last bytes are each checked on the next link,
/// and one that was set not to be is used there at once, as it was before.
#[test]
fn addresses_set_by_hand_come_back_with_the_link() {
    let _serial = serial();
    fresh();
    let [first, second, quiet] = [1, 2, 3].map(|net| host([0x20, 1, 0x0d, 0xb8, 0, net, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 1));
    for addr in [first, second] {
        inet6::set_address(Link::Ethernet(0), &manual(addr, 64), ADD).unwrap();
    }
    inet6::set_address(Link::Ethernet(0), &Manual { checked: false, ..manual(quiet, 64) }, ADD).unwrap();
    OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    OFFLINE.store(false, Ordering::Relaxed);
    inet6::refresh();
    assert_eq!([first, second, quiet].map(|addr| inet6::is_own(&addr)), [false, false, true]);
    frames();
    after(1000);
    let probed = |addr: Addr| frames().iter().filter(|(_, sent)| sent[40] == 135 && sent[48..64] == addr).count();
    assert_eq!(probed(quiet), 0);
    after(1000);
    assert!([first, second, quiet].iter().all(inet6::is_own));
    // It is shown, and a later word on the address changes it.
    let nodad = |addr| {
        let own = made().into_iter().find(|own| own.addr == addr).unwrap();
        inet6::address_flags(&own, 0) & 2 != 0
    };
    assert_eq!([first, quiet].map(nodad), [false, true]);
    inet6::set_address(Link::Ethernet(0), &manual(quiet, 64), REPLACE).unwrap();
    assert!(!nodad(quiet) && inet6::is_own(&quiet));
    inet6::forget_set(Link::Ethernet(0));
}

/// Of the routes to a destination the longest prefix is taken, and then the
/// lowest metric, whoever made them.
#[test]
fn routes_are_set_and_removed_by_hand() {
    let _serial = serial();
    fresh();
    usual();
    (0..2).for_each(|_| after(1000));
    let far = [0x20, 1, 0x0d, 0xb8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let any = ipv6::UNSPECIFIED;
    let hop = || inet6::next_hop(&FAR, None).map(|(_, hop)| hop);
    assert_eq!(hop(), Some(ROUTER));
    inet6::set_route(Link::Ethernet(0), way(far, 48, Hop::Via(SECOND), 1024), ADD).unwrap();
    assert_eq!(hop(), Some(SECOND));
    assert_eq!(inet6::set_route(Link::Ethernet(0), way(FAR, 48, Hop::Link, 1024), ADD), Err(EEXIST), "the host's bits do not count");
    inet6::set_route(Link::Ethernet(0), way(FAR, 48, Hop::Link, 1024), REPLACE).unwrap();
    assert_eq!(hop(), Some(FAR));
    inet6::set_route(Link::Ethernet(0), way(far, 48, Hop::Refused, 10), ADD).unwrap();
    assert_eq!((hop(), inet6::reaches(None, &FAR, None)), (None, false));
    let which = |dst, len, to, metric| Which { dst, len, to, metric, protocol: None, source: None, mtu: None };
    // Of another protocol: `way` has 3, a router 9, and an address 2.
    let of = |dst, len, protocol| Which { protocol: Some(protocol), ..which(dst, len, None, None) };
    for (dst, len, protocol) in [(far, 48, 4), (any, 0, 4), (PREFIX, 64, 2)] {
        assert_eq!(inet6::remove_route(Some(Link::Ethernet(0)), &of(dst, len, protocol)), Err(ESRCH));
    }
    assert_eq!(inet6::remove_route(Some(Link::Ethernet(0)), &which(far, 48, Some(Hop::Via(PEER)), None)), Err(ESRCH));
    inet6::remove_route(Some(Link::Ethernet(0)), &which(far, 48, Some(Hop::Refused), None)).unwrap();
    inet6::remove_route(Some(Link::Ethernet(0)), &which(far, 48, None, Some(1024))).unwrap();
    assert_eq!(hop(), Some(ROUTER));
    // A default route beside the router's: the metric says which.
    inet6::set_route(Link::Ethernet(0), way(any, 0, Hop::Via(SECOND), 2000), ADD).unwrap();
    assert_eq!(hop(), Some(ROUTER));
    inet6::set_route(Link::Ethernet(0), way(any, 0, Hop::Via(SECOND), 100), ADD).unwrap();
    assert_eq!(hop(), Some(SECOND));
    // A router's own route can be removed too, until it tells of it again.
    inet6::remove_route(Some(Link::Ethernet(0)), &which(any, 0, None, Some(100))).unwrap();
    inet6::remove_route(Some(Link::Ethernet(0)), &which(any, 0, Some(Hop::Via(ROUTER)), None)).unwrap();
    assert_eq!(hop(), Some(SECOND));
    let gone = host([0x20, 1, 0x0d, 0xb8, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 1);
    for (to, errno) in [(Hop::Via(ipv6::ALL_NODES), EINVAL), (Hop::Via(OWN), EINVAL)] {
        assert_eq!(inet6::set_route(Link::Ethernet(0), way(gone, 64, to, 1), ADD), Err(errno));
    }
    inet6::remove_route(Some(Link::Ethernet(0)), &which(any, 0, None, None)).unwrap();
    assert_eq!(inet6::set_route(Link::Ethernet(0), way(gone, 64, Hop::Via(FAR), 1), ADD), Err(EHOSTUNREACH), "a gateway is a neighbor");
    inet6::set_route(Link::Ethernet(0), Route { on_link: true, ..way(gone, 64, Hop::Via(FAR), 1) }, ADD).unwrap();
    assert_eq!(inet6::next_hop(&gone, None), Some((Link::Ethernet(0), FAR)), "or is said to be one");
    inet6::remove_route(Some(Link::Ethernet(0)), &which(gone, 64, None, None)).unwrap();
    let near = host(gone, 0x99);
    inet6::set_address(Link::Ethernet(0), &Manual { checked: false, ..manual(near, 64) }, ADD).unwrap();
    assert_eq!(inet6::remove_route(Some(Link::Ethernet(0)), &of(gone, 64, 3)), Err(ESRCH));
    inet6::remove_route(Some(Link::Ethernet(0)), &of(gone, 64, 2)).unwrap();
    inet6::remove_address(Link::Ethernet(0), &near, 64).unwrap();
    // They wait for the next link, and go with the interface.
    inet6::set_route(Link::Ethernet(0), way(far, 48, Hop::Via(SECOND), 1024), ADD).unwrap();
    fresh();
    assert_eq!(hop(), Some(SECOND));
    inet6::forget_set(Link::Ethernet(0));
    assert_eq!(hop(), None);
}

/// A route of its own source and MTU, which goes with that address.
#[test]
fn a_route_has_a_source_and_an_mtu() {
    let _serial = serial();
    fresh();
    let [first, second] = [1, 2].map(|last| host(PREFIX, last));
    for addr in [first, second] {
        inet6::set_address(Link::FIRST, &Manual { checked: false, ..manual(addr, 64) }, ADD).unwrap();
    }
    let far = host([0x20, 1, 0x0d, 0xb8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0);
    let mtu = |dst| inet6::mtu_toward(None, &dst, Wish::default());
    for (source, other) in [(first, second), (second, first)] {
        let route = Route { source: Some(source), mtu: 1400, ..way(far, 48, Hop::Via(SECOND), 1024) };
        inet6::set_route(Link::FIRST, route, REPLACE).unwrap();
        assert_eq!((inet6::source_to(&FAR, None), mtu(FAR), mtu(SECOND)), (Some(source), 1400, 1500));
        let which = Which { dst: far, len: 48, to: None, metric: None, protocol: None, source: Some(other), mtu: None };
        assert_eq!(inet6::remove_route(Some(Link::FIRST), &which), Err(ESRCH));
        assert_eq!(inet6::remove_route(Some(Link::FIRST), &Which { source: None, mtu: Some(1300), ..which }), Err(ESRCH));
    }
    inet6::remove_address(Link::FIRST, &second, 64).unwrap();
    assert_eq!((inet6::next_hop(&FAR, None), mtu(FAR)), (None, 1500));
    inet6::forget_set(Link::FIRST);
}

/// An address on `lo` is this host's from every link, and can be a source.
#[test]
fn lo_has_addresses_beside_its_own() {
    let _serial = serial();
    fresh();
    let inner = host(FAR, 0x50);
    let quiet = Manual { lifetimes: Lifetimes { preferred: 30_000, valid: 60_000 }, ..manual(inner, 128) };
    inet6::set_address(Link::Loopback, &quiet, ADD).unwrap();
    assert_eq!(inet6::set_address(Link::Loopback, &quiet, ADD), Err(EEXIST));
    assert!(inet6::is_own(&inner) && !inet6::is_own(&host(FAR, 0x51)));
    // The next link's neighbors reach it, and it sends to them where no link has a
    // better one.
    frames();
    inet6::set_neighbor(Link::FIRST, &PEER, PEER_MAC, ndisc::NUD_PERMANENT, ADD).unwrap();
    inet6::set_route(Link::FIRST, way(host(FAR, 0), 64, Hop::Via(PEER), 1024), ADD).unwrap();
    arrive_icmp(host(FAR, 9), inner, 64, vec![128, 0, 0, 0, 0, 1, 0, 1]);
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0, sent[0].1[40]), (1, PEER_MAC, 129));
    assert_eq!((&sent[0].1[8..24], inet6::source_to(&FAR, None)), (&inner[..], Some(inner)));
    // It is over at its time.
    after(60_000);
    assert!(!inet6::is_own(&inner));
    assert_eq!(inet6::remove_address(Link::Loopback, &inner, 128), Err(EADDRNOTAVAIL));
    inet6::forget_set(Link::FIRST);
}

/// This host answers for another's address when it is to, sends packets on, and has the
/// setting; and not one that asks whether the address is free.
#[test]
fn a_neighbor_is_answered_for_another() {
    use crate::net::proxies::{self, Proxy};
    use crate::net::{firewall::FORWARDS, forward::PROXY_NDP};
    let _serial = serial();
    fresh();
    let target = host(PREFIX, 0x77);
    let proxy = Proxy { ip: target.into(), link: Some(Link::FIRST) };
    let ask = |src: Addr, options: &[u8]| {
        frames();
        arrive_icmp(src, ipv6::solicited_node(&target), 255, neighbor(135, 0, target, options));
        frames()
    };
    let asked = || ask(PEER, &link_option(1, PEER_MAC));
    FORWARDS.store(true, Ordering::Relaxed);
    PROXY_NDP.store(1, Ordering::Relaxed);
    assert!(asked().is_empty());
    proxies::add(proxy).unwrap();
    proxies::add(proxy).unwrap();
    let sent = asked();
    assert_eq!((sent.len(), sent[0].0, &sent[0].1[24..40]), (1, PEER_MAC, &PEER[..]));
    // Solicited, and not to take the place of what the one itself says.
    let message = &sent[0].1[40..];
    assert_eq!((message[0], message[4] & 0x60, &message[8..24]), (136, 0x40, &target[..]));
    assert_eq!(message[24..], link_option(2, MAC)[..]);
    assert!(ask(ipv6::UNSPECIFIED, &[]).is_empty());
    for setting in [&PROXY_NDP as &dyn Switch, &FORWARDS] {
        setting.turn(false);
        assert!(asked().is_empty());
        setting.turn(true);
    }
    proxies::remove(&proxy).unwrap();
    assert_eq!(proxies::remove(&proxy), Err(ENOENT));
    assert!(asked().is_empty());

    // IPv4's: for who asks on a link that its way does not lead out by, and has an
    // address.
    let config = crate::net::config();
    let (near, far) = ([10, 0, 2, 77], [8, 8, 8, 8]);
    for ip in [near, far] {
        proxies::add(Proxy { ip: ip.into(), link: None }).unwrap();
    }
    let answers = |link, who, ip| proxies::answers4(&config, link, who, ip);
    let (second, who) = (Link::Ethernet(1), [10, 1, 0, 9]);
    assert!(answers(second, who, near) && answers(second, who, far) && !answers(second, who, [10, 0, 2, 78]));
    assert!(!answers(Link::FIRST, who, near) && !answers(second, [0; 4], near));
    FORWARDS.store(false, Ordering::Relaxed);
    PROXY_NDP.store(0, Ordering::Relaxed);
    assert!(!answers(second, who, near));
    for n in 0..2 * proxies::MOST as u8 {
        let result = proxies::add(Proxy { ip: [10, 9, 9, n].into(), link: None });
        assert_eq!(result, if usize::from(n) < proxies::MOST - 2 { Ok(()) } else { Err(crate::errno::ENOBUFS) });
    }
    proxies::list().iter().flatten().for_each(|proxy| proxies::remove(proxy).unwrap());
}

/// What a check turns on and off.
trait Switch {
    fn turn(&self, on: bool);
}
impl Switch for std::sync::atomic::AtomicBool {
    fn turn(&self, on: bool) {
        self.store(on, Ordering::Relaxed);
    }
}
impl Switch for std::sync::atomic::AtomicI32 {
    fn turn(&self, on: bool) {
        self.store(on.into(), Ordering::Relaxed);
    }
}

/// A neighbor set by hand is not asked for, and not learned over.
#[test]
fn neighbors_are_set_and_removed_by_hand() {
    let _serial = serial();
    fresh();
    let mac = [2, 0, 0, 0, 0, 0x77];
    inet6::set_neighbor(Link::Ethernet(0), &PEER, mac, ndisc::NUD_PERMANENT, ADD).unwrap();
    assert_eq!(inet6::set_neighbor(Link::Ethernet(0), &PEER, mac, ndisc::NUD_PERMANENT, ADD), Err(EEXIST));
    assert_eq!(inet6::set_neighbor(Link::Ethernet(0), &OWN, mac, ndisc::NUD_PERMANENT, ADD), Err(EINVAL));
    arrive_icmp(PEER, OWN, 255, neighbor(136, 0x60, PEER, &link_option(2, PEER_MAC)));
    assert_eq!(sent_to(PEER).unwrap().1, mac);
    assert_eq!(inet6::set_neighbor(Link::Ethernet(0), &PEER, [0; 6], ndisc::NUD_PERMANENT, CHANGE), Err(EINVAL));
    let listed = inet6::neighbors(Link::Ethernet(0)).unwrap()[0];
    assert_eq!(inet6::neighbor(Link::Ethernet(0), &PEER), Some(listed));
    assert_eq!(inet6::neighbor(Link::Ethernet(0), &SECOND), None);
    assert_eq!((listed.addr, listed.mac, listed.state), (PEER, Some(mac), ndisc::NUD_PERMANENT));
    // Half of the table is left to learn in.
    let other = |n: usize| host([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0], n as u8);
    let set = (1..40).take_while(|&n| inet6::set_neighbor(Link::Ethernet(0), &other(n), mac, ndisc::NUD_PERMANENT, ADD).is_ok());
    assert_eq!(set.count(), ndisc::NEIGHBORS / 2 - 1);
    // They outlive the link, unlike what was learned, and go when the interface
    // is taken down.
    inet6::set_neighbor(Link::Ethernet(0), &other(40), mac, ndisc::NUD_REACHABLE, ADD).unwrap();
    fresh();
    assert_eq!(sent_to(PEER).unwrap().1, mac);
    assert_eq!(inet6::neighbors(Link::Ethernet(0)).unwrap().len(), ndisc::NEIGHBORS / 2);
    inet6::set_neighbor(Link::Ethernet(0), &PEER, PEER_MAC, ndisc::NUD_STALE, CHANGE).unwrap();
    assert_eq!(sent_to(PEER).unwrap().1, PEER_MAC);
    inet6::remove_neighbor(Link::Ethernet(0), &PEER).unwrap();
    assert_eq!(inet6::remove_neighbor(Link::Ethernet(0), &PEER), Err(ENOENT));
    inet6::forget_set(Link::Ethernet(0));
    assert!(inet6::neighbors(Link::Ethernet(0)).unwrap().is_empty());
}

fn solicitations() -> Vec<Vec<u8>> {
    let sent = core::mem::take(&mut *FRAMES.lock().unwrap());
    let ours = sent.into_iter().filter(|(to, packet)| *to == [0x33, 0x33, 0, 0, 0, 2] && packet[40] == 133);
    ours.map(|(_, packet)| packet).collect()
}

/// RFC 7559 section 2: a host asks until a router answers, less and less
/// often.
#[test]
fn a_host_asks_for_a_router_until_one_answers() {
    let _serial = serial();
    fresh();
    let mut asked = Vec::new();
    for _ in 0..40 {
        after(1000);
        asked.extend(solicitations().into_iter().map(|packet| (NOW_MS.load(Ordering::Relaxed), packet)));
    }
    assert!((4..=5).contains(&asked.len()), "{}", asked.len());
    let gaps: Vec<u64> = asked.windows(2).map(|pair| pair[1].0 - pair[0].0).collect();
    assert!(gaps.windows(2).all(|pair| pair[1] >= 2 * pair[0] - 2000), "{gaps:?}");
    let packet = &asked[0].1;
    assert_eq!((packet[7], &packet[8..24], &packet[24..40]), (255, &OWN[..], &ipv6::ALL_ROUTERS[..]));
    assert_eq!((&packet[44..48], &packet[48..]), (&[0; 4][..], &link_option(1, MAC)[..]));
    // One that does not forward is no router, and its prefix still counts.
    let own = prefix(PREFIX, 64, AUTONOMOUS, HOUR, HOUR);
    hear(ROUTER, advert(0, 0, 0, &[&own]));
    after(60_000);
    assert_eq!((solicitations().len(), made().len()), (1, 1));
    usual();
    after(7_200_000);
    assert!(solicitations().is_empty());
}

/// RFC 4862 section 5.5.3, and RFC 7217: the same prefix gives the same
/// address, another one tells nothing of it, and another key gives another.
#[test]
fn a_prefix_makes_a_stable_private_address() {
    let _serial = serial();
    inet6::set_key([7; 16]);
    fresh();
    assert_eq!(inet6::source_to(&FAR, None), Some(OWN), "the only one there is");
    assert!(!inet6::reaches(None, &FAR, None));
    usual();
    let own = made()[0];
    assert_eq!((made().len(), &own.addr[..8], own.status), (1, &PREFIX[..8], Status::Tentative));
    assert_ne!(own.addr[8..], OWN[8..], "the hardware address is not in it");
    assert!(inet6::link_of(&own.addr) == Some(Link::Ethernet(0)) && !inet6::is_own(&own.addr));
    // It is checked like the first: one probe within a second, then a second.
    frames();
    after(1000);
    let probe = frames();
    assert_eq!((probe.len(), probe[0].1[40]), (1, 135));
    assert_eq!((&probe[0].1[8..24], &probe[0].1[48..64]), (&[0; 16][..], &own.addr[..]));
    after(1000);
    assert!(inet6::is_own(&own.addr));
    // A second advertisement renews it.
    usual();
    assert_eq!(made().len(), 1);

    // Off the link by the router, and on it by itself.
    assert_eq!(sent_to(FAR), Some((own.addr, ROUTER_MAC)));
    let near = host(PREFIX, 9);
    let (src, to) = sent_to(near).unwrap();
    assert_eq!((src, to), (own.addr, ipv6::group_mac(&ipv6::solicited_node(&near))), "asks for its address");
    assert!(inet6::reaches(None, &near, NEAR) && !inet6::reaches(None, &FAR, NEAR));
    // A link-local neighbor is spoken to from the link-local address.
    assert_eq!(inet6::source_to(&PEER, None), Some(OWN));

    // Answers come back to the address asked, from off the link too.
    arrive_icmp(FAR, own.addr, 60, vec![128, 0, 0, 0, 0, 1, 0, 2]);
    let reply = frames();
    assert_eq!((reply.len(), reply[0].0), (1, ROUTER_MAC));
    assert_eq!((&reply[0].1[8..24], &reply[0].1[24..40]), (&own.addr[..], &FAR[..]));

    let shown = inet6::if_inet6(&Names::DEFAULT, true).unwrap();
    let hex: String = own.addr.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(shown.contains(&format!("{hex} 02 40 00 00     eth0\n")), "{shown}");

    fresh();
    assert!(made().is_empty(), "the link went away, and what its routers said");
    usual();
    assert_eq!(made()[0].addr, own.addr);
    let other = prefix(host([0x20, 1, 0x0d, 0xb8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0), 64, AUTONOMOUS, HOUR, HOUR);
    hear(ROUTER, advert(0, 0, 1800, &[&other]));
    assert_ne!(made()[1].addr[8..], own.addr[8..]);
    // A new key asks the routers again and makes others.
    inet6::set_key([8; 16]);
    assert_eq!((made().len(), solicitations().len()), (0, 1));
    usual();
    assert_ne!(made()[0].addr, own.addr);
}

/// RFC 7217 section 6: a duplicate is replaced three times, and then given up.
#[test]
fn a_duplicate_is_replaced_by_the_next() {
    let _serial = serial();
    inet6::set_key([7; 16]);
    fresh();
    usual();
    let mut seen = Vec::new();
    for _ in 0..4 {
        let addr = made()[0].addr;
        assert!(!seen.contains(&addr));
        seen.push(addr);
        after(2000);
        arrive_icmp(PEER, ipv6::ALL_NODES, 255, neighbor(136, 0x20, addr, &link_option(2, PEER_MAC)));
    }
    assert_eq!((made()[0].addr, made()[0].status), (seen[3], Status::Duplicate));
    // An address that passed its check is defended.
    fresh();
    usual();
    after(1000);
    after(1000);
    let addr = made()[0].addr;
    arrive_icmp(PEER, ipv6::ALL_NODES, 255, neighbor(136, 0x20, addr, &link_option(2, PEER_MAC)));
    assert!(inet6::is_own(&addr));
}

/// RFC 4862 sections 5.5.3(e) and 5.5.4.
#[test]
fn lifetimes_end_and_a_forged_one_does_not_end_them_early() {
    let _serial = serial();
    fresh();
    let say = |valid, preferred| {
        let option = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, valid, preferred);
        hear(ROUTER, advert(0, 0, 9000, &[&option]));
    };
    let now = || NOW_MS.load(Ordering::Relaxed);
    let left = || (made()[0].valid_until - now(), made()[0].deprecated(now()));
    say(u32::MAX, u32::MAX);
    assert_eq!(made()[0].valid_until, FOREVER);
    say(24 * HOUR, HOUR);
    assert_eq!(left(), (24 * 3_600_000, false));
    say(60, 0);
    assert_eq!(left(), (2 * 3_600_000, true), "not under two hours at once");
    say(60, 60);
    assert_eq!(left(), (2 * 3_600_000, false));
    say(3 * HOUR, 60);
    assert_eq!(left(), (3 * 3_600_000, false));
    after(1000);
    after(1000);
    after(2 * 3_600_000);
    assert!(left().1);
    say(HOUR - 60, 0);
    assert_eq!(left().0, 3_600_000 - 2000, "what is left stays");
    say(HOUR, 0);
    assert_eq!(left().0, 3_600_000, "or grows");
    after(3_600_000);
    assert!(made().is_empty());
    // Not under these: too long a preferred lifetime, another length, the
    // link-local prefix, a group, and none at all.
    for (addr, len, valid, preferred) in
        [(PREFIX, 64, 60, 61), (PREFIX, 63, 60, 60), (OWN, 64, 60, 60), (ipv6::ALL_NODES, 64, 60, 60), (PREFIX, 64, 0, 0)]
    {
        hear(ROUTER, advert(0, 0, 9000, &[&prefix(addr, len, AUTONOMOUS, valid, preferred)]));
    }
    assert!(made().is_empty());
}

/// RFC 4191 section 3.2, and RFC 4861 sections 6.3.4 to 6.3.6.
#[test]
fn the_best_router_that_answers_is_taken() {
    let _serial = serial();
    fresh();
    let (high, low) = (0x08, 0x18);
    let own = prefix(PREFIX, 64, AUTONOMOUS, HOUR, HOUR);
    hear(ROUTER, advert(0, low, 1800, &[&link_option(1, ROUTER_MAC), &own]));
    after(1000);
    after(1000);
    let via = || sent_to(FAR).unwrap().1;
    assert_eq!(via(), ROUTER_MAC);
    hear(SECOND, advert(0, high, 60, &[&link_option(1, SECOND_MAC)]));
    assert_eq!(via(), SECOND_MAC);
    after(61_000);
    assert_eq!(via(), ROUTER_MAC, "the other's time is over");
    // Two of which nothing is known take turns: a silent one is not asked
    // again and again while there is another.
    fresh();
    hear(ROUTER, advert(0, 0, 1800, &[&own]));
    hear(SECOND, advert(0, 0, 1800, &[]));
    after(1000);
    after(1000);
    let first = via();
    for _ in 0..4 {
        after(1000);
    }
    assert_ne!(via(), first);
    // A better one goes first before anything else is known of it, and not
    // once it was silent. When it answers again, that is forgotten.
    fresh();
    let asks = ipv6::group_mac(&ipv6::solicited_node(&SECOND));
    hear(ROUTER, advert(0, low, 1800, &[&link_option(1, ROUTER_MAC), &own]));
    after(1000);
    after(1000);
    assert_eq!(via(), ROUTER_MAC);
    hear(SECOND, advert(0, high, 1800, &[]));
    assert_eq!(via(), asks);
    for _ in 0..4 {
        after(1000);
    }
    assert_eq!(via(), ROUTER_MAC);
    hear(SECOND, advert(0, high, 1800, &[&link_option(1, SECOND_MAC)]));
    assert_eq!(via(), SECOND_MAC);
    // One that stops forwarding is dropped.
    hear(ROUTER, advert(0, 0, 0, &[]));
    hear(SECOND, advert(0, 0, 0, &[]));
    assert!(!inet6::reaches(None, &FAR, None));
}

/// RFC 4861 section 7.2.5: a router that became a host says so when it
/// answers for its address.
#[test]
fn a_router_that_became_a_host_is_dropped() {
    let _serial = serial();
    fresh();
    usual();
    hear(SECOND, advert(0, 0x18, 1800, &[&link_option(1, SECOND_MAC)]));
    after(1000);
    after(1000);
    let via = |dst: Addr| sent_to(dst).unwrap().1;
    let answer = |flags: u8, mac: [u8; 6]| {
        arrive_icmp(ROUTER, OWN, 255, neighbor(136, flags, ROUTER, &link_option(2, mac)));
    };
    let mut redirect = vec![137, 0, 0, 0, 0, 0, 0, 0];
    redirect.extend_from_slice(&ROUTER);
    redirect.extend_from_slice(&FAR);
    answer(0xe0, ROUTER_MAC);
    // One that may not change the entry changes nothing else either.
    answer(0x40, PEER_MAC);
    assert_eq!(via(FAR), ROUTER_MAC);
    answer(0x60, ROUTER_MAC);
    assert_eq!(via(FAR), SECOND_MAC);
    // The same for one that another router named.
    arrive_icmp(SECOND, made()[0].addr, 255, redirect);
    assert_eq!(via(FAR), ROUTER_MAC);
    answer(0x60, ROUTER_MAC);
    assert_eq!((via(FAR), via(ROUTER)), (SECOND_MAC, ROUTER_MAC), "still a neighbor");
}

/// RFC 4861 sections 8.1 and 8.3.
#[test]
fn a_redirect_from_the_router_in_use_is_followed() {
    let _serial = serial();
    fresh();
    usual();
    hear(SECOND, advert(0, 0x18, 1800, &[&link_option(1, SECOND_MAC)]));
    after(1000);
    after(1000);
    let redirect = |hop: Addr, dst: Addr, options: &[u8]| {
        let mut message = vec![137, 0, 0, 0, 0, 0, 0, 0];
        message.extend_from_slice(&hop);
        message.extend_from_slice(&dst);
        message.extend_from_slice(options);
        message
    };
    let own = made()[0].addr;
    let mac = link_option(2, PEER_MAC);
    // From another router, from a neighbor, over a hop, with a code, cut
    // short, and to a hop that is neither a router nor the destination.
    arrive_icmp(SECOND, own, 255, redirect(PEER, FAR, &mac));
    arrive_icmp(PEER, own, 255, redirect(PEER, FAR, &mac));
    arrive_icmp(ROUTER, own, 254, redirect(PEER, FAR, &mac));
    let mut coded = redirect(PEER, FAR, &mac);
    coded[1] = 1;
    arrive_icmp(ROUTER, own, 255, coded);
    arrive_icmp(ROUTER, own, 255, redirect(PEER, FAR, &[])[..39].to_vec());
    arrive_icmp(ROUTER, own, 255, redirect(host(FAR, 8), FAR, &mac));
    arrive_icmp(ROUTER, own, 255, redirect(PEER, ipv6::ALL_NODES, &mac));
    assert_eq!(sent_to(FAR).unwrap().1, ROUTER_MAC);
    arrive_icmp(ROUTER, own, 255, redirect(PEER, FAR, &mac));
    assert_eq!(sent_to(FAR).unwrap().1, PEER_MAC);
    assert_eq!(sent_to(host(FAR, 8)).unwrap().1, ROUTER_MAC, "the others go as before");
    // A silent hop is forgotten, and the router asked again.
    after(5000);
    for _ in 0..4 {
        after(1000);
    }
    assert_ne!(sent_to(FAR).unwrap().1, PEER_MAC);
}

/// RFC 8106: three servers at most, each for its time.
#[test]
fn a_router_names_dns_servers() {
    let _serial = serial();
    fresh();
    let servers = || inet6::servers().into_iter().flatten().map(|(addr, _)| addr).collect::<Vec<_>>();
    let own = [host(PREFIX, 0x53), ROUTER];
    hear(ROUTER, advert(0, 0, 1800, &[&dns(600, &own)]));
    assert_eq!(servers(), own);
    hear(ROUTER, advert(0, 0, 1800, &[&dns(60, &[host(PREFIX, 0x54), ipv6::ALL_NODES, host(PREFIX, 0x55)])]));
    assert_eq!(servers(), [host(PREFIX, 0x54), own[0], own[1]], "a group is no server, and three are enough");
    hear(ROUTER, advert(0, 0, 1800, &[&dns(0, &own[..1])]));
    assert_eq!(servers(), [host(PREFIX, 0x54), ROUTER]);
    after(60_000);
    assert_eq!(servers(), [ROUTER]);
    after(600_000);
    assert!(servers().is_empty());
}

/// RFC 8106 section 5.2: search domains, each for its time, and none that could
/// write another line into resolv.conf(5).
#[test]
fn a_router_names_search_domains() {
    let _serial = serial();
    fresh();
    let domains = || {
        let mut all = Vec::new();
        inet6::domains(|domain| all.push(domain.as_str().to_owned()));
        all
    };
    hear(ROUTER, advert(0, 0, 1800, &[&search(600, b"\x04home\x04test\0\x03lan\0")]));
    assert_eq!(domains(), ["home.test", "lan"]);
    // What is new goes first, in the router's order (section 6.3), and what is
    // only told again stays where it is.
    hear(ROUTER, advert(0, 0, 1800, &[&search(600, b"\x03new\0\x04home\x04test\0")]));
    assert_eq!(domains(), ["new", "home.test", "lan"]);
    hear(SECOND, advert(0, 0, 1800, &[&search(600, b"\x03lan\0")]));
    assert_eq!(domains(), ["new", "home.test", "lan"]);
    hear(ROUTER, advert(0, 0, 1800, &[&search(600, b"\x04home\x04test\0"), &search(600, b"\x03new\0")]));
    assert_eq!(domains(), ["home.test", "new", "lan"]);
    hear(ROUTER, advert(0, 0, 1800, &[&search(0, b"\x03new\0")]));
    let long = [&[63][..], &[b'x'; 63]].concat();
    let longest = [&long.repeat(3)[..], &[61], &[b'y'; 61], &[0]].concat();
    hear(ROUTER, advert(0, 0, 1800, &[&search(60, &longest)]));
    assert_eq!(domains()[0].len(), 253);
    for bad in [&b"\x05a\nb c\0"[..], b"\xc0\x0c", b"\x09cut", &[&long.repeat(3)[..], &[62], &[b'y'; 62], &[0]].concat()] {
        hear(ROUTER, advert(0, 0, 1800, &[&search(600, bad)]));
    }
    assert_eq!(domains().len(), 3);
    after(60_000);
    hear(ROUTER, advert(0, 0, 1800, &[&search(0, b"\x03lan\0")]));
    assert_eq!(domains(), ["home.test"]);
}

/// What is listed changes by the time alone too, with nothing for discovery to
/// do then: a router is gone, and an address is deprecated.
#[test]
fn the_next_change_of_a_list_is_known() {
    let _serial = serial();
    fresh();
    hear(ROUTER, advert(0, 0, 10, &[&prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, HOUR, 600)]));
    (0..5).for_each(|_| after(1000));
    let start = NOW_MS.load(Ordering::Relaxed) - 5_000;
    assert_eq!(inet6::next_change(), Some(start + 10_000));
    after(5_000);
    assert!(!inet6::reaches(None, &FAR, None));
    assert_eq!(inet6::next_change(), Some(start + 600_000));
    after(590_000);
    assert_eq!(inet6::next_change(), Some(start + u64::from(HOUR) * 1000));
}

/// The link's parameters: a router may lower the MTU, but not under the
/// least IPv6 has, nor over the interface's.
#[test]
fn a_router_sets_the_mtu_and_the_hop_limit() {
    let _serial = serial();
    fresh();
    let mtu = |mtu: u32| {
        let mut option = vec![5, 1, 0, 0];
        option.extend_from_slice(&mtu.to_be_bytes());
        hear(ROUTER, advert(0, 0, 1800, &[&option]));
        inet6::path_mtu(None, &FAR, None, inet6::Fit::CUT)
    };
    assert_eq!([1400, 1279, 9000].map(mtu), [1400, 1400, 1500]);
    assert_eq!(inet6::hop_limit(Link::FIRST), 64);
    hear(ROUTER, advert(32, 0, 1800, &[]));
    hear(ROUTER, advert(0, 0, 1800, &[]));
    assert_eq!(inet6::hop_limit(Link::FIRST), 32, "0 leaves it");
}

/// Cut, wrong, and random advertisements change nothing.
#[test]
fn a_hostile_advertisement_changes_nothing() {
    let _serial = serial();
    fresh();
    let own = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, HOUR, HOUR);
    let good = advert(9, 0xc0, 1800, &[&own, &dns(600, &[ROUTER]), &search(600, b"\x03lan\0")]);
    let untouched = |why: &str| {
        let servers = inet6::servers().iter().all(Option::is_none);
        inet6::domains(|_| panic!("{why}"));
        assert!(made().is_empty() && servers && !inet6::reaches(None, &FAR, None), "{why}");
        assert_eq!(inet6::hop_limit(Link::FIRST), 64, "{why}");
    };
    arrive_icmp(ROUTER, ipv6::ALL_NODES, 254, good.clone());
    arrive_icmp(FAR, ipv6::ALL_NODES, 255, good.clone());
    arrive_icmp(ipv6::UNSPECIFIED, ipv6::ALL_NODES, 255, good.clone());
    let mut coded = good.clone();
    coded[1] = 1;
    hear(ROUTER, coded);
    untouched("the header");
    for cut in (4..good.len()).filter(|cut| ![16, 48, 72].contains(cut)) {
        hear(ROUTER, good[..cut].to_vec());
        untouched("cut");
    }
    let mut endless = good.clone();
    endless[17] = 0;
    hear(ROUTER, endless);
    let mut long = good.clone();
    long[17] = 200;
    hear(ROUTER, long);
    untouched("option lengths");
    // Random options behind a whole header, for what they do to memory.
    for n in 0..20_000u64 {
        let len = (crate::random::next_u64() % 200) as usize;
        let mut message = advert(0, n as u8, 1800, &[]);
        let mut noise = vec![0; len];
        crate::random::fill(&mut noise);
        if let [kind, units, ..] = &mut noise[..] {
            (*kind, *units) = ([1, 3, 5, 25, 31][n as usize % 5], *units % 8);
        }
        message.extend_from_slice(&noise);
        hear([ROUTER, SECOND][n as usize % 2], message.clone());
        message[0] = 137;
        arrive_icmp(ROUTER, OWN, 255, message);
        if n % 100 == 0 {
            after(1000);
        }
    }
    assert!(inet6::own(Link::Ethernet(0))[0].is_some_and(|own| own.addr == OWN && own.status == Status::Valid));
    assert!(made().len() < 9);
    frames();
}

/// RFC 6724 section 10.1's examples, as far as this host has the addresses
/// they choose from.
#[test]
fn the_source_is_the_one_rfc_6724_chooses() {
    let maker = Maker { key: [1; 16], mac: MAC, temporary_key: [2; 16] };
    let net = |bytes: &[u8]| -> Addr { core::array::from_fn(|n| bytes.get(n).copied().unwrap_or(0)) };
    let forever = Lifetimes { preferred: FOREVER, valid: FOREVER };
    let choose = |prefixes: &[(&[u8], Lifetimes)], dst: Addr| {
        let mut own = Addresses::new();
        own.start(OWN, 0, [0; 6]);
        for (prefix, lifetimes) in prefixes {
            own.renew(&net(prefix), *lifetimes, &maker, 0, 0, [0; 6]);
        }
        own.iter_mut().for_each(|own| own.status = Status::Valid);
        own.source_to(&dst, false, 10).map(|addr| addr[..8].to_vec())
    };
    let is = |prefix: &[u8]| Some(net(prefix)[..8].to_vec());
    let (db1, db2) = (&[0x20, 1, 0x0d, 0xb8, 0, 1][..], &[0x20, 1, 0x0d, 0xb8, 0, 2][..]);
    let ula = &[0xfd, 0x11][..];
    let old = Lifetimes { preferred: 5, valid: FOREVER };
    // The scope that reaches the destination, and the smallest of those.
    assert_eq!(choose(&[(db1, forever)], net(&[0x20, 1, 0x0d, 0xb8, 0, 9])), is(db1));
    assert_eq!(choose(&[(db1, forever)], PEER), is(&OWN[..8]));
    assert_eq!(choose(&[(db1, forever)], ipv6::ALL_NODES), is(&OWN[..8]));
    let site_group = net(&[0xff, 5]);
    assert_eq!(choose(&[(db1, forever)], site_group), is(db1));
    assert_eq!(choose(&[(db1, forever), (&[0xfe, 0xc0], forever)], site_group), is(&[0xfe, 0xc0]));
    // Not a deprecated one, if there is another; but it before a small scope.
    assert_eq!(choose(&[(db1, old), (db2, forever)], host(net(db1), 7)), is(db2));
    assert_eq!(choose(&[(db1, old)], FAR), is(db1));
    // The same label, before the longer prefix.
    let six_to_four = &[0x20, 2, 0xc6, 0x33, 0x64][..];
    assert_eq!(choose(&[(db1, forever), (six_to_four, forever)], net(&[0x20, 2, 0xc6, 1])), is(six_to_four));
    assert_eq!(choose(&[(db1, forever), (ula, forever)], net(&[0xfc, 1])), is(ula));
    assert_eq!(choose(&[(ula, forever), (db1, forever)], net(&[0x26, 6])), is(db1));
    // The longest common prefix, and else the first.
    assert_eq!(choose(&[(db1, forever), (db2, forever)], host(net(db2), 7)), is(db2));
    assert_eq!(choose(&[(db1, forever), (db2, forever)], net(&[0x26, 6])), is(db1));
    assert_eq!(Addresses::new().source_to(&FAR, false, 0), None);
}

/// Two ports, each with a router of its own: a port has the addresses that its
/// router tells of, what is from one leaves by it, and without the first port's
/// cable a new flow goes by the second.
#[test]
fn each_port_has_addresses_and_routers_of_its_own() {
    const OTHER: Addr = [0x20, 1, 0x0d, 0xb8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let port = Link::Ethernet(1);
    let _serial = serial();
    fresh();
    usual();
    crate::net::SECOND_PORT.store(true, Ordering::Relaxed);
    crate::net::SECOND_LINKED.store(true, Ordering::Relaxed);
    inet6::refresh();
    (0..4).for_each(|_| after(1000));
    let other = prefix(OTHER, 64, ON_LINK | AUTONOMOUS, 24 * HOUR, 4 * HOUR);
    let message = sealed(SECOND, ipv6::ALL_NODES, advert(33, 0, 1800, &[&link_option(1, SECOND_MAC), &other]));
    let packet = ipv6::build(&SECOND, &ipv6::ALL_NODES, ipv6::ICMPV6, 255, &message).unwrap();
    inet6::receive(port, &ipv6::group_mac(&ipv6::ALL_NODES), &packet);
    (0..3).for_each(|_| after(1000));
    assert_eq!([Link::FIRST, port].map(inet6::hop_limit), [64, 33]);

    let one = made()[0].addr;
    let two = inet6::own(port).into_iter().flatten().nth(1).expect("an address of the second port").addr;
    assert_eq!((&one[..8], &two[..8]), (&PREFIX[..8], &OTHER[..8]));
    assert_eq!((inet6::link_of(&one), inet6::link_of(&two)), (Some(Link::FIRST), Some(port)));
    let way = |src: Option<&Addr>, dst: &Addr| inet6::way(src, dst, None);
    assert_eq!([way(None, &FAR), way(Some(&one), &FAR), way(Some(&two), &FAR)], [Link::FIRST, Link::FIRST, port]);
    // A network is reached by its own port, whatever the source is.
    assert_eq!((way(None, &host(OTHER, 9)), way(Some(&one), &host(OTHER, 9))), (port, port));
    assert_eq!(inet6::source_to(&host(OTHER, 9), None), Some(two));
    // The frame goes to the router of the port, by the port.
    crate::net::SECOND_FRAMES.lock().unwrap().clear();
    let sender = inet6::Sender::Socket { loop_back: false, fit: inet6::Fit::CUT };
    inet6::output(&two, &FAR, ipv6::UDP, Marks::from(64), &[0; 8], sender).unwrap();
    assert_eq!(crate::net::SECOND_FRAMES.lock().unwrap().iter().map(|frame| frame.0).collect::<Vec<_>>(), [SECOND_MAC]);

    // Another host has on the second link the link-local address that this one has on
    // the first: what names the port goes there.
    let [ours, own] = [Link::FIRST, port].map(|link| inet6::own(link)[0].unwrap().addr);
    assert_eq!([Some(Link::FIRST), Some(port)].map(|by| inet6::here(None, &ours, by)), [Some(Link::FIRST), None]);
    crate::net::SECOND_FRAMES.lock().unwrap().clear();
    let marks = Marks { wish: port.into(), ..Marks::from(64) };
    inet6::output(&own, &ours, ipv6::UDP, marks, &[0; 8], sender).unwrap();
    let asked: Vec<_> = crate::net::SECOND_FRAMES.lock().unwrap().iter().map(|frame| frame.0).collect();
    assert_eq!(asked, [ipv6::group_mac(&ipv6::solicited_node(&ours))]);
    // A socket that is connected to a host there keeps the zone, for its name and for
    // each send.
    crate::net::SECOND_FRAMES.lock().unwrap().clear();
    let (sk, _) = bound(ipv6::UNSPECIFIED, 0);
    let peer = at([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x99], 4000, 3);
    sk.ops().connect(&sk, &peer, true).unwrap();
    assert_eq!(sk.ops().peer_name(&sk), Ok(peer));
    assert_eq!(send_with(&sk, b"to the second link", None, Default::default()), Ok(18));
    assert!(!crate::net::SECOND_FRAMES.lock().unwrap().is_empty());

    // By the port that is named, with its router and its address, and by none when only
    // a neighbor will do.
    let by = |link| Wish::from(Some(link));
    for (link, own) in [(Link::FIRST, one), (port, two)] {
        assert_eq!((inet6::way(None, &FAR, link), inet6::source_to(&FAR, link)), (link, Some(own)));
        let near = Wish { near: true, ..by(link) };
        assert!(inet6::reaches(None, &FAR, link) && !inet6::reaches(None, &FAR, near) && !inet6::reaches(Some(&own), &FAR, NEAR));
        assert_eq!(inet6::reaches(None, &host(OTHER, 9), near), link == port);
    }

    OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    assert_eq!((way(None, &FAR), inet6::source_to(&FAR, None)), (port, Some(two)));
    // The checks after this one have one port.
    crate::net::SECOND_LINKED.store(false, Ordering::Relaxed);
    inet6::refresh();
    crate::net::SECOND_PORT.store(false, Ordering::Relaxed);
}
