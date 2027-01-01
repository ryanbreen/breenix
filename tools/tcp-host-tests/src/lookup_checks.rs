//! Fixed-clock checks of the TCP demux and port ownership paths.

use crate::errno::{EADDRINUSE, ENOMEM};
use crate::harness::{self, Flow, PEER_IP, PEER_PORT};
use crate::net::tcp::lookup_probe::{self, Fixture, Index, FAIL, VISITS};
use crate::net::tcp::*;
use crate::net::LOCAL_IP;
use crate::process::process::ProcessId;

use crate::random::siphash as fixture_hash;
use crate::socket::{
    addr::SockAddr,
    object::{ProtoOps, Socket, SocketProto},
    tcp::{TcpSock, TcpSockState},
};

fn socket() -> std::sync::Arc<Socket> {
    Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap()
}

#[test]
fn socket_connect_stream_reservation_precedes_syn_and_publication() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let port = 15030;
    let sk = socket();
    let SocketProto::Tcp(sock) = &sk.proto else {
        unreachable!()
    };
    sock.bind(
        &sk,
        &SockAddr::Inet {
            addr: LOCAL_IP,
            port,
        },
    )
    .unwrap();
    let peer = SockAddr::Inet {
        addr: PEER_IP,
        port: PEER_PORT,
    };
    let id = ConnectionId {
        local_ip: LOCAL_IP.into(),
        local_port: port,
        remote_ip: PEER_IP.into(),
        remote_port: PEER_PORT,
    };
    let entry = std::mem::size_of::<crate::net::packet::Fragment>();

    for count in [64, 128] {
        let (result, failed) =
            crate::fail_alloc::fail_size(count * entry, || sock.connect(&sk, &peer, true));
        assert!(
            failed,
            "stream reservation of {count} entries was not reached"
        );
        assert_eq!(result, Err(ENOMEM));
        assert_eq!(tcp_get_state(&id), None);
        assert!(matches!(sock.state(), TcpSockState::Bound { port: bound, .. } if bound == port));
        assert_eq!(tcp_bind_port(LOCAL_IP, port, false), Err(EADDRINUSE));
        assert!(harness::take_sent(port).is_empty());
    }

    assert_eq!(
        sock.connect(&sk, &peer, true),
        Err(crate::errno::EINPROGRESS)
    );
    assert_eq!(tcp_get_state(&id), Some(TcpState::SynSent));
    assert_eq!(harness::take_sent(port).len(), 1);
}

#[test]
fn socket_accept_stream_reservation_keeps_child_queued_on_failure() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let port = 15031;
    let sk = socket();
    let SocketProto::Tcp(sock) = &sk.proto else {
        unreachable!()
    };
    sock.bind(
        &sk,
        &SockAddr::Inet {
            addr: LOCAL_IP,
            port,
        },
    )
    .unwrap();
    sock.listen(&sk, 4).unwrap();
    let TcpSockState::Listening { id, .. } = sock.state() else {
        unreachable!()
    };
    deliver(LOCAL_IP, port, PEER_PORT, 19, 0, TcpFlags::syn());
    let reply = harness::take_sent(port);
    assert_eq!(reply.len(), 1);
    deliver(
        LOCAL_IP,
        port,
        PEER_PORT,
        20,
        reply[0].seq.wrapping_add(1),
        TcpFlags::ack(),
    );
    assert_eq!(tcp_pending_accept_depth(id), 1);
    let entry = std::mem::size_of::<crate::net::packet::Fragment>();

    for count in [64, 128] {
        let (result, failed) =
            crate::fail_alloc::fail_size(count * entry, || sock.accept(&sk, true));
        assert!(
            failed,
            "stream reservation of {count} entries was not reached"
        );
        assert_eq!(result.err(), Some(ENOMEM));
        assert_eq!(tcp_pending_accept_depth(id), 1);
        assert!(harness::take_sent(port).is_empty());
    }
    // Defect: without memory for its socket, the connection was reset, and an
    // accept that was made again waited for another.
    let object = std::mem::size_of::<Socket>() + 2 * std::mem::size_of::<usize>();
    let (result, failed) = crate::fail_alloc::fail_size(object, || sock.accept(&sk, true));
    assert!(failed, "the socket's allocation of {object} bytes was not reached");
    assert_eq!(result.err(), Some(ENOMEM));
    assert_eq!(tcp_pending_accept_depth(id), 1);
    assert!(harness::take_sent(port).is_empty());

    let (_, peer) = sock.accept(&sk, true).unwrap();
    assert!(matches!(
        peer,
        SockAddr::Inet {
            addr: PEER_IP,
            port: PEER_PORT
        }
    ));
    assert_eq!(tcp_pending_accept_depth(id), 0);
}

