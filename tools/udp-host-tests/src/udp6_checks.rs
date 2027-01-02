//! UDP over IPv6 through the kernel's own files (RFC 768, RFC 8200 section
//! 8.1, udp(7), ipv6(7), and RFC 3542's ancillary data), and an IPv6 socket's
//! IPv4 half (RFC 3493 sections 3.7 and 5.3).
use super::inet6_checks::*;
use super::tests::serial;
use super::*;
use crate::errno::*;
use crate::net::firewall::Pass;
use crate::net::interface::Link;
use crate::net::ip::{Bound, Ip};
use crate::net::ipv6::{self, Addr, Ipv6Packet, Payload, LOOPBACK, UNSPECIFIED};
use crate::net::udp::try_build_udp6_packet;
use crate::net::{icmpv6, inet6};
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::control::{Control6, PktInfo6};
use crate::socket::object::{RecvMsg, SendMsg, Socket, SocketProto};
use crate::socket::opts::{self, *};
use crate::socket::udp::UdpSock;

pub(super) fn udp6() -> Arc<Socket> {
    Socket::new(10, 2, 17, SocketProto::Udp(UdpSock::new().unwrap())).unwrap()
}

pub(super) fn at(addr: Addr, port: u16, scope_id: u32) -> SockAddr {
    SockAddr::Inet6 { addr, port, scope_id }
}

const V4: [u8; 4] = [10, 0, 2, 15];

pub(super) fn mapped(v4: [u8; 4]) -> Addr {
    Ip::from(v4).as_v6()
}

/// A socket bound to `addr`, and its port.
pub(super) fn bound(addr: Addr, scope_id: u32) -> (Arc<Socket>, u16) {
    let sk = udp6();
    sk.ops().bind(&sk, &at(addr, 0, scope_id)).unwrap();
    let SockAddr::Inet6 { port, .. } = sk.ops().local_name(&sk) else { panic!() };
    (sk, port)
}

pub(super) fn send_with(sk: &Arc<Socket>, data: &[u8], dest: Option<SockAddr>, control6: Control6) -> Result<usize, i32> {
    let mut msg = SendMsg {
        data, dest, flags: 0, nonblock: true, rights: Vec::new(), cred: (), info: None, control6,
    };
    sk.ops().sendmsg(sk, &mut msg)
}

/// A datagram from the wire, `PEER`'s port 700.
pub(super) fn datagram(dst: Addr, port: u16, data: &[u8]) -> Vec<u8> {
    try_build_udp6_packet(&PEER, &dst, 700, port, data).unwrap()
}

fn received(sk: &Arc<Socket>) -> RecvMsg {
    let (n, msg) = recv(sk, 2000, 0);
    assert_eq!(n, Ok(msg.data.len()));
    msg
}

/// Have `PEER` ask for this host's address, which makes an entry for it.
pub(super) fn known_peer() {
    let mut message = vec![135, 0, 0, 0, 0, 0, 0, 0];
    message.extend_from_slice(&OWN);
    message.extend_from_slice(&[1, 1]);
    message.extend_from_slice(&PEER_MAC);
    arrive_icmp(PEER, ipv6::solicited_node(&OWN), 255, message);
    frames();
}

/// The options of RFC 3542 that a receiver turns on.
fn ask_everything(sk: &Arc<Socket>) {
    for name in [IPV6_RECVPKTINFO, IPV6_RECVHOPLIMIT, IPV6_RECVTCLASS] {
        set(sk, name, 1).unwrap();
    }
}

/// The control messages of a packet to `dst`.
fn told(dst: Addr, link: Link, hops: i32, class: i32) -> Vec<(i32, i32, Vec<u8>)> {
    let mut info = dst.to_vec();
    info.extend_from_slice(&link.index().to_ne_bytes());
    let int = |value: i32| value.to_ne_bytes().to_vec();
    vec![(41, 50, info), (41, 52, int(hops)), (41, 67, int(class))]
}

