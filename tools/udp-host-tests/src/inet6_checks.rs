//! IPv6 through the kernel's own files: the header and extension-header walk
//! (RFC 8200), ICMPv6 (RFC 4443), neighbor discovery (RFC 4861) with duplicate
//! address detection (RFC 4862 and RFC 7527), and the ICMPv6 datagram socket.
//! The errnos, control messages, and address formats expected are what a Linux
//! container answered to the same calls, except where a comment says otherwise.
use super::tests::serial;
use super::*;
use crate::errno::*;
use crate::net::interface::{Link, Names};
use crate::net::ipv6::{self, Addr, Ipv6Packet, Payload};
use crate::net::{icmpv6, inet6, nd_timer, ndisc, neighbors, FRAMES, NOW_MS, OFFLINE};
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::control::{Control6, PktInfo6};
use crate::socket::icmp::set_ping_groups;
use crate::socket::object::{OptBuf, RecvMsg, SendMsg, Socket};
use crate::socket::opts;
use crate::socket::{icmp6, opts::*};
use std::sync::atomic::Ordering;

pub(super) const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
pub(super) const PEER_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x09];
/// RFC 4291 appendix A: the MAC with ff:fe in its middle and the
/// universal/local bit inverted.
pub(super) const OWN: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0, 0xff, 0xfe, 0x12, 0x34, 0x56];
pub(super) const PEER: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
pub(super) const GLOBAL: Addr = [0x20, 1, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
pub(super) const ETH: u32 = 2;
/// A protocol for experiments (RFC 3692), which no host has.
const UNKNOWN: u8 = 253;
pub(super) const MSG_ERRQUEUE: u32 = 0x2000;
const MSG_TRUNC: u32 = 0x20;

fn at(addr: Addr, scope_id: u32) -> SockAddr {
    SockAddr::Inet6 { addr, port: 0, scope_id }
}

/// An ICMPv6 message with its checksum.
pub(super) fn sealed(src: Addr, dst: Addr, mut message: Vec<u8>) -> Vec<u8> {
    icmpv6::seal(&src, &dst, &mut message);
    message
}

fn echo(kind: u8, ident: u16, payload: &[u8]) -> Vec<u8> {
    let mut message = vec![kind, 0, 0, 0];
    message.extend_from_slice(&ident.to_be_bytes());
    message.extend_from_slice(&[0, 1]);
    message.extend_from_slice(payload);
    message
}

/// A packet from the wire.
pub(super) fn arrive(src: Addr, dst: Addr, next: u8, hop_limit: u8, payload: &[u8]) {
    let to = if ipv6::is_multicast(&dst) { ipv6::group_mac(&dst) } else { MAC };
    inet6::receive(Link::FIRST, &to, &ipv6::build(&src, &dst, next, hop_limit, payload).unwrap());
}

pub(super) fn arrive_icmp(src: Addr, dst: Addr, hop_limit: u8, message: Vec<u8>) {
    arrive(src, dst, ipv6::ICMPV6, hop_limit, &sealed(src, dst, message));
}

/// A neighbor solicitation (type 135) or advertisement (136).
pub(super) fn neighbor(kind: u8, flags: u8, target: Addr, options: &[u8]) -> Vec<u8> {
    let mut message = vec![kind, 0, 0, 0, flags, 0, 0, 0];
    message.extend_from_slice(&target);
    message.extend_from_slice(options);
    message
}

pub(super) fn link_option(kind: u8, mac: [u8; 6]) -> Vec<u8> {
    let mut option = vec![kind, 1];
    option.extend_from_slice(&mac);
    option
}

/// The frames sent since the last call, as (destination MAC, packet), without
/// the solicitations of routers, which router6_checks.rs reads, and the reports
/// of groups, which groups6_checks.rs does.
pub(super) fn frames() -> Vec<([u8; 6], Vec<u8>)> {
    let mut frames = core::mem::take(&mut *FRAMES.lock().unwrap());
    frames.retain(|(_, packet)| !about_groups(packet) && (packet[6] != ipv6::ICMPV6 || packet[40] != 133));
    frames
}

/// Whether `packet` reports a group: nothing else here has a Router Alert.
pub(super) fn about_groups(packet: &[u8]) -> bool {
    packet[6] == ipv6::HOP_BY_HOP
}

/// What became of the link-local address.
pub(super) fn status() -> Option<ndisc::Status> {
    inet6::own(Link::Ethernet(0))[0].map(|own| own.status)
}

/// Move the clock on by `ms` and run what is due.
pub(super) fn after(ms: u64) {
    NOW_MS.fetch_add(ms, Ordering::Relaxed);
    nd_timer::run();
}

/// Bring `eth0` up and wait out the random delay before its duplicate address
/// probe (RFC 4862 section 5.4.2), up to the moment that is sent.
fn probing() {
    OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    frames();
    OFFLINE.store(false, Ordering::Relaxed);
    inet6::refresh();
    for _ in 0..1000 {
        if FRAMES.lock().unwrap().iter().any(|(_, packet)| !about_groups(packet)) {
            return;
        }
        after(1);
    }
    panic!("no probe");
}

/// Take `eth0` down and up, and wait out duplicate address detection.
pub(super) fn fresh() {
    probing();
    after(1000);
    assert_eq!(status(), Some(ndisc::Status::Valid));
    frames();
}

/// Have `PEER` answer for its address.
pub(super) fn resolve_peer() {
    let options = link_option(2, PEER_MAC);
    arrive_icmp(PEER, OWN, 255, neighbor(136, 0x60, PEER, &options));
}

fn socket() -> Arc<Socket> {
    set_ping_groups(0, 0).unwrap();
    let sk = icmp6::open().unwrap();
    set_ping_groups(1, 0).unwrap();
    sk
}

fn send(sk: &Arc<Socket>, data: &[u8], dest: Option<SockAddr>, info6: Option<PktInfo6>) -> Result<usize, i32> {
    let control6 = Control6 { info: info6, ..Control6::default() };
    let mut msg = SendMsg {
        data, dest, flags: 0, nonblock: true, rights: Vec::new(), cred: (), info: None, control6,
    };
    sk.ops().sendmsg(sk, &mut msg)
}

fn request() -> Vec<u8> {
    echo(128, 0x7777, b"payload")
}

/// Request number `n`.
fn numbered(n: u8) -> Vec<u8> {
    let mut request = request();
    request[7] = n;
    request
}

/// The numbers of the echo requests among `sent`, each of which went to `to`.
fn numbers(sent: &[([u8; 6], Vec<u8>)], to: [u8; 6]) -> Vec<u8> {
    let requests = sent.iter().filter(|(_, packet)| packet[40] == 128);
    requests.map(|(mac, packet)| { assert_eq!(*mac, to); packet[47] }).collect()
}

pub(super) fn set(sk: &Arc<Socket>, name: i32, value: i32) -> Result<(), i32> {
    opts::setsockopt(sk, IPPROTO_IPV6, name, &value.to_ne_bytes())
}

pub(super) fn get(sk: &Arc<Socket>, name: i32) -> Result<i32, i32> {
    let mut out = OptBuf::new();
    opts::getsockopt(sk, IPPROTO_IPV6, name, &mut out)?;
    Ok(i32::from_ne_bytes(out.bytes[..4].try_into().unwrap()))
}

pub(super) fn control(msg: &RecvMsg) -> Vec<(i32, i32, Vec<u8>)> {
    msg.control.iter().map(|c| (c.level, c.kind, c.data().to_vec())).collect()
}

fn ident(sk: &Arc<Socket>) -> u16 {
    let SockAddr::Inet6 { port, .. } = sk.ops().local_name(sk) else { panic!() };
    port
}

#[test]
fn addresses_follow_their_rfcs() {
    assert_eq!(ipv6::link_local(MAC), OWN);
    let group = ipv6::solicited_node(&OWN);
    assert_eq!(group[..13], [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff]);
    assert_eq!(group[13..], OWN[13..]);
    assert_eq!(ipv6::group_mac(&group), [0x33, 0x33, 0xff, 0x12, 0x34, 0x56]);
    assert_eq!(ipv6::group_mac(&ipv6::ALL_NODES), [0x33, 0x33, 0, 0, 0, 1]);
}

fn walk(first: u8, payload: &[u8]) -> Vec<u8> {
    ipv6::build(&PEER, &OWN, first, 64, payload).unwrap()
}

#[test]
fn a_hostile_header_chain_is_bounded_and_answered_as_rfc_8200_says() {
    let parse = |bytes: &[u8]| Ipv6Packet::parse(bytes, Link::Ethernet(0)).map(|ip| match ip.payload() {
        Payload::Upper { next, message, fragment } => {
            let name = if next == ipv6::ICMPV6 { "icmp" } else { "udp" };
            format!("{name} {} {fragment}", message.len())
        }
        Payload::Part(part) => format!("part {} {} {}", part.offset, part.more, part.next),
        Payload::Discard => "discard".into(),
        Payload::Other { next, message, pointer } => format!("other {next} {} {pointer}", message.len()),
        Payload::Problem { code, pointer, multicast } => format!("problem {code} {pointer} {multicast}"),
    });
    let is = |first: u8, payload: &[u8], expected: &str| {
        assert_eq!(parse(&walk(first, payload)).as_deref(), Some(expected), "{first} {payload:?}");
    };
    // The header: a version, a whole header, and a payload the frame holds.
    let whole = walk(58, &[128; 8]);
    assert!(parse(&whole[..39]).is_none());
    assert!(parse(&whole[..47]).is_none(), "the payload length is over the frame's");
    let mut version = whole.clone();
    version[0] = 0x45;
    assert!(parse(&version).is_none());
    let mut padded = whole.clone();
    padded.extend_from_slice(&[0; 6]);
    assert_eq!(parse(&padded).as_deref(), Some("icmp 8 false"), "Ethernet padding is not payload");
    is(58, &[], "icmp 0 false");
    is(59, &[1, 2, 3], "discard");
    // Next headers this host has no protocol for point at the field that named them.
    is(UNKNOWN, &[0; 8], "other 253 8 6");
    is(ipv6::UDP, &[0; 8], "udp 8 false");
    is(60, &[UNKNOWN, 0, 1, 4, 0, 0, 0, 0], "other 253 0 40");
    // Options: padding and what may be skipped, then the two top bits.
    is(0, &[58, 0, 5, 2, 0, 0, 1, 0, 9], "icmp 1 false");
    is(60, &[58, 0, 0x1e, 1, 0, 0, 0, 0, 9], "icmp 1 false");
    is(60, &[58, 0, 0x5e, 1, 0, 0, 0, 0], "discard");
    is(60, &[58, 0, 0, 0x9e, 1, 0, 0, 0], "problem 2 43 true");
    is(60, &[58, 0, 0xde, 4, 0, 0, 0, 0], "problem 2 42 false");
    is(60, &[58, 0, 1, 5, 0, 0, 0, 0], "discard");
    is(60, &[58, 0, 0, 0, 0, 0, 0, 1], "discard");
    // A header that runs past the packet, or is cut short.
    is(60, &[58, 1, 1, 4, 0, 0, 0, 0], "discard");
    is(60, &[58, 0, 1], "discard");
    // Hop-by-Hop Options come first or not at all.
    is(60, &[0, 0, 1, 4, 0, 0, 0, 0, 58, 0, 1, 4, 0, 0, 0, 0], "problem 1 40 false");
    // A routing header with 0 segments left is passed over; the
    // deprecated type 0 (RFC 5095) with segments left is refused.
    is(43, &[58, 0, 0, 0, 0, 0, 0, 0, 9], "icmp 1 false");
    is(43, &[58, 0, 0, 1, 0, 0, 0, 0], "problem 0 42 false");
    // An atomic fragment (RFC 6946) is whole; others wait for each other, and
    // nothing is cut twice.
    is(44, &[58, 0, 0, 0, 1, 2, 3, 4, 9], "icmp 1 true");
    is(44, &[58, 0, 0, 1, 1, 2, 3, 4, 9], "part 0 true 58");
    is(44, &[58, 0, 0, 8, 1, 2, 3, 4, 9], "part 8 false 58");
    is(44, &[44, 0, 0, 0, 1, 2, 3, 4, 58, 0, 0, 1, 1, 2, 3, 4], "discard");
    is(44, &[58, 0, 0], "discard");
    // The longest chain an Ethernet frame holds ends.
    let mut chain = Vec::new();
    for _ in 0..182 {
        chain.extend_from_slice(&[60, 0, 1, 4, 0, 0, 0, 0]);
    }
    is(60, &chain, "discard");
}

/// What IANA's registry of special-purpose addresses has as reserved by the protocol,
/// and groups.
#[test]
fn addresses_of_one_link_a_group_or_nobody_are_never_passed_on() {
    let passes = |addr: &str| !ipv6::never_passes(&addr.parse::<std::net::Ipv6Addr>().unwrap().octets());
    for addr in ["::", "::1", "::ffff:0:0", "::ffff:10.1.0.2", "fe80::1", "febf:ffff::1", "ff02::1", "ff05::2", "ff0e::1"] {
        assert!(!passes(addr), "{addr}");
    }
    for addr in ["::2", "::fffe:10.1.0.2", "64:ff9b::1", "fc00::1", "fe7f::1", "fec0::1", "2001:db8::1"] {
        assert!(passes(addr), "{addr}");
    }
}

#[test]
fn the_checksum_is_the_one_worked_out_by_hand() {
    // RFC 8200 section 8.1 over 52 bytes, the last a pad, by another program.
    let src = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0b];
    let mut message = echo(128, 0x1234, b"abc");
    icmpv6::seal(&src, &OWN, &mut message);
    assert_eq!(message[2..4], [0x28, 0x59]);
}