/// listen(2): one more than the backlog can wait, and the SYN after them is
/// dropped, so that its sender tries again, not reset. Handshakes under way have
/// a limit of their own. Both numbers are what a Linux container did.
#[test]
fn a_listener_that_is_behind_drops_a_syn_and_does_not_reset_it() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let port = 15040;
    let id = tcp_listen(LOCAL_IP, port, 2, ProcessId(1), false, 64, DEFAULT_RCVBUF, 0, None).unwrap();
    // The flags of the answer to a SYN, whose handshake then ends if `whole`.
    let knock = |peer: u16, whole: bool| {
        deliver(LOCAL_IP, port, peer, 19, 0, TcpFlags::syn());
        let reply = harness::take_sent(port).pop()?;
        if whole {
            deliver(LOCAL_IP, port, peer, 20, reply.seq.wrapping_add(1), TcpFlags::ack());
        }
        Some((reply.flags & 2 != 0, reply.flags & 4 != 0))
    };
    let queue = || {
        let row = rows(false).unwrap().next().unwrap().0;
        assert!(proc_net_tcp(false).unwrap().contains(&format!(" 0A 00000000:{:08X} ", row.rx)));
        (row.rx, row.tx)
    };
    for waiting in 0..3 {
        assert_eq!(queue(), (waiting, 2));
        assert_eq!(knock(1000 + waiting as u16, true), Some((true, false)));
    }
    assert_eq!(knock(2000, true), None);
    assert_eq!(queue(), (3, 2));
    tcp_accept(id).unwrap();
    assert_eq!(knock(2000, true), Some((true, false)));
    // None of these is waiting for accept.
    tcp_accept(id).unwrap();
    let begun = (3000..4000).filter(|peer| knock(*peer, false).is_some()).count();
    assert_eq!((begun, queue()), (256, (2, 2)));
}

fn visits(index: Index, f: impl FnOnce()) -> usize {
    VISITS.set([0; 3]);
    f();
    VISITS.get()[index as usize]
}

fn fail(index: Index, f: impl FnOnce()) {
    FAIL.set(Some(index));
    f();
    assert_eq!(FAIL.take(), None, "the requested reservation was reached");
}

fn active(local_port: u16, remote_port: u16) -> Result<ConnectionId, i32> {
    tcp_connect(
        [0; 4],
        local_port,
        PEER_IP,
        remote_port,
        ProcessId(1),
        64,
        DEFAULT_RCVBUF,
    )
}

fn listen(addr: [u8; 4], port: u16) -> Result<ListenerId, i32> {
    tcp_listen(addr, port, 4, ProcessId(1), false, 64, DEFAULT_RCVBUF, 0, None)
}

fn deliver(dst: [u8; 4], port: u16, peer_port: u16, seq: u32, ack: u32, flags: TcpFlags) {
    let mut wire = [0; 20];
    wire[..2].copy_from_slice(&peer_port.to_be_bytes());
    wire[2..4].copy_from_slice(&port.to_be_bytes());
    wire[4..8].copy_from_slice(&seq.to_be_bytes());
    wire[8..12].copy_from_slice(&ack.to_be_bytes());
    wire[12] = 5 << 4;
    wire[13] = flags.to_byte();
    wire[14..16].copy_from_slice(&u16::MAX.to_be_bytes());
    let checksum = tcp_checksum(PEER_IP, dst, &wire);
    wire[16..18].copy_from_slice(&checksum.to_be_bytes());
    let ip = crate::net::ipv4::Ipv4Packet {
        src_ip: PEER_IP,
        dst_ip: dst,
        link: crate::net::interface::Link::Ethernet(0),
        payload: &wire,
        ttl: 64,
        tos: 0,
    };
    handle_tcp(&ip, wire.as_slice());
}

fn tuple_hash(local_port: u16, remote_port: u16) -> u64 {
    let mut key = [0; 12];
    key[..4].copy_from_slice(&LOCAL_IP);
    key[4..6].copy_from_slice(&local_port.to_be_bytes());
    key[6..10].copy_from_slice(&PEER_IP);
    key[10..].copy_from_slice(&remote_port.to_be_bytes());
    fixture_hash::hash(&[0; 16], &key)
}

