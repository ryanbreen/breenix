//! What ip(7) and raw(7) give a socket of IPv4: options, groups, and packets of
//! any protocol. The bytes and the errors are those of Linux's kernel, seen from
//! outside, with this harness's addresses.
use super::tests::serial;
use super::*;
use crate::errno::*;
use crate::net::interface::Link;
use crate::net::ip_options::Options;
use crate::net::ipv4::{internet_checksum, Ipv4Packet, PROTOCOL_ICMP, PROTOCOL_TCP, PROTOCOL_UDP};
use crate::net::{igmp, nd_timer, tcp, NOW_MS, SENT};
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::icmp;
use crate::socket::object::{OptBuf, Socket};
use crate::socket::opts::*;
use std::sync::atomic::Ordering;

const LO: [u8; 4] = [127, 0, 0, 1];
const HOST: [u8; 4] = [10, 0, 2, 15];
const PEER: [u8; 4] = [10, 0, 2, 2];
const FAR: [u8; 4] = [203, 0, 113, 1];
const GROUP: [u8; 4] = [239, 1, 1, 1];
const SOCK_RAW: u16 = 3;

fn inet(addr: [u8; 4], port: u16) -> SockAddr {
    SockAddr::Inet { addr, port }
}

fn set(sk: &Arc<Socket>, name: i32, value: &[u8]) -> Result<(), i32> {
    setsockopt(sk, IPPROTO_IP, name, value)
}

fn get(sk: &Arc<Socket>, name: i32) -> Result<Vec<u8>, i32> {
    let mut out = OptBuf::new();
    getsockopt(sk, IPPROTO_IP, name, &mut out)?;
    Ok(out.bytes[..out.len].to_vec())
}

fn arrive(packet: &[u8]) {
    let frame = net::ethernet::EthernetFrame {
        src_mac: [1; 6],
        dst_mac: [2; 6],
        ethertype: net::ethernet::ETHERTYPE_IPV4,
        payload: packet,
    };
    net::ipv4::handle_ipv4(&frame, &Ipv4Packet::parse(packet).unwrap());
}

/// What is sent to the wire while `f` runs.
fn sent(f: impl FnOnce()) -> Vec<Vec<u8>> {
    *SENT.lock().unwrap() = Some(Vec::new());
    f();
    SENT.lock().unwrap().take().unwrap()
}

/// `start`, and zeros up to `len` bytes.
fn padded(start: &[u8], len: usize) -> Vec<u8> {
    let mut bytes = start.to_vec();
    bytes.resize(len, 0);
    bytes
}

#[test]
fn ip_options_are_checked_and_padded() {
    let _serial = serial();
    let sk = endpoint();
    let stamps = |pointer, flags| padded(&[68, 8, pointer, flags], 8);
    let good: [(&[u8], &[u8]); 8] = [
        (&padded(&[7, 39, 4], 39), &padded(&[7, 39, 4], 40)),
        (&[7, 7, 8, 0, 0, 0, 0], &[7, 7, 8, 0, 0, 0, 0, 0]),
        (&stamps(5, 0x10), &stamps(5, 0x10)),
        (&[1, 131, 7, 4, 10, 9, 0, 2], &[1, 131, 7, 4, 10, 9, 0, 2]),
        (&[148, 4, 0, 0], &[148, 4, 0, 0]),
        (&[0, 9, 9, 9], &[0; 4]),
        (&[1], &[1, 0, 0, 0]),
        (&[], &[]),
    ];
    for (value, kept) in good {
        assert_eq!(set(&sk, IP_OPTIONS, value), Ok(()), "{value:?}");
        assert_eq!(get(&sk, IP_OPTIONS).unwrap(), kept);
    }
    let route = [131, 7, 4, 10, 9, 0, 2];
    let bad: [&[u8]; 9] = [
        &[7, 39, 4],
        &[7],
        &padded(&[7, 7, 3], 8),
        &padded(&[7, 7, 5], 8),
        &padded(&[7, 2], 4),
        &stamps(4, 0),
        &[131, 7, 8, 10, 9, 0, 2, 0],
        &[&route[..], &route].concat(),
        &[0; 41],
    ];
    for value in bad {
        assert_eq!(set(&sk, IP_OPTIONS, value), Err(EINVAL), "{value:?}");
    }
    EUID.set(1000);
    let sets = [&[7, 7, 4, 0, 0, 0, 0][..], &[148, 4, 0, 0], &[99, 4, 0, 0], &route].map(|value| set(&sk, IP_OPTIONS, value));
    EUID.set(0);
    assert_eq!(sets, [Ok(()), Ok(()), Err(EINVAL), Err(EPERM)]);
}

