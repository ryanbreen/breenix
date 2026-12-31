//! The options a web server sets: TCP_CORK, TCP_DEFER_ACCEPT, and TCP_FASTOPEN,
//! by tcp(7), with the values and the times that Linux showed from outside.
use crate::errno::{EINVAL, EOPNOTSUPP};
use crate::harness::{self, data, Flow, PEER_IP, PEER_PORT};
use crate::net::interface::Link;
use crate::net::ipv4::Ipv4Packet;
use crate::net::socket_rows::LISTEN;
use crate::net::tcp::lookup_probe::{Fixture, Index, VISITS};
use crate::net::tcp::{self, TcpFlags};
use crate::net::LOCAL_IP;
use crate::socket::addr::SockAddr;
use crate::socket::object::{OptBuf, Socket, SocketProto};
use crate::socket::opts::{
    self, IPPROTO_TCP, TCP_CORK, TCP_DEFER_ACCEPT, TCP_FASTOPEN, TCP_FASTOPEN_CONNECT, TCP_NODELAY,
};
use crate::socket::tcp::TcpSock;
use std::sync::Arc;

fn set(sk: &Arc<Socket>, name: i32, value: i32) -> Result<(), i32> {
    opts::setsockopt(sk, IPPROTO_TCP, name, &value.to_ne_bytes())
}

fn get(sk: &Socket, name: i32) -> i32 {
    let mut out = OptBuf::new();
    opts::getsockopt(sk, IPPROTO_TCP, name, &mut out).unwrap();
    i32::from_ne_bytes(out.bytes[..4].try_into().unwrap())
}

/// Our data's sequence number, `n` bytes in.
fn at(flow: &Flow, n: u32) -> u32 {
    flow.data_start.wrapping_add(n)
}

/// An open flow and the socket over it, with the cork in.
fn corked(port: u16) -> (Flow, Arc<Socket>) {
    let flow = Flow::open(port, 700, false);
    flow.sent();
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    assert_eq!(get(&sk, TCP_CORK), 0);
    set(&sk, TCP_CORK, 1).unwrap();
    assert_eq!(get(&sk, TCP_CORK), 1);
    (flow, sk)
}

#[test]
fn a_cork_holds_a_short_segment_until_it_is_taken_out() {
    let _serial = harness::lock(5_000_000);
    let (flow, sk) = corked(41701);
    flow.write(300);
    assert_eq!(data(&flow.sent()), [], "nothing is in flight, and still it waits");
    flow.write(500);
    assert_eq!(data(&flow.sent()), [(at(&flow, 0), 700)], "a whole segment goes");
    set(&sk, TCP_CORK, 0).unwrap();
    assert_eq!(data(&flow.sent()), [(at(&flow, 700), 100)], "Nagle does not hold it for the 700 in flight");
    flow.write(50);
    assert!(flow.sent().is_empty(), "Nagle holds what comes later");
    flow.ack(at(&flow, 800));
    assert_eq!(data(&flow.sent()), [(at(&flow, 800), 50)]);
    flow.ack(at(&flow, 850));
}

/// What the peer's window has no room for when the cork is taken out goes once
/// it does, and does not wait until all before it is acknowledged.
#[test]
fn a_cork_taken_out_with_the_window_full_lets_go_of_all_it_held() {
    let _serial = harness::lock(5_005_000);
    let (mut flow, sk) = corked(41704);
    flow.set_window(1400);
    flow.ack(at(&flow, 0));
    flow.write(1500);
    assert_eq!(data(&flow.sent()), [(at(&flow, 0), 700), (at(&flow, 700), 700)]);
    set(&sk, TCP_CORK, 0).unwrap();
    assert!(flow.sent().is_empty(), "the window is full");
    flow.ack(at(&flow, 700));
    assert_eq!(data(&flow.sent()), [(at(&flow, 1400), 100)]);
    flow.ack(at(&flow, 1500));
}