/// The hashes of the counts that a holder of `port` is in, the one a bind asks for first.
fn port_hashes(port: u16) -> Vec<u64> {
    let keys = lookup_probe::port_keys(LOCAL_IP.into(), port);
    keys.iter().map(|key| fixture_hash::hash(&[0; 16], key)).collect()
}

fn listener_hash(ip: [u8; 4], port: u16) -> u64 {
    // The IPv4-mapped address, then the port.
    let mut key = [0; 18];
    key[10..12].fill(0xff);
    key[12..16].copy_from_slice(&ip);
    key[16..].copy_from_slice(&port.to_be_bytes());
    fixture_hash::hash(&[0; 16], &key)
}

#[test]
fn indexed_demux_and_bind_consult_only_their_buckets() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let target = 15000;
    let bind_port = 15001;
    let listen_port = 15002;
    let bind_hash = port_hashes(bind_port)[0];
    let apart = |port| port_hashes(port).iter().all(|hash| hash & 7 != bind_hash & 7);
    // Exclude the selected buckets by checking their low hash bits.
    for port in (16000..60000)
        .filter(|&port| {
            tuple_hash(port, PEER_PORT) & 7 != tuple_hash(target, PEER_PORT) & 7
                && apart(port)
                && apart(port + 1000)
                && listener_hash(LOCAL_IP, port) & 7 != listener_hash(LOCAL_IP, listen_port) & 7
                && listener_hash(LOCAL_IP, port) & 7 != listener_hash([0; 4], listen_port) & 7
        })
        .take(96)
    {
        active(port, PEER_PORT).unwrap();
        tcp_bind_port(LOCAL_IP, port + 1000, false).unwrap();
        listen(LOCAL_IP, port).unwrap();
    }
    let mut flow = Flow::connect(target);
    tcp_bind_port(LOCAL_IP, bind_port, false).unwrap();
    let exact = listen(LOCAL_IP, listen_port).unwrap();
    // Public listen rejects overlap. Seed a wildcard only to exercise demux
    // precedence with both candidates present.
    let wildcard = lookup_probe::seed_wildcard(listen_port, ProcessId(1));

    // Same buckets, different complete keys, inserted after the wanted entry.
    let peer = (PEER_PORT + 1..u16::MAX)
        .find(|&port| tuple_hash(target, port) & 255 == tuple_hash(target, PEER_PORT) & 255)
        .unwrap();
    let other = active(target, peer).unwrap();
    // The 96 unrelated endpoints of each kind grow the index of the ports
    // to 512 buckets in this fixture.
    let bind_collision = (60001..u16::MAX)
        .find(|&port| port_hashes(port)[0] & 511 == bind_hash & 511)
        .unwrap();
    tcp_bind_port(LOCAL_IP, bind_collision, false).unwrap();
    let listener_collision = (60001..u16::MAX)
        .find(|&port| {
            listener_hash(LOCAL_IP, port) & 255 == listener_hash(LOCAL_IP, listen_port) & 255
                && port_hashes(port).iter().all(|hash| hash & 511 != bind_hash & 511)
        })
        .unwrap();
    listen(LOCAL_IP, listener_collision).unwrap();

    // Cross the old sweep interval with 96 unrelated connections still live.
    // The target tuple and its collision are the two receive candidates.
    harness::advance(1000);
    let demux = visits(Index::Established, || flow.send(9));
    assert_eq!(flow.read(9), 9);
    assert_eq!(tcp_get_state(&other), Some(TcpState::SynSent));
    let bind = visits(Index::Bind, || {
        assert_eq!(tcp_bind_port(LOCAL_IP, bind_port, false), Err(EADDRINUSE))
    });
    harness::refuse_output(true);
    let exact_visits = visits(Index::Listener, || {
        deliver(LOCAL_IP, listen_port, PEER_PORT, 19, 0, TcpFlags::syn());
    });
    let alt = [127, 0, 0, 2];
    deliver(alt, listen_port, PEER_PORT, 19, 0, TcpFlags::syn());
    for (local_ip, wanted) in [(LOCAL_IP, exact), (alt, wildcard)] {
        let id = ConnectionId {
            local_ip: local_ip.into(),
            local_port: listen_port,
            remote_ip: PEER_IP.into(),
            remote_port: PEER_PORT,
        };
        assert_eq!(lookup_probe::parent(&id), Some(wanted));
    }
    tcp_close_connection(&other, true, false).unwrap();
    assert_eq!(tcp_get_state(&other), None);
    assert_eq!(
        tcp_get_state(&ConnectionId {
            local_ip: alt.into(),
            local_port: listen_port,
            remote_ip: PEER_IP.into(),
            remote_port: PEER_PORT
        }),
        Some(TcpState::SynReceived)
    );
    flow.send(2);
    assert_eq!(flow.read(2), 2);
    assert_eq!(
        (demux, bind, exact_visits),
        (2, 2, 2),
        "candidate visits in the three affected buckets"
    );
}