#[test]
fn a_packets_options_record_its_way() {
    let own = |addr: [u8; 4]| addr == HOST;
    let options = |bytes: &[u8]| Options::parse(bytes, true).unwrap();
    // The record of the route: sent, arrived at the other end, and returned.
    let there = options(&padded(&[7, 15, 4], 15)).leaving(HOST, PEER, own, 1);
    assert_eq!(there.bytes(), padded(&[7, 15, 8, 10, 0, 2, 15], 16));
    let back = there.arrived(PEER, |addr| addr == PEER, 2).returned().leaving(PEER, HOST, own, 2);
    assert_eq!(back.bytes(), [7, 15, 16, 10, 0, 2, 15, 10, 0, 2, 2, 10, 0, 2, 2, 0]);
    assert_eq!(back.arrived(HOST, own, 3), back, "it is full");
    // Times, with the address, and where the sender asks for them.
    let time = |bytes: &[u8]| options(bytes).leaving(HOST, PEER, own, 0x0102_0304).bytes().to_vec();
    assert_eq!(time(&padded(&[68, 8, 5, 0], 8)), [68, 8, 9, 0, 1, 2, 3, 4]);
    assert_eq!(time(&padded(&[68, 12, 5, 1], 12)), [68, 12, 13, 1, 10, 0, 2, 15, 1, 2, 3, 4]);
    let asked = |addr: [u8; 4]| [&[68, 12, 5, 3][..], &addr, &[0; 4]].concat();
    assert_eq!(time(&asked(HOST)), [68, 12, 13, 3, 10, 0, 2, 15, 1, 2, 3, 4]);
    assert_eq!(time(&asked(PEER)), asked(PEER));
    // A host that found no room is counted, as far as there is room for that.
    let full = options(&[68, 4, 5, 0xe0]);
    assert_eq!(full.arrived(HOST, own, 1).arrived(HOST, own, 1).bytes(), [68, 4, 5, 0xf0]);
    // A source route has the rest of the way.
    let route = options(&[1, 131, 11, 4, 10, 9, 0, 2, 10, 9, 0, 1]);
    assert_eq!(route.first_hop(PEER), [10, 9, 0, 2]);
    assert_eq!(route.leaving(HOST, PEER, own, 0).bytes(), [1, 131, 11, 4, 10, 9, 0, 1, 10, 0, 2, 2]);
    // Fragments after the first have the options that each of them needs.
    let both = options(&[7, 7, 4, 0, 0, 0, 0, 1, 148, 4, 0, 0]);
    assert_eq!(both.later().bytes(), [1, 1, 1, 1, 1, 1, 1, 1, 148, 4, 0, 0]);
}

#[test]
fn a_ping_gets_the_record_of_its_route() {
    let _serial = serial();
    let raw = icmp::open(SOCK_RAW, PROTOCOL_ICMP.into()).unwrap();
    raw.ops().connect(&raw, &inet(LO, 0), false).unwrap();
    set(&raw, IP_OPTIONS, &padded(&[7, 39, 4], 39)).unwrap();
    for name in [IP_RECVOPTS, IP_RETOPTS, IP_RECVTOS] {
        set(&raw, name, &[1]).unwrap();
    }
    set(&raw, IP_TOS, &[0x28]).unwrap();
    let mut echo = vec![8, 0, 0, 0, 0, 9, 0, 1];
    let checksum = internet_checksum(&echo).to_be_bytes();
    echo[2..4].copy_from_slice(&checksum);
    send(&raw, &echo, None).unwrap();
    let replies: Vec<_> = (0..2).map(|_| recv(&raw, 100, 0).1).collect();
    let reply = replies.iter().find(|msg| msg.data[60] == 0).unwrap();
    // Out, in, back, and in again.
    let record = padded(&[&[7, 39, 20][..], &LO, &LO, &LO, &LO].concat(), 40);
    assert_eq!((reply.data[1], &reply.data[20..60]), (0x28, &record[..]));
    let told: Vec<_> = reply.control.iter().map(|c| (c.level, c.kind, c.data().to_vec())).collect();
    assert_eq!(told, [(0, IP_TOS, vec![0x28]), (0, IP_RECVOPTS, record.clone()), (0, IP_RETOPTS, record)]);
    // A stranger may not choose the way through this host.
    let route = Options::parse(&[1, 131, 7, 8, 10, 0, 2, 15], true);
    assert_eq!(route, Err(EINVAL), "nor may a program say that it was gone");
    let mut packet = Ipv4Packet::try_build(PEER, HOST, PROTOCOL_ICMP, 61, &[&[0; 8][..], &echo].concat()).unwrap();
    packet[0] = 0x47;
    packet[20..28].copy_from_slice(&[1, 131, 7, 8, 10, 0, 2, 15]);
    packet[10..12].fill(0);
    let checksum = internet_checksum(&packet[..28]).to_be_bytes();
    packet[10..12].copy_from_slice(&checksum);
    let any = icmp::open(SOCK_RAW, PROTOCOL_ICMP.into()).unwrap();
    assert!(sent(|| arrive(&packet)).is_empty());
    assert_eq!(recv(&any, 100, 0).0, Err(EAGAIN));
}