#[test]
fn duplicate_address_detection_precedes_the_address() {
    let _serial = serial();
    OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    assert_eq!(status(), None);
    assert_eq!(inet6::if_inet6(&Names::DEFAULT, true).unwrap(), "00000000000000000000000000000001 01 80 10 80       lo\n");
    frames();
    OFFLINE.store(false, Ordering::Relaxed);
    inet6::refresh();
    assert!(inet6::listens(Link::FIRST, &[0x33, 0x33, 0, 0, 0, 1]) && inet6::listens(Link::FIRST, &[0x33, 0x33, 0xff, 0x12, 0x34, 0x56]));
    assert!(!inet6::listens(Link::FIRST, &[0x33, 0x33, 0, 0, 0, 2]));
    let sk = socket();
    assert_eq!(sk.ops().bind(&sk, &at(OWN, ETH)), Err(EADDRNOTAVAIL), "a tentative address is not assigned");
    probing();
    let sent = frames();
    assert_eq!(sent.len(), 1);
    let (to, packet) = &sent[0];
    // RFC 4862 5.4.2: from ::, to the solicited-node group, with hop limit 255.
    assert_eq!(*to, [0x33, 0x33, 0xff, 0x12, 0x34, 0x56]);
    let ip = Ipv6Packet::parse(packet, Link::Ethernet(0)).unwrap();
    assert_eq!((ip.src, ip.dst, ip.marks.hop_limit), (ipv6::UNSPECIFIED, ipv6::solicited_node(&OWN), 255));
    let Payload::Upper { next: ipv6::ICMPV6, message, .. } = ip.payload() else { panic!() };
    assert!(icmpv6::intact(&ip, message));
    assert_eq!((message[0], &message[8..24]), (135, &OWN[..]));
    assert_eq!(message[24..26], [14, 1], "RFC 7527's nonce, and no source address option");
    // Our own solicitation looped back carries our nonce, so it is no conflict.
    inet6::receive(Link::FIRST, to, packet);
    assert!(inet6::if_inet6(&Names::DEFAULT, true).unwrap().ends_with("fe80000000000000505400fffe123456 02 40 20 c0     eth0\n"));
    // Until then an echo reply does not reach it (RFC 4862 5.4).
    let early = socket();
    send(&early, &request(), Some(at(ipv6::LOOPBACK, 0)), None).unwrap();
    recv(&early, 100, 0).0.unwrap();
    arrive_icmp(PEER, OWN, 64, echo(129, ident(&early), b"early"));
    assert_eq!(recv(&early, 100, 0).0, Err(EAGAIN));
    after(1000);
    assert!(inet6::if_inet6(&Names::DEFAULT, false).unwrap().starts_with("fe80000000000000505400fffe123456 02 40 20 80     eth0\n"));
    // A solicitation from another node probing the same address, or an
    // advertisement of it, fails the detection.
    for conflict in [(ipv6::UNSPECIFIED, 135, vec![14, 1, 9, 9, 9, 9, 9, 9]), (OWN, 136, link_option(2, PEER_MAC))] {
        probing();
        let dst = if conflict.1 == 135 { ipv6::solicited_node(&OWN) } else { ipv6::ALL_NODES };
        arrive_icmp(conflict.0, dst, 255, neighbor(conflict.1, 0x20, OWN, &conflict.2));
        after(5000);
        assert!(inet6::if_inet6(&Names::DEFAULT, true).unwrap().contains(" 02 40 20 c8     eth0\n"), "IFA_F_DADFAILED");
        assert_eq!(send(&sk, &request(), Some(at(PEER, ETH)), None), Err(EADDRNOTAVAIL));
    }
    fresh();
}