#[test]
fn a_cork_lets_go_after_200_ms_and_for_nodelay_and_a_fin() {
    let _serial = harness::lock(5_010_000);
    let (flow, sk) = corked(41702);
    flow.write(10);
    harness::advance(199);
    tcp::run_timers();
    assert_eq!(data(&flow.sent()), []);
    harness::advance(1);
    tcp::run_timers();
    assert_eq!(data(&flow.sent()), [(at(&flow, 0), 10)]);

    // The next one is held anew, and TCP_NODELAY sends it with the cork in.
    flow.write(20);
    assert_eq!(data(&flow.sent()), []);
    set(&sk, TCP_NODELAY, 1).unwrap();
    assert_eq!(data(&flow.sent()), [(at(&flow, 10), 20)]);
    flow.write(30);
    assert!(flow.sent().is_empty(), "the cork outlasts TCP_NODELAY");
    tcp::tcp_shutdown(&flow.id, false, true);
    assert_eq!(data(&flow.sent()), [(at(&flow, 30), 30)]);
}

/// A listener with the option, and a function that brings one client to it.
fn deferring(port: u16, seconds: i32) -> Arc<Socket> {
    listening(port, seconds, 8)
}

fn listening(port: u16, seconds: i32, backlog: i32) -> Arc<Socket> {
    let sk = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap();
    sk.ops().bind(&sk, &SockAddr::Inet { addr: LOCAL_IP, port }).unwrap();
    set(&sk, TCP_DEFER_ACCEPT, seconds).unwrap();
    sk.ops().listen(&sk, backlog).unwrap();
    sk
}

fn deliver(peer_port: u16, port: u16, seq: u32, ack: u32, flags: TcpFlags, payload: &[u8]) {
    let segment = tcp::build_tcp_packet_with_checksum(
        PEER_IP, LOCAL_IP, peer_port, port, seq, ack, flags, u16::MAX, payload,
    );
    let ip = Ipv4Packet { src_ip: PEER_IP, dst_ip: LOCAL_IP, link: Link::Ethernet(0), payload: &segment, ttl: 64, tos: 0 };
    tcp::handle_tcp(&ip, segment.as_slice());
}

/// A SYN, and what acknowledges its answer.
fn knock(peer_port: u16, port: u16) -> u32 {
    deliver(peer_port, port, 100, 0, TcpFlags::syn(), &[]);
    // An ACK of an earlier connection may come behind it.
    let mut sent = harness::take_sent(port).into_iter();
    sent.rfind(|sent| sent.flags & 2 != 0).expect("a SYN+ACK").seq.wrapping_add(1)
}

/// The three-way handshake, and the acknowledgment the client sends with data.
fn arrive(peer_port: u16, port: u16) -> u32 {
    let ack = knock(peer_port, port);
    deliver(peer_port, port, 101, ack, TcpFlags::ack(), &[]);
    ack
}

/// How many connections the tables show waiting for accept at `port`.
fn waiting(port: u16) -> usize {
    let mut rows = tcp::rows(false).unwrap();
    rows.find(|(row, _)| (row.local.1, row.state) == (port, LISTEN)).unwrap().0.rx
}

fn accepted(sk: &Arc<Socket>) -> Option<(Arc<Socket>, u16)> {
    match sk.ops().accept(sk, true) {
        Ok((child, SockAddr::Inet { port, .. })) => Some((child, port)),
        Ok(_) => panic!("an IPv4 peer"),
        Err(_) => None,
    }
}

