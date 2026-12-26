//! Global IPv6 addresses through the kernel's own files: router discovery (RFC
//! 4861, RFC 4191, RFC 7559), the addresses made from prefixes (RFC 4862, RFC
//! 7217), the choice of one to send from (RFC 6724), and DNS servers (RFC 8106).
use super::inet6_checks::*;
use super::tests::serial;
use crate::net::ipv6::{self, Addr, Marks};
use crate::net::ndisc::Status;
use crate::net::own6::{Addresses, Lifetimes, Maker, Own, FOREVER};
use crate::net::{inet6, FRAMES, NOW_MS};
use std::sync::atomic::Ordering;

const ROUTER: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const SECOND: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
const ROUTER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x11];
const SECOND_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x22];
const PREFIX: Addr = [0x20, 1, 0x0d, 0xb8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const FAR: Addr = [0x20, 1, 0x0d, 0xb8, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];
const ON_LINK: u8 = 0x80;
const AUTONOMOUS: u8 = 0x40;
const HOUR: u32 = 3600;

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

fn dns(lifetime: u32, servers: &[Addr]) -> Vec<u8> {
    let mut option = vec![25, 1 + 2 * servers.len() as u8, 0, 0];
    option.extend_from_slice(&lifetime.to_be_bytes());
    servers.iter().for_each(|server| option.extend_from_slice(server));
    option
}

/// An advertisement that names a hop limit, flags, and the router's lifetime in
/// seconds.
fn advert(hops: u8, flags: u8, lifetime: u16, options: &[&[u8]]) -> Vec<u8> {
    let mut message = vec![134, 0, 0, 0, hops, flags];
    message.extend_from_slice(&lifetime.to_be_bytes());
    message.extend_from_slice(&[0; 8]);
    options.iter().for_each(|option| message.extend_from_slice(option));
    message
}

fn hear(router: Addr, message: Vec<u8>) {
    arrive_icmp(router, ipv6::ALL_NODES, 255, message);
}

/// The router with one prefix, on the link and for addresses.
fn usual() {
    let own = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, 24 * HOUR, 4 * HOUR);
    hear(ROUTER, advert(0, 0, 1800, &[&link_option(1, ROUTER_MAC), &own]));
}

/// The addresses made from prefixes.
fn made() -> Vec<Own> {
    inet6::own().into_iter().flatten().skip(1).collect()
}

/// Send a UDP segment from the address chosen for `dst`, and say from which,
/// and where the frame went.
fn sent_to(dst: Addr) -> Option<(Addr, [u8; 6])> {
    let src = inet6::source_to(&dst)?;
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
    assert_eq!(inet6::ipv6_route("lo", "eth0", true).unwrap(), [
        row(&format!("{:0>32}", 1), 128, &any, 0, 0x8020_0001, "lo"),
        row("20010db80001", 64, &any, 256, 0x0044_0001, "eth0"),
        row("fe80", 64, &any, 256, 1, "eth0"),
        row("", 0, &router, 1024, 0x0045_0003, "eth0"),
        row(&format!("fe80000000000000{link_local}"), 128, &any, 0, 0x8020_0001, "eth0"),
        row(&own, 128, &any, 0, 0x8020_0001, "eth0"),
        row("ff", 8, &any, 256, 1, "eth0"),
    ].concat());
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
    assert_eq!(inet6::source_to(&FAR), Some(OWN), "the only one there is");
    assert!(!inet6::reaches(&FAR, false));
    usual();
    let own = made()[0];
    assert_eq!((made().len(), &own.addr[..8], own.status), (1, &PREFIX[..8], Status::Tentative));
    assert_ne!(own.addr[8..], OWN[8..], "the hardware address is not in it");
    assert!(inet6::has(&own.addr) && !inet6::is_own(&own.addr));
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
    assert!(inet6::reaches(&near, true) && !inet6::reaches(&FAR, true));
    // A link-local neighbor is spoken to from the link-local address.
    assert_eq!(inet6::source_to(&PEER), Some(OWN));

    // Answers come back to the address asked, from off the link too.
    arrive_icmp(FAR, own.addr, 60, vec![128, 0, 0, 0, 0, 1, 0, 2]);
    let reply = frames();
    assert_eq!((reply.len(), reply[0].0), (1, ROUTER_MAC));
    assert_eq!((&reply[0].1[8..24], &reply[0].1[24..40]), (&own.addr[..], &FAR[..]));

    let shown = inet6::if_inet6("lo", "eth0", true).unwrap();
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
    assert!(!inet6::reaches(&FAR, false));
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
    let servers = || inet6::servers().into_iter().flatten().collect::<Vec<_>>();
    let own = [host(PREFIX, 0x53), ROUTER];
    hear(ROUTER, advert(0, 0, 1800, &[&dns(600, &own)]));
    assert_eq!(servers(), own);
    hear(ROUTER, advert(0, 0, 1800, &[&dns(60, &[host(PREFIX, 0x54), ipv6::ALL_NODES, host(PREFIX, 0x55)])]));
    assert_eq!(servers(), [own[0], own[1], host(PREFIX, 0x54)], "a group is no server, and three are enough");
    hear(ROUTER, advert(0, 0, 1800, &[&dns(0, &own[..1])]));
    assert_eq!(servers(), [ROUTER, host(PREFIX, 0x54)]);
    after(60_000);
    assert_eq!(servers(), [ROUTER]);
    after(600_000);
    assert!(servers().is_empty());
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
        inet6::path_mtu(&FAR, inet6::Fit::CUT)
    };
    assert_eq!([1400, 1279, 9000].map(mtu), [1400, 1400, 1500]);
    assert_eq!(inet6::hop_limit(), 64);
    hear(ROUTER, advert(32, 0, 1800, &[]));
    hear(ROUTER, advert(0, 0, 1800, &[]));
    assert_eq!(inet6::hop_limit(), 32, "0 leaves it");
}