#[test]
fn a_probe_the_device_refuses_is_sent_again() {
    let _serial = serial();
    OFFLINE.store(true, Ordering::Relaxed);
    inet6::refresh();
    net::REFUSE.store(true, Ordering::Relaxed);
    OFFLINE.store(false, Ordering::Relaxed);
    inet6::refresh();
    after(1000);
    after(1000);
    net::REFUSE.store(false, Ordering::Relaxed);
    assert_eq!(status(), Some(ndisc::Status::Tentative));
    frames();
    after(1000);
    assert_eq!(frames().len(), 1);
    after(1000);
    assert_eq!(status(), Some(ndisc::Status::Valid));
}

#[test]
fn solicitations_are_answered_only_when_valid() {
    let _serial = serial();
    fresh();
    let group = ipv6::solicited_node(&OWN);
    let good = neighbor(135, 0, OWN, &link_option(1, PEER_MAC));
    arrive_icmp(PEER, group, 255, good.clone());
    let sent = frames();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, PEER_MAC);
    let ip = Ipv6Packet::parse(&sent[0].1, Link::Ethernet(0)).unwrap();
    let Payload::Upper { next: ipv6::ICMPV6, message, .. } = ip.payload() else { panic!() };
    assert!(icmpv6::intact(&ip, message));
    assert_eq!((ip.src, ip.dst, ip.marks.hop_limit), (OWN, PEER, 255));
    assert_eq!(message[..5], [136, 0, message[2], message[3], 0x60], "solicited and override");
    assert_eq!((&message[8..24], &message[24..32]), (&OWN[..], &link_option(2, MAC)[..]));
    // Another node's duplicate address detection is told on the all-nodes group.
    arrive_icmp(ipv6::UNSPECIFIED, group, 255, neighbor(135, 0, OWN, &[]));
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0), (1, [0x33, 0x33, 0, 0, 0, 1]));
    assert_eq!(sent[0].1[40 + 4], 0x20, "override alone");
    // RFC 4861 7.1.1, one fault at a time.
    arrive_icmp(PEER, group, 254, good.clone());
    let mut code = good.clone();
    code[1] = 1;
    arrive_icmp(PEER, group, 255, code);
    arrive_icmp(PEER, group, 255, good[..23].to_vec());
    arrive_icmp(PEER, group, 255, neighbor(135, 0, group, &[]));
    arrive_icmp(PEER, group, 255, neighbor(135, 0, OWN, &[1, 0, 0, 0, 0, 0, 0, 0]));
    arrive_icmp(PEER, group, 255, neighbor(135, 0, OWN, &[1, 2, 0, 0, 0, 0, 0, 0]));
    arrive_icmp(PEER, group, 255, neighbor(135, 0, OWN, &[1]));
    arrive_icmp(PEER, group, 255, neighbor(135, 0, OWN, &link_option(1, [0xff; 6])));
    arrive_icmp(ipv6::UNSPECIFIED, OWN, 255, neighbor(135, 0, OWN, &[]));
    arrive_icmp(ipv6::UNSPECIFIED, group, 255, good.clone());
    let mut corrupt = sealed(PEER, group, good.clone());
    corrupt[2] ^= 1;
    arrive(PEER, group, ipv6::ICMPV6, 255, &corrupt);
    // RFC 6980: neighbor discovery is not fragmented, atomically either.
    let mut fragment = vec![58, 0, 0, 0, 0, 0, 0, 1];
    fragment.extend_from_slice(&sealed(PEER, group, good));
    arrive(PEER, group, 44, 255, &fragment);
    // A target that is not ours.
    arrive_icmp(PEER, group, 255, neighbor(135, 0, PEER, &[]));
    assert!(frames().is_empty());
}

#[test]
fn a_neighbor_is_resolved_then_confirmed_then_forgotten() {
    let _serial = serial();
    fresh();
    let sk = socket();
    for n in 1..=4 {
        assert_eq!(send(&sk, &numbered(n), Some(at(PEER, ETH)), None), Ok(15));
    }
    let sent = frames();
    assert_eq!(sent.len(), 1, "one solicitation for four packets");
    assert_eq!(sent[0].0, [0x33, 0x33, 0xff, 0, 0, 9]);
    assert_eq!(sent[0].1[40 + 24..40 + 32], link_option(1, MAC)[..]);
    // An unsolicited address for another target does not resolve this one.
    arrive_icmp(PEER, OWN, 255, neighbor(136, 0x60, GLOBAL, &link_option(2, PEER_MAC)));
    assert!(frames().is_empty());
    resolve_peer();
    let sent = frames();
    assert_eq!((sent.len(), numbers(&sent, PEER_MAC)), (3, vec![2, 3, 4]), "RFC 4861 7.2.2: a full queue drops the oldest");
    // Reachable for up to 45 s, then stale: used, and probed 5 s later.
    after(46_000);
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    assert_eq!(frames().len(), 1);
    after(4_999);
    assert!(frames().is_empty());
    after(1);
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0, sent[0].1[40]), (1, PEER_MAC, 135), "a unicast solicitation");
    // An answer without Override and with another address does not replace it.
    arrive_icmp(PEER, OWN, 255, neighbor(136, 0x40, PEER, &link_option(2, [2, 0, 0, 0, 0, 0x66])));
    send(&sk, &numbered(9), Some(at(PEER, ETH)), None).unwrap();
    assert_eq!(numbers(&frames(), PEER_MAC), [9]);
    for _ in 0..2 {
        after(1000);
        let sent = frames();
        assert_eq!((sent.len(), sent[0].0, sent[0].1[40]), (1, PEER_MAC, 135), "MAX_UNICAST_SOLICIT is 3");
    }
    after(1000);
    assert!(frames().is_empty());
    // Unconfirmed, it is resolved afresh.
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0), (1, [0x33, 0x33, 0xff, 0, 0, 9]));
}

