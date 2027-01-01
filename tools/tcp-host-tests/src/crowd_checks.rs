//! What a connection costs beside thousands of others, counted in the entries of
//! the tables that anybody looks at, and TIME_WAIT's records (RFC 9293 3.6.1).

use crate::errno::{EADDRINUSE, EADDRNOTAVAIL};
use crate::harness::{self, Sent, PEER6, PEER_IP};
use crate::net::inet6::LOCAL6;
use crate::net::interface::Link;
use crate::net::ip::Ip;
use crate::net::tcp::lookup_probe::{self, Fixture, STEPS};
use crate::net::tcp::*;
use crate::net::LOCAL_IP;
use crate::process::process::ProcessId;

const CROWD: u16 = 10_000;
/// The port that the peers connect to, and the one that this host connects to.
const SERVER: u16 = 80;
const FAR: u16 = 443;

/// This host and its peer, over one version of IP.
#[derive(Clone, Copy)]
struct Net {
    here: Ip,
    there: Ip,
}

fn nets() -> [Net; 2] {
    [
        Net { here: LOCAL_IP.into(), there: PEER_IP.into() },
        Net { here: LOCAL6.into(), there: PEER6.into() },
    ]
}

impl Net {
    fn id(self, port: u16, peer: u16) -> ConnectionId {
        ConnectionId { local_ip: self.here, local_port: port, remote_ip: self.there, remote_port: peer }
    }

    /// The peer's segment, and what this host sent for it.
    fn deliver(self, id: &ConnectionId, seq: u32, ack: u32, flags: TcpFlags, data: &[u8]) -> Vec<Sent> {
        let segment = build_tcp_packet_with_checksum(
            self.there, self.here, id.remote_port, id.local_port, seq, ack, flags, u16::MAX, data,
        );
        handle_tcp(Arrived { link: Link::Ethernet(0), src: self.there, dst: self.here }, segment.as_slice());
        drain_deferred_tx();
        harness::take_sent(id.local_port)
    }

    fn listen(self, port: u16) -> ListenerId {
        tcp_listen(self.here, port, 4096, ProcessId(1), true, 64, DEFAULT_RCVBUF, 0, None).unwrap()
    }

    fn connect(self, port: u16) -> Result<ConnectionId, i32> {
        tcp_connect(self.here, port, self.there, FAR, ProcessId(1), 64, DEFAULT_RCVBUF)
    }

    /// A connection from `port` to the peer, which has acknowledged all: this end's
    /// next sequence number, and the peer's.
    fn open(self, port: u16) -> (ConnectionId, u32, u32) {
        let id = self.connect(port).unwrap();
        let syn = harness::take_sent(port).pop().unwrap();
        self.deliver(&id, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack(), &[]);
        (id, syn.seq.wrapping_add(1), 101)
    }

    /// One that the peer opened and that accept has not taken.
    fn arrive(self, port: u16, peer: u16) -> (ConnectionId, u32, u32) {
        let id = self.id(port, peer);
        let answer = self.deliver(&id, 100, 0, TcpFlags::syn(), &[]).pop().expect("a SYN+ACK");
        self.deliver(&id, 101, answer.seq.wrapping_add(1), TcpFlags::ack(), &[]);
        (id, answer.seq.wrapping_add(1), 101)
    }

    /// This end closes first, and TIME_WAIT begins.
    fn wait(self, (id, ours, theirs): (ConnectionId, u32, u32)) {
        tcp_close(&id).unwrap();
        harness::take_sent(id.local_port);
        self.deliver(&id, theirs, ours.wrapping_add(1), TcpFlags::fin_ack(), &[]);
        assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
    }