#[test]
fn reservation_failure_keeps_all_memberships() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let held = Flow::connect(15010);
    let port = 15011;
    let listener = listen(LOCAL_IP, 15012).unwrap();
    tcp_bind_port([0; 4], port, false).unwrap();
    let before = proc_net_tcp(false).unwrap();
    let assert_unchanged = || {
        assert_eq!(proc_net_tcp(false).unwrap(), before);
        assert_eq!(tcp_get_state(&held.id), Some(TcpState::Established));
        assert_eq!(tcp_bind_port(LOCAL_IP, port, false), Err(EADDRINUSE));
        assert_eq!(tcp_bind_port(LOCAL_IP, 15012, true), Err(EADDRINUSE));
        assert!(lookup_probe::has_listener(listener));
    };

    fail(Index::Established, || {
        assert_eq!(active(port, PEER_PORT), Err(ENOMEM))
    });
    assert_unchanged();
    fail(Index::Listener, || {
        assert_eq!(listen([0; 4], port), Err(ENOMEM))
    });
    assert_unchanged();
    fail(Index::Bind, || {
        assert_eq!(active(port, PEER_PORT), Err(ENOMEM))
    });
    assert_unchanged();
    fail(Index::Bind, || {
        assert_eq!(listen([0; 4], port), Err(ENOMEM))
    });
    assert_unchanged();

    let child = ConnectionId {
        local_ip: LOCAL_IP.into(),
        local_port: 15012,
        remote_ip: PEER_IP.into(),
        remote_port: PEER_PORT,
    };
    fail(Index::Bind, || {
        deliver(LOCAL_IP, 15012, PEER_PORT, 19, 0, TcpFlags::syn())
    });
    assert_eq!(tcp_get_state(&child), None);
    assert!(harness::take_sent(15012).is_empty());
    assert_unchanged();
    deliver(LOCAL_IP, 15012, PEER_PORT, 19, 0, TcpFlags::syn());
    assert_eq!(tcp_get_state(&child), Some(TcpState::SynReceived));
    tcp_unlisten(listener);
    assert_eq!(tcp_get_state(&child), None);
    assert_eq!(tcp_bind_port(LOCAL_IP, 15012, false), Ok(()));
}

#[test]
fn simultaneous_close_holds_port_through_time_wait() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let flow = Flow::connect(15020);
    let port = flow.id.local_port;
    tcp_close_connection(&flow.id, false, true).unwrap();
    assert_eq!(tcp_get_state(&flow.id), Some(TcpState::FinWait1));
    deliver(
        LOCAL_IP,
        port,
        PEER_PORT,
        flow.peer_next(),
        flow.data_start,
        TcpFlags::fin_ack(),
    );
    assert_eq!(tcp_get_state(&flow.id), Some(TcpState::Closing));
    deliver(
        LOCAL_IP,
        port,
        PEER_PORT,
        flow.peer_next().wrapping_add(1),
        flow.data_start.wrapping_add(1),
        TcpFlags::ack(),
    );
    assert_eq!(tcp_get_state(&flow.id), Some(TcpState::TimeWait));
    assert_eq!(tcp_bind_port([0; 4], port, false), Err(EADDRINUSE));
    assert_eq!(tcp_bind_port([0; 4], port, true), Ok(()));
    tcp_unbind_port([0; 4], port, true);
    harness::advance(60_000);
    assert_eq!(tcp_bind_port([0; 4], port, false), Ok(()));
    run_timers();
    assert_eq!(tcp_get_state(&flow.id), None);
    let id = active(port, PEER_PORT).unwrap();
    assert_eq!(id, flow.id);
    assert_eq!(tcp_get_state(&id), Some(TcpState::SynSent));
    tcp_close_connection(&id, true, false).unwrap();
    assert_eq!(tcp_get_state(&id), None);
    assert_eq!(tcp_bind_port([0; 4], port, false), Ok(()));
}