/// The groups in the report `packet`, with what it says of each.
fn reported(packet: &[u8]) -> Vec<(u8, [u8; 4])> {
    assert_eq!((&packet[..2], packet[8], packet[9]), (&[0x46, 0xc0][..], 1, 2));
    assert_eq!(packet[16..25], [224, 0, 0, 22, 148, 4, 0, 0, 0x22]);
    assert_eq!(internet_checksum(&packet[24..]), 0);
    packet[32..].chunks(8).map(|record| (record[0], record[4..].try_into().unwrap())).collect()
}

#[test]
fn a_group_is_joined_told_of_and_heard() {
    let _serial = serial();
    let request = |group: [u8; 4], at: [u8; 4], index: i32| [&group[..], &at, &index.to_ne_bytes()].concat();
    let (sk, port) = (endpoint(), 45410);
    for (request, error) in [
        (request(GROUP, [0; 4], 77), ENODEV),
        (request(GROUP, FAR, 0), ENODEV),
        (request(HOST, [0; 4], 0), EINVAL),
        (request(GROUP, [0; 4], 0)[..7].to_vec(), EINVAL),
    ] {
        assert_eq!(set(&sk, IP_ADD_MEMBERSHIP, &request), Err(error), "{request:?}");
    }
    let hears = |sk: &Arc<Socket>| recv(sk, 8, 0).0 == Ok(1);
    let [any, group, own] = [[0; 4], GROUP, HOST].map(|addr| {
        let sk = endpoint();
        sk.common.with_opts(|o| o.reuseaddr = true);
        sk.ops().bind(&sk, &inet(addr, port)).unwrap();
        sk
    });
    // Nobody here is in it yet.
    let first = sent(|| {
        let _ = send(&sk, b"x", Some(inet(GROUP, port)));
    });
    assert_eq!((first.len(), first[0][8]), (1, 1), "it stays on the link");
    assert_eq!([&any, &group, &own].map(hears), [false; 3]);
    // Two reports of its coming, and two of its going.
    let whole = request(GROUP, HOST, 0);
    let reports = sent(|| {
        set(&sk, IP_ADD_MEMBERSHIP, &whole).unwrap();
        NOW_MS.fetch_add(1_000, Ordering::Relaxed);
        nd_timer::run();
        nd_timer::run();
    });
    assert_eq!(reports.iter().map(|report| reported(report)).collect::<Vec<_>>(), [[(4, GROUP)], [(4, GROUP)]]);
    assert_eq!(set(&sk, IP_ADD_MEMBERSHIP, &whole), Err(EADDRINUSE));
    assert!(igmp::listens(Link::FIRST, &[1, 0, 0x5e, 1, 1, 1]) && !igmp::listens(Link::FIRST, &[1, 0, 0x5e, 1, 1, 2]));
    // Every socket bound to receive it has it, whoever joined.
    let hello = || drop(sent(|| assert_eq!(send(&sk, b"x", Some(inet(GROUP, port))), Ok(1))));
    hello();
    assert_eq!([&any, &group, &own].map(hears), [true, true, false]);
    set(&any, IP_MULTICAST_ALL, &0i32.to_ne_bytes()).unwrap();
    hello();
    assert_eq!([&any, &group].map(hears), [false, true]);
    set(&sk, IP_MULTICAST_LOOP, &[0]).unwrap();
    hello();
    assert!(!hears(&group));
    // Its members answer a query, and none by a broadcast's sender.
    let query = [0x11, 10, 0, 0, 0, 0, 0, 0, 2, 125, 0, 0];
    let mut query = query.to_vec();
    let checksum = internet_checksum(&query).to_be_bytes();
    query[2..4].copy_from_slice(&checksum);
    let answers = sent(|| {
        arrive(&Ipv4Packet::try_build(PEER, [224, 0, 0, 1], 2, 1, &query).unwrap());
        NOW_MS.fetch_add(1_000, Ordering::Relaxed);
        nd_timer::run();
    });
    assert_eq!(answers.iter().map(|report| reported(report)).collect::<Vec<_>>(), [[(2, GROUP)]]);
    let gone = sent(|| drop(sk));
    assert_eq!(reported(&gone[0]), [(3, GROUP)]);
    assert!(!igmp::joined(Link::Ethernet(0), GROUP));
    // A socket is in twenty groups at most.
    let many = endpoint();
    let joins: Vec<_> = sent_with(|| (0..21).map(|n| set(&many, IP_ADD_MEMBERSHIP, &request([239, 9, 9, n], HOST, 0))).collect());
    assert!(joins[..20].iter().all(Result::is_ok) && joins[20] == Err(ENOBUFS));
    sent(|| {
        drop(many);
        NOW_MS.fetch_add(1_000, Ordering::Relaxed);
        nd_timer::run();
    });
}