#[test]
fn datagrams_cross_this_host_with_their_ancillary_data() {
    let _serial = serial();
    fresh();
    let (server, port) = bound(UNSPECIFIED, 0);
    ask_everything(&server);
    let client = udp6();
    for (dst, link, scope) in [(LOOPBACK, Link::Loopback, 0), (OWN, Link::Ethernet(0), ETH)] {
        assert_eq!(send(&client, b"hello", Some(at(dst, port, scope))), Ok(5));
        let msg = received(&server);
        assert_eq!(msg.data, b"hello");
        assert_eq!(control(&msg), told(dst, link, 64, 0));
        // An answer goes back to the address it came from.
        assert_eq!(send(&server, b"back", msg.from.clone()), Ok(4));
        let back = received(&client);
        assert_eq!((&back.data[..], back.from), (&b"back"[..], Some(at(dst, port, scope))));
    }
    // Options set the class and the hop limit; a send's messages come first,
    // and -1 is the kernel's default (RFC 3542 sections 6.3 and 6.5).
    set(&client, IPV6_TCLASS, 0xb9).unwrap();
    set(&client, IPV6_UNICAST_HOPS, 7).unwrap();
    let int = |value: i32| Control6::byte(&value.to_ne_bytes());
    let some = |value| Some(int(value).unwrap());
    let cases = [
        (None, None, (7, 0xb9)), (some(-1), None, (64, 0xb9)), (None, some(-1), (7, 0)),
        (some(3), some(2), (3, 2)), (some(0), some(0), (0, 0)),
    ];
    for (hop_limit, traffic_class, expected) in cases {
        let marks = Control6 { hop_limit, traffic_class, ..Control6::default() };
        send_with(&client, b"", Some(at(LOOPBACK, port, 0)), marks).unwrap();
        let msg = received(&server);
        assert_eq!(control(&msg), told(LOOPBACK, Link::Loopback, expected.0, expected.1));
    }
    assert_eq!((int(256), int(-2), Control6::byte(&[0; 3])), (Err(EINVAL), Err(EINVAL), Err(EINVAL)));
    assert!(frames().is_empty(), "nothing left the host");
}

