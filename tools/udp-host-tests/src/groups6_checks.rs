//! Groups and raw sockets through the kernel's own files: Multicast Listener
//! Discovery (RFC 3810, RFC 2710), where these checks are the querier, and the
//! raw IPv6 socket (RFC 3542 sections 3 and 11).
use super::inet6_checks::*;
use super::tests::serial;
use super::udp6_checks::{bound, datagram, known_peer};
use super::*;
use crate::errno::*;
use crate::net::interface::{Link, Names};
use crate::net::ipv6::{self, Addr, Ipv6Packet};
use crate::net::{icmpv6, inet6, FRAMES};
use std::sync::atomic::Ordering;
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::control::Control6;
use crate::socket::object::{OptBuf, SendMsg, Socket};
use crate::socket::{icmp6, opts, opts::*};

const GROUP: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x34];
const V2_ROUTERS: Addr = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x16];
const ALERT: [u8; 6] = [5, 2, 0, 0, 1, 0];
/// A protocol for experiments (RFC 3692), which only a raw socket has.
const UNKNOWN: u8 = 253;

fn at(addr: Addr) -> SockAddr {
    SockAddr::Inet6 { addr, port: 0, scope_id: ETH }
}

fn raw(protocol: u8) -> Arc<Socket> {
    icmp6::open_raw(protocol.into()).unwrap()
}

fn group(sk: &Arc<Socket>, name: i32, addr: Addr, index: i32) -> Result<(), i32> {
    opts::setsockopt(sk, IPPROTO_IPV6, name, &[&addr[..], &index.to_ne_bytes()].concat())
}

/// The reports sent since the last call: each message's type, where it went,
/// and its groups, with the kind of record in version 2.
fn reports() -> Vec<(u8, Addr, Vec<(u8, Addr)>)> {
    let mut frames = core::mem::take(&mut *FRAMES.lock().unwrap());
    frames.retain(|(_, packet)| about_groups(packet));
    let read = |(mac, packet): ([u8; 6], Vec<u8>)| {
        let ip = Ipv6Packet::parse(&packet, Link::Ethernet(0)).unwrap();
        assert_eq!((mac, ip.marks.hop_limit, ip.alerts_routers()), (ipv6::group_mac(&ip.dst), 1, true));
        let message = &packet[48..];
        assert!(icmpv6::intact(&ip, message));
        let groups = if message[0] == 143 {
            assert_eq!(message.len(), 8 + 20 * usize::from(message[7]));
            message[8..].chunks(20).map(|record| (record[0], record[4..].try_into().unwrap())).collect()
        } else {
            vec![(0, message[8..].try_into().unwrap())]
        };
        (message[0], ip.dst, groups)
    };
    frames.into_iter().map(read).collect()
}

/// A message about groups from `src`, whose options are `options`.
fn say(src: Addr, dst: Addr, hop_limit: u8, options: [u8; 6], message: &[u8]) {
    let mut payload = vec![58, 0];
    payload.extend_from_slice(&options);
    payload.extend_from_slice(&sealed(src, dst, message.to_vec()));
    arrive(src, dst, ipv6::HOP_BY_HOP, hop_limit, &payload);
}

/// A query about `group` with the code `delay`, whose version `rest` decides.
fn query(delay: u16, group: Addr, rest: &[u8]) -> Vec<u8> {
    [&[130, 0, 0, 0][..], &delay.to_be_bytes(), &[0, 0], &group, rest].concat()
}

fn ask(message: &[u8]) {
    say(PEER, ipv6::ALL_NODES, 1, ALERT, message);
}

/// Whether an echo request to `GROUP` is answered.
fn hears() -> bool {
    frames();
    arrive_icmp(PEER, GROUP, 64, vec![128, 0, 0, 0, 0, 5, 0, 1]);
    frames().iter().any(|(_, packet)| packet[40] == 129)
}

/// `ms` milliseconds, a tenth at a time.
fn wait(ms: u64) -> Vec<(u8, Addr, Vec<(u8, Addr)>)> {
    (0..10).for_each(|_| after(ms / 10));
    reports()
}