fn sent_with<R>(f: impl FnOnce() -> R) -> R {
    let mut result = None;
    sent(|| result = Some(f()));
    result.unwrap()
}

#[test]
fn a_raw_socket_sends_and_sees_any_protocol() {
    let _serial = serial();
    tcp::SEGMENTS.lock().unwrap().clear();
    assert_eq!(super::icmp_checks::unprivileged(|| icmp::open(SOCK_RAW, 6).err()), Some(EPERM));
    let raw = icmp::open(SOCK_RAW, PROTOCOL_TCP.into()).unwrap();
    let other = icmp::open(SOCK_RAW, 253).unwrap();
    assert_eq!(raw.ops().local_name(&raw), inet([0; 4], 6));
    set(&raw, IP_TTL, &3i32.to_ne_bytes()).unwrap();
    let out = sent(|| assert_eq!(send(&raw, &[7; 20], Some(inet(FAR, 80))), Ok(20)));
    assert_eq!((out[0][8], out[0][9], &out[0][12..20], &out[0][20..]), (3, 6, &[10, 0, 2, 15, 203, 0, 113, 1][..], &[7; 20][..]));
    // It sees a segment beside TCP, header and all.
    let packet = Ipv4Packet::try_build(FAR, HOST, PROTOCOL_TCP, 61, &[9; 20]).unwrap();
    arrive(&packet);
    assert_eq!(recv(&raw, 100, 0).1.data, packet);
    assert_eq!(tcp::SEGMENTS.lock().unwrap().as_slice(), [vec![9; 20]]);
    assert_eq!(recv(&other, 100, 0).0, Err(EAGAIN));
    // An error about its packet.
    set(&raw, IP_RECVERR, &[1]).unwrap();
    let mut message = [&[11, 0, 0, 0, 0, 0, 0, 0][..], &out[0]].concat();
    let checksum = internet_checksum(&message).to_be_bytes();
    message[2..4].copy_from_slice(&checksum);
    arrive(&Ipv4Packet::try_build(PEER, HOST, PROTOCOL_ICMP, 61, &message).unwrap());
    let (n, told) = recv(&raw, 100, 0x2000);
    assert_eq!((n, told.from), (Ok(20), Some(inet(FAR, 0))));
    // A protocol that nobody takes draws an error; one with a socket does not.
    // The errors come no faster than a limit allows.
    time::TICKS.fetch_add(1_000, Ordering::Relaxed);
    let unknown = |protocol| sent(|| arrive(&Ipv4Packet::try_build(PEER, HOST, protocol, 61, &[1; 20]).unwrap()));
    assert_eq!(unknown(254)[0][20..22], [3, 2]);
    assert!(unknown(253).is_empty());
    // Nor does one that is for another host's packets speak for the protocol.
    other.ops().connect(&other, &inet(FAR, 0), false).unwrap();
    time::TICKS.fetch_add(1_000, Ordering::Relaxed);
    assert_eq!(unknown(253)[0][20..22], [3, 2]);
}

