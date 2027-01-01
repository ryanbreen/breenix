//! TCP over IPv6, and IPv6 sockets that serve both versions (RFC 9293, RFC 3493
//! section 5.3, and ipv6(7)), through the real option dispatch, socket adapter,
//! and TCP. The state machine is the one the other checks drive over IPv4.

use crate::errno::{
    EADDRINUSE, EADDRNOTAVAIL, EAFNOSUPPORT, EHOSTUNREACH, EINPROGRESS, EINVAL, ENETUNREACH,
};
use crate::harness::{self, ANOTHER_IP, PEER6, PEER_IP, PEER_PORT};
use crate::net::inet6::{HOP_LIMITS, LEARNED, LOCAL6, MARKS};
use crate::net::interface::Link;
use crate::net::ip::Ip;
use crate::net::ipv6::{Addr, Marks, LOOPBACK, UNSPECIFIED};
use crate::net::tcp::{self, Arrived, ConnectionId, TcpFlags, TcpState};
use crate::net::LOCAL_IP;
use crate::socket::addr::SockAddr;
use crate::socket::object::{RecvMsg, SendMsg, Socket, SocketProto};
use crate::socket::opts::{
    self, IPPROTO_IP, IPPROTO_IPV6, IPV6_MTU, IPV6_MTU_DISCOVER, IPV6_PKTINFO, IPV6_TCLASS, IPV6_TRANSPARENT,
    IPV6_UNICAST_HOPS, IPV6_V6ONLY, IP_TRANSPARENT,
};
use crate::socket::tcp::TcpSock;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const ETH0: u32 = 2;
const ALL_NODES: Addr = crate::net::ipv6::ALL_NODES;

