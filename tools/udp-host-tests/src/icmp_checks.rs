//! Raw and datagram ICMP sockets and the errors ICMP reports, through the
//! production socket, ICMP, and IPv4 code. The errnos are raw(7)'s, icmp(7)'s,
//! and ip(7)'s; what those pages leave open was observed on Linux from outside.
use super::tests::serial;
use super::*;
use crate::fs::permissions::{EGID, GROUPS};
use crate::net::icmp::IcmpPacket;
use crate::net::ipv4::{internet_checksum, Ipv4Packet, PROTOCOL_ICMP};
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::icmp::{open, ping_groups, set_ping_groups};
use crate::socket::object::{RecvMsg, Socket};
use crate::socket::opts::{self, IPPROTO_IP, IP_MTU_DISCOVER, IP_RECVERR, IP_RECVTTL};

const SOCK_DGRAM: u16 = 2;
const SOCK_RAW: u16 = 3;
const MSG_ERRQUEUE: u32 = 0x2000;
const POLLIN: u16 = 1;
const POLLERR: u16 = 8;
const LO: [u8; 4] = [127, 0, 0, 1];
const HOST: [u8; 4] = [10, 0, 2, 15];
const ROUTER: [u8; 4] = [10, 0, 2, 2];
const FAR: [u8; 4] = [203, 0, 113, 1];

fn inet(addr: [u8; 4]) -> SockAddr {
    SockAddr::Inet { addr, port: 0 }
}

fn message(kind: u8, code: u8, ident: u16, sequence: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![kind, code, 0, 0];
    bytes.extend_from_slice(&ident.to_be_bytes());
    bytes.extend_from_slice(&sequence.to_be_bytes());
    bytes.extend_from_slice(payload);
    let checksum = internet_checksum(&bytes);
    bytes[2..4].copy_from_slice(&checksum.to_be_bytes());
    bytes
}

/// A packet from the network.
fn arrive(src: [u8; 4], dst: [u8; 4], protocol: u8, payload: &[u8]) {
    let packet = Ipv4Packet::try_build(src, dst, protocol, 61, payload).unwrap();
    let frame = net::ethernet::EthernetFrame {
        src_mac: [1; 6],
        dst_mac: [2; 6],
        ethertype: net::ethernet::ETHERTYPE_IPV4,
        payload: &packet,
    };
    net::ipv4::handle_ipv4(&frame, &Ipv4Packet::parse(&packet).unwrap());
}

/// `ROUTER` reports that it could not forward `l4` from `HOST` to `FAR`.
fn report(kind: u8, code: u8, mtu: u16, protocol: u8, l4: &[u8]) {
    let original = Ipv4Packet::try_build(HOST, FAR, protocol, 1, l4).unwrap();
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &message(kind, code, 0, mtu, &original));
}

fn set(sk: &Arc<Socket>, name: i32) {
    opts::setsockopt(sk, IPPROTO_IP, name, &1i32.to_ne_bytes()).unwrap();
}

/// The control messages of `msg`, as (level, type, data).
fn control(msg: &RecvMsg) -> Vec<(i32, i32, Vec<u8>)> {
    msg.control.iter().map(|c| (c.level, c.kind, c.data().to_vec())).collect()
}

pub(super) fn unprivileged<R>(f: impl FnOnce() -> R) -> R {
    EUID.set(1000);
    EGID.set(1000);
    let result = f();
    EUID.set(0);
    EGID.set(0);
    result
}

fn permit(low: u32, high: u32) {
    set_ping_groups(low, high).unwrap();
}

fn datagram() -> Arc<Socket> {
    permit(0, 0);
    let sk = open(SOCK_DGRAM, 1).unwrap();
    permit(1, 0);
    sk
}

fn port(sk: &Arc<Socket>) -> u16 {
    let SockAddr::Inet { port, .. } = sk.ops().local_name(sk) else { panic!() };
    port
}

#[test]
fn only_root_opens_a_raw_socket() {
    let _serial = serial();
    assert!(open(SOCK_RAW, 1).is_ok());
    // The groups that may ping are no way around it.
    permit(0, 5000);
    assert_eq!(unprivileged(|| open(SOCK_RAW, 1).err()), Some(errno::EPERM));
    permit(1, 0);
}