/// A raw socket that opens or closes on another processor costs TCP and UDP no
/// packet from the wire, and itself none.
#[test]
fn a_held_list_of_raw_sockets_loses_no_packet() {
    let _serial = serial();
    tcp::SEGMENTS.lock().unwrap().clear();
    let raw = icmp::open(SOCK_RAW, PROTOCOL_UDP.into()).unwrap();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet(HOST, 45411)).unwrap();
    let datagram = net::udp::try_build_udp_packet(PEER, HOST, 53, 45411, b"answer").unwrap();
    for (protocol, message) in [(PROTOCOL_UDP, &datagram[..]), (PROTOCOL_TCP, &[9; 20])] {
        let packet = Ipv4Packet::try_build(PEER, HOST, protocol, 61, message).unwrap();
        while_held(icmp::hold_raw_registry_for_test, || arrive(&packet));
    }
    assert_eq!((recv(&sk, 100, 0).1.data, recv(&raw, 100, 0).0), (b"answer".to_vec(), Ok(34)));
    assert_eq!(tcp::SEGMENTS.lock().unwrap().as_slice(), [vec![9; 20]]);
}

/// Another thread that leaves the group while this one joins it finds it in the
/// socket's list and the host's, or in neither: the host does not stay in it.
#[test]
fn a_group_left_while_it_is_joined_is_gone() {
    let _serial = serial();
    let sk = endpoint();
    let request = [&GROUP[..], &[0; 4], &Link::Loopback.index().to_ne_bytes()].concat();
    let (leaver, same) = (sk.clone(), request.clone());
    let leave = move || {
        let _ = set(&leaver, IP_DROP_MEMBERSHIP, &same);
    };
    masked::with_pauses(leave, || set(&sk, IP_ADD_MEMBERSHIP, &request)).unwrap();
    assert_eq!(set(&sk, IP_DROP_MEMBERSHIP, &request), Err(EADDRNOTAVAIL));
    assert!(!igmp::joined(Link::Loopback, GROUP));
}

#[test]
fn a_raw_socket_may_write_the_header() {
    let _serial = serial();
    let raw = icmp::open(SOCK_RAW, 255).unwrap();
    assert_eq!(get(&raw, IP_HDRINCL).unwrap(), 1i32.to_ne_bytes());
    let tcp = icmp::open(SOCK_RAW, 6).unwrap();
    assert_eq!(get(&tcp, IP_HDRINCL).unwrap(), 0i32.to_ne_bytes());
    assert_eq!(set(&endpoint(), IP_HDRINCL, &[1]), Err(ENOPROTOOPT));
    let mut packet = Ipv4Packet::try_build([0; 4], FAR, 6, 5, b"hello").unwrap();
    (packet[2], packet[3], packet[4], packet[5], packet[10]) = (0, 0, 0, 0, 99);
    let out = sent(|| assert_eq!(send(&raw, &packet, Some(inet(FAR, 0))), Ok(25)));
    let sent = Ipv4Packet::parse(&out[0]).unwrap();
    assert_eq!((sent.src_ip, sent.ttl, sent.total_length, sent.payload), (HOST, 5, 25, &b"hello"[..]));
    assert_eq!(internet_checksum(sent.header), 0);
    for bad in [&packet[..19], &[0x44; 30], &[0x4f; 30]] {
        assert_eq!(send(&raw, bad, Some(inet(FAR, 0))), Err(EINVAL));
    }
}

#[test]
fn a_socket_may_be_kept_to_its_links() {
    let _serial = serial();
    let sk = endpoint();
    let option = |name, value: i32| setsockopt(&sk, SOL_SOCKET, name, &value.to_ne_bytes());
    option(SO_DONTROUTE, 1).unwrap();
    assert_eq!(send(&sk, b"x", Some(inet(FAR, 9))), Err(ENETUNREACH));
    assert_eq!(send(&sk, b"x", Some(inet(PEER, 9))), Ok(1));
    option(SO_DONTROUTE, 0).unwrap();
    assert_eq!(send(&sk, b"x", Some(inet(FAR, 9))), Ok(1));
    EUID.set(1000);
    let refused = [(SO_MARK, 1), (SO_PRIORITY, 7), (SO_DEBUG, 1), (SO_PRIORITY, 6)].map(|(name, value)| option(name, value));
    EUID.set(0);
    assert_eq!(refused, [Err(EPERM), Err(EPERM), Err(EACCES), Ok(())]);
}