#[test]
fn a_group_is_received_and_reported_while_a_socket_is_in_it() {
    let _serial = serial();
    fresh();
    known_peer();
    let own = ipv6::solicited_node(&OWN);
    // What was said before the address was there is said again (RFC 3810
    // section 5.2.13).
    let said = wait(3000);
    assert!(!said.is_empty() && said.iter().all(|report| *report == (143, V2_ROUTERS, vec![(4, own)])), "{said:?}");
    let (first, second) = (raw(58), raw(58));
    assert!(!hears());
    assert_eq!(group(&first, IPV6_JOIN_GROUP, GROUP, 2), Ok(()));
    let joined = (143, V2_ROUTERS, vec![(4, GROUP)]);
    assert_eq!(reports(), [joined.clone()], "at once");
    assert!(hears());
    assert_eq!(wait(1000), [joined], "and once more in case it was lost");
    assert_eq!(group(&second, IPV6_JOIN_GROUP, GROUP, 0), Ok(()));
    let listed = inet6::igmp6(&Names::DEFAULT).unwrap();
    assert!(listed.contains("2    eth0            ff020000000000000000000000001234     2 00000000 0\n"), "{listed}");
    // What the options refuse.
    assert_eq!(group(&first, IPV6_JOIN_GROUP, GROUP, 2), Err(EADDRINUSE));
    assert_eq!(group(&first, IPV6_LEAVE_GROUP, ipv6::ALL_ROUTERS, 2), Err(EADDRNOTAVAIL));
    assert_eq!((group(&first, IPV6_JOIN_GROUP, PEER, 2), group(&first, IPV6_JOIN_GROUP, GROUP, 9)), (Err(EINVAL), Err(ENODEV)));
    // A query is answered within its delay, for one group or for all.
    ask(&query(1000, ipv6::UNSPECIFIED, &[2, 125, 0, 0]));
    assert_eq!(wait(1010), [(143, V2_ROUTERS, vec![(2, own), (2, GROUP)])]);
    ask(&query(1000, GROUP, &[2, 125, 0, 0]));
    assert_eq!(wait(1010), [(143, V2_ROUTERS, vec![(2, GROUP)])]);
    // The last socket in it takes the host out, by asking or by being closed.
    assert_eq!(group(&first, IPV6_LEAVE_GROUP, GROUP, 2), Ok(()));
    assert!(hears());
    assert!(wait(2000).is_empty());
    drop(second);
    assert!(!hears());
    assert_eq!(wait(2000).last(), Some(&(143, V2_ROUTERS, vec![(3, GROUP)])));
    // There is an end to them.
    let many = |n: u8| -> Addr { core::array::from_fn(|at| if at == 15 { n } else { GROUP[at] }) };
    let results: Vec<_> = (0..40).map(|n| group(&first, IPV6_JOIN_GROUP, many(n), 2)).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 32);
    assert_eq!(results[32], Err(ENOBUFS));
    wait(3000);
    ask(&query(100, ipv6::UNSPECIFIED, &[2, 125, 0, 0]));
    let told: usize = wait(1000).iter().map(|(_, _, groups)| groups.len()).sum();
    assert_eq!(told, 33, "in as many reports as they take");
}

/// A bond whose traffic moves to another port tells the switches of its address and groups.
#[test]
fn a_link_that_moved_is_told_of_again() {
    let _serial = serial();
    fresh();
    wait(5_000);
    assert!(inet6::announce(Link::Ethernet(0)));
    // The advertisement goes to all nodes, and nobody asked for it (RFC 4861 section 7.2.6).
    let sent = std::mem::take(&mut *FRAMES.lock().unwrap());
    let told: Vec<_> = sent.iter().filter(|(_, packet)| packet[40] == 136).collect();
    assert_eq!((told.len(), told[0].0), (1, [0x33, 0x33, 0, 0, 0, 1]));
    let message = &told[0].1[40..];
    assert_eq!((message[0], message[4], &message[8..24]), (136, 0x20, &OWN[..]));
    FRAMES.lock().unwrap().extend(sent.into_iter().filter(|(_, packet)| about_groups(packet)));
    let own = ipv6::solicited_node(&OWN);
    assert!(wait(1_000).iter().any(|(_, _, groups)| groups.iter().any(|(_, group)| *group == own)));
    // Without an address in use there is none to tell of.
    net::OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    assert!(!inet6::announce(Link::Ethernet(0)));
    net::OFFLINE.store(false, Ordering::Relaxed);
    fresh();
}