fn socket(family: u16) -> Arc<Socket> {
    Socket::new(family, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap()
}

fn set(sk: &Arc<Socket>, name: i32, value: i32) -> Result<(), i32> {
    opts::setsockopt(sk, IPPROTO_IPV6, name, &value.to_ne_bytes())
}

fn v6(addr: Addr, port: u16) -> SockAddr {
    SockAddr::Inet6 { addr, port, scope_id: 0 }
}

fn on_link(addr: Addr, port: u16) -> SockAddr {
    SockAddr::Inet6 { addr, port, scope_id: ETH0 }
}

fn mapped(addr: [u8; 4], port: u16) -> SockAddr {
    v6(Ip::v4(addr).as_v6(), port)
}

fn bound(family: u16, addr: SockAddr, v6only: bool) -> Result<Arc<Socket>, i32> {
    let sk = socket(family);
    if v6only {
        set(&sk, IPV6_V6ONLY, 1).unwrap();
    }
    sk.ops().bind(&sk, &addr)?;
    Ok(sk)
}

fn deliver(peer: (Ip, u16), to: (Ip, u16), seq: u32, ack: u32, flags: TcpFlags, data: &[u8]) {
    let segment = tcp::build_tcp_packet_with_checksum(
        peer.0, to.0, peer.1, to.1, seq, ack, flags, u16::MAX, data,
    );
    let ip = Arrived { link: Link::Ethernet(0), src: peer.0, dst: to.0 };
    tcp::handle_tcp(ip, segment.as_slice());
    tcp::drain_deferred_tx();
}

/// The peer's three-way handshake with a listener. False when it was refused
/// with a reset.
fn handshake(peer: Ip, peer_port: u16, to: Ip, port: u16) -> bool {
    deliver((peer, peer_port), (to, port), 100, 0, TcpFlags::syn(), &[]);
    let answer = harness::take_sent(port).pop().expect("an answer to the SYN");
    if TcpFlags::from_byte(answer.flags).rst {
        return false;
    }
    let ack = answer.seq.wrapping_add(1);
    deliver((peer, peer_port), (to, port), 101, ack, TcpFlags::ack(), &[]);
    true
}

fn read(sk: &Arc<Socket>, cap: usize) -> Result<Vec<u8>, i32> {
    let mut msg = RecvMsg {
        cap,
        data: Vec::new(),
        flags: 0,
        nonblock: true,
        out_flags: 0,
        from: None,
        rights: Vec::new(),
        cred: None,
        control: Default::default(),
    };
    sk.ops().recvmsg(sk, &mut msg)?;
    Ok(msg.data)
}

fn write(sk: &Arc<Socket>, data: &[u8]) -> Result<usize, i32> {
    sk.ops().sendmsg(sk, &mut SendMsg {
        data,
        dest: None,
        flags: 0,
        nonblock: true,
        rights: Vec::new(),
        cred: crate::socket::object::UCred::KERNEL,
        info: None,
        control6: Default::default(),
    })
}

#[test]
fn a_connection_to_a_link_local_peer_carries_data_both_ways() {
    let _clock = harness::lock(1000);
    let port = 16001;
    let sk = bound(10, v6(UNSPECIFIED, port), false).unwrap();
    set(&sk, IPV6_UNICAST_HOPS, 9).unwrap();
    // ECN's two bits are TCP's own.
    set(&sk, IPV6_TCLASS, 0xb8 | 3).unwrap();
    let peer = on_link(PEER6, PEER_PORT);
    assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EINPROGRESS));
    let syn = harness::take_sent(port).pop().expect("a SYN");
    let wish = Link::Ethernet(0).into();
    assert_eq!(*MARKS.lock().unwrap(), Some(Marks { hop_limit: 9, traffic_class: 0xb8, wish }));
    let (here, there) = ((LOCAL6.into(), port), (PEER6.into(), PEER_PORT));
    let ack = syn.seq.wrapping_add(1);
    deliver(there, here, 100, ack, TcpFlags::syn_ack(), &[]);
    let id = ConnectionId { local_ip: here.0, local_port: port, remote_ip: there.0, remote_port: PEER_PORT };
    assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::Established));
    assert_eq!(sk.ops().try_local_name(&sk), Ok(on_link(LOCAL6, port)));
    assert_eq!(sk.ops().peer_name(&sk), Ok(peer));

    harness::take_sent(port);
    deliver(there, here, 101, ack, TcpFlags::ack(), b"over IPv6");
    assert_eq!(read(&sk, 64), Ok(b"over IPv6".to_vec()));
    // The peer's SYN+ACK had no MSS option, so it takes what IPv6's least MTU
    // leaves at a time (RFC 9293 section 3.7.1).
    assert_eq!(write(&sk, &[7; 1300]), Ok(1300));
    let sizes: Vec<_> = harness::take_sent(port).iter().map(|sent| sent.len).filter(|len| *len != 0).collect();
    assert_eq!(sizes, [1220]);
}