    /// The peer closes first.
    fn end(self, (id, ours, theirs): (ConnectionId, u32, u32)) {
        self.deliver(&id, theirs, ours, TcpFlags::fin_ack(), &[]);
        tcp_close(&id).unwrap();
        harness::take_sent(id.local_port);
        self.deliver(&id, theirs.wrapping_add(1), ours.wrapping_add(1), TcpFlags::ack(), &[]);
        assert_eq!(tcp_get_state(&id), None);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Crowd {
    Nobody,
    /// Connections that this end closed first: those it opened, and those it accepted.
    WeWait,
    ServerWaits,
    Idle,
    Queued,
    HalfOpen,
}

impl Crowd {
    fn gather(self, net: Net, server: ListenerId) {
        for n in 0..CROWD {
            match self {
                Crowd::Nobody => return,
                Crowd::WeWait => net.wait(net.open(20_000 + n)),
                Crowd::ServerWaits | Crowd::Idle => {
                    let conn = net.arrive(SERVER, 20_000 + n);
                    assert_eq!(tcp_accept(server), Some(conn.0));
                    if self == Crowd::ServerWaits {
                        net.wait(conn);
                    }
                }
                // Of these a listener has a limited number.
                Crowd::Queued => {
                    let port = 1_000 + n / 4_000;
                    if n % 4_000 == 0 {
                        net.listen(port);
                    }
                    net.arrive(port, 20_000 + n);
                }
                Crowd::HalfOpen => {
                    let port = 1_000 + n / 200;
                    if n % 200 == 0 {
                        net.listen(port);
                    }
                    assert_eq!(net.deliver(&net.id(port, 20_000 + n), 100, 0, TcpFlags::syn(), &[]).len(), 1);
                }
            }
        }
    }
}

fn steps<R>(f: impl FnOnce() -> R) -> (usize, R) {
    let before = STEPS.get();
    let result = f();
    (STEPS.get() - before, result)
}

/// Defect: each connection in TIME_WAIT made the next one dearer, at both ends: the
/// timers, the output that was put off, a listener's accept and poll, and a bind
/// walked over all of the table, or over all connections of a port.
#[test]
fn a_connection_costs_no_more_beside_ten_thousand_others() {
    let _clock = harness::lock(1000);
    let crowds = [Crowd::WeWait, Crowd::ServerWaits, Crowd::Idle, Crowd::Queued, Crowd::HalfOpen];
    let mut dear = Vec::new();
    for net in nets() {
        let cost = |crowd: Crowd| {
            let _fixture = Fixture::new();
            let server = net.listen(SERVER);
            crowd.gather(net, server);
            // One comes to an end first, so that the timers have work.
            harness::advance(300);
            run_timers();
            let (accepted, ()) = steps(|| {
                let conn = net.arrive(SERVER, 50_000);
                assert_eq!(tcp_pending_accept_depth(server), 1);
                assert_eq!(tcp_accept(server), Some(conn.0));
                net.deliver(&conn.0, conn.2, conn.1, TcpFlags::ack_psh(), b"GET /");
                run_timers();
                net.end((conn.0, conn.1, conn.2 + 5));
                run_timers();
            });
            let (opened, ()) = steps(|| {
                let port = tcp_bind_ephemeral(net.here, false).unwrap();
                tcp_unbind_port(net.here, port, false);
                let conn = net.open(port);
                run_timers();
                net.wait(conn);
                run_timers();
            });
            let (listened, ()) = steps(|| {
                tcp_bind_port(net.here, 81, true).unwrap();
                let id = net.listen(81);
                snmp_counters();
                send_owed_signals();
                tcp_unlisten(id);
            });
            [accepted, opened, listened]
        };
        let alone = cost(Crowd::Nobody);
        // The timers' order takes a few steps more for each doubling.
        let most = alone.map(|steps| steps + 100);
        for crowd in crowds {
            let costs = cost(crowd);
            println!("{} {crowd:?}: {costs:?}, alone {alone:?}", if net.here.is_v4() { "IPv4" } else { "IPv6" });
            if costs.iter().zip(most).any(|(cost, most)| *cost > most) {
                dear.push((crowd, costs));
            }
        }
    }
    assert!(dear.is_empty(), "accepted, opened, listened: {dear:?}");
}

const MS_60: u64 = 60_000;

/// Our SYN+ACK's sequence number, if the peer's SYN at `seq` drew one.
fn begin_again(net: Net, id: &ConnectionId, seq: u32) -> Option<u32> {
    let answer = net.deliver(id, seq, 0, TcpFlags::syn(), &[]).pop()?;
    TcpFlags::from_byte(answer.flags).syn.then_some(answer.seq)
}

/// RFC 9293 3.6.1, and RFC 6191 for a connection without timestamps: a SYN beyond
/// all that the peer has sent begins another connection, with a sequence number
/// beyond all that this end has sent. Defect: the peer that used a port again got
/// an acknowledgment, which it reset, and tried again after a second.
#[test]
fn a_peer_may_use_its_port_again_while_we_wait() {
    let _clock = harness::lock(1000);
    for net in nets() {
        let _fixture = Fixture::new();
        let server = net.listen(SERVER);
        let old = net.arrive(SERVER, 20_000);
        assert_eq!(tcp_accept(server), Some(old.0));
        let (id, ours, theirs) = old;
        net.wait(old);
        assert!(lookup_probe::is_record(&id));
        // The first SYN again, late, and one that is not beyond the FIN. Each may
        // draw an acknowledgment of the old connection, and no more.
        for seq in [100, theirs, theirs.wrapping_sub(1 << 30)] {
            assert_eq!(begin_again(net, &id, seq), None);
            assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
        }
        let again = begin_again(net, &id, theirs + 2).expect("a new connection");
        assert!((again.wrapping_sub(ours) as i32) > 0, "{again} is not after {ours}");
        assert_eq!(tcp_get_state(&id), Some(TcpState::SynReceived));
        assert!(!lookup_probe::is_record(&id));
        // What is late from the old connection changes nothing in the new one.
        net.deliver(&id, theirs - 1, ours, TcpFlags::ack_psh(), b"old");
        net.deliver(&id, theirs, ours.wrapping_add(1), TcpFlags::fin_ack(), &[]);
        net.deliver(&id, theirs, 0, TcpFlags::rst(), &[]);
        assert_eq!(tcp_get_state(&id), Some(TcpState::SynReceived));
        net.deliver(&id, theirs + 3, again.wrapping_add(1), TcpFlags::ack_psh(), b"new");
        assert_eq!(tcp_accept(server), Some(id));
        let mut data = [0; 8];
        assert_eq!((tcp_recv(&id, &mut data), &data[..3]), (Ok(3), &b"new"[..]));
        // With no listener left, no SYN ends the wait.
        net.wait((id, again.wrapping_add(1), theirs + 6));
        tcp_unlisten(server);
        assert_eq!(begin_again(net, &id, theirs + 100), None);
        assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
    }
}

/// What a Linux container without timestamps showed: this end does not connect again
/// over the same addresses and ports, whatever SO_REUSEADDR says.
#[test]
fn we_do_not_use_our_port_again_with_the_same_peer() {
    let _clock = harness::lock(1000);
    for net in nets() {
        let _fixture = Fixture::new();
        let port = 20_000;
        net.wait(net.open(port));
        assert_eq!(net.connect(port), Err(EADDRNOTAVAIL));
        assert_eq!(tcp_bind_port(net.here, port, false), Err(EADDRINUSE));
        harness::advance(MS_60 - 1);
        assert_eq!(net.connect(port), Err(EADDRNOTAVAIL));
        harness::advance(1);
        assert_eq!(tcp_bind_port(net.here, port, false), Ok(()));
        tcp_unbind_port(net.here, port, false);
        net.connect(port).unwrap();
    }
}

/// RFC 9293 3.10.7.4: the peer's FIN again has the wait begin again, and is
/// acknowledged. A reset ends it only at the very number that comes next (RFC 5961).
#[test]
fn a_record_answers_as_the_connection_did() {
    let _clock = harness::lock(1000);
    let net = nets()[0];
    let _fixture = Fixture::new();
    let first = net.open(20_000);
    let second = net.open(20_001);
    let (id, ours, theirs) = first;
    net.wait(first);
    net.wait(second);
    harness::advance(50_000);
    let answer = net.deliver(&id, theirs, ours.wrapping_add(1), TcpFlags::fin_ack(), &[]);
    let numbers: Vec<_> = answer.iter().map(|sent| (sent.seq, sent.ack, sent.flags)).collect();
    assert_eq!(numbers, [(ours.wrapping_add(1), theirs + 1, TcpFlags::ack().to_byte())]);
    let text = proc_net_tcp(false).unwrap();
    let row = text.lines().find(|row| row.contains(":4E20 ")).unwrap();
    let row: Vec<_> = row.split_whitespace().collect();
    assert_eq!((row[3], row[4], row[5]), ("06", "00000000:00000000", "03:00001770"));
    harness::advance(10_000);
    assert_eq!(run_timers(), Some(now() + 50_000));
    assert_eq!((tcp_get_state(&id), tcp_get_state(&second.0)), (Some(TcpState::TimeWait), None));
    net.deliver(&id, theirs + 9, 0, TcpFlags::rst(), &[]);
    assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
    net.deliver(&id, theirs + 1, 0, TcpFlags::rst(), &[]);
    assert_eq!(tcp_get_state(&id), None);
    assert_eq!(tcp_bind_port(net.here, 20_000, false), Ok(()));
}

/// A peer that keeps an older connection whatever this end says (RFC 1337 has reasons to)
/// gets the SYN again once for each time that the timer allows, and no storm.
#[test]
fn an_older_connection_that_stays_gets_one_more_syn_for_each_timeout() {
    let _clock = harness::lock(1000);
    for net in nets() {
        let _fixture = Fixture::new();
        let id = net.connect(20_000).unwrap();
        let first = harness::take_sent(20_000).pop().unwrap();
        for _ in 0..2 {
            for (n, sent) in [(0, 2), (1, 1), (2, 1)] {
                let old = first.seq.wrapping_sub(50 + n);
                let answer = net.deliver(&id, 7_000, old, TcpFlags::ack(), &[]);
                assert_eq!(answer.len(), sent);
                assert_eq!((answer[0].flags, answer[0].seq), (TcpFlags::rst().to_byte(), old));
                if let Some(syn) = answer.get(1) {
                    assert_eq!((syn.flags, syn.seq, syn.mss), (first.flags, first.seq, first.mss));
                }
            }
            let due = run_timers().unwrap();
            assert!(harness::take_sent(20_000).is_empty());
            harness::advance(due - now());
            run_timers();
            assert_eq!(harness::take_sent(20_000).len(), 1);
        }
        net.deliver(&id, 100, first.seq.wrapping_add(1), TcpFlags::syn_ack(), &[]);
        assert_eq!(tcp_get_state(&id), Some(TcpState::Established));
    }
}

fn now() -> u64 {
    harness::now_ms()
}

/// Defect: a connection whose descriptor was closed late stood behind those whose wait
/// had begun after its own, and held its port until theirs were over. A bind also ended
/// only the first few that were due.
#[test]
fn each_wait_ends_at_its_own_time() {
    let _clock = harness::lock(1000);
    for net in nets() {
        let _fixture = Fixture::new();
        let listener = net.listen(SERVER);
        let [late, second] = [SERVER, 20_000].map(|port| match port {
            SERVER => net.arrive(port, 30_000),
            _ => net.open(port),
        });
        assert_eq!(tcp_accept(listener), Some(late.0));
        // The first is only shut down, and its wait begins at 0 seconds, the second's at 50.
        let (id, ours, theirs) = late;
        tcp_shutdown(&id, false, true);
        harness::take_sent(SERVER);
        net.deliver(&id, theirs, ours.wrapping_add(1), TcpFlags::fin_ack(), &[]);
        assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
        assert!(!lookup_probe::is_record(&id));
        harness::advance(50_000);
        net.wait(second);
        harness::advance(5_000);
        tcp_close(&id).unwrap();
        assert!(lookup_probe::is_record(&id));
        tcp_unlisten(listener);
        harness::advance(4_999);
        assert_eq!(tcp_bind_port(net.here, SERVER, false), Err(EADDRINUSE));
        harness::advance(1);
        // The timers have not run.
        assert_eq!(tcp_bind_port(net.here, SERVER, false), Ok(()));
        tcp_unbind_port(net.here, SERVER, false);
        assert_eq!(run_timers(), Some(now() + 50_000));
        // The other has its own time.
        assert_eq!(tcp_bind_port(net.here, 20_000, false), Err(EADDRINUSE));
        harness::advance(49_999);
        assert_eq!(net.connect(20_000), Err(EADDRNOTAVAIL));
        harness::advance(1);
        assert_eq!(tcp_bind_port(net.here, 20_000, false), Ok(()));
        tcp_unbind_port(net.here, 20_000, false);

        // More are over than one hold of the table lets go of.
        for port in 21_000..21_200 {
            net.wait(net.open(port));
        }
        harness::advance(MS_60);
        assert_eq!(tcp_bind_port(net.here, 21_199, false), Ok(()));
    }
}

/// Defect: a FIN with any number outside the window had the wait begin again, so that
/// anybody who knew the addresses and ports could keep it going. Only the peer's own does,
/// with the last of its data or without.
#[test]
fn only_the_peers_own_fin_has_the_wait_begin_again() {
    let _clock = harness::lock(1000);
    let net = nets()[0];
    for closed in [true, false] {
        let _fixture = Fixture::new();
        let (id, ours, theirs) = net.open(20_000);
        let next = ours.wrapping_add(1);
        net.deliver(&id, theirs, ours, TcpFlags::ack_psh(), b"last");
        let fin = theirs + 4;
        assert_eq!(tcp_recv(&id, &mut [0; 8]), Ok(4));
        if closed { tcp_close(&id).unwrap() } else { tcp_shutdown(&id, false, true) }
        harness::take_sent(20_000);
        net.deliver(&id, fin, next, TcpFlags::fin_ack(), &[]);
        assert_eq!((tcp_get_state(&id), lookup_probe::is_record(&id)), (Some(TcpState::TimeWait), closed));
        let began = now();
        // How long the wait still is, as a program reads it.
        let left = || {
            let text = proc_net_tcp(false).unwrap();
            let row = text.lines().find(|row| row.contains(":4E20 ")).unwrap().to_owned();
            u64::from_str_radix(&row.split_whitespace().nth(5).unwrap()[3..], 16).unwrap() * 10
        };
        harness::advance(10_000);
        for (seq, data) in [(fin - 1, &b""[..]), (fin - 100, b""), (fin + (1 << 30), b""), (fin, b"x"), (fin - 9, b"last")] {
            // As any segment with a sequence number outside the window, it is answered.
            assert_eq!(net.deliver(&id, seq, next, TcpFlags::fin_ack(), data).len(), 1, "{seq} {data:?}");
        }
        net.deliver(&id, fin, 0, TcpFlags::from_byte(1), &[]);
        if closed {
            assert_eq!(left(), began + MS_60 - now());
        }
        for (seq, data) in [(fin, &b""[..]), (theirs, b"last")] {
            harness::advance(30_000);
            assert_eq!(net.deliver(&id, seq, next, TcpFlags::fin_ack(), data).len(), 1);
            if closed {
                assert_eq!(left(), MS_60);
            }
        }
        if !closed {
            tcp_close(&id).unwrap();
            assert_eq!(left(), MS_60);
        }
        harness::advance(MS_60 - 1);
        assert_eq!(tcp_get_state(&id), Some(TcpState::TimeWait));
        harness::advance(1);
        assert_eq!(tcp_get_state(&id), None);
    }
}

/// net.ipv4.tcp_max_tw_buckets, as a Linux container showed it: one more than that is
/// gone at once, and counted.
#[test]
fn no_more_wait_than_the_limit() {
    let _clock = harness::lock(1000);
    let net = nets()[0];
    let _fixture = Fixture::new();
    let overflows = harness::stat("time_wait_overflows");
    time_wait::set_most(3);
    for port in 20_000..20_003 {
        net.wait(net.open(port));
    }
    let (id, ours, theirs) = net.open(20_003);
    tcp_close(&id).unwrap();
    net.deliver(&id, theirs, ours.wrapping_add(1), TcpFlags::fin_ack(), &[]);
    time_wait::set_most(32_768);
    assert_eq!(tcp_get_state(&id), None);
    assert_eq!(harness::stat("time_wait_overflows"), overflows + 1);
    assert_eq!(tcp_bind_port(net.here, 20_003, false), Ok(()));
}

/// Defect: with few of the 28,232 ephemeral ports left, a connect tried one after
/// the other.
#[test]
fn the_last_free_port_is_found_at_once() {
    let _clock = harness::lock(1000);
    let _fixture = Fixture::new();
    let here: Ip = LOCAL_IP.into();
    let ports: Vec<_> = (0..28_232).map(|_| tcp_bind_ephemeral(here, false).unwrap()).collect();
    assert_eq!(tcp_bind_ephemeral(here, false), Err(EADDRINUSE));
    // One at another address alone is free here.
    let (free, elsewhere) = (ports[7], ports[1000]);
    tcp_unbind_port(here, free, false);
    let (cost, found) = steps(|| tcp_bind_ephemeral(here, false));
    assert_eq!(found, Ok(free));
    assert!(cost < 50, "{cost} steps");
    tcp_unbind_port(here, elsewhere, false);
    tcp_bind_port([127, 0, 0, 1], elsewhere, false).unwrap();
    assert_eq!(tcp_bind_ephemeral(here, false), Ok(elsewhere));
}

/// A list is made in parts, while others end, wait, and begin between two of them. What
/// stays is in it, what came since is not, and it has an end.
#[test]
fn a_list_in_parts_has_all_that_stay() {
    let _clock = harness::lock(1000);
    let net = nets()[0];
    let _fixture = Fixture::new();
    let ports: Vec<u16> = (100..300).collect();
    ports.iter().for_each(|port| _ = net.listen(*port));
    let stays: Vec<_> = (0..300).map(|n| net.open(20_000 + 2 * n)).collect();
    let mut goes: Vec<_> = (0..300).map(|n| net.open(20_001 + 2 * n)).collect();
    let (list, mut place, mut found, mut new) = (List::new(false, false), Some(List::START), Vec::new(), 30_000);
    let mut parts = 0;
    while let Some(at) = place {
        let (some, next) = list.part(at).unwrap();
        found.extend(some.into_iter().map(|(_, (row, ..))| row.local.1));
        for turn in 0..40 {
            if let Some(conn) = goes.pop() {
                if turn % 2 == 0 { net.wait(conn) } else { net.end(conn) }
            }
            net.open(new);
            new += 1;
        }
        (place, parts) = (next, parts + 1);
        assert!(parts < 60, "it goes on for as long as others begin");
    }
    for port in ports.iter().copied().chain(stays.iter().map(|(id, ..)| id.local_port)) {
        assert!(found.contains(&port), "{port}");
    }
    assert!(found.iter().all(|port| *port < 30_000));
}