/// Defect: TCP waited out the time for which a neighbor counts as reachable, and for its
/// check, when the neighbor had got another hardware address.
#[test]
fn a_neighbor_that_tcp_gets_no_answer_through_is_asked_at_once() {
    let _serial = serial();
    fresh();
    let sk = socket();
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    resolve_peer();
    frames();
    // Its answer is believed for five seconds, and it is asked once in a second.
    for (ms, ask) in [(4_999, 0), (1, 1), (0, 0)] {
        after(ms);
        inet6::doubt(&OWN, &PEER, None.into());
        after(0);
        let sent = frames();
        assert_eq!(sent.len(), ask);
        assert!(sent.iter().all(|sent| (sent.0, sent.1[40]) == (PEER_MAC, 135)));
    }
    let new = [2, 0, 0, 0, 0, 0x66];
    arrive_icmp(PEER, OWN, 255, neighbor(136, 0x60, PEER, &link_option(2, new)));
    send(&sk, &numbered(9), Some(at(PEER, ETH)), None).unwrap();
    assert_eq!(numbers(&frames(), new), [9]);
}

#[test]
fn a_flood_of_neighbors_does_not_displace_one_in_use() {
    let _serial = serial();
    fresh();
    let sk = socket();
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    resolve_peer();
    for n in 0..neighbors::KNOWN as u16 + 200 {
        let mut addr = PEER;
        let [high, low] = n.to_be_bytes();
        addr[13..].copy_from_slice(&[1, high, low]);
        arrive_icmp(addr, ipv6::solicited_node(&OWN), 255, neighbor(135, 0, OWN, &link_option(1, [2, 0, 0, 1, high, low])));
        // Strangers this host answers: a known one, and one it has to look for.
        arrive_icmp(addr, OWN, 64, echo(128, 5, b""));
        addr[13] = 2;
        arrive_icmp(addr, OWN, 64, echo(128, 5, b""));
    }
    frames();
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0, sent[0].1[40]), (1, PEER_MAC, 128));
}

#[test]
fn a_full_cache_keeps_a_resolution_in_progress_and_drops_the_oldest() {
    let _serial = serial();
    fresh();
    let sk = socket();
    let peer = |n: u16| {
        let mut addr = PEER;
        addr[14..].copy_from_slice(&(0x300 + n).to_be_bytes());
        addr
    };
    let mac = |n: u16| {
        let [high, low] = n.to_be_bytes();
        [2, 0, 0, 0, 3 + high, low]
    };
    let answer = |n: u16| {
        let options = link_option(2, mac(n));
        arrive_icmp(peer(n), OWN, 255, neighbor(136, 0x60, peer(n), &options));
    };
    // Fill the entries, each sent to and answered within one millisecond.
    let known = neighbors::KNOWN as u16;
    for n in 0..known {
        send(&sk, &request(), Some(at(peer(n), ETH)), None).unwrap();
        answer(n);
    }
    frames();
    for n in [100, 101] {
        send(&sk, &numbered(n), Some(at(peer(known + u16::from(n)), ETH)), None).unwrap();
    }
    frames();
    for n in [100, 101] {
        let late = known + u16::from(n);
        answer(late);
        assert_eq!(numbers(&frames(), mac(late)), [n]);
    }
    // The first two of them made room; the third is still known.
    send(&sk, &request(), Some(at(peer(2), ETH)), None).unwrap();
    assert_eq!(frames()[0].1[40], 128);
    send(&sk, &request(), Some(at(peer(0), ETH)), None).unwrap();
    assert_eq!(frames()[0].1[40], 135);
}

/// Host `n` of net `net`, on the link.
fn there(net: u8, n: u8) -> Addr {
    let mut addr = PEER;
    addr[14..].copy_from_slice(&[net, n]);
    addr
}

fn answer(addr: Addr) {
    let mac = [2, 0, 0, 0, addr[14], addr[15]];
    arrive_icmp(addr, OWN, 255, neighbor(136, 0x60, addr, &link_option(2, mac)));
}

fn questions(sent: &[([u8; 6], Vec<u8>)]) -> usize {
    sent.iter().filter(|(_, packet)| packet[40] == 135).count()
}

/// Defect: a program that looked for 254 neighbors found those among its first 16 alone, and
/// no other program reached a new one.
#[test]
fn a_sweep_finds_each_neighbor_that_is_there() {
    let _serial = serial();
    fresh();
    let sk = socket();
    let living = [7, 77, 130, 200, 254];
    for n in 1..=254 {
        send(&sk, &numbered(n), Some(at(there(4, n), ETH)), None).unwrap();
    }
    assert_eq!(questions(&frames()), 254);
    let other = socket();
    send(&other, &numbered(1), Some(at(there(5, 9), ETH)), None).unwrap();
    frames();
    for (addr, n) in living.map(|n| (there(4, n), n)).into_iter().chain([(there(5, 9), 1)]) {
        answer(addr);
        assert_eq!(numbers(&frames(), [2, 0, 0, 0, addr[14], addr[15]]), [n]);
    }
    set(&sk, IPV6_RECVERR, 1).unwrap();
    for asked in [249, 249, 0] {
        after(1_000);
        assert_eq!(questions(&frames()), asked);
    }
    assert_eq!(sk.common.take_error(), EHOSTUNREACH);
    assert_eq!(inet6::neighbors(Link::FIRST).unwrap().len(), 6);
    fresh();
}