/// RFC 8201 section 5.4, and ipv6(7)'s IPV6_MTU and IPV6_MTU_DISCOVER: a
/// connection starts with segments its path and its socket take, and still
/// offers its peer what the interface takes.
#[test]
fn a_connection_starts_within_the_path_and_ipv6_mtu() {
    let _clock = harness::lock(1000);
    let smss = |local_port, remote_port| {
        let id = ConnectionId { local_ip: LOCAL6.into(), local_port, remote_ip: PEER6.into(), remote_port };
        tcp::tcp_sender_info(&id).unwrap().smss
    };
    let connect = |port, options: &[(i32, i32)]| {
        let sk = bound(10, v6(UNSPECIFIED, port), false).unwrap();
        options.iter().for_each(|(name, value)| set(&sk, *name, *value).unwrap());
        assert_eq!(sk.ops().connect(&sk, &on_link(PEER6, PEER_PORT), true), Err(EINPROGRESS));
        assert_eq!(harness::take_sent(port)[0].mss, Some(1440));
        (smss(port, PEER_PORT), sk)
    };
    // A SYN that offers 1440 bytes.
    let accept = |port, options: &[(i32, i32)]| {
        let sk = bound(10, v6(UNSPECIFIED, port), false).unwrap();
        sk.ops().listen(&sk, 4).unwrap();
        options.iter().for_each(|(name, value)| set(&sk, *name, *value).unwrap());
        let (src, dst): (Ip, Ip) = (PEER6.into(), LOCAL6.into());
        let mut syn = tcp::build_tcp_packet(6100, port, 100, 0, TcpFlags::syn(), u16::MAX, &[2, 4, 5, 0xa0]);
        syn[12] = 0x60;
        let sum = tcp::tcp_checksum(src, dst, &syn);
        syn[16..18].copy_from_slice(&sum.to_be_bytes());
        tcp::handle_tcp(Arrived { link: Link::Ethernet(0), src, dst }, syn.as_slice());
        assert_eq!(harness::take_sent(port)[0].mss, Some(1440));
        smss(port, 6100)
    };
    assert_eq!((connect(16071, &[]).0, accept(16072, &[])), (1440, 1440));
    LEARNED.store(1300, Ordering::Relaxed);
    let on_path = (connect(16073, &[]).0, accept(16074, &[]), connect(16075, &[(IPV6_MTU_DISCOVER, 3)]).0);
    LEARNED.store(u32::MAX, Ordering::Relaxed);
    assert_eq!(on_path, (1240, 1240, 1440), "PROBE does not look at the path's");
    let asked = [(IPV6_MTU, 1280)];
    assert_eq!((connect(16076, &asked).0, accept(16077, &asked)), (1220, 1220));
    // One that is open takes it from then on.
    let (before, sk) = connect(16078, &[]);
    set(&sk, IPV6_MTU, 1400).unwrap();
    assert_eq!((before, smss(16078, PEER_PORT)), (1440, 1340));
}

/// RFC 3542 section 6.2: a TCP socket's address is bind's to choose.
#[test]
fn ipv6_pktinfo_gives_a_tcp_socket_no_address() {
    let _clock = harness::lock(1000);
    let sk = socket(10);
    let info = |addr: Addr, index: u32| {
        let value = [&addr[..], &index.to_ne_bytes()[..]].concat();
        opts::setsockopt(&sk, IPPROTO_IPV6, IPV6_PKTINFO, &value)
    };
    assert_eq!((info(LOCAL6, 0), info(LOCAL6, ETH0), info(UNSPECIFIED, ETH0)), (Err(EINVAL), Err(EINVAL), Ok(())));
    // The interface it may name.
    assert_eq!(sk.ops().connect(&sk, &v6(PEER6, PEER_PORT), true), Err(EINPROGRESS));
}

/// RFC 8200 section 8.3: 40 bytes of header and 20 of TCP leave 1440 of a
/// 1500-byte MTU.
#[test]
fn the_mss_leaves_room_for_the_longer_header() {
    let _clock = harness::lock(1000);
    let connect = |remote: Ip, from: Ip, port| {
        let ends = tcp::Ends { at: from.into(), port, from, remote: (remote, PEER_PORT) };
        let owner = crate::process::process::ProcessId(1);
        let id = tcp::tcp_connect_socket(ends, owner, 64, 65536, Default::default(), None).unwrap();
        tcp::tcp_sender_info(&id).unwrap().smss
    };
    assert_eq!(connect(PEER6.into(), LOCAL6.into(), 16010), 1440);
    assert_eq!(connect(PEER_IP.into(), LOCAL_IP.into(), 16011), 1460);
    assert_eq!(connect(LOOPBACK.into(), LOOPBACK.into(), 16012), u32::from(tcp::LOOPBACK_MSS));
    tcp::limit_mss(Link::FIRST, 1300);
    let smss = |local: Ip, port, remote: Ip| {
        let id = ConnectionId { local_ip: local, local_port: port, remote_ip: remote, remote_port: PEER_PORT };
        tcp::tcp_sender_info(&id).unwrap().smss
    };
    assert_eq!(smss(LOCAL6.into(), 16010, PEER6.into()), 1240);
    assert_eq!(smss(LOCAL_IP.into(), 16011, PEER_IP.into()), 1260);
    assert_eq!(smss(LOOPBACK.into(), 16012, LOOPBACK.into()), u32::from(tcp::LOOPBACK_MSS));
    // A route of its own MTU lowers what goes that way, and what comes after.
    let route = &crate::net::ROUTE_MTU;
    route.store(1280, std::sync::atomic::Ordering::Relaxed);
    tcp::limit_to_ways();
    let after = connect(PEER_IP.into(), LOCAL_IP.into(), 16013);
    route.store(u16::MAX, std::sync::atomic::Ordering::Relaxed);
    assert_eq!((smss(LOCAL6.into(), 16010, PEER6.into()), smss(LOCAL_IP.into(), 16011, PEER_IP.into()), after), (1220, 1240, 1240));
    assert_eq!(smss(LOOPBACK.into(), 16012, LOOPBACK.into()), u32::from(tcp::LOOPBACK_MSS));
}