#[test]
fn a_deferred_connection_waits_for_data_a_fin_or_its_time() {
    let _serial = harness::lock(5_020_000);
    let port = 15401;
    let sk = deferring(port, 5);
    assert_eq!(get(&sk, TCP_DEFER_ACCEPT), 7);
    let silent = arrive(PEER_PORT, port);
    let speaks = arrive(PEER_PORT + 1, port);
    let leaves = arrive(PEER_PORT + 2, port);
    let _ = silent;
    assert!(accepted(&sk).is_none(), "none has said anything");

    deliver(PEER_PORT + 1, port, 101, speaks, TcpFlags::ack(), b"GET /");
    let (child, peer) = accepted(&sk).expect("the one with data");
    assert_eq!((peer, get(&child, TCP_DEFER_ACCEPT)), (PEER_PORT + 1, 0));
    deliver(PEER_PORT + 2, port, 101, leaves, TcpFlags::fin_ack(), &[]);
    assert_eq!(accepted(&sk).map(|(_, peer)| peer), Some(PEER_PORT + 2));

    harness::advance(6_999);
    tcp::run_timers();
    assert!(accepted(&sk).is_none());
    harness::advance(1);
    tcp::run_timers();
    assert_eq!(accepted(&sk).map(|(_, peer)| peer), Some(PEER_PORT));
}

/// Ten SYNs come before the first acknowledgment: no more connections than the
/// backlog has room for are established. The others go on when there is room.
#[test]
fn a_burst_stays_within_the_backlog() {
    let _serial = harness::lock(5_050_000);
    let port = 15404;
    let sk = listening(port, 0, 2);
    let clients: Vec<_> = (0..10).map(|n| (PEER_PORT + n, knock(PEER_PORT + n, port))).collect();
    let acknowledge = || clients.iter().for_each(|(peer, ack)| deliver(*peer, port, 101, *ack, TcpFlags::ack(), &[]));
    let take = || std::iter::from_fn(|| accepted(&sk).map(|(_, peer)| peer - PEER_PORT)).collect::<Vec<_>>();
    clients.iter().for_each(|(peer, ack)| deliver(*peer, port, 101, *ack, TcpFlags::ack(), &[]));
    assert_eq!(waiting(port), 3);
    assert_eq!(harness::take_sent(port), [], "none is reset");
    assert_eq!(take(), [0, 1, 2]);
    harness::advance(1_000);
    tcp::run_timers();
    let again = harness::take_sent(port).iter().filter(|sent| sent.flags & 2 != 0).count();
    assert_eq!(again, 7, "the SYN+ACKs come again");
    acknowledge();
    assert_eq!((waiting(port), take()), (3, vec![3, 4, 5]));
}

/// What waits for data is not for accept yet: neither the tables nor the backlog
/// count it, until its data comes and there is room.
#[test]
fn a_deferred_connection_is_not_in_the_backlog() {
    let _serial = harness::lock(5_060_000);
    let port = 15405;
    let sk = listening(port, 5, 1);
    let clients: Vec<_> = (0..5).map(|n| (PEER_PORT + n, arrive(PEER_PORT + n, port))).collect();
    let speak = |n: usize| deliver(clients[n].0, port, 101, clients[n].1, TcpFlags::ack(), b"GET /");
    assert!(waiting(port) == 0 && accepted(&sk).is_none());
    (0..3).for_each(speak);
    assert_eq!(waiting(port), 2);
    let children = [(); 2].map(|()| accepted(&sk).unwrap());
    assert!(accepted(&sk).is_none());
    speak(2);
    assert_eq!(waiting(port), 1);
    // The time of two is up, and one has room.
    harness::advance(7_000);
    tcp::run_timers();
    assert_eq!(waiting(port), 2);
    let more = [(); 2].map(|()| accepted(&sk).unwrap());
    harness::advance(1_000);
    tcp::run_timers();
    assert_eq!(waiting(port), 1);
    drop((children, more));
}