#[test]
fn ping_group_range_decides_who_opens_a_datagram_socket() {
    let _serial = serial();
    assert_eq!(ping_groups(), (1, 0), "icmp(7): no group by default");
    assert_eq!(open(SOCK_DGRAM, 1).err(), Some(errno::EACCES), "root has no exemption");
    permit(1000, 1000);
    assert!(unprivileged(|| open(SOCK_DGRAM, 1)).is_ok());
    permit(2000, 2001);
    assert_eq!(unprivileged(|| open(SOCK_DGRAM, 1).err()), Some(errno::EACCES));
    GROUPS.with_borrow_mut(|groups| groups.push(2001));
    assert!(unprivileged(|| open(SOCK_DGRAM, 1)).is_ok(), "a supplementary group counts");
    GROUPS.with_borrow_mut(Vec::clear);
    permit(5, 4);
    assert_eq!(ping_groups(), (1, 0), "an empty range is stored as the default");
    assert_eq!(set_ping_groups(0, u32::MAX), Err(errno::EINVAL));
    assert_eq!(ping_groups(), (1, 0));
}

#[test]
fn a_datagram_socket_sends_echo_requests_under_the_kernels_identifier() {
    let _serial = serial();
    let sk = datagram();
    for (kind, code) in [(0, 0), (3, 3), (5, 0), (8, 1), (11, 0), (13, 0), (17, 0)] {
        let forged = message(kind, code, 7, 1, &[0; 28]);
        assert_eq!(send(&sk, &forged, Some(inet(LO))), Err(errno::EINVAL), "type {kind} code {code}");
    }
    assert_eq!(send(&sk, &[8, 0, 0, 0, 0, 0, 0], Some(inet(LO))), Err(errno::EINVAL));
    assert_eq!(send(&sk, &message(8, 0, 1, 1, b""), None), Err(errno::EDESTADDRREQ));

    // Identifier 1 is the kernel's own ping. Neither it nor the sender's
    // checksum goes out.
    let mut echo = message(8, 0, 1, 9, b"hello");
    echo[2..4].fill(0xff);
    assert_eq!(send(&sk, &echo, Some(inet(LO))), Ok(echo.len()));
    let ident = port(&sk);
    assert!(ident >= 1024, "identifier {ident}");
    let (count, reply) = recv(&sk, 100, 0);
    assert_eq!(count, Ok(echo.len()));
    assert_eq!(reply.data, message(0, 0, ident, 9, b"hello"), "the reply, without its IP header");
    assert_eq!(reply.from, Some(inet(LO)));
}

#[test]
fn a_datagram_socket_cannot_choose_its_identifier() {
    let _serial = serial();
    let sk = datagram();
    let chosen = SockAddr::Inet { addr: LO, port: 77 };
    assert_eq!(sk.ops().bind(&sk, &chosen), Err(errno::EINVAL));
    assert_eq!(sk.ops().bind(&sk, &inet(FAR)), Err(errno::EADDRNOTAVAIL));
    sk.ops().bind(&sk, &inet(LO)).unwrap();
    assert_ne!(port(&sk), 0);
    assert_eq!(sk.ops().bind(&sk, &inet(LO)), Err(errno::EINVAL));
}

#[test]
fn a_datagram_socket_receives_only_its_own_replies() {
    let _serial = serial();
    let (a, b) = (datagram(), datagram());
    for sk in [&a, &b] {
        sk.ops().bind(sk, &inet([0; 4])).unwrap();
    }
    assert_ne!(port(&a), port(&b));
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &message(0, 0, port(&b), 1, b"for b"));
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &message(8, 0, port(&a), 1, b"a request"));
    let mut corrupt = message(0, 0, port(&a), 1, b"corrupt");
    corrupt[8] ^= 1;
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &corrupt);
    assert_eq!(recv(&a, 100, 0).0, Err(errno::EAGAIN));
    assert_eq!(a.ops().poll(&a) & POLLIN, 0);
    assert_ne!(b.ops().poll(&b) & POLLIN, 0);
    assert_eq!(&recv(&b, 100, 0).1.data[8..], b"for b");
    a.ops().connect(&a, &inet(FAR), false).unwrap();
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &message(0, 0, port(&a), 1, b"not the peer"));
    assert_eq!(recv(&a, 100, 0).0, Err(errno::EAGAIN));
}