/// Nothing caps the connections or the listeners, so what looks at each lets
/// interrupts in after a few of them. Each one's timer still runs, once.
#[test]
fn a_pass_over_many_connections_masks_interrupts_a_few_at_a_time() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    const COUNT: u16 = 4000;
    let ids: Vec<_> = (1..=COUNT).map(|remote| active(15100, remote).unwrap()).collect();
    assert_eq!(harness::take_sent(15100).len(), ids.len());
    (20_000..40_000).for_each(|port| {
        lookup_probe::seed_wildcard(port, ProcessId(1));
    });
    let masked = crate::masked::longest(|| {
        assert_eq!(run_timers(), Some(2000));
        assert_eq!(snmp_counters().established, 0);
        assert_eq!(proc_net_tcp(false).unwrap().lines().count(), 1 + 20_000 + ids.len());
        send_owed_signals();
        tcp_unlisten(lookup_probe::seed_wildcard(15101, ProcessId(1)));
    });
    harness::advance(1000);
    assert_eq!(run_timers(), Some(4000));
    let mut again: Vec<_> = harness::take_sent(15100).iter().map(|sent| sent.dst_port).collect();
    again.sort_unstable();
    assert_eq!(again, (1..=COUNT).collect::<Vec<_>>());
    assert!(masked < std::time::Duration::from_micros(200), "masked for {masked:?}");
}

/// 400 connections leave their memory once they are gone, and a server whose
/// connections come and go around one number keeps its tables as they are.
#[test]
fn the_tables_shrink_with_a_distance_to_growing() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    // What ktcptimerd does in its turn.
    let turn = || { run_timers(); make_room(); };
    let mut ids: Vec<_> = (1..=400).map(|remote| active(15100, remote).unwrap()).collect();
    turn();
    let full = lookup_probe::table_sizes();
    // One port has one count at its address, and one for its version.
    assert!((400..=1024).contains(&full[0]) && full[2] <= 8, "{full:?}");
    // Down to 100 nothing changes, and again up.
    for id in ids.drain(100..) { lookup_probe::remove(&id); turn(); }
    assert_eq!(lookup_probe::table_sizes(), full);
    // At each size where it changes, half as many go or half as many come without another change.
    let mut before = full;
    while !ids.is_empty() {
        lookup_probe::remove(&ids.pop().unwrap());
        turn();
        let now = lookup_probe::table_sizes();
        assert!(ids.iter().all(|id| tcp_get_state(id).is_some()));
        if now != before && ids.len() >= 8 {
            let more: Vec<_> = (0..ids.len() / 2).map(|n| active(15101, 1 + n as u16).unwrap()).collect();
            turn();
            assert_eq!(lookup_probe::table_sizes(), now, "grew again with {} connections", ids.len());
            more.iter().for_each(lookup_probe::remove);
            turn();
            assert_eq!(lookup_probe::table_sizes(), now, "shrank twice at {}", ids.len());
        }
        before = now;
    }
    assert!(before.iter().all(|size| *size <= 8), "{before:?}");
}

/// A program that closes hundreds of listeners leaves no memory of theirs, and
/// those that stay are found.
#[test]
fn the_table_of_listeners_shrinks() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let mut ids: Vec<_> = (15_200..15_600).map(|port| lookup_probe::seed_wildcard(port, ProcessId(1))).collect();
    assert!((400..=1024).contains(&lookup_probe::listener_table_size()));
    while let Some(id) = ids.pop() {
        tcp_unlisten(id);
        run_timers();
        make_room();
        assert!(!lookup_probe::has_listener(id) && ids.iter().all(|id| lookup_probe::has_listener(*id)));
        let size = lookup_probe::listener_table_size();
        assert!(size <= 8 || ids.len() >= size / 8, "{} listeners keep room for {size}", ids.len());
    }
    assert!(lookup_probe::listener_table_size() <= 8 && lookup_probe::table_sizes()[2] <= 8);
}