/// Cut, wrong, and random advertisements change nothing.
#[test]
fn a_hostile_advertisement_changes_nothing() {
    let _serial = serial();
    fresh();
    let own = prefix(PREFIX, 64, ON_LINK | AUTONOMOUS, HOUR, HOUR);
    let good = advert(9, 0, 1800, &[&own, &dns(600, &[ROUTER])]);
    let untouched = |why: &str| {
        let servers = inet6::servers().iter().all(Option::is_none);
        assert!(made().is_empty() && servers && !inet6::reaches(&FAR, false), "{why}");
        assert_eq!(inet6::hop_limit(), 64, "{why}");
    };
    arrive_icmp(ROUTER, ipv6::ALL_NODES, 254, good.clone());
    arrive_icmp(FAR, ipv6::ALL_NODES, 255, good.clone());
    arrive_icmp(ipv6::UNSPECIFIED, ipv6::ALL_NODES, 255, good.clone());
    let mut coded = good.clone();
    coded[1] = 1;
    hear(ROUTER, coded);
    untouched("the header");
    for cut in (4..16).chain(17..48).chain(49..good.len()) {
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
            (*kind, *units) = ([1, 3, 5, 25][n as usize % 4], *units % 8);
        }
        message.extend_from_slice(&noise);
        hear([ROUTER, SECOND][n as usize % 2], message.clone());
        message[0] = 137;
        arrive_icmp(ROUTER, OWN, 255, message);
        if n % 100 == 0 {
            after(1000);
        }
    }
    assert!(inet6::own()[0].is_some_and(|own| own.addr == OWN && own.status == Status::Valid));
    assert!(made().len() < 9);
    frames();
}

/// RFC 6724 section 10.1's examples, as far as this host has the addresses
/// they choose from.
#[test]
fn the_source_is_the_one_rfc_6724_chooses() {
    let maker = Maker { key: [1; 16], mac: MAC };
    let net = |bytes: &[u8]| -> Addr { core::array::from_fn(|n| bytes.get(n).copied().unwrap_or(0)) };
    let forever = Lifetimes { preferred: FOREVER, valid: FOREVER };
    let choose = |prefixes: &[(&[u8], Lifetimes)], dst: Addr| {
        let mut own = Addresses::new();
        own.start(OWN, 0, [0; 6]);
        for (prefix, lifetimes) in prefixes {
            own.renew(&net(prefix), *lifetimes, &maker, 0, 0, [0; 6]);
        }
        own.iter_mut().for_each(|own| own.status = Status::Valid);
        own.source_to(&dst, 10).map(|addr| addr[..8].to_vec())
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
    assert_eq!(Addresses::new().source_to(&FAR, 0), None);
}