/// Strangers whose packets are forwarded or answered take 64 places at most. One more of
/// them takes the place of the one that is asked for longest, a second after that was, and a
/// sender without a place hears at once that the host cannot be reached.
#[test]
fn neighbors_asked_for_by_strangers_leave_room() {
    use crate::net::{arp_pending::Forwarded, fragment6::Packets, neighbors, tcp, TxError};
    let _serial = serial();
    fresh();
    resolve_peer();
    let sk = socket();
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    resolve_peer();
    let from = |n: u8| ipv6::build(&PEER, &there(6, n), UNKNOWN, 64, &[n; 8]).unwrap();
    let forward = |n: u8| {
        let quote = || Some(Forwarded { quote: from(n), seen: None });
        inet6::pass_on(Link::FIRST, &there(6, n), Packets::one(from(n)), quote)
    };
    // Whom `PEER` hears of as unreachable.
    let told = || {
        let sent = frames();
        let told = sent.iter().filter(|(to, packet)| (*to, packet[40], packet[41]) == (PEER_MAC, 1, 3));
        told.map(|(_, packet)| packet[48 + 39]).collect::<Vec<_>>()
    };
    for n in 0..neighbors::ROOM_FOR_OTHERS as u8 {
        if n % 2 == 0 {
            assert_eq!(forward(n), Ok(()));
        } else {
            arrive_icmp(there(6, n), OWN, 64, echo(128, 5, b""));
        }
    }
    after(200);
    assert_eq!(told(), []);
    assert_eq!((forward(200), told()), (Err(TxError::NoHost), vec![200]));
    // An answer that is lost has nobody to tell.
    after(200);
    arrive_icmp(there(6, 201), OWN, 64, echo(128, 5, b""));
    assert_eq!(told(), []);
    after(600);
    assert_eq!((forward(202), told()), (Ok(()), vec![0]));
    assert_eq!(forward(203), Ok(()), "the place of an echo reply");
    assert_eq!(told(), []);

    // A socket has room all the same, until each place is taken.
    for n in 0..(neighbors::ROOM - neighbors::ROOM_FOR_OTHERS) as u8 {
        send(&sk, &request(), Some(at(there(7, n), ETH)), None).unwrap();
    }
    // It takes the place of the one of anybody's that is asked for longest.
    assert_eq!(send(&sk, &request(), Some(at(there(8, 0), ETH)), None), Ok(request().len()));
    assert_eq!(inet6::neighbors(Link::FIRST).unwrap().len(), neighbors::ROOM + 1, "with PEER");
    fresh();
    // With all of them just asked for, there is no place to take.
    for n in 0..=255 {
        send(&sk, &request(), Some(at(there(9, n), ETH)), None).unwrap();
    }
    assert_eq!(send(&sk, &request(), Some(at(there(8, 0), ETH)), None), Err(EHOSTUNREACH));
    // TCP hears it as from a router, and its connection goes on or gives up by that.
    tcp::ERRORS.lock().unwrap().clear();
    let syn = |flags: u8| {
        let mut segment = vec![0; 20];
        (segment[1], segment[3], segment[12], segment[13]) = (80, 81, 0x50, flags);
        inet6::output(&OWN, &there(8, 0), ipv6::TCP, 64.into(), &segment, inet6::Sender::Tcp)
    };
    assert_eq!((syn(0x02), syn(0x04)), (Ok(()), Ok(())));
    let errors = core::mem::take(&mut *tcp::ERRORS.lock().unwrap());
    let errors: Vec<_> = errors.iter().map(|(id, _, errno)| (id.remote_ip, id.remote_port, *errno)).collect();
    assert_eq!(errors, [(there(8, 0).into(), 81, EHOSTUNREACH)]);
    fresh();
}

#[test]
fn a_neighbor_that_never_answers_is_reported_unreachable() {
    let _serial = serial();
    fresh();
    let sk = socket();
    set(&sk, IPV6_RECVERR, 1).unwrap();
    set(&sk, IPV6_RECVPKTINFO, 1).unwrap();
    send(&sk, &request(), Some(at(PEER, ETH)), None).unwrap();
    after(1000);
    after(1000);
    assert_eq!(frames().len(), 3, "MAX_MULTICAST_SOLICIT");
    assert_eq!(sk.common.peek_error(), 0);
    after(1000);
    assert!(frames().is_empty());
    assert_eq!(sk.common.take_error(), EHOSTUNREACH);
    let (n, msg) = recv(&sk, 100, MSG_ERRQUEUE);
    assert_eq!(n, Ok(15));
    assert_eq!((&msg.data[..1], &msg.data[8..]), (&[128u8][..], &b"payload"[..]), "the message, header included");
    assert_eq!(msg.from, Some(at(PEER, ETH)));
    let messages = control(&msg);
    let mut info = OWN.to_vec();
    info.extend_from_slice(&ETH.to_ne_bytes());
    assert_eq!(messages[0], (41, 50, info), "the report came to this host's address");
    let (level, kind, data) = messages.last().unwrap();
    assert_eq!((*level, *kind, data.len()), (41, 25, 44));
    assert_eq!(data[..4], EHOSTUNREACH.to_ne_bytes());
    assert_eq!(data[4..8], [3, 1, 3, 0], "SO_EE_ORIGIN_ICMP6, address unreachable");
    assert_eq!(data[16..18], 10u16.to_ne_bytes());
    assert_eq!((&data[24..40], &data[40..44]), (&OWN[..], &ETH.to_ne_bytes()[..]));
    // Each waiting packet is reported, with `lo` down too, but not to a
    // socket without IPV6_RECVERR.
    net::LO_DOWN.store(true, Ordering::Relaxed);
    let quiet = socket();
    quiet.ops().connect(&quiet, &at(PEER, ETH), false).unwrap();
    for n in [7, 8] {
        send(&sk, &numbered(n), Some(at(PEER, ETH)), None).unwrap();
    }
    send(&quiet, &request(), None, None).unwrap();
    for _ in 0..3 {
        after(1000);
    }
    net::LO_DOWN.store(false, Ordering::Relaxed);
    for n in [7, 8] {
        assert_eq!(recv(&sk, 100, MSG_ERRQUEUE).1.data[7], n);
    }
    assert_eq!(recv(&quiet, 100, 0).0, Err(EAGAIN));
    sk.common.take_error();
}

#[test]
fn a_waiting_packet_over_a_lowered_mtu_does_not_leave() {
    let _serial = serial();
    fresh();
    let sk = socket();
    let mut big = numbered(1);
    big.resize(1400, 0);
    send(&sk, &big, Some(at(PEER, ETH)), None).unwrap();
    send(&sk, &numbered(2), Some(at(PEER, ETH)), None).unwrap();
    net::MTU.store(1280, Ordering::Relaxed);
    inet6::refresh();
    frames();
    resolve_peer();
    let sent = frames();
    net::MTU.store(1500, Ordering::Relaxed);
    assert_eq!(numbers(&sent, PEER_MAC), [2]);
}