/// IP_TRANSPARENT: a socket at another host's address sends from it, to this host too.
#[test]
fn a_transparent_socket_may_be_at_another_hosts_address() {
    let _serial = serial();
    let other = [198, 51, 100, 77];
    let on = 1i32.to_ne_bytes();
    let bind = |sk: &Arc<Socket>, addr| sk.ops().bind(sk, &inet(addr, 0));
    let sk = endpoint();
    EUID.set(1000);
    let refused = [set(&sk, IP_TRANSPARENT, &on), set(&sk, IP_TRANSPARENT, &[1]), set(&sk, IP_TRANSPARENT, &[])];
    let off = set(&sk, IP_TRANSPARENT, &[0; 4]);
    EUID.set(0);
    assert_eq!((refused, off), ([Err(EPERM), Err(EPERM), Err(EINVAL)], Ok(())));
    assert_eq!(get(&sk, IP_TRANSPARENT).unwrap(), 0i32.to_ne_bytes());
    assert_eq!(bind(&sk, other), Err(EADDRNOTAVAIL));

    set(&sk, IP_TRANSPARENT, &on).unwrap();
    assert_eq!(get(&sk, IP_TRANSPARENT).unwrap(), on);
    bind(&sk, other).unwrap();
    let SockAddr::Inet { addr, port } = sk.ops().local_name(&sk) else { panic!() };
    assert_eq!(addr, other);
    let out = sent(|| assert_eq!(send(&sk, b"x", Some(inet(FAR, 9))), Ok(1)));
    assert_eq!(Ipv4Packet::parse(&out[0]).unwrap().src_ip, other);
    let here = endpoint();
    bind(&here, LO).unwrap();
    assert_eq!(send(&sk, b"here", Some(here.ops().local_name(&here))), Ok(4));
    let (n, msg) = recv(&here, 2000, 0);
    assert_eq!((n, msg.from), (Ok(4), Some(inet(other, port))));

    // Without it, the address is one that this host does not have.
    set(&sk, IP_TRANSPARENT, &[0]).unwrap();
    assert_eq!(send(&sk, b"x", Some(inet(FAR, 9))), Err(EADDRNOTAVAIL));

    let raw = icmp::open(SOCK_RAW, 1).unwrap();
    assert_eq!(bind(&raw, other), Err(EADDRNOTAVAIL));
    set(&raw, IP_TRANSPARENT, &on).unwrap();
    assert_eq!(bind(&raw, other), Ok(()));
}

/// 127.255.255.255 is a broadcast address too: a socket asks for the right to send
/// there, a socket bound to one address does not hear it, and no echo is answered.
#[test]
fn los_broadcast_address_is_one() {
    let _serial = serial();
    let all = [127, 255, 255, 255];
    let port = 7777;
    let sk = endpoint();
    assert_eq!(send(&sk, b"x", Some(inet(all, port))), Err(EACCES));
    assert_eq!(sk.ops().connect(&sk, &inet(all, port), true), Err(EACCES));
    let [any, own] = [[0; 4], LO].map(|addr| {
        let sk = endpoint();
        sk.common.with_opts(|o| o.reuseaddr = true);
        sk.ops().bind(&sk, &inet(addr, port)).unwrap();
        sk
    });
    sk.common.with_opts(|o| o.broadcast = true);
    assert_eq!(send(&sk, b"x", Some(inet(all, port))), Ok(1));
    assert_eq!([&any, &own].map(|sk| recv(sk, 8, 0).0.is_ok()), [true, false]);
    let before = net::ICMP_OUTPUT.load(Ordering::Relaxed);
    let echo = net::icmp::IcmpPacket::echo_request(1, 1, b"x");
    net::ip_output_as(LO, all, PROTOCOL_ICMP, 64, &echo, 0).unwrap();
    assert_eq!(net::ICMP_OUTPUT.load(Ordering::Relaxed) - before, 1, "an echo to all was answered");
}