#[test]
fn a_querier_of_version_1_is_answered_in_it() {
    let _serial = serial();
    fresh();
    known_peer();
    wait(3000);
    let sk = raw(58);
    let old = query(1000, ipv6::UNSPECIFIED, &[]);
    ask(&old);
    assert_eq!(wait(1010), [(131, ipv6::solicited_node(&OWN), vec![(0, ipv6::solicited_node(&OWN))])]);
    group(&sk, IPV6_JOIN_GROUP, GROUP, 2).unwrap();
    assert_eq!(reports(), [(131, GROUP, vec![(0, GROUP)])]);
    group(&sk, IPV6_LEAVE_GROUP, GROUP, 2).unwrap();
    assert_eq!(reports(), [(132, ipv6::ALL_ROUTERS, vec![(0, GROUP)])], "Done");
    assert!(wait(20_000).is_empty());
    // Another host that reports the group spares this one the answer, and it
    // then leaves without a word.
    group(&sk, IPV6_JOIN_GROUP, GROUP, 2).unwrap();
    wait(20_000);
    ask(&query(1000, GROUP, &[]));
    say(PEER, GROUP, 1, ALERT, &[&[131, 0, 0, 0, 0, 0, 0, 0][..], &GROUP].concat());
    group(&sk, IPV6_LEAVE_GROUP, GROUP, 2).unwrap();
    assert!(wait(20_000).is_empty());
    // It counts for two of its query intervals and a delay.
    wait(260_000);
    group(&sk, IPV6_JOIN_GROUP, GROUP, 2).unwrap();
    assert_eq!(reports(), [(143, V2_ROUTERS, vec![(4, GROUP)])]);
}

/// Forged, cut, and random messages about groups change nothing.
#[test]
fn a_hostile_querier_is_not_answered() {
    let _serial = serial();
    fresh();
    known_peer();
    wait(3000);
    let sk = raw(58);
    group(&sk, IPV6_JOIN_GROUP, GROUP, 2).unwrap();
    wait(3000);
    let good = query(10, ipv6::UNSPECIFIED, &[2, 125, 0, 0]);
    for (src, hop_limit, options) in [(GLOBAL, 1, ALERT), (ipv6::UNSPECIFIED, 1, ALERT), (PEER, 64, ALERT), (PEER, 1, [1, 4, 0, 0, 0, 0])] {
        say(src, ipv6::ALL_NODES, hop_limit, options, &good);
        assert!(wait(100).is_empty(), "{src:?} {hop_limit} {options:?}");
    }
    // 24 bytes are a query of version 1, and no other length under 28 is one.
    for len in (4..good.len()).filter(|&len| len != 24) {
        ask(&good[..len]);
        assert!(wait(100).is_empty(), "cut at {len}");
    }
    for n in 0..20_000 {
        let mut noise = vec![0; (crate::random::next_u64() % 120) as usize];
        crate::random::fill(&mut noise);
        if let Some(kind) = noise.first_mut() {
            *kind = [130, 131, 132, 143][n % 4];
        }
        if noise.len() >= 4 {
            ask(&noise);
        }
        if n % 50 == 0 {
            after(1000);
        }
    }
    wait(1_000_000);
    ask(&good);
    assert_eq!(wait(100).len(), 1);
}