#[test]
fn echo_requests_are_answered_on_the_link_and_errors_are_not() {
    let _serial = serial();
    fresh();
    resolve_peer();
    arrive_icmp(PEER, ipv6::solicited_node(&OWN), 255, neighbor(135, 0, OWN, &link_option(1, PEER_MAC)));
    frames();
    let reply = |dst: Addr| {
        arrive_icmp(PEER, dst, 64, echo(128, 5, b"abc"));
        let sent = frames();
        assert_eq!((sent.len(), sent[0].0), (1, PEER_MAC));
        let ip = Ipv6Packet::parse(&sent[0].1, Link::Ethernet(0)).unwrap();
        let Payload::Upper { next: ipv6::ICMPV6, message, .. } = ip.payload() else { panic!() };
        assert!(icmpv6::intact(&ip, message));
        assert_eq!((ip.src, ip.dst, ip.marks.hop_limit), (OWN, PEER, 64));
        assert_eq!((message[0], &message[4..]), (129, &echo(129, 5, b"abc")[4..]));
    };
    reply(OWN);
    reply(ipv6::ALL_NODES);
    // Sources and destinations no wire packet has, and other hosts' packets.
    for (src, dst) in [
        (ipv6::LOOPBACK, OWN), (PEER, ipv6::LOOPBACK), (OWN, OWN), (ipv6::UNSPECIFIED, OWN),
        (ipv6::ALL_NODES, OWN), (PEER, PEER), (PEER, GLOBAL), (GLOBAL, OWN),
        (PEER, ipv6::INTERFACE_ALL_NODES),
    ] {
        arrive_icmp(src, dst, 64, echo(128, 5, b"abc"));
        assert!(frames().is_empty(), "{src:?} to {dst:?}");
    }
    // To this host inside a frame to many (RFC 4443 2.4(e)).
    let request = ipv6::build(&PEER, &OWN, 58, 64, &sealed(PEER, OWN, echo(128, 5, b"abc"))).unwrap();
    inet6::receive(Link::FIRST, &[0x33, 0x33, 0, 0, 0, 1], &request);
    let mut corrupt = sealed(PEER, OWN, echo(128, 5, b"abc"));
    corrupt[9] ^= 1;
    arrive(PEER, OWN, 58, 64, &corrupt);
    arrive(PEER, OWN, 58, 64, &[128, 0, 0]);
    assert!(frames().is_empty());
    // An unknown protocol draws one Parameter Problem, not one per packet; a
    // multicast one is dropped.
    after(1000);
    arrive(PEER, ipv6::ALL_NODES, UNKNOWN, 64, &[0; 8]);
    assert!(frames().is_empty());
    for _ in 0..5 {
        arrive(PEER, OWN, UNKNOWN, 64, &[7; 1400]);
    }
    let sent = frames();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.len(), ipv6::MIN_MTU, "RFC 4443 2.4(c)");
    assert_eq!(sent[0].1[40..42], [4, 1]);
    assert_eq!(sent[0].1[44..48], 6u32.to_be_bytes());
    assert_eq!(sent[0].1[48 + 40..48 + 48], [7; 8], "the packet it answers");
    // An error draws no error (RFC 4443 2.4(e)); an echo request behind the
    // same option does.
    for (kind, answers) in [(1, 0), (137, 0), (128, 1)] {
        after(1000);
        let mut payload = vec![58, 0, 0xde, 4, 0, 0, 0, 0];
        payload.extend_from_slice(&sealed(PEER, OWN, echo(kind, 5, b"abc")));
        arrive(PEER, OWN, 60, 64, &payload);
        assert_eq!(frames().len(), answers, "type {kind}");
    }
    // A later fragment does not show whether it belongs to an error.
    after(1000);
    let mut payload = vec![44, 0, 0xde, 4, 0, 0, 0, 0, 58, 0, 0, 8, 0, 0, 0, 1];
    payload.extend_from_slice(&[128; 8]);
    arrive(PEER, OWN, 60, 64, &payload);
    assert!(frames().iter().all(|(_, packet)| packet[40] != 4), "no Parameter Problem");
    // Forged from this host's own address, an advertisement changes no entry.
    arrive_icmp(OWN, OWN, 255, neighbor(136, 0x60, PEER, &link_option(2, [2, 0, 0, 0, 0, 0x66])));
    reply(OWN);
}

#[test]
fn a_socket_pings_this_host_under_the_kernels_identifier() {
    let _serial = serial();
    fresh();
    assert_eq!(set_ping_groups(1, 0), Ok(()));
    assert_eq!(icmp6::open().err(), Some(EACCES), "icmp(7)'s ping_group_range decides here too");
    EUID.set(0);
    let sk = socket();
    let other = socket();
    assert_eq!(sk.ops().local_name(&sk), at(ipv6::UNSPECIFIED, 0));
    assert_eq!(send(&other, &request(), Some(at(ipv6::LOOPBACK, 0)), None), Ok(15));
    recv(&other, 100, 0).0.unwrap();
    for name in [IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT] {
        set(&sk, name, 1).unwrap();
    }
    for (dst, link, scope) in [(ipv6::LOOPBACK, Link::Loopback, 0), (OWN, Link::Ethernet(0), ETH)] {
        assert_eq!(send(&sk, &request(), Some(at(dst, scope)), None), Ok(15));
        let (n, msg) = recv(&sk, 100, 0);
        assert_eq!(n, Ok(15));
        assert_eq!((msg.data[0], &msg.data[8..]), (129, &b"payload"[..]));
        assert_eq!(msg.data[4..6], ident(&sk).to_be_bytes(), "the kernel's identifier, not the caller's");
        assert_eq!(msg.from, Some(at(dst, scope)));
        let mut info = dst.to_vec();
        info.extend_from_slice(&link.index().to_ne_bytes());
        assert_eq!(control(&msg), [(41, 50, info), (41, 52, 64i32.to_ne_bytes().to_vec())]);
        assert_eq!(recv(&other, 100, 0).0, Err(EAGAIN), "another socket's reply");
    }
    assert!(frames().is_empty(), "nothing left the host");
    assert_ne!(ident(&sk), ident(&other));
    // A reply forged on the link reaches only the identifier it names, and
    // not a connected socket when it comes from another peer.
    let named = ident(&sk);
    arrive_icmp(PEER, OWN, 9, echo(129, named, b"forged"));
    let (n, msg) = recv(&sk, 4, MSG_TRUNC);
    assert_eq!((n, msg.out_flags), (Ok(14), MSG_TRUNC));
    sk.ops().connect(&sk, &at(ipv6::LOOPBACK, 0), false).unwrap();
    arrive_icmp(PEER, OWN, 9, echo(129, named, b"forged"));
    assert_eq!(recv(&sk, 100, 0).0, Err(EAGAIN));
    // The all-nodes groups include this host.
    let sk = socket();
    for (group, sent) in [(ipv6::ALL_NODES, 1), (ipv6::INTERFACE_ALL_NODES, 0)] {
        send(&sk, &request(), Some(at(group, ETH)), None).unwrap();
        assert_eq!(recv(&sk, 100, 0).1.from, Some(at(OWN, ETH)));
        assert_eq!(frames().len(), sent, "an interface-local packet stays here (RFC 4291 2.7)");
    }
    set(&sk, IPV6_MULTICAST_LOOP, 0).unwrap();
    send(&sk, &request(), Some(at(ipv6::ALL_NODES, ETH)), None).unwrap();
    assert_eq!(recv(&sk, 100, 0).0, Err(EAGAIN));
    assert_eq!(frames()[0].1[7], 1, "IPV6_MULTICAST_HOPS defaults to 1");
}

#[test]
fn a_reply_to_the_loopback_address_comes_from_an_address_that_can_be_sent_to() {
    let _serial = serial();
    fresh();
    let sk = socket();
    sk.ops().bind(&sk, &at(ipv6::LOOPBACK, 0)).unwrap();
    set(&sk, IPV6_RECVPKTINFO, 1).unwrap();
    let mut to = at(OWN, ETH);
    for _ in 0..2 {
        assert_eq!(send(&sk, &request(), Some(to), None), Ok(15));
        let (n, msg) = recv(&sk, 100, 0);
        assert_eq!(n, Ok(15));
        // The reply arrives over `lo`, and its sender's zone is still eth0's
        // link (RFC 4007 section 8).
        let mut info = ipv6::LOOPBACK.to_vec();
        info.extend_from_slice(&1i32.to_ne_bytes());
        assert_eq!(control(&msg), [(41, 50, info)]);
        assert_eq!(msg.from, Some(at(OWN, ETH)));
        to = msg.from.unwrap();
    }
}