#[test]
fn a_dual_listener_takes_both_versions_and_an_ipv6_only_one_does_not() {
    let _clock = harness::lock(1000);
    let dual = socket(10);
    dual.ops().bind(&dual, &v6(UNSPECIFIED, 16021)).unwrap();
    dual.ops().listen(&dual, 4).unwrap();
    assert!(handshake(PEER_IP.into(), 6000, LOCAL_IP.into(), 16021));
    let (child, peer) = dual.ops().accept(&dual, true).unwrap();
    assert_eq!((child.family, peer), (10, mapped(PEER_IP, 6000)));
    assert_eq!(child.ops().try_local_name(&child), Ok(mapped(LOCAL_IP, 16021)));
    assert!(handshake(PEER6.into(), 6000, LOCAL6.into(), 16021));
    let (_child, peer) = dual.ops().accept(&dual, true).unwrap();
    assert_eq!(peer, on_link(PEER6, 6000));

    // Both are the listener's table, and not IPv4's.
    let rows = |v6: bool| crate::net::tcp::proc_net_tcp(v6).unwrap();
    assert!(rows(true).contains(": 00000000000000000000000000000000:3E95 00000000000000000000000000000000:0000 0A "));
    assert!(rows(true).contains(" 0000000000000000FFFF0000"));
    assert!(!rows(false).contains(":3E95 "));
    let only = bound(10, v6(UNSPECIFIED, 16022), true).unwrap();
    only.ops().listen(&only, 4).unwrap();
    assert!(!handshake(PEER_IP.into(), 6001, LOCAL_IP.into(), 16022));
    assert!(handshake(PEER6.into(), 6001, LOCAL6.into(), 16022));
    // The port is free for IPv4, whose own listener then takes its segments.
    let v4 = bound(2, SockAddr::Inet { addr: [0; 4], port: 16022 }, false).unwrap();
    v4.ops().listen(&v4, 4).unwrap();
    assert!(handshake(PEER_IP.into(), 6002, LOCAL_IP.into(), 16022));
    assert!(v4.ops().accept(&v4, true).is_ok());

    // A dual listener does not share its port with either.
    let any4 = SockAddr::Inet { addr: [0; 4], port: 16021 };
    assert_eq!(bound(2, any4, false).err(), Some(EADDRINUSE));
    assert_eq!(bound(10, v6(LOOPBACK, 16021), true).err(), Some(EADDRINUSE));
}