#[test]
fn a_raw_socket_receives_every_message_with_its_ip_header() {
    let _serial = serial();
    let raw = open(SOCK_RAW, 1).unwrap();
    let echo = message(8, 0, 0x1234, 1, b"raw");
    assert_eq!(send(&raw, &echo, Some(inet(LO))), Ok(echo.len()));
    for (kind, name) in [(8, "the request"), (0, "the kernel's reply")] {
        let (count, msg) = recv(&raw, 100, 0);
        assert_eq!(count, Ok(20 + echo.len()), "{name}");
        let ip = Ipv4Packet::parse(&msg.data).unwrap();
        assert_eq!((ip.src_ip, ip.dst_ip, ip.protocol), (LO, LO, PROTOCOL_ICMP));
        assert_eq!(IcmpPacket::parse(ip.payload).unwrap().icmp_type, kind, "{name}");
        assert_eq!(msg.from, Some(inet(LO)));
    }
    // A corrupt message is shown, but the kernel does not answer it.
    let mut corrupt = message(8, 0, 1, 2, b"raw");
    corrupt[9] ^= 1;
    send(&raw, &corrupt, Some(inet(LO))).unwrap();
    assert_eq!(recv(&raw, 100, 0).1.data[20..], corrupt);
    assert_eq!(recv(&raw, 100, 0).0, Err(errno::EAGAIN));
    raw.ops().connect(&raw, &inet(FAR), false).unwrap();
    arrive(ROUTER, HOST, PROTOCOL_ICMP, &echo);
    assert_eq!(recv(&raw, 100, 0).0, Err(errno::EAGAIN), "not from its peer");
}

#[test]
fn a_contended_registry_repeats_nothing() {
    let _serial = serial();
    let raw = open(SOCK_RAW, 1).unwrap();
    let packet = Ipv4Packet::try_build(LO, LO, PROTOCOL_ICMP, 64, &message(8, 0, 1, 2, b"x")).unwrap();
    let ip = Ipv4Packet::parse(&packet).unwrap();
    let held = crate::socket::icmp::hold_registry_for_test();
    let replies = net::ICMP_OUTPUT.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(net::ipv4::handle_loopback_ipv4(&ip, &mut net::firewall::Pass::default()), net::ipv4::Handled::Retry);
    assert_eq!(net::ICMP_OUTPUT.load(std::sync::atomic::Ordering::Relaxed), replies);
    // The other version's sockets are not among them.
    let raw6 = crate::socket::icmp6::open_raw(58).unwrap();
    super::inet6_checks::fresh();
    super::inet6_checks::arrive_icmp(super::inet6_checks::PEER, super::inet6_checks::OWN, 64, vec![1; 8]);
    assert_eq!(recv(&raw6, 100, 0).0, Ok(8));
    drop(held);
    assert_eq!(recv(&raw, 100, 0).0, Err(errno::EAGAIN));
}

#[test]
fn time_exceeded_reaches_the_raw_socket_that_probed() {
    let _serial = serial();
    let raw = open(SOCK_RAW, 1).unwrap();
    let probe = message(8, 0, 0x1234, 3, b"probe");
    report(11, 0, 0, PROTOCOL_ICMP, &probe);
    let (_, msg) = recv(&raw, 200, 0);
    assert_eq!(msg.from, Some(inet(ROUTER)));
    assert_eq!(msg.data[20], 11);
    assert_eq!(msg.data[48..], probe, "the quoted probe");
    assert_eq!(raw.common.peek_error(), 0, "raw(7): only with IP_RECVERR");

    set(&raw, IP_RECVERR);
    report(11, 0, 0, PROTOCOL_ICMP, &probe);
    assert_eq!(raw.common.take_error(), errno::EHOSTUNREACH);
    let (count, msg) = recv(&raw, 200, MSG_ERRQUEUE);
    assert_eq!(count, Ok(probe.len()));
    assert_eq!(msg.data, probe);
    assert_eq!(msg.from, Some(inet(FAR)), "ip(7): the original destination");
}

#[test]
fn a_datagram_socket_learns_of_errors_about_its_own_probe() {
    let _serial = serial();
    let sk = datagram();
    sk.ops().bind(&sk, &inet([0; 4])).unwrap();
    set(&sk, IP_RECVERR);
    report(11, 0, 0, PROTOCOL_ICMP, &message(8, 0, port(&sk) ^ 1, 3, b"another's"));
    assert_eq!(recv(&sk, 200, MSG_ERRQUEUE).0, Err(errno::EAGAIN));
    let probe = message(8, 0, port(&sk), 3, b"mine");
    report(11, 0, 0, PROTOCOL_ICMP, &probe);
    assert_eq!(recv(&sk, 200, MSG_ERRQUEUE).1.data, probe);
}

fn udp_probe(sk: &Arc<Socket>, payload: &[u8]) -> Vec<u8> {
    net::udp::try_build_udp_packet(HOST, FAR, port(sk), 33434, payload).unwrap()
}