/// RFC 3810 section 6.2: a query about some sources is answered with those, and
/// one answer is enough where one for all of the group comes too.
#[test]
fn a_query_about_sources_is_answered_with_them() {
    let _serial = serial();
    fresh();
    known_peer();
    let sk = raw(58);
    group(&sk, IPV6_JOIN_GROUP, GROUP, 2).unwrap();
    wait(3000);
    let source = |n: u8| -> Addr { core::array::from_fn(|at| if at == 15 { n } else { PEER[at] }) };
    let about = |group: Addr, count: u8, sources: u8| {
        let sources: Vec<u8> = (0..sources).flat_map(source).collect();
        ask(&query(1000, group, &[&[2, 125, 0, count][..], &sources].concat()));
    };
    // Each report's records, as they are.
    let answers = || {
        (0..11).for_each(|_| after(100));
        let mut frames = core::mem::take(&mut *FRAMES.lock().unwrap());
        frames.retain(|(_, packet)| about_groups(packet));
        frames.into_iter().map(|(_, packet)| packet[52..].to_vec()).collect::<Vec<_>>()
    };
    let with = |sources: core::ops::Range<u8>| {
        let head = [0, 0, 0, 1, 1, 0, 0, sources.len() as u8];
        [&head[..], &GROUP, &sources.flat_map(source).collect::<Vec<u8>>()].concat()
    };
    about(GROUP, 2, 2);
    assert_eq!(answers(), [with(0..2)]);
    // Two queries in turn, more than one report holds, and one that is cut.
    about(GROUP, 2, 2);
    about(GROUP, 3, 3);
    assert_eq!(answers(), [with(0..3)]);
    about(GROUP, 40, 40);
    assert_eq!(answers(), [with(0..18), with(18..36), with(36..40)]);
    about(GROUP, 3, 2);
    about(V2_ROUTERS, 1, 1);
    assert!(answers().is_empty());
    let whole = [&[0, 0, 0, 1, 2, 0, 0, 0][..], &GROUP].concat();
    about(GROUP, 2, 2);
    about(GROUP, 0, 0);
    assert_eq!(answers(), [whole]);
    // Not after the last socket left.
    about(GROUP, 2, 2);
    drop(sk);
    assert!(answers().iter().all(|answer| answer[4] == 3));
}

fn send(sk: &Arc<Socket>, data: &[u8]) -> Result<usize, i32> {
    let control6 = Control6::default();
    let dest = Some(at(PEER));
    let mut msg = SendMsg { data, dest, flags: 0, nonblock: true, rights: Vec::new(), cred: (), info: None, control6 };
    sk.ops().sendmsg(sk, &mut msg)
}

/// As IPv4's (`ip4_checks.rs`): a raw socket that opens or closes on another
/// processor costs UDP no datagram from the wire, and itself none.
#[test]
fn a_held_list_of_raw_sockets_loses_no_packet() {
    let _serial = serial();
    fresh();
    let raw = raw(ipv6::UDP);
    let (sk, port) = bound(OWN, ETH);
    let datagram = datagram(OWN, port, b"answer");
    while_held(icmp6::hold_registry_for_test, || arrive(PEER, OWN, ipv6::UDP, 64, &datagram));
    assert_eq!((recv(&sk, 100, 0).1.data, recv(&raw, 100, 0).1.data), (b"answer".to_vec(), datagram));
}