#[test]
fn sends_and_binds_refuse_what_linux_refuses() {
    let _serial = serial();
    fresh();
    let sk = socket();
    let to = |addr, scope| send(&sk, &request(), Some(at(addr, scope)), None);
    assert_eq!(send(&sk, &request(), None, None), Err(EDESTADDRREQ));
    let lo = || Some(at(ipv6::LOOPBACK, 0));
    for bad in [&b""[..], &request()[..7], &echo(129, 0, b""), &[128, 1, 0, 0, 0, 0, 0, 0]] {
        assert_eq!(send(&sk, bad, lo(), None), Err(EINVAL), "{bad:?}");
    }
    let v4 = SockAddr::Inet { addr: [127, 0, 0, 1], port: 0 };
    assert_eq!(send(&sk, &request(), Some(v4), None), Err(EAFNOSUPPORT));
    let mut mapped = [0; 16];
    mapped[10..].copy_from_slice(&[0xff, 0xff, 127, 0, 0, 1]);
    assert_eq!(to(mapped, 0), Err(EINVAL));
    assert_eq!(to(GLOBAL, 0), Err(ENETUNREACH));
    assert_eq!(to(ipv6::UNSPECIFIED, 0), Err(ENETUNREACH));
    // A link-local destination needs a link (ipv6(7)'s sin6_scope_id).
    for addr in [OWN, PEER, ipv6::ALL_NODES] {
        assert_eq!(to(addr, 0), Err(EINVAL));
        assert_eq!(to(addr, 1), Err(ENETUNREACH));
        assert_eq!(to(addr, 99), Err(ENETUNREACH));
    }
    // With fragments refused, the interface's MTU bounds a message.
    set(&sk, IPV6_DONTFRAG, 1).unwrap();
    let mut big = request();
    big.resize(1500 - 40, 0);
    assert_eq!(send(&sk, &big, Some(at(ipv6::ALL_NODES, ETH)), None), Ok(1460));
    big.push(0);
    assert_eq!(send(&sk, &big, Some(at(ipv6::ALL_NODES, ETH)), None), Err(EMSGSIZE));
    big.resize(65536 - 40, 0);
    assert_eq!(send(&sk, &big, lo(), None), Ok(65496));
    big.push(0);
    assert_eq!(send(&sk, &big, lo(), None), Err(EMSGSIZE));
    set(&sk, IPV6_DONTFRAG, 0).unwrap();
    // IPV6_PKTINFO.
    let info = |addr: Addr, index: i32| {
        let mut data = addr.to_vec();
        data.extend_from_slice(&index.to_ne_bytes());
        PktInfo6::parse(&data)
    };
    assert_eq!(PktInfo6::parse(&[0; 19]).err(), Some(EINVAL));
    assert_eq!(info(ipv6::UNSPECIFIED, 99).err(), Some(ENODEV));
    for (addr, index, result) in [
        (ipv6::UNSPECIFIED, 0, Ok(15)), (ipv6::LOOPBACK, 1, Ok(15)), (ipv6::LOOPBACK, 2, Err(EINVAL)),
        (GLOBAL, 0, Err(EINVAL)), (ipv6::UNSPECIFIED, 2, Err(ENETUNREACH)),
    ] {
        assert_eq!(send(&sk, &request(), lo(), info(addr, index).ok()), result, "{addr:?} {index}");
    }
    let scoped = |scope| send(&sk, &request(), Some(at(OWN, scope)), info(ipv6::UNSPECIFIED, 2).ok());
    assert_eq!((scoped(2), scoped(1)), (Ok(15), Err(EINVAL)));
    // RFC 3542 6.7 lets IPV6_PKTINFO name the link; Linux answered EINVAL.
    assert_eq!(scoped(0), Ok(15));

    let bind = |addr, scope| {
        let sk = socket();
        sk.ops().bind(&sk, &at(addr, scope)).map(|()| sk)
    };
    assert_eq!(bind(ipv6::ALL_NODES, ETH).err(), Some(EINVAL));
    assert_eq!(bind(mapped, 0).err(), Some(EINVAL));
    assert_eq!(bind(GLOBAL, 0).err(), Some(EADDRNOTAVAIL));
    assert_eq!(bind(OWN, 0).err(), Some(EINVAL));
    assert_eq!(bind(OWN, 1).err(), Some(EADDRNOTAVAIL));
    assert_eq!(bind(OWN, 99).err(), Some(ENODEV));
    assert_eq!(bind(PEER, ETH).err(), Some(EADDRNOTAVAIL));
    let own = bind(OWN, ETH).ok().unwrap();
    assert_eq!(own.ops().bind(&own, &at(OWN, ETH)), Err(EINVAL), "it binds once");
    assert!(matches!(own.ops().local_name(&own), SockAddr::Inet6 { addr: OWN, scope_id: ETH, port } if port != 0));
    assert_eq!(send(&own, &request(), lo(), None), Err(ENETUNREACH));
    assert_eq!(send(&own, &request(), Some(at(OWN, 0)), None), Ok(15), "the bound link is the destination's");
    let here = bind(ipv6::LOOPBACK, 0).ok().unwrap();
    assert_eq!(send(&here, &request(), Some(at(OWN, ETH)), None), Ok(15));
    assert_eq!(send(&here, &request(), Some(at(PEER, ETH)), None), Err(EINVAL), "::1 stays on this host");

    assert_eq!(sk.ops().peer_name(&sk), Err(ENOTCONN));
    assert_eq!(sk.ops().shutdown(&sk, 2), Err(ENOTCONN));
    assert_eq!(sk.ops().connect(&sk, &at(GLOBAL, 0), false), Err(ENETUNREACH));
    assert_eq!(sk.ops().connect(&sk, &at(ipv6::ALL_NODES, 0), false), Err(EINVAL));
    let port = |addr, port, scope_id| SockAddr::Inet6 { addr, port, scope_id };
    sk.ops().connect(&sk, &port(ipv6::UNSPECIFIED, 33, 0), false).unwrap();
    assert_eq!(sk.ops().peer_name(&sk), Ok(port(ipv6::LOOPBACK, 33, 0)), ":: is this host");
    sk.ops().connect(&sk, &port(OWN, 5, ETH), false).unwrap();
    assert_eq!(sk.ops().peer_name(&sk), Ok(port(OWN, 5, ETH)));
    assert_eq!(sk.ops().local_name(&sk), port(OWN, ident(&sk), ETH));
    sk.ops().connect(&sk, &SockAddr::Unspec, false).unwrap();
    assert_eq!(sk.ops().peer_name(&sk), Err(ENOTCONN));
}