#[test]
fn a_udp_socket_queues_every_error_under_ip_recverr() {
    use errno::*;
    let _serial = serial();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet([0; 4])).unwrap();
    let probe = udp_probe(&sk, b"DATA");
    report(11, 0, 0, 17, &probe);
    assert_eq!(sk.common.peek_error(), 0, "without the option it is not reported");
    set(&sk, IP_RECVERR);
    set(&sk, IP_RECVTTL);
    for (kind, code, errno) in [
        (3, 0, ENETUNREACH), (3, 1, EHOSTUNREACH), (3, 2, ENOPROTOOPT), (3, 3, ECONNREFUSED),
        (3, 4, EMSGSIZE), (3, 5, EOPNOTSUPP), (3, 11, ENETUNREACH), (3, 12, EHOSTUNREACH),
        (3, 13, EHOSTUNREACH), (11, 0, EHOSTUNREACH), (12, 0, EPROTO),
    ] {
        report(kind, code, 1000, 17, &probe);
        assert_eq!(sk.common.take_error(), errno, "type {kind} code {code}");
        let (count, msg) = recv(&sk, 100, MSG_ERRQUEUE);
        assert_eq!((count, &msg.data[..]), (Ok(4), &b"DATA"[..]));
        assert_eq!(msg.from, Some(SockAddr::Inet { addr: FAR, port: 33434 }));
        assert_eq!(msg.out_flags, MSG_ERRQUEUE);
        // struct sock_extended_err, then the offender's sockaddr_in.
        let mut expected = (errno as u32).to_ne_bytes().to_vec();
        expected.extend_from_slice(&[2, kind, code, 0]);
        let mtu = if (kind, code) == (3, 4) { 1000u32 } else { 0 };
        expected.extend_from_slice(&mtu.to_ne_bytes());
        expected.extend_from_slice(&[0; 4]);
        expected.extend_from_slice(&2u16.to_ne_bytes());
        expected.extend_from_slice(&[0, 0, 10, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
        let ttl = (IPPROTO_IP, 2, 61i32.to_ne_bytes().to_vec());
        assert_eq!(control(&msg), [ttl, (IPPROTO_IP, IP_RECVERR, expected)]);
    }
    for (kind, code) in [(3, 16), (4, 0), (5, 0), (11, 1)] {
        report(kind, code, 0, 17, &probe);
        assert_eq!(sk.common.peek_error(), 0, "type {kind} code {code}");
    }
}

/// IP_PMTUDISC_PROBE does not fragment, so a send over the interface's MTU is
/// EMSGSIZE, reported with that MTU whatever the path's estimate. What ip(7)'s
/// SO_EE_ORIGIN_LOCAL then carries was observed on Linux. (The default, WANT,
/// fragments such a send instead.)
#[test]
fn a_send_over_the_mtu_queues_an_error_of_this_hosts() {
    let _serial = serial();
    let mut expected = errno::EMSGSIZE.to_ne_bytes().to_vec();
    expected.extend_from_slice(&[1, 0, 0, 0]);
    expected.extend_from_slice(&1500u32.to_ne_bytes());
    expected.extend_from_slice(&[0; 20]);
    // Its 1481 bytes are one more than fit, and UDP's header adds to them.
    let data = message(8, 0, 7, 1, &[0; 1473]);
    for (sk, port) in [(endpoint(), 33434), (open(SOCK_RAW, 1).unwrap(), 0)] {
        opts::setsockopt(&sk, IPPROTO_IP, IP_MTU_DISCOVER, &3i32.to_ne_bytes()).unwrap();
        let dest = || Some(SockAddr::Inet { addr: FAR, port: 33434 });
        assert_eq!(send(&sk, &data, dest()), Err(errno::EMSGSIZE));
        assert_eq!(recv(&sk, 9, MSG_ERRQUEUE).0, Err(errno::EAGAIN), "without the option");
        set(&sk, IP_RECVERR);
        set(&sk, IP_RECVTTL);
        for _ in 0..2 {
            assert_eq!(send(&sk, &data, dest()), Err(errno::EMSGSIZE));
        }
        for _ in 0..2 {
            assert_eq!(sk.common.peek_error(), 0, "the send returned it");
            assert_ne!(sk.ops().poll(&sk) & POLLERR, 0);
            let (count, msg) = recv(&sk, 9, MSG_ERRQUEUE);
            assert_eq!((count, msg.out_flags), (Ok(0), MSG_ERRQUEUE));
            assert_eq!(msg.from, Some(SockAddr::Inet { addr: FAR, port }));
            assert_eq!(control(&msg), [(IPPROTO_IP, IP_RECVERR, expected.clone())]);
        }
        assert_eq!(sk.ops().poll(&sk) & POLLERR, 0);
        // More than any IPv4 packet holds is refused before there is a packet.
        assert_eq!(send(&sk, &[8; 65516], dest()), Err(errno::EMSGSIZE));
        assert_eq!(recv(&sk, 9, MSG_ERRQUEUE).0, Err(errno::EAGAIN));
    }
}

#[test]
fn reading_an_error_raises_the_next_one() {
    let _serial = serial();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet([0; 4])).unwrap();
    set(&sk, IP_RECVERR);
    let probe = udp_probe(&sk, b"DATA");
    report(11, 0, 0, 17, &probe);
    report(3, 3, 0, 17, &probe);
    sk.common.take_error();
    assert_ne!(sk.ops().poll(&sk) & POLLERR, 0, "errors are still queued");
    let (count, msg) = recv(&sk, 3, MSG_ERRQUEUE);
    assert_eq!((count, msg.out_flags), (Ok(3), MSG_ERRQUEUE | 0x20));
    assert_eq!(sk.common.peek_error(), errno::ECONNREFUSED);
    assert!(recv(&sk, 9, MSG_ERRQUEUE).0.is_ok());
    assert_eq!(sk.common.peek_error(), 0);
    assert_eq!(sk.ops().poll(&sk) & POLLERR, 0);
    assert_eq!(recv(&sk, 9, MSG_ERRQUEUE).0, Err(errno::EAGAIN));
}