#[test]
fn a_raw_socket_filters_and_has_its_checksums_made() {
    let _serial = serial();
    fresh();
    known_peer();
    EUID.set(1000);
    assert_eq!(icmp6::open_raw(58).err(), Some(EPERM), "raw(7): as IPv4's");
    EUID.set(0);
    let allowed: Vec<i32> = [-1, 0, 6, 17, 43, 44, 58, 59, 60, 253, 255, 256].into_iter().filter(|&n| icmp6::raw_protocol(n)).collect();
    assert_eq!(allowed, [6, 17, 58, 253]);
    // ICMP6_FILTER, whose set bits are the types that do not pass.
    let (all, some) = (raw(58), raw(58));
    let mut filter = [0xff; 32];
    filter[134 / 8] &= !(1u8 << (134 % 8));
    opts::setsockopt(&some, IPPROTO_ICMPV6, ICMP6_FILTER, &filter).unwrap();
    assert_eq!(opts::setsockopt(&some, IPPROTO_ICMPV6, ICMP6_FILTER, &filter[..31]), Err(EINVAL));
    let mut out = OptBuf::new();
    opts::getsockopt(&some, IPPROTO_ICMPV6, ICMP6_FILTER, &mut out).unwrap();
    assert_eq!(out.bytes[..out.len], filter);
    frames();
    arrive_icmp(PEER, OWN, 64, vec![128, 0, 0, 0, 0, 5, 0, 1]);
    assert_eq!(frames().len(), 1, "the kernel answers all the same");
    let (n, msg) = recv(&all, 100, 0);
    assert_eq!((n, &msg.data[..2], msg.from), (Ok(8), &[128, 0][..], Some(at(PEER))));
    assert_eq!(recv(&some, 100, 0).0, Err(EAGAIN));
    arrive_icmp(PEER, OWN, 255, vec![134, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!((recv(&some, 100, 0).0, recv(&all, 100, 0).0), (Ok(16), Ok(16)));
    let mut wrong = sealed(PEER, OWN, vec![134, 0, 0, 0, 0, 0, 0, 0]);
    wrong[2] ^= 1;
    arrive(PEER, OWN, 58, 255, &wrong);
    assert_eq!(recv(&all, 100, 0).0, Err(EAGAIN), "a wrong checksum is nobody's");
    // ICMPv6's checksum is the kernel's, whatever the program put there.
    assert_eq!(opts::setsockopt(&all, IPPROTO_IPV6, IPV6_CHECKSUM, &(-1i32).to_ne_bytes()), Err(EINVAL));
    send(&all, &[138, 0, 9, 9, 0, 0, 0, 0]).unwrap();
    assert_eq!(frames()[0].1[40..], sealed(OWN, PEER, vec![138, 0, 0, 0, 0, 0, 0, 0]));
    assert_eq!(send(&all, &[138, 0, 9]), Err(EINVAL));
    // Another protocol's, where the program says it is.
    let other = raw(UNKNOWN);
    assert_eq!(get(&other, IPV6_CHECKSUM), Ok(-1));
    send(&other, &[1, 2, 3]).unwrap();
    assert_eq!(frames()[0].1[40..], [1, 2, 3]);
    assert_eq!((set(&other, IPV6_CHECKSUM, 3), set(&other, IPV6_CHECKSUM, 4)), (Err(EINVAL), Ok(())));
    send(&other, &[1, 2, 3, 4, 5, 6, 7]).unwrap();
    let sent = frames().remove(0).1;
    assert_eq!((sent[6], ipv6::checksum(&OWN, &PEER, UNKNOWN, &sent[40..])), (UNKNOWN, 0));
    assert_eq!(send(&other, &[0; 5]), Err(EINVAL));
    let mut good = sent[40..].to_vec();
    arrive(PEER, OWN, UNKNOWN, 64, &good);
    assert_eq!(recv(&other, 100, 0).1.data, good);
    good[0] ^= 1;
    arrive(PEER, OWN, UNKNOWN, 64, &good);
    arrive(PEER, OWN, UNKNOWN, 64, &good[..5]);
    assert_eq!(recv(&other, 100, 0).0, Err(EAGAIN));
    assert!(frames().is_empty(), "a protocol that a program has draws no Parameter Problem");
    // One for another host's packets does not speak for the protocol.
    let mut elsewhere = PEER;
    elsewhere[15] ^= 0x55;
    other.ops().connect(&other, &at(elsewhere), false).unwrap();
    after(1000);
    arrive(PEER, OWN, UNKNOWN, 64, &good);
    assert_eq!(frames()[0].1[40..42], [4, 1]);
    drop(other);
    after(1000);
    arrive(PEER, OWN, UNKNOWN, 64, &good);
    assert_eq!(frames()[0].1[40..42], [4, 1]);
}