#[test]
fn icmpv6_errors_reach_the_socket_whose_echo_they_quote() {
    let _serial = serial();
    fresh();
    // RFC 4443's types with the errno and, for a connected socket without
    // IPV6_RECVERR, whether Linux reported it.
    for (kind, code, errno, hard) in [
        (1, 0, ENETUNREACH, false), (1, 1, EACCES, true), (1, 2, EHOSTUNREACH, false),
        (1, 3, EHOSTUNREACH, false), (1, 4, ECONNREFUSED, true), (1, 5, EACCES, true),
        (1, 6, EACCES, true), (1, 7, EPROTO, true), (2, 0, EMSGSIZE, false),
        (3, 0, EHOSTUNREACH, false), (4, 1, EPROTO, true), (100, 0, EPROTO, false),
    ] {
        for recverr in [false, true] {
            let sk = socket();
            sk.ops().connect(&sk, &at(PEER, ETH), false).unwrap();
            set(&sk, IPV6_RECVERR, i32::from(recverr)).unwrap();
            let report = |ident: u16, src: Addr| {
                let mut message = vec![kind, code, 0, 0, 0, 0, 5, 0x14];
                let quoted = sealed(src, PEER, echo(128, ident, b"q"));
                message.extend_from_slice(&ipv6::build(&src, &PEER, 58, 1, &quoted).unwrap());
                arrive_icmp(PEER, OWN, 64, message);
            };
            report(ident(&sk) ^ 1, OWN);
            report(ident(&sk), PEER);
            assert_eq!(sk.common.peek_error(), 0, "another socket's, and another host's");
            report(ident(&sk), OWN);
            let expected = if recverr || hard { errno } else { 0 };
            assert_eq!(sk.common.take_error(), expected, "{kind}/{code} {recverr}");
            let (n, msg) = recv(&sk, 100, MSG_ERRQUEUE);
            if recverr {
                assert_eq!(n, Ok(9));
                assert_eq!(control(&msg)[0].2[8..12], 0x514u32.to_ne_bytes(), "ee_info: the MTU or pointer");
            } else {
                assert_eq!(n, Err(EAGAIN));
            }
        }
    }
    // An error goes to the source of the packet it quotes, so one from the wire
    // is not about a packet from ::1.
    let sk = socket();
    sk.ops().connect(&sk, &at(ipv6::LOOPBACK, 0), false).unwrap();
    let mut message = vec![1, 4, 0, 0, 0, 0, 0, 0];
    let quoted = sealed(ipv6::LOOPBACK, ipv6::LOOPBACK, echo(128, ident(&sk), b""));
    message.extend_from_slice(&ipv6::build(&ipv6::LOOPBACK, &ipv6::LOOPBACK, 58, 1, &quoted).unwrap());
    arrive_icmp(PEER, OWN, 64, message);
    assert_eq!(sk.common.take_error(), 0);
    // An unconnected socket hears only of packets this host sent, and not of a
    // quotation cut short, of another version, or of another protocol.
    let sk = socket();
    set(&sk, IPV6_RECVERR, 1).unwrap();
    send(&sk, &request(), Some(at(ipv6::LOOPBACK, 0)), None).unwrap();
    for (src, expected) in [(PEER, 0), (OWN, ENETUNREACH)] {
        let mut message = vec![1, 0, 0, 0, 0, 0, 0, 0];
        let quoted = sealed(src, PEER, echo(128, ident(&sk), b""));
        message.extend_from_slice(&ipv6::build(&src, &PEER, 58, 1, &quoted).unwrap());
        arrive_icmp(PEER, OWN, 64, message);
        assert_eq!(sk.common.take_error(), expected);
    }
    let quoted = ipv6::build(&OWN, &PEER, 58, 1, &sealed(OWN, PEER, echo(128, ident(&sk), b""))).unwrap();
    for (len, at, byte) in [(47, 0, 0x60), (48, 0, 0x45), (48, 6, ipv6::UDP), (48, 40, 129), (48, 5, 7), (0, 0, 0)] {
        let mut bytes = quoted.clone();
        if byte != 0 {
            bytes[at] = byte;
        }
        let mut message = vec![1, 0, 0, 0, 0, 0, 0, 0];
        message.extend_from_slice(&bytes[..len]);
        arrive_icmp(PEER, OWN, 64, message);
        assert_eq!(sk.common.take_error(), 0, "{len} {at} {byte}");
    }
}

#[test]
fn ipv6_options_keep_linuxs_ranges_and_the_rest_are_refused() {
    let _serial = serial();
    // No router gave a hop limit.
    fresh();
    let sk = socket();
    assert_eq!((get(&sk, IPV6_UNICAST_HOPS), get(&sk, IPV6_MULTICAST_HOPS)), (Ok(64), Ok(1)));
    for name in [IPV6_UNICAST_HOPS, IPV6_MULTICAST_HOPS] {
        let default = get(&sk, name).unwrap();
        for (value, result) in [(0, Ok(())), (255, Ok(())), (256, Err(EINVAL)), (-2, Err(EINVAL))] {
            assert_eq!(set(&sk, name, value), result);
        }
        assert_eq!(get(&sk, name), Ok(255));
        set(&sk, name, -1).unwrap();
        assert_eq!(get(&sk, name), Ok(default));
        assert_eq!(opts::setsockopt(&sk, 41, name, &[1]), Err(EINVAL), "an int, not a byte");
    }
    for (name, default) in [(IPV6_RECVERR, 0), (IPV6_RECVPKTINFO, 0), (IPV6_RECVHOPLIMIT, 0), (IPV6_RECVTCLASS, 0), (IPV6_V6ONLY, 0)] {
        assert_eq!(get(&sk, name), Ok(default));
        for (value, stored) in [(0, 0), (7, 1)] {
            set(&sk, name, value).unwrap();
            assert_eq!(get(&sk, name), Ok(stored));
        }
    }
    assert_eq!((set(&sk, IPV6_MULTICAST_LOOP, 2), get(&sk, IPV6_MULTICAST_LOOP)), (Err(EINVAL), Ok(1)));
    assert_eq!((set(&sk, IPV6_MULTICAST_IF, 7), set(&sk, IPV6_MULTICAST_IF, -1)), (Err(ENODEV), Err(ENODEV)));
    set(&sk, IPV6_MULTICAST_IF, 2).unwrap();
    assert_eq!(get(&sk, IPV6_MULTICAST_IF), Ok(2));
    // RFC 3542 section 6.5: 0 to 255, and -1 for the default of 0.
    for (value, result, stored) in [(0xb8, Ok(()), 0xb8), (256, Err(EINVAL), 0xb8), (-1, Ok(()), 0)] {
        assert_eq!((set(&sk, IPV6_TCLASS, value), get(&sk, IPV6_TCLASS)), (result, Ok(stored)));
    }
    // A group is set and not read, and a raw socket's options are its own.
    for name in [IPV6_JOIN_GROUP, IPV6_LEAVE_GROUP] {
        assert_eq!((set(&sk, name, 1), get(&sk, name)), (Err(EINVAL), Err(ENOPROTOOPT)));
    }
    assert_eq!((set(&sk, IPV6_CHECKSUM, 2), get(&sk, IPV6_CHECKSUM)), (Err(ENOPROTOOPT), Err(ENOPROTOOPT)));
    // An IPv4 socket refuses them, and this one refuses IPv4's options.
    let v4 = endpoint();
    assert_eq!(opts::setsockopt(&v4, 41, IPV6_UNICAST_HOPS, &[0; 4]), Err(ENOPROTOOPT));
    assert_eq!(opts::setsockopt(&sk, 0, IP_TTL, &[1; 4]), Err(ENOPROTOOPT));
    // SO_BINDTODEVICE names the link a link-local destination lacks.
    fresh();
    opts::setsockopt(&sk, SOL_SOCKET, SO_BINDTODEVICE, b"eth0").unwrap();
    assert_eq!(send(&sk, &request(), Some(at(OWN, 0)), None), Ok(15));
    assert_eq!(send(&sk, &request(), Some(at(OWN, 1)), None), Err(EINVAL));
    assert_eq!(send(&sk, &request(), Some(at(ipv6::LOOPBACK, 0)), None), Err(ENETUNREACH));
}

#[test]
fn a_refused_allocation_is_an_error_and_not_a_panic() {
    let _serial = serial();
    fresh();
    resolve_peer();
    let sk = socket();
    let data = request();
    // To an unresolved neighbor, to a resolved one, and to this host.
    for dst in [PEER, PEER, OWN] {
        for nth in 0.. {
            let dest = Some(at(dst, ETH));
            let (sent, failed) = fail_alloc::fail_nth(nth, || send(&sk, &data, dest, None));
            if !failed {
                assert_eq!(sent, Ok(15));
                break;
            }
            // Replies and copies this host cannot hold are lost, as on a wire.
            assert!(matches!(sent, Err(ENOBUFS) | Ok(15)), "{sent:?}");
        }
        resolve_peer();
    }
    let (text, _) = fail_alloc::fail_nth(0, || inet6::if_inet6(&Names::DEFAULT, true));
    assert_eq!(text, Err(ENOMEM));
}