#[test]
fn queued_errors_are_bounded_and_go_with_the_option() {
    let _serial = serial();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet([0; 4])).unwrap();
    set(&sk, IP_RECVERR);
    sk.common.with_opts(|o| o.rcvbuf = 2304);
    let probe = udp_probe(&sk, &[0; 512]);
    for _ in 0..1000 {
        report(11, 0, 0, 17, &probe);
    }
    let mut queued = 0;
    while recv(&sk, 600, MSG_ERRQUEUE).0.is_ok() {
        queued += 1;
    }
    assert!((1..=8).contains(&queued), "{queued} errors in a 2304-byte buffer");
    report(11, 0, 0, 17, &probe);
    opts::setsockopt(&sk, IPPROTO_IP, IP_RECVERR, &0i32.to_ne_bytes()).unwrap();
    assert_eq!(recv(&sk, 600, MSG_ERRQUEUE).0, Err(errno::EAGAIN));
}

/// A Datagram Too Big report about a TCP segment, once the connection accepts
/// it, lowers the path MTU IP_MTU reads (IP_MTU(2const)) to the size that
/// connection now sends, though this check sends no UDP datagram to that
/// destination; after a report no connection accepts, the path MTU stays the
/// link's 1500. The short segment is the boundary: its 508-byte next hop is
/// below TCP's 552-byte floor, so the accepted size equals the quoted length.
/// The destinations are this check's own, so other checks' estimates stay as
/// they were.
#[test]
fn an_accepted_tcp_report_sets_the_path_mtu() {
    let _serial = serial();
    // (destination, connection as (MSS, first unacked, in flight), segment
    // data bytes, next-hop MTU, IP_MTU afterwards)
    let cases = [
        ([198, 51, 100, 7], None, 1460, 1400, 1500),
        ([198, 51, 100, 8], Some((1460, 0, 1460)), 1460, 1400, 1400),
        ([198, 51, 100, 9], Some((1460, 0, 512)), 512, 508, 552),
    ];
    for (dst, connection, data, next_hop, mtu) in cases {
        *net::tcp::CONNECTION.lock().unwrap() = connection;
        // A segment with Don't Fragment, as TCP sends, its sequence the first
        // unacknowledged (0); the router returns its IP header and first 8
        // bytes (RFC 792).
        let tcp = vec![0; 20 + data];
        let segment = Ipv4Packet::try_build(HOST, dst, net::ipv4::PROTOCOL_TCP, 64, &tcp).unwrap();
        arrive(ROUTER, HOST, PROTOCOL_ICMP, &message(3, 4, 0, next_hop, &segment[..28]));
        assert_eq!(net::path_mtu([0; 4], dst, None.into(), net::pmtu::WANT), mtu, "connection: {connection:?}");
    }
    *net::tcp::CONNECTION.lock().unwrap() = None;
}