/// The time of many deferred connections is up at once, on a port with many
/// others. None of them has the others looked at, with the tables held.
#[test]
fn the_end_of_a_deferral_does_not_look_at_the_other_connections() {
    let _serial = harness::lock(5_070_000);
    let _fixture = Fixture::new();
    let port = 15406;
    let sk = listening(port, 5, 20);
    let speak = |peer: u16| {
        let ack = arrive(peer, port);
        deliver(peer, port, 101, ack, TcpFlags::ack(), b"GET /");
        accepted(&sk).unwrap().0
    };
    let busy: Vec<_> = (0..300).map(|n| speak(2_000 + n)).collect();
    for n in 0..60 {
        arrive(3_000 + n, port);
    }
    harness::advance(7_000);
    VISITS.set([0; 3]);
    tcp::run_timers();
    let [connections, _, bindings] = VISITS.get();
    assert_eq!(waiting(port), 21, "one more than the backlog");
    assert_eq!(bindings, 0);
    assert!(connections <= 2 * 360, "{connections} looked at");
    // Nor do a SYN and the end of a handshake, once there is room for them.
    let taken = [(); 2].map(|()| accepted(&sk).unwrap());
    VISITS.set([0; 3]);
    arrive(4_000, port);
    // They look at the two counts of the port, and at no connection for each.
    assert!(VISITS.get()[Index::Bind as usize] <= 4);
    drop((busy, taken));
}

/// Each way in which a connection leaves what waits for accept makes room.
#[test]
fn what_no_longer_waits_for_accept_makes_room() {
    let _serial = harness::lock(5_080_000);
    let _fixture = Fixture::new();
    let port = 15407;
    let sk = listening(port, 0, 1);
    for round in 0..3 {
        let peers = [0, 1].map(|n| PEER_PORT + 10 * round + n);
        let acks = peers.map(|peer| arrive(peer, port));
        assert_eq!(waiting(port), 2);
        deliver(PEER_PORT + 500, port, 100, 0, TcpFlags::syn(), &[]);
        assert_eq!(harness::take_sent(port), [], "accept is behind");
        // One is reset by its peer, and one is accepted.
        deliver(peers[0], port, 101, acks[0], TcpFlags::rst(), &[]);
        assert_eq!(accepted(&sk).map(|(_, peer)| peer), Some(peers[1]));
        assert_eq!(waiting(port), 0);
        harness::take_sent(port);
    }
    // So do handshakes that end or fail, against their own limit.
    let begin = |peer: u16| {
        deliver(peer, port, 100, 0, TcpFlags::syn(), &[]);
        harness::take_sent(port).pop().map(|sent| sent.seq.wrapping_add(1))
    };
    let begun: Vec<_> = (0..256).map(|n| begin(20_000 + n).unwrap()).collect();
    assert_eq!(begin(21_000), None);
    deliver(20_000, port, 101, begun[0], TcpFlags::rst(), &[]);
    assert!(begin(21_000).is_some());
    assert_eq!(begin(21_001), None);
    deliver(20_001, port, 101, begun[1], TcpFlags::ack(), &[]);
    assert!(begin(21_001).is_some());
    assert_eq!(begin(21_002), None);
}

#[test]
fn a_listener_without_the_option_does_not_wait_for_data() {
    let _serial = harness::lock(5_030_000);
    let sk = deferring(15402, 0);
    arrive(PEER_PORT, 15402);
    assert!(accepted(&sk).is_some());
}

/// As Linux answers with tcp_fastopen at 0.
#[test]
fn fast_open_is_off_and_says_so() {
    let _serial = harness::lock(5_040_000);
    let sk = deferring(15403, 0);
    assert_eq!((set(&sk, TCP_FASTOPEN, 5), get(&sk, TCP_FASTOPEN)), (Ok(()), 5));
    assert_eq!((set(&sk, TCP_FASTOPEN, 1 << 20), get(&sk, TCP_FASTOPEN)), (Ok(()), 4096));
    assert_eq!(set(&sk, TCP_FASTOPEN, -1), Err(EINVAL));
    let flow = Flow::open(41703, 700, false);
    let connected = Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(flow.id))).unwrap();
    assert_eq!(set(&connected, TCP_FASTOPEN, 5), Err(EINVAL));
    assert_eq!(set(&connected, TCP_FASTOPEN_CONNECT, 1), Err(EOPNOTSUPP));
}