/// IPV6_TRANSPARENT: a socket at another host's address sends from it, to this host too.
/// A link-local address stays the link's own.
#[test]
fn a_transparent_socket_may_be_at_another_hosts_address() {
    let _serial = serial();
    fresh();
    known_peer();
    let other = [0x20, 1, 0xd, 0xb8, 0, 77, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let sk = udp6();
    let bind = |addr, scope_id| sk.ops().bind(&sk, &at(addr, 0, scope_id));
    EUID.set(1000);
    let refused = set(&sk, IPV6_TRANSPARENT, 1);
    EUID.set(0);
    assert_eq!((refused, bind(other, 0)), (Err(EPERM), Err(EADDRNOTAVAIL)));
    set(&sk, IPV6_TRANSPARENT, 1).unwrap();
    assert_eq!(get(&sk, IPV6_TRANSPARENT), Ok(1));
    assert_eq!((bind(PEER, ETH), bind(ipv6::ALL_NODES, ETH)), (Err(EADDRNOTAVAIL), Err(EINVAL)));
    bind(other, 0).unwrap();
    for (dst, group) in [(PEER, false), (ipv6::ALL_NODES, true)] {
        assert_eq!(send(&sk, b"x", Some(at(dst, 700, ETH))), Ok(1));
        let sent = frames();
        assert_eq!((sent.len(), Ipv6Packet::parse(&sent[0].1, Link::Ethernet(0)).unwrap().src), (1, other), "{group}");
    }
    let (here, port) = bound(LOOPBACK, 0);
    assert_eq!(send(&sk, b"here", Some(at(LOOPBACK, port, 0))), Ok(4));
    let SockAddr::Inet6 { addr, .. } = received(&here).from.unwrap() else { panic!() };
    assert_eq!(addr, other);
    // Without it, the address is one that this host does not have.
    set(&sk, IPV6_TRANSPARENT, 0).unwrap();
    assert_eq!(send(&sk, b"x", Some(at(PEER, 700, ETH))), Err(EADDRNOTAVAIL));
}

#[test]
fn datagrams_cross_the_link_with_a_checksum() {
    let _serial = serial();
    fresh();
    let (sk, port) = bound(OWN, ETH);
    ask_everything(&sk);
    let dest = || Some(at(PEER, 700, ETH));
    let ecn = Control6 { traffic_class: Some(Some(1)), ..Control6::default() };
    assert_eq!(send_with(&sk, b"odd", dest(), ecn), Ok(3));
    resolve_peer();
    let sent = frames();
    let (to, packet) = sent.last().unwrap();
    assert_eq!((*to, packet.len()), (PEER_MAC, 40 + 8 + 3));
    let ip = Ipv6Packet::parse(packet, Link::Ethernet(0)).unwrap();
    assert_eq!((ip.src, ip.dst, ip.marks.traffic_class, ip.marks.hop_limit), (OWN, PEER, 1, 64));
    let Payload::Upper { next: ipv6::UDP, message, .. } = ip.payload() else { panic!() };
    assert_eq!((&message[..2], &message[2..6]), (&port.to_be_bytes()[..], &[2, 188, 0, 11][..]));
    assert_eq!((ipv6::checksum(&OWN, &PEER, 17, message), &message[8..]), (0, &b"odd"[..]));
    // Congestion met on the way (RFC 3168) reaches the receiver.
    let mut packet = ipv6::build(&PEER, &OWN, 17, 9, &datagram(OWN, port, b"abc")).unwrap();
    packet[1] = 0x30;
    inet6::receive(Link::FIRST, &MAC, &packet);
    let msg = received(&sk);
    assert_eq!((&msg.data[..], msg.from.clone()), (&b"abc"[..], dest()));
    assert_eq!(control(&msg), told(OWN, Link::Ethernet(0), 9, 3));
    // A connected socket hears its peer alone.
    sk.ops().connect(&sk, &at(PEER, 700, ETH), false).unwrap();
    assert_eq!(sk.ops().peer_name(&sk), Ok(at(PEER, 700, ETH)));
    let stranger = try_build_udp6_packet(&PEER, &OWN, 701, port, b"no").unwrap();
    arrive(PEER, OWN, 17, 64, &stranger);
    assert_eq!(recv(&sk, 10, 0).0, Err(EAGAIN));
    arrive(PEER, OWN, 17, 64, &datagram(OWN, port, b"yes"));
    assert_eq!(received(&sk).data, b"yes");
    // The all-nodes group reaches each socket of the port.
    let (all, group) = bound(UNSPECIFIED, 0);
    let other = udp6();
    for sk in [&all, &other] {
        opts::setsockopt(sk, SOL_SOCKET, SO_REUSEADDR, &[1, 0, 0, 0]).unwrap();
    }
    assert_eq!(other.ops().bind(&other, &at(UNSPECIFIED, group, 0)), Err(EADDRINUSE), "as it stood at the bind");
    drop(all);
    let (all, group) = {
        let sk = udp6();
        opts::setsockopt(&sk, SOL_SOCKET, SO_REUSEADDR, &[1, 0, 0, 0]).unwrap();
        sk.ops().bind(&sk, &at(UNSPECIFIED, group, 0)).unwrap();
        (sk, group)
    };
    other.ops().bind(&other, &at(UNSPECIFIED, group, 0)).unwrap();
    // From no address only ICMPv6 comes. Linux takes others as well.
    let nobody = try_build_udp6_packet(&UNSPECIFIED, &ipv6::ALL_NODES, 700, group, b"no").unwrap();
    arrive(UNSPECIFIED, ipv6::ALL_NODES, 17, 1, &nobody);
    arrive(PEER, ipv6::ALL_NODES, 17, 1, &datagram(ipv6::ALL_NODES, group, b"many"));
    assert_eq!((received(&all).data, received(&other).data), (b"many".to_vec(), b"many".to_vec()));
}

#[test]
fn a_damaged_datagram_is_dropped() {
    let _serial = serial();
    fresh();
    let (sk, port) = bound(UNSPECIFIED, 0);
    let good = datagram(OWN, port, b"payload");
    let mut unsummed = good.clone();
    unsummed[6..8].fill(0);
    let mut damaged = good.clone();
    damaged[9] ^= 1;
    let mut long = good.clone();
    long[5] += 1;
    let mut short = good.clone();
    short[4..6].copy_from_slice(&[0, 7]);
    for bad in [&unsummed, &damaged, &long, &short, &good[..7].to_vec(), &Vec::new()] {
        arrive(PEER, OWN, 17, 64, bad);
        assert_eq!(recv(&sk, 10, 0).0, Err(EAGAIN), "{bad:?}");
    }
    // What the datagram's own length leaves out is not its payload.
    let mut padded = good.clone();
    padded.extend_from_slice(b"more");
    arrive(PEER, OWN, 17, 64, &padded);
    assert_eq!(received(&sk).data, b"payload");
    // A sum of zero is sent as all ones, which the receiver takes.
    let zero = (0..=u16::MAX)
        .map(|word| datagram(OWN, port, &word.to_be_bytes()))
        .find(|packet| packet[6..8] == [0xff; 2])
        .unwrap();
    arrive(PEER, OWN, 17, 64, &zero);
    assert_eq!(received(&sk).data.len(), 2);
}

#[test]
fn a_closed_port_is_reported_to_its_sender() {
    let _serial = serial();
    fresh();
    known_peer();
    let (closed, port) = bound(LOOPBACK, 0);
    drop(closed);
    let sk = udp6();
    assert_eq!(send(&sk, b"x", Some(at(LOOPBACK, port, 0))), Ok(1));
    assert_eq!(sk.common.take_error(), 0, "udp(7): an unconnected socket is told under IPV6_RECVERR");
    sk.ops().connect(&sk, &at(LOOPBACK, port, 0), false).unwrap();
    for _ in 0..3 {
        assert_eq!(send(&sk, b"query", None), Ok(5));
        assert_eq!(recv(&sk, 10, 0).0, Err(ECONNREFUSED));
    }
    set(&sk, IPV6_RECVERR, 1).unwrap();
    send(&sk, b"query", None).unwrap();
    let (n, msg) = recv(&sk, 10, MSG_ERRQUEUE);
    assert_eq!((n, &msg.data[..], msg.from.clone()), (Ok(5), &b"query"[..], Some(at(LOOPBACK, port, 0))));
    let (level, kind, data) = control(&msg).pop().unwrap();
    assert_eq!((level, kind, &data[..4]), (41, 25, &ECONNREFUSED.to_ne_bytes()[..]));
    assert_eq!((&data[4..8], &data[24..40]), (&[3, 1, 4, 0][..], &LOOPBACK[..]));
    // The wire is told once per interval, and nobody of a group's packet.
    after(1000);
    for _ in 0..3 {
        arrive(PEER, OWN, 17, 64, &datagram(OWN, port, b"x"));
    }
    arrive(PEER, ipv6::ALL_NODES, 17, 64, &datagram(ipv6::ALL_NODES, port, b"x"));
    let sent = frames();
    assert_eq!((sent.len(), sent[0].0, &sent[0].1[40..42]), (1, PEER_MAC, &[1, 4][..]));
    // An error from the wire goes to the socket whose datagram it quotes.
    let (sk, ours) = bound(OWN, ETH);
    sk.ops().connect(&sk, &at(PEER, 700, ETH), false).unwrap();
    let error = |src_port: u16, dst_port: u16, cut: usize| {
        let quoted = try_build_udp6_packet(&OWN, &PEER, src_port, dst_port, b"abc").unwrap();
        let packet = ipv6::build(&OWN, &PEER, 17, 1, &quoted).unwrap();
        let mut message = vec![1, 4, 0, 0, 0, 0, 0, 0];
        message.extend_from_slice(&packet[..packet.len() - cut]);
        arrive_icmp(PEER, OWN, 64, message);
        sk.common.take_error()
    };
    assert_eq!((error(ours, 701, 0), error(ours ^ 1, 700, 0), error(ours, 700, 4)), (0, 0, 0));
    assert_eq!((error(ours, 700, 0), error(ours, 700, 3)), (ECONNREFUSED, ECONNREFUSED));
}

#[test]
fn ports_are_shared_as_ipv6_7_says() {
    let v4 = |addr: [u8; 4]| Bound::from(Ip::from(addr));
    let v6 = |addr: Addr, v6only: bool| Bound { addr: addr.into(), v6only };
    let any4 = v4([0; 4]);
    for (a, b, overlap) in [
        (any4, any4, true), (any4, v4(V4), true), (v4(V4), v4([127, 0, 0, 1]), false),
        (v6(UNSPECIFIED, false), any4, true), (v6(UNSPECIFIED, false), v4(V4), true),
        (v6(UNSPECIFIED, true), any4, false), (v6(UNSPECIFIED, true), v4(V4), false),
        (v6(UNSPECIFIED, true), v6(UNSPECIFIED, false), true), (v6(UNSPECIFIED, true), v6(LOOPBACK, true), true),
        (v6(LOOPBACK, false), any4, false), (v6(LOOPBACK, false), v6(OWN, false), false),
        (v6(LOOPBACK, false), v6(LOOPBACK, true), true),
    ] {
        assert_eq!((a.overlaps(&b), b.overlaps(&a)), (overlap, overlap), "{a:?} {b:?}");
    }
    let _serial = serial();
    let ipv4 = |port| {
        let sk = endpoint();
        sk.ops().bind(&sk, &SockAddr::Inet { addr: [0; 4], port }).map(|()| sk)
    };
    let (dual, port) = bound(UNSPECIFIED, 0);
    assert_eq!(ipv4(port).err(), Some(EADDRINUSE));
    assert_eq!(set(&dual, IPV6_V6ONLY, 1), Err(EINVAL), "a bound socket keeps its version");
    drop(dual);
    let only = udp6();
    set(&only, IPV6_V6ONLY, 1).unwrap();
    only.ops().bind(&only, &at(UNSPECIFIED, port, 0)).unwrap();
    let beside = ipv4(port).unwrap();
    // Each takes its own version's datagrams.
    let client = udp6();
    send(&client, b"six", Some(at(LOOPBACK, port, 0))).unwrap();
    send(&client, b"four", Some(at(mapped([127, 0, 0, 1]), port, 0))).unwrap();
    assert_eq!((received(&only).data, received(&beside).data), (b"six".to_vec(), b"four".to_vec()));
    assert_eq!((recv(&only, 9, 0).0, recv(&beside, 9, 0).0), (Err(EAGAIN), Err(EAGAIN)));
}

#[test]
fn a_dual_socket_speaks_ipv4_by_mapped_addresses() {
    let _serial = serial();
    fresh();
    let (server, port) = bound(UNSPECIFIED, 0);
    ask_everything(&server);
    opts::setsockopt(&server, IPPROTO_IP, IP_RECVTTL, &[1, 0, 0, 0]).unwrap();
    let client = endpoint();
    send(&client, b"four", Some(SockAddr::Inet { addr: [127, 0, 0, 1], port })).unwrap();
    let msg = received(&server);
    let Some(SockAddr::Inet6 { addr, port: from, scope_id: 0 }) = msg.from.clone() else { panic!() };
    assert_eq!(addr, mapped([127, 0, 0, 1]));
    let mut info = mapped([127, 0, 0, 1]).to_vec();
    info.extend_from_slice(&1i32.to_ne_bytes());
    assert_eq!(control(&msg), [(41, 50, info), (0, 2, 64i32.to_ne_bytes().to_vec())]);
    send(&server, b"back", msg.from.clone()).unwrap();
    let back = received(&client);
    assert_eq!(back.from, Some(SockAddr::Inet { addr: [127, 0, 0, 1], port }));
    // The source of a send over IPv4, by RFC 3542's message.
    let info = |v4: [u8; 4]| {
        let mut data = mapped(v4).to_vec();
        data.extend_from_slice(&0i32.to_ne_bytes());
        Control6 { info: PktInfo6::parse(&data).ok(), ..Control6::default() }
    };
    let to = Some(at(mapped([127, 0, 0, 1]), from, 0));
    send_with(&server, b"src", to.clone(), info(V4)).unwrap();
    assert_eq!(received(&client).from, Some(SockAddr::Inet { addr: V4, port }));
    let mut six = info(V4);
    six.info = six.info.map(|info| PktInfo6 { source: Some(LOOPBACK), ..info });
    assert_eq!(send_with(&server, b"x", to, six), Err(EINVAL));

    // Connected over IPv4, its names are IPv4-mapped, and an IPv4 error is its.
    let sk = udp6();
    drop(client);
    sk.ops().connect(&sk, &at(mapped([127, 0, 0, 1]), from, 0), false).unwrap();
    assert!(matches!(sk.ops().local_name(&sk), SockAddr::Inet6 { addr, .. } if addr == mapped([127, 0, 0, 1])));
    send(&sk, b"x", None).unwrap();
    assert_eq!(recv(&sk, 9, 0).0, Err(ECONNREFUSED));
    set(&sk, IPV6_RECVERR, 1).unwrap();
    send(&sk, b"x", None).unwrap();
    let (_, msg) = recv(&sk, 9, MSG_ERRQUEUE);
    assert_eq!(msg.from, Some(at(mapped([127, 0, 0, 1]), from, 0)));
    let (level, kind, data) = control(&msg).pop().unwrap();
    assert_eq!((level, kind, &data[4..7]), (41, 25, &[2, 3, 3][..]), "SO_EE_ORIGIN_ICMP");
    assert_eq!(data[24..40], mapped([127, 0, 0, 1]));

    // An IPV6_V6ONLY socket has no IPv4 half, and a socket of one version no
    // way to the other.
    let only = udp6();
    set(&only, IPV6_V6ONLY, 1).unwrap();
    assert_eq!(only.ops().bind(&only, &at(mapped(V4), 0, 0)), Err(EINVAL));
    assert_eq!(send(&only, b"x", Some(at(mapped(V4), 9, 0))), Err(ENETUNREACH));
    let (four, _) = bound(mapped(V4), 0);
    assert_eq!(send(&four, b"x", Some(at(LOOPBACK, 9, 0))), Err(ENETUNREACH));
    let (six, _) = bound(LOOPBACK, 0);
    assert_eq!(send(&six, b"x", Some(at(mapped(V4), 9, 0))), Err(ENETUNREACH));
    assert_eq!(udp6().ops().bind(&udp6(), &at(mapped([192, 0, 2, 1]), 0, 0)), Err(EADDRNOTAVAIL));
}

#[test]
fn sends_binds_and_the_sticky_option_refuse_what_they_must() {
    let _serial = serial();
    fresh();
    known_peer();
    let sk = udp6();
    assert_eq!(sk.ops().local_name(&sk), at(UNSPECIFIED, 0, 0));
    let to = |addr, port, scope| send(&sk, b"x", Some(at(addr, port, scope)));
    assert_eq!(send(&sk, b"x", None), Err(EDESTADDRREQ));
    assert_eq!(to(LOOPBACK, 0, 0), Err(EINVAL));
    assert_eq!(send(&sk, b"x", Some(address(9))), Err(EAFNOSUPPORT));
    assert_eq!((to(PEER, 9, 0), to(PEER, 9, 1), to(GLOBAL, 9, 0)), (Err(EINVAL), Err(ENETUNREACH), Err(ENETUNREACH)));
    assert_eq!(to(PEER, 9, ETH), Ok(1));
    let big = vec![0; 65528];
    assert_eq!(send(&sk, &big, Some(at(LOOPBACK, 9, 0))), Err(EMSGSIZE));
    set(&sk, IPV6_DONTFRAG, 1).unwrap();
    assert_eq!(send(&sk, &big[1..], Some(at(LOOPBACK, 9, 0))), Err(EMSGSIZE), "over lo's MTU");
    assert_eq!(send(&sk, &big[..65536 - 48], Some(at(LOOPBACK, 9, 0))), Ok(65488));
    assert_eq!(send(&sk, &big[..1453], Some(at(PEER, 9, ETH))), Err(EMSGSIZE));
    set(&sk, IPV6_DONTFRAG, 0).unwrap();
    let bind = |addr, scope| udp6().ops().bind(&udp6(), &at(addr, 0, scope));
    assert_eq!((bind(OWN, 0), bind(OWN, 9), bind(PEER, ETH)), (Err(EINVAL), Err(ENODEV), Err(EADDRNOTAVAIL)));
    assert_eq!((bind(GLOBAL, 0), bind(ipv6::ALL_NODES, ETH)), (Err(EADDRNOTAVAIL), Err(EINVAL)));
    // RFC 3542 section 6: IPV6_PKTINFO as an option is each send's own, until
    // it is taken back.
    let info = |addr: Addr, index: i32| {
        let mut data = addr.to_vec();
        data.extend_from_slice(&index.to_ne_bytes());
        data
    };
    let sticky = |data: &[u8]| opts::setsockopt(&sk, IPPROTO_IPV6, IPV6_PKTINFO, data);
    assert_eq!((sticky(&[0; 19]), sticky(&info(UNSPECIFIED, 9))), (Err(EINVAL), Err(ENODEV)));
    sticky(&info(UNSPECIFIED, 2)).unwrap();
    let mut out = crate::socket::object::OptBuf::new();
    opts::getsockopt(&sk, IPPROTO_IPV6, IPV6_PKTINFO, &mut out).unwrap();
    assert_eq!(out.bytes[..out.len], info(UNSPECIFIED, 2)[..]);
    assert_eq!((to(PEER, 9, 0), to(LOOPBACK, 9, 0)), (Ok(1), Err(ENETUNREACH)));
    sticky(&info(UNSPECIFIED, 0)).unwrap();
    assert_eq!(to(PEER, 9, 0), Err(EINVAL));
    assert_eq!(value_len(IPPROTO_IPV6, IPV6_PKTINFO, 64), 20);
}

/// A TCP segment goes to TCP, unless a group got it, and an error that quotes
/// one of this host's is TCP's too, with the segment's sequence number.
#[test]
fn tcp_segments_and_their_errors_go_to_tcp() {
    use crate::net::tcp::{ConnectionId, ERRORS, SEGMENTS};
    let _serial = serial();
    fresh();
    SEGMENTS.lock().unwrap().clear();
    let segment = [&[0x1f, 0x40, 0x04, 0xd2, 1, 2, 3, 4][..], &[0; 12]].concat();
    arrive(PEER, OWN, ipv6::TCP, 64, &segment);
    arrive(PEER, ipv6::ALL_NODES, ipv6::TCP, 64, &segment);
    assert_eq!(core::mem::take(&mut *SEGMENTS.lock().unwrap()), [segment.clone()]);

    let ours = ipv6::build(&OWN, &PEER, ipv6::TCP, 64, &segment).unwrap();
    for (kind, code) in [(1, 3), (2, 0), (3, 0)] {
        let error = icmpv6::error(&PEER, &OWN, (kind, code), 0, &ours).unwrap();
        arrive(PEER, OWN, ipv6::ICMPV6, 64, &error);
    }
    let id = ConnectionId {
        local_ip: OWN.into(),
        local_port: 8000,
        remote_ip: PEER.into(),
        remote_port: 1234,
    };
    let errors = core::mem::take(&mut *ERRORS.lock().unwrap());
    assert_eq!(errors, [(id, 0x0102_0304, crate::errno::EHOSTUNREACH)]);
}

/// Cut, long, and random packets: none stops this host, and none reaches a
/// socket unless its checksum holds.
#[test]
fn hostile_packets_change_nothing() {
    let _serial = serial();
    fresh();
    known_peer();
    let (sk, port) = bound(UNSPECIFIED, 0);
    let ping = sealed(PEER, OWN, vec![128, 0, 0, 0, 0, 1, 0, 2, 3]);
    let mut error = vec![1, 4, 0, 0, 0, 0, 0, 0];
    error.extend_from_slice(&ipv6::build(&OWN, &PEER, 17, 1, &datagram(PEER, 9, b"q")).unwrap());
    let mut chained = vec![60, 0, 1, 4, 0, 0, 0, 0, 44, 0, 1, 4, 0, 0, 0, 0, 17, 0, 0, 0, 0, 0, 0, 1];
    chained.extend_from_slice(&datagram(OWN, port, b"payload"));
    let seeds = [
        ipv6::build(&PEER, &OWN, 17, 64, &datagram(OWN, port, b"payload")).unwrap(),
        ipv6::build(&PEER, &OWN, 58, 64, &ping).unwrap(),
        ipv6::build(&PEER, &OWN, 58, 64, &sealed(PEER, OWN, error)).unwrap(),
        ipv6::build(&PEER, &OWN, 0, 64, &chained).unwrap(),
    ];
    for seed in &seeds {
        for len in 0..seed.len() {
            inet6::receive(Link::FIRST, &MAC, &seed[..len]);
            inet6::handle_local(&seed[..len], Link::Loopback, &mut Pass::default());
        }
    }
    assert_eq!(recv(&sk, 10, 0).0, Err(EAGAIN), "a cut datagram");
    let mut taken = 0;
    for _ in 0..60_000 {
        let mut packet = seeds[random::next_u64() as usize % seeds.len()].clone();
        for _ in 0..1 + random::next_u64() % 4 {
            let at = random::next_u64() as usize % packet.len();
            packet[at] = random::next_u64() as u8;
        }
        if random::next_u64() % 4 == 0 {
            packet.resize(random::next_u64() as usize % 200, random::next_u64() as u8);
        }
        inet6::receive(Link::FIRST, &MAC, &packet);
        inet6::handle_local(&packet, Link::Ethernet(0), &mut Pass::default());
        while let (Ok(_), msg) = recv(&sk, 2000, 0) {
            // The fields no checksum covers may differ.
            assert!(msg.data.len() <= 7);
            taken += 1;
        }
        frames();
        sk.common.take_error();
    }
    assert!(taken > 0);
    for _ in 0..20_000 {
        let len = random::next_u64() as usize % 120;
        let mut packet: Vec<u8> = (0..len).map(|_| random::next_u64() as u8).collect();
        if let Some(first) = packet.first_mut() {
            *first = 0x60;
        }
        inet6::handle_local(&packet, Link::Ethernet(0), &mut Pass::default());
        if let Some(ip) = Ipv6Packet::parse(&packet, Link::Ethernet(0)) {
            let _ = (ip.payload(), ip.draws_errors());
        }
        if packet.len() >= icmpv6::MESSAGE_HEADER {
            let _ = icmpv6::Quote::of(&packet).map(|quote| (quote.echo_ident(), quote.udp().is_some()));
        }
    }
    frames();
}

/// Every number of the range has an IPv4 socket: one of the kernel's choice is still
/// free wherever bind(2) to it would work, as on Debian 13, and nowhere else.
#[test]
fn a_port_of_the_kernels_choice_is_one_that_bind_would_take() {
    use crate::net::tcp_ident::{EPHEMERAL_FIRST, EPHEMERAL_LAST};
    let _serial = serial();
    let with = |family: u16, options: fn(&mut SockOpts)| {
        let sk = Socket::new(family, 2, 17, SocketProto::Udp(UdpSock::new().unwrap())).unwrap();
        sk.common.with_opts(options);
        sk
    };
    let ipv4 = |last: u8, port| SockAddr::Inet { addr: [127, 0, 0, last], port };
    let holders: Vec<_> = (EPHEMERAL_FIRST..=EPHEMERAL_LAST).map(|port| {
        let sk = with(2, |options| options.reuseaddr = true);
        sk.ops().bind(&sk, &ipv4(1, port)).unwrap();
        sk
    }).collect();
    let own = |sk: Arc<Socket>, to: SockAddr| {
        sk.ops().bind(&sk, &to).map(|()| match sk.ops().local_name(&sk) {
            SockAddr::Inet { port, .. } | SockAddr::Inet6 { port, .. } => {
                (EPHEMERAL_FIRST..=EPHEMERAL_LAST).contains(&port)
            }
            _ => false,
        })
    };
    let any = || at(UNSPECIFIED, 0, 0);
    assert_eq!(own(with(10, |options| options.v6only = true), any()), Ok(true), "IPv6 alone");
    assert_eq!(own(with(2, |_| ()), ipv4(2, 0)), Ok(true), "another address");
    assert_eq!(own(with(2, |options| options.reuseaddr = true), ipv4(1, 0)), Ok(true), "SO_REUSEADDR of both");
    assert_eq!(own(with(2, |_| ()), ipv4(1, 0)), Err(EADDRINUSE), "the same address");
    assert_eq!(own(with(10, |_| ()), any()), Err(EADDRINUSE), "IPv4 too");
    // The bind that sending makes.
    let send = |sk: Arc<Socket>| send_with(&sk, b"x", Some(at(LOOPBACK, 9, 0)), Control6::default());
    assert_eq!(send(with(10, |options| options.v6only = true)), Ok(1));
    assert_eq!(send(with(10, |_| ())), Err(EAGAIN));
    drop(holders);
    assert_eq!(own(with(2, |_| ()), ipv4(1, 0)), Ok(true));
}