#[test]
fn an_ipv6_socket_reaches_an_ipv4_peer_by_its_mapped_address() {
    let _clock = harness::lock(1000);
    let sk = bound(10, v6(UNSPECIFIED, 16031), false).unwrap();
    let peer = mapped(PEER_IP, PEER_PORT);
    let asked = HOP_LIMITS.load(Ordering::Relaxed);
    assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EINPROGRESS));
    let syn = harness::take_sent(16031).pop().expect("a SYN");
    let (here, there) = ((LOCAL_IP.into(), 16031), (PEER_IP.into(), PEER_PORT));
    deliver(there, here, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack(), &[]);
    assert_eq!(sk.ops().peer_name(&sk), Ok(peer));
    assert_eq!(sk.ops().try_local_name(&sk), Ok(mapped(LOCAL_IP, 16031)));
    // Its options change nothing of IPv6's, whose locks it leaves alone.
    opts::setsockopt(&sk, opts::IPPROTO_TCP, opts::TCP_NODELAY, &1i32.to_ne_bytes()).unwrap();
    assert_eq!(HOP_LIMITS.load(Ordering::Relaxed), asked);

    let only = bound(10, v6(UNSPECIFIED, 16032), true).unwrap();
    assert_eq!(only.ops().connect(&only, &peer, true), Err(ENETUNREACH));
    assert_eq!(bound(10, mapped(LOCAL_IP, 16033), true).err(), Some(EINVAL));
    let named = bound(10, on_link(LOCAL6, 16034), false).unwrap();
    assert_eq!(named.ops().connect(&named, &peer, true), Err(ENETUNREACH));
}

#[test]
fn addresses_a_connection_cannot_use_are_refused() {
    let _clock = harness::lock(1000);
    let sk = socket(10);
    let connect = |to: SockAddr| sk.ops().connect(&sk, &to, true);
    assert_eq!(connect(v6(PEER6, PEER_PORT)), Err(EINVAL), "no scope");
    assert_eq!(connect(on_link(ALL_NODES, PEER_PORT)), Err(ENETUNREACH), "a group");
    let global = [0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    assert_eq!(connect(v6(global, PEER_PORT)), Err(ENETUNREACH), "no route");
    assert_eq!(connect(SockAddr::Inet { addr: PEER_IP, port: PEER_PORT }), Err(EAFNOSUPPORT));
    assert_eq!(bound(10, v6(global, 16041), false).err(), Some(EADDRNOTAVAIL));
    assert_eq!(bound(10, v6(LOCAL6, 16041), false).err(), Some(EINVAL), "no scope");
    // None of them kept a port: the socket is still unbound.
    assert_eq!(sk.ops().try_local_name(&sk), Ok(v6(UNSPECIFIED, 0)));
}

/// IP_TRANSPARENT, which is IPV6_TRANSPARENT too: a connection from another host's
/// address, but not from a group's.
#[test]
fn a_transparent_socket_connects_from_another_hosts_address() {
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let own = |port| SockAddr::Inet { addr: ANOTHER_IP, port };
    assert_eq!(bound(2, own(16045), false).err(), Some(EADDRNOTAVAIL));
    let transparent = |family: u16| {
        let sk = socket(family);
        let (level, name) = if family == 2 { (IPPROTO_IP, IP_TRANSPARENT) } else { (IPPROTO_IPV6, IPV6_TRANSPARENT) };
        opts::setsockopt(&sk, level, name, &1i32.to_ne_bytes()).unwrap();
        sk
    };
    let sk = transparent(2);
    let group = SockAddr::Inet { addr: [239, 1, 1, 1], port: 16045 };
    assert_eq!(sk.ops().bind(&sk, &group), Err(EADDRNOTAVAIL));
    for (family, port, here, to) in
        [(2, 16045, own(16045), peer), (10, 16046, mapped(ANOTHER_IP, 16046), mapped(PEER_IP, PEER_PORT))]
    {
        let sk = transparent(family);
        sk.ops().bind(&sk, &here).unwrap();
        assert_eq!(sk.ops().connect(&sk, &to, true), Err(EINPROGRESS));
        assert!(TcpFlags::from_byte(harness::take_sent(port).pop().expect("a SYN").flags).syn);
        let id = ConnectionId {
            local_ip: ANOTHER_IP.into(),
            local_port: port,
            remote_ip: PEER_IP.into(),
            remote_port: PEER_PORT,
        };
        assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::SynSent));
        assert_eq!(sk.ops().try_local_name(&sk), Ok(here));
    }
}