/// A removal between two holds of a table moves another entry into the free
/// place, and a new connection can have the addresses of one that ended. Each
/// is still listed and counted once.
#[test]
fn what_moves_between_two_holds_is_listed_once() {
    let _clock = harness::lock(1000);
    let establish = |remote| {
        let id = active(15100, remote).unwrap();
        with_tcp_connections(|conns| conns.get_mut(&id).unwrap().state = TcpState::Established);
        id
    };
    {
        // The count of those that are open needs no walk.
        let _fixture = Fixture::new();
        let ids: Vec<_> = (1..=200).map(establish).collect();
        assert_eq!(snmp_counters().established, 200);
        ids[..3].iter().for_each(lookup_probe::remove);
        assert_eq!(snmp_counters().established, 197);
    }
    // `read` with the last connection moved to the first place after `skipped`
    // holds, and then ended, made again, and moved to the second place.
    let read = |skipped: usize, read: &dyn Fn() -> usize| {
        let _fixture = Fixture::new();
        let ids: Vec<_> = (1..=200).map(establish).collect();
        let mut holds = 0;
        crate::masked::with_pauses(
            move || {
                holds += 1;
                if holds == skipped + 1 {
                    lookup_probe::remove(&ids[0]);
                } else if holds == skipped + 2 {
                    lookup_probe::remove(&ids[199]);
                    establish(200);
                    lookup_probe::remove(&ids[1]);
                }
            },
            read,
        )
    };
    let listed = || {
        let text = proc_net_tcp(false).unwrap();
        let mut peers: Vec<_> = text.lines().skip(1).map(|row| row.split_whitespace().nth(2).unwrap()).collect();
        let rows = peers.len();
        peers.sort_unstable();
        peers.dedup();
        assert_eq!(peers.len(), rows, "a connection is listed twice");
        rows
    };
    // The one hold of the listeners comes first.
    assert_eq!(read(1, &listed), 198);

    let _fixture = Fixture::new();
    let listeners: Vec<_> = (15_200..15_400).map(|port| lookup_probe::seed_wildcard(port, ProcessId(1))).collect();
    let mut first = Some(listeners[0]);
    let text = crate::masked::with_pauses(move || first.take().into_iter().for_each(tcp_unlisten), || proc_net_tcp(false));
    assert_eq!(text.unwrap().lines().count(), 1 + 199);
}

/// A listener that is disconnected and connects while /proc/net/tcp is read has
/// one row, not one of each kind.
#[test]
fn a_listener_that_connects_meanwhile_is_listed_once() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let sk = socket();
    sk.ops().bind(&sk, &SockAddr::Inet { addr: LOCAL_IP, port: 15092 }).unwrap();
    sk.ops().listen(&sk, 2).unwrap();
    let mut moving = Some(sk.clone());
    let text = crate::masked::with_pauses(
        move || {
            if let Some(sk) = moving.take() {
                sk.ops().connect(&sk, &SockAddr::Unspec, true).unwrap();
                let peer = SockAddr::Inet { addr: PEER_IP, port: 80 };
                assert_eq!(sk.ops().connect(&sk, &peer, true), Err(crate::errno::EINPROGRESS));
            }
        },
        || proc_net_tcp(false).unwrap(),
    );
    let inode = sk.common.ino().to_string();
    let states = |text: &str| -> Vec<_> {
        let rows = text.lines().skip(1).map(|row| row.split_whitespace().collect::<Vec<_>>());
        rows.filter(|row| row[9] == inode).map(|row| row[3].to_string()).collect()
    };
    assert_eq!(states(&text), ["0A"]);
    assert_eq!(states(&proc_net_tcp(false).unwrap()), ["02"]);
}

#[test]
fn proc_socket_inodes_and_queued_data() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let listener = socket();
    listener.ops().bind(&listener, &SockAddr::Inet { addr: LOCAL_IP, port: 15090 }).unwrap();
    listener.ops().listen(&listener, 2).unwrap();
    let mut flow = Flow::connect(15091);
    let client = socket();
    tcp_set_owner(&flow.id, std::sync::Arc::downgrade(&client));
    flow.send(7);
    let text = proc_net_tcp(false).unwrap();
    let rows: Vec<_> = text.lines().skip(1).map(|s| s.split_whitespace().collect::<Vec<_>>()).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][3], "0A");
    assert_eq!(rows[0].get(9).and_then(|s| s.parse().ok()), Some(listener.common.ino()));
    assert_eq!(rows[1][9], client.common.ino().to_string());
    assert_eq!(rows[1][4], "00000000:00000007");
}