/// An error for our SYN ends the attempt, so that a program can go on to
/// another address. One for a segment that was not sent does nothing, and
/// neither does one for an open connection (RFC 9293 section 3.9.2.2).
#[test]
fn an_unreachable_peer_ends_only_an_attempt_to_connect() {
    let _clock = harness::lock(1000);
    let sk = bound(10, v6(UNSPECIFIED, 16051), false).unwrap();
    let peer = on_link(PEER6, PEER_PORT);
    assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EINPROGRESS));
    let syn = harness::take_sent(16051).pop().expect("a SYN");
    let id = ConnectionId {
        local_ip: LOCAL6.into(),
        local_port: 16051,
        remote_ip: PEER6.into(),
        remote_port: PEER_PORT,
    };
    tcp::handle_unreachable(&id, syn.seq.wrapping_add(1), EHOSTUNREACH);
    assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::SynSent));
    tcp::handle_unreachable(&id, syn.seq, EHOSTUNREACH);
    assert_eq!(sk.common.take_error(), EHOSTUNREACH);
    assert_ne!(tcp::tcp_get_state(&id), Some(TcpState::SynSent));

    let sk = bound(10, v6(UNSPECIFIED, 16052), false).unwrap();
    assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EINPROGRESS));
    let syn = harness::take_sent(16052).pop().expect("a SYN");
    let id = ConnectionId { local_port: 16052, ..id };
    let (here, there) = ((LOCAL6.into(), 16052), (PEER6.into(), PEER_PORT));
    deliver(there, here, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack(), &[]);
    tcp::handle_unreachable(&id, syn.seq, EHOSTUNREACH);
    assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::Established));
    assert_eq!(sk.common.peek_error(), 0);
}

/// Cut, long, damaged, and random segments to a listener and to a connection.
/// Those with a right checksum reach the state machine with random fields.
#[test]
fn hostile_segments_leave_the_tables_sound() {
    let _clock = harness::lock(1000);
    let listener = bound(10, v6(UNSPECIFIED, 16061), false).unwrap();
    listener.ops().listen(&listener, 4).unwrap();
    let mut random = 0x1234_5678_9abc_def1u64;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    for round in 0..60_000u32 {
        let v4 = next() % 4 == 0;
        let (src, dst): (Ip, Ip) = if v4 {
            (PEER_IP.into(), LOCAL_IP.into())
        } else {
            (PEER6.into(), LOCAL6.into())
        };
        let len = [next() % 24, next() % 80, next() % 3000][round as usize % 3] as usize;
        let mut segment: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        if len >= 20 {
            segment[..2].copy_from_slice(&(7000 + (next() % 8) as u16).to_be_bytes());
            segment[2..4].copy_from_slice(&16061u16.to_be_bytes());
            if next() % 2 == 0 {
                segment[12] = 0x50;
            }
            if next() % 8 != 0 {
                segment[16..18].fill(0);
                let sum = tcp::tcp_checksum(src, dst, &segment);
                segment[16..18].copy_from_slice(&sum.to_be_bytes());
            }
        }
        tcp::handle_tcp(Arrived { link: Link::Ethernet(0), src, dst }, segment.as_slice());
        if round % 64 == 0 {
            tcp::drain_deferred_tx();
            harness::take_sent(16061);
            harness::advance(500);
            tcp::run_timers();
            while listener.ops().accept(&listener, true).is_ok() {}
        }
    }
    harness::take_sent(16061);
    harness::advance(600_000);
    tcp::run_timers();
    // An ordinary connection still opens.
    while listener.ops().accept(&listener, true).is_ok() {}
    assert!(handshake(PEER6.into(), 7100, LOCAL6.into(), 16061));
    assert!(listener.ops().accept(&listener, true).is_ok());
}
