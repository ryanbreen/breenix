//! TCP_KEEPIDLE, TCP_KEEPINTVL, TCP_KEEPCNT, SO_REUSEPORT, and SO_BINDTODEVICE
//! through the real option dispatch, socket adapter, and TCP. The rules are
//! tcp(7)'s and socket(7)'s; the ranges were observed on Linux from outside.
use crate::errno::{EADDRINUSE, EINVAL, ENETUNREACH, ENOPROTOOPT, EPERM, ETIMEDOUT};
use crate::harness::{self, PEER_IP, PEER_PORT};
use crate::net::interface::Link;
use crate::net::ipv4::Ipv4Packet;
use crate::net::tcp::{self, ConnectionId, TcpFlags, TcpState};
use crate::net::LOCAL_IP;
use crate::process::{EUID, PRIVILEGED};
use crate::socket::addr::SockAddr;
use crate::socket::object::{OptBuf, Socket, SocketProto};
use crate::socket::opts::{
    self, IPPROTO_TCP, SOL_SOCKET, SO_ACCEPTCONN, SO_BINDTODEVICE, SO_DOMAIN, SO_ERROR,
    SO_KEEPALIVE, SO_OOBINLINE, SO_PEERCRED, SO_PROTOCOL, SO_REUSEPORT, SO_SNDBUF, SO_TYPE, TCP_KEEPCNT, TCP_KEEPIDLE,
    TCP_KEEPINTVL,
};
use crate::socket::tcp::TcpSock;
use crate::socket::wait;
use std::sync::Arc;

fn socket() -> Arc<Socket> {
    Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::new())).unwrap()
}

fn set(sk: &Arc<Socket>, level: i32, name: i32, value: i32) -> Result<(), i32> {
    opts::setsockopt(sk, level, name, &value.to_ne_bytes())
}

fn get(sk: &Socket, level: i32, name: i32) -> i32 {
    let mut out = OptBuf::new();
    opts::getsockopt(sk, level, name, &mut out).unwrap();
    i32::from_ne_bytes(out.bytes[..4].try_into().unwrap())
}

fn local(port: u16) -> SockAddr {
    SockAddr::Inet { addr: LOCAL_IP, port }
}

fn deliver(link: Link, peer_port: u16, port: u16, seq: u32, ack: u32, flags: TcpFlags) {
    let segment = tcp::build_tcp_packet_with_checksum(
        PEER_IP, LOCAL_IP, peer_port, port, seq, ack, flags, u16::MAX, &[],
    );
    let ip = Ipv4Packet { src_ip: PEER_IP, dst_ip: LOCAL_IP, link, payload: &segment, ttl: 64, tos: 0 };
    tcp::handle_tcp(&ip, segment.as_slice());
}

fn flow(port: u16, peer_port: u16) -> ConnectionId {
    ConnectionId { local_ip: LOCAL_IP.into(), local_port: port, remote_ip: PEER_IP.into(), remote_port: peer_port }
}

fn connected(sk: &Arc<Socket>, port: u16) -> ConnectionId {
    sk.ops().bind(sk, &local(port)).unwrap();
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    assert_eq!(sk.ops().connect(sk, &peer, true), Err(crate::errno::EINPROGRESS));
    let syn = harness::take_sent(port).pop().expect("a SYN");
    deliver(Link::Ethernet(0), PEER_PORT, port, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack());
    harness::take_sent(port);
    let id = flow(port, PEER_PORT);
    assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::Established));
    id
}

#[test]
fn keepalive_options_have_tcp_7s_defaults_and_limits() {
    let _clock = harness::lock(1000);
    let sk = socket();
    for (name, default, most) in
        [(TCP_KEEPIDLE, 7200, 32767), (TCP_KEEPINTVL, 75, 32767), (TCP_KEEPCNT, 9, 127)]
    {
        assert_eq!(get(&sk, IPPROTO_TCP, name), default);
        for bad in [0, -1, most + 1] {
            assert_eq!(set(&sk, IPPROTO_TCP, name, bad), Err(EINVAL), "option {name} = {bad}");
        }
        assert_eq!(opts::setsockopt(&sk, IPPROTO_TCP, name, &[1, 0]), Err(EINVAL));
        assert_eq!(get(&sk, IPPROTO_TCP, name), default);
        for good in [1, most] {
            assert_eq!(set(&sk, IPPROTO_TCP, name, good), Ok(()));
            assert_eq!(get(&sk, IPPROTO_TCP, name), good);
        }
    }
}

/// The options set the first probe's delay, the probes' interval, and how many
/// go unanswered before ETIMEDOUT, on a connection that already exists.
#[test]
fn keepalive_options_time_the_probes_of_a_live_connection() {
    let _clock = harness::lock(1000);
    let sk = socket();
    let id = connected(&sk, 15301);
    set(&sk, SOL_SOCKET, SO_KEEPALIVE, 1).unwrap();
    for (name, value) in [(TCP_KEEPIDLE, 5), (TCP_KEEPINTVL, 2), (TCP_KEEPCNT, 3)] {
        set(&sk, IPPROTO_TCP, name, value).unwrap();
    }
    let probes = |ms| {
        harness::advance(ms);
        tcp::run_timers();
        harness::take_sent(15301).len()
    };
    assert_eq!(probes(4_999), 0);
    assert_eq!([probes(1), probes(1_999), probes(1), probes(2_000)], [1, 0, 1, 1]);
    assert_eq!(sk.common.peek_error(), 0);
    assert_eq!(probes(2_000), 1, "the reset that gives up");
    assert_eq!(sk.common.take_error(), ETIMEDOUT);
    assert!(!matches!(tcp::tcp_get_state(&id), Some(TcpState::Established)));
}

/// tcp(7): TCP_KEEPINTVL separates the probes, also when a shorter TCP_KEEPIDLE
/// finds the connection idle for longer than the probes together would take.
#[test]
fn a_shorter_idle_time_leaves_the_probes_their_interval() {
    let _clock = harness::lock(1000);
    let sk = socket();
    connected(&sk, 15305);
    set(&sk, SOL_SOCKET, SO_KEEPALIVE, 1).unwrap();
    for (name, value) in [(TCP_KEEPIDLE, 60), (TCP_KEEPINTVL, 5), (TCP_KEEPCNT, 3)] {
        set(&sk, IPPROTO_TCP, name, value).unwrap();
    }
    let probes = |ms| {
        harness::advance(ms);
        tcp::run_timers();
        harness::take_sent(15305).len()
    };
    assert_eq!(probes(30_000), 0);
    set(&sk, IPPROTO_TCP, TCP_KEEPIDLE, 1).unwrap();
    let sent = [0, 0, 4_999, 1, 5_000, 4_999].map(probes);
    assert_eq!((sent, sk.common.peek_error()), ([1, 0, 0, 1, 1, 0], 0));
    assert_eq!(probes(1), 1, "the reset that gives up");
    assert_eq!(sk.common.take_error(), ETIMEDOUT);
}

/// tcp(7): TCP_KEEPCNT counts probes sent. One that IP output refused reached
/// nobody, so it is tried again an interval later and does not count.
#[test]
fn a_probe_that_ip_output_refused_does_not_count() {
    let _clock = harness::lock(1000);
    let sk = socket();
    connected(&sk, 15306);
    set(&sk, SOL_SOCKET, SO_KEEPALIVE, 1).unwrap();
    for (name, value) in [(TCP_KEEPIDLE, 5), (TCP_KEEPINTVL, 2), (TCP_KEEPCNT, 1)] {
        set(&sk, IPPROTO_TCP, name, value).unwrap();
    }
    let probes = |ms| {
        harness::advance(ms);
        let next = tcp::run_timers();
        assert!(next.is_none_or(|at| at > harness::now_ms()), "the timer thread would spin");
        harness::take_sent(15306).len()
    };
    harness::refuse_output(true);
    let refused = [5_000, 2_000].map(probes);
    harness::refuse_output(false);
    assert_eq!((refused, sk.common.peek_error()), ([0, 0], 0));
    assert_eq!([1_999, 1, 1_999].map(probes), [0, 1, 0]);
    assert_eq!(sk.common.peek_error(), 0);
    assert_eq!(probes(1), 1, "the reset that gives up");
    assert_eq!(sk.common.take_error(), ETIMEDOUT);
}

/// With no route to the peer, no probe leaves, and the reader still gets
/// ETIMEDOUT: after the time all the probes take, and 100 seconds at least.
#[test]
fn a_peer_that_ip_output_never_reaches_is_given_up() {
    let _clock = harness::lock(1000);
    for (port, interval, count, wait) in [(15307, 2, 3, 100_000), (15308, 60, 3, 180_000)] {
        let sk = socket();
        let id = connected(&sk, port);
        set(&sk, SOL_SOCKET, SO_KEEPALIVE, 1).unwrap();
        for (name, value) in [(TCP_KEEPIDLE, 5), (TCP_KEEPINTVL, interval), (TCP_KEEPCNT, count)] {
            set(&sk, IPPROTO_TCP, name, value).unwrap();
        }
        harness::refuse_output(true);
        harness::advance(5_000);
        tcp::run_timers();
        let mut waited = 0;
        while sk.common.peek_error() == 0 && waited <= wait {
            harness::advance(interval as u64 * 1_000);
            waited += interval as u64 * 1_000;
            tcp::run_timers();
        }
        harness::refuse_output(false);
        assert_eq!((waited, sk.common.take_error()), (wait, ETIMEDOUT));
        assert!(!matches!(tcp::tcp_get_state(&id), Some(TcpState::Established)));
    }
}

/// socket(7)'s read-only options: what socket() was asked for, whether the
/// socket listens, and the pending error, which one read clears.
#[test]
fn read_only_options_report_the_socket_and_refuse_a_value() {
    let _clock = harness::lock(1000);
    let sk = socket();
    let read = |name| get(&sk, SOL_SOCKET, name);
    assert_eq!([SO_DOMAIN, SO_TYPE, SO_PROTOCOL, SO_ACCEPTCONN].map(read), [2, 1, 6, 0]);
    sk.ops().bind(&sk, &local(15309)).unwrap();
    sk.ops().listen(&sk, 1).unwrap();
    assert_eq!(read(SO_ACCEPTCONN), 1);
    sk.common.set_error(ETIMEDOUT);
    for name in [SO_DOMAIN, SO_TYPE, SO_PROTOCOL, SO_ACCEPTCONN, SO_ERROR, SO_PEERCRED] {
        assert_eq!(set(&sk, SOL_SOCKET, name, 1), Err(ENOPROTOOPT), "option {name}");
        assert_eq!(opts::setsockopt(&sk, SOL_SOCKET, name, &[1]), Err(EINVAL), "option {name}");
    }
    assert_eq!([SO_ERROR, SO_ERROR].map(read), [ETIMEDOUT, 0]);
}

#[test]
fn an_accepted_connection_inherits_the_keepalive_options() {
    let _clock = harness::lock(1000);
    let listener = socket();
    set(&listener, IPPROTO_TCP, TCP_KEEPIDLE, 11).unwrap();
    set(&listener, IPPROTO_TCP, TCP_KEEPCNT, 13).unwrap();
    listener.ops().bind(&listener, &local(15302)).unwrap();
    listener.ops().listen(&listener, 4).unwrap();
    handshake(Link::Ethernet(0), PEER_PORT, 15302);
    let (child, _) = listener.ops().accept(&listener, true).unwrap();
    let read = [TCP_KEEPIDLE, TCP_KEEPINTVL, TCP_KEEPCNT].map(|name| get(&child, IPPROTO_TCP, name));
    assert_eq!(read, [11, 75, 13]);
}

/// A peer's handshake: whether a listener answered it with a SYN+ACK.
fn handshake(link: Link, peer_port: u16, port: u16) -> bool {
    harness::take_sent(port);
    deliver(link, peer_port, port, 100, 0, TcpFlags::syn());
    let Some(answer) = harness::take_sent(port).pop() else { return false };
    if answer.flags & 4 != 0 {
        return false;
    }
    deliver(link, peer_port, port, 101, answer.seq.wrapping_add(1), TcpFlags::ack());
    true
}

fn bound(port: u16, reuseport: bool) -> Result<Arc<Socket>, i32> {
    let sk = socket();
    if reuseport {
        set(&sk, SOL_SOCKET, SO_REUSEPORT, 1)?;
    }
    sk.ops().bind(&sk, &local(port))?;
    Ok(sk)
}

#[test]
fn reuseport_listeners_of_one_user_share_connections() {
    let _clock = harness::lock(1000);
    let group: Vec<_> = (0..2).map(|_| bound(15303, true).unwrap()).collect();
    for sk in &group {
        sk.ops().listen(sk, 64).unwrap();
    }
    assert_eq!(bound(15303, false).err(), Some(EADDRINUSE));
    EUID.set(1000);
    let hijack = bound(15303, true).err();
    EUID.set(0);
    assert_eq!(hijack, Some(EADDRINUSE), "socket(7): another user cannot join");
    for peer_port in 6000..6032 {
        assert!(handshake(Link::Ethernet(0), peer_port, 15303));
    }
    let mut children = Vec::new();
    let taken: Vec<_> = group
        .iter()
        .map(|sk| {
            let before = children.len();
            children.extend(std::iter::from_fn(|| sk.ops().accept(sk, true).ok()));
            children.len() - before
        })
        .collect();
    assert_eq!(taken.iter().sum::<usize>(), 32);
    assert!(taken.iter().all(|&n| n > 0), "{taken:?}");
    // A restarted server joins while the old connections live.
    drop(group);
    let again = bound(15303, true).unwrap();
    again.ops().listen(&again, 4).unwrap();
    EUID.set(1000);
    let hijack = bound(15303, true).err();
    EUID.set(0);
    assert_eq!(hijack, Some(EADDRINUSE));
}

#[test]
fn an_interface_binding_limits_listeners_and_connections() {
    let _clock = harness::lock(1000);
    let sk = bound(15304, false).unwrap();
    PRIVILEGED.set(false);
    let refused = opts::setsockopt(&sk, SOL_SOCKET, SO_BINDTODEVICE, b"eth0\0");
    PRIVILEGED.set(true);
    assert_eq!(refused, Err(EPERM));
    opts::setsockopt(&sk, SOL_SOCKET, SO_BINDTODEVICE, b"eth0\0").unwrap();
    sk.ops().listen(&sk, 4).unwrap();
    assert!(!handshake(Link::Loopback, 6000, 15304));
    assert!(handshake(Link::Ethernet(0), 6001, 15304));
    let (child, _) = sk.ops().accept(&sk, true).unwrap();
    let mut out = OptBuf::new();
    opts::getsockopt(&child, SOL_SOCKET, SO_BINDTODEVICE, &mut out).unwrap();
    assert_eq!(&out.bytes[..out.len], b"eth0\0");
    // A segment for the connection that came through another interface.
    deliver(Link::Loopback, 6001, 15304, 101, 0, TcpFlags::rst());
    assert_eq!(tcp::tcp_get_state(&flow(15304, 6001)), Some(TcpState::Established));

    let client = socket();
    opts::setsockopt(&client, SOL_SOCKET, SO_BINDTODEVICE, b"lo\0").unwrap();
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    assert_eq!(client.ops().connect(&client, &peer, true), Err(ENETUNREACH));
}

/// ip(7) gives these options to datagram and raw sockets only, and IP_RECVERR
/// to stream sockets too.
#[test]
fn a_stream_socket_refuses_the_datagram_options() {
    let _clock = harness::lock(1000);
    let sk = socket();
    for name in [opts::IP_PKTINFO, opts::IP_RECVTTL] {
        assert_eq!(set(&sk, opts::IPPROTO_IP, name, 1), Err(ENOPROTOOPT));
    }
    assert_eq!(set(&sk, opts::IPPROTO_IP, opts::IP_RECVERR, 1), Ok(()));
    assert_eq!(get(&sk, opts::IPPROTO_IP, opts::IP_RECVERR), 1);
    assert_eq!(set(&sk, SOL_SOCKET, opts::SO_TIMESTAMP, 1), Err(ENOPROTOOPT));
}

/// The outcome owed to an interrupted connect is for that call alone: not for
/// one to another peer or port (POSIX.1-2024 connect: EALREADY, then EISCONN),
/// and not for a connection made after the socket was disconnected, whose
/// addresses and ports are the same.
#[test]
fn an_interrupted_connect_owes_its_outcome_to_the_same_call_only() {
    use crate::errno::{EALREADY, EINPROGRESS, EINTR, EISCONN, RESTART_CALL};
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let [a, b, c, d] = PEER_IP;
    let others = [
        SockAddr::Inet { addr: [a, b, c, d ^ 1], port: PEER_PORT },
        SockAddr::Inet { addr: PEER_IP, port: PEER_PORT + 1 },
    ];
    let mut port = 55830;
    for ended in [RESTART_CALL, EINTR] {
        port += 1;
        let sk = socket();
        let accept = || {
            let syn = harness::take_sent(port).pop().expect("a SYN");
            deliver(Link::Ethernet(0), PEER_PORT, port, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack());
        };
        sk.ops().bind(&sk, &local(port)).unwrap();
        wait::signal_next_wait(ended);
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(ended));
        for other in &others {
            assert_eq!(sk.ops().connect(&sk, other, false), Err(EALREADY), "while it opens");
        }
        accept();
        for other in &others {
            assert_eq!(sk.ops().connect(&sk, other, false), Err(EISCONN), "once it is open");
        }

        // The outcome is still due when the socket is disconnected.
        sk.ops().connect(&sk, &SockAddr::Unspec, false).unwrap();
        harness::take_sent(port);
        assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EINPROGRESS));
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EALREADY), "a new connection owes nothing");
        accept();
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EISCONN), "a new connection owes nothing");
        sk.ops().connect(&sk, &SockAddr::Unspec, false).unwrap();
    }
}

/// Defect: a thread in accept slept on after its socket had stopped listening. As on Linux
/// accept is EINVAL then, and the error that SOCK_DESTROY leaves is SO_ERROR's.
#[test]
fn accept_ends_with_the_listening() {
    const SO_ERROR: i32 = 4;
    fn of(sk: &Socket) -> &TcpSock {
        let SocketProto::Tcp(sock) = &sk.proto else { panic!() };
        sock
    }
    type Stop = fn(&Arc<Socket>);
    let stops: [(u16, Stop, i32); 5] = [
        (56270, |sk| of(sk).abort_listening(sk), 103),
        (56271, |sk| sk.ops().connect(sk, &SockAddr::Unspec, false).unwrap(), 0),
        (56272, |sk| sk.ops().shutdown(sk, 0).unwrap(), 0),
        (56273, |sk| sk.ops().shutdown(sk, 2).unwrap(), 0),
        // It listens again, and who waited for the former one does not wait for this.
        (56274, |sk| {
            sk.ops().connect(sk, &SockAddr::Unspec, false).unwrap();
            sk.ops().listen(sk, 5).unwrap();
        }, 0),
    ];
    let _clock = harness::lock(1000);
    for (port, stop, left) in stops {
        let sk = socket();
        sk.ops().bind(&sk, &local(port)).unwrap();
        sk.ops().listen(&sk, 5).unwrap();
        let (other, before) = (sk.clone(), sk.common.edges());
        // One that listens sends nothing, and a shutdown for that changes nothing.
        sk.ops().shutdown(&sk, 1).unwrap();
        assert_eq!(sk.ops().accept(&sk, true).err(), Some(crate::errno::EAGAIN));
        wait::on_wait(move || stop(&other));
        assert_eq!(sk.ops().accept(&sk, false).err(), Some(EINVAL), "{port}");
        assert!(sk.common.edges().0 > before.0, "{port}: who sleeps hears of it");
        assert_eq!(get(&sk, SOL_SOCKET, SO_ERROR), left, "{port}");
    }
}

/// Another thread disconnects the socket, and connects it to the same peer
/// again, while a connect waits: the signal that then ends that wait leaves
/// nothing owed on the new connection.
#[test]
fn a_connect_that_lost_its_connection_is_owed_nothing() {
    use crate::errno::{EALREADY, EINPROGRESS, RESTART_CALL};
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let sk = socket();
    sk.ops().bind(&sk, &local(55840)).unwrap();
    let other = sk.clone();
    wait::on_wait(move || {
        other.ops().connect(&other, &SockAddr::Unspec, false).unwrap();
        let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
        assert_eq!(other.ops().connect(&other, &peer, true), Err(EINPROGRESS));
        wait::signal_next_wait(RESTART_CALL);
    });
    assert_eq!(sk.ops().connect(&sk, &peer, false), Err(RESTART_CALL));
    assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EALREADY));
    sk.ops().connect(&sk, &SockAddr::Unspec, false).unwrap();
}

/// POSIX.1-2024 connect: after EINTR the connection is made asynchronously, and
/// a later connect finds it on its way (EALREADY) or made (EISCONN), also one to
/// the same peer. The call fails with EINTR when its wait had a timeout, or when
/// the handler that runs next was installed without SA_RESTART.
#[test]
fn a_connect_after_eintr_is_a_new_call() {
    use crate::errno::{EALREADY, EINTR, EISCONN, RESTART_CALL};
    use crate::task::thread::PLACE;
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    for (port, ended) in [(55850, EINTR), (55851, RESTART_CALL)] {
        let sk = socket();
        sk.ops().bind(&sk, &local(port)).unwrap();
        wait::signal_next_wait(ended);
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(ended));
        if ended == RESTART_CALL {
            // The handler made the call fail, and returned.
            PLACE.set((0, 1));
        }
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EALREADY), "ended with {ended}");
        let syn = harness::take_sent(port).pop().expect("a SYN");
        deliver(Link::Ethernet(0), PEER_PORT, port, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack());
        assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EISCONN), "ended with {ended}");
        PLACE.set((0, 0));
    }
}

/// The outcome is owed to the call that the thread makes once more, and to no
/// later one, also when that call ends before it gets to the connection: here the
/// address cannot be read. The next connect is a new one (POSIX.1-2024 connect:
/// EALREADY, then EISCONN).
#[test]
fn the_outcome_of_an_interrupted_connect_does_not_outlive_its_restart() {
    use crate::errno::{EALREADY, EFAULT, EISCONN, RESTART_CALL};
    use crate::syscall::{socket::sys_connect, SyscallResult};
    use crate::task::thread::PLACE;
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let sk = socket();
    sk.ops().bind(&sk, &local(55870)).unwrap();
    crate::process::with_socket_fd(sk.clone(), || {
        let connect = |to: Option<&SockAddr>| match sys_connect(3, to.map_or(0, |to| to as *const _ as u64), 16) {
            SyscallResult::Ok(_) => Ok(()),
            SyscallResult::Err(error) => Err(error as i32),
        };
        wait::signal_next_wait(RESTART_CALL);
        assert_eq!(connect(Some(&peer)), Err(RESTART_CALL));
        assert_eq!(connect(None), Err(EFAULT), "the call made once more");
        assert_eq!(connect(Some(&peer)), Err(EALREADY));
        let syn = harness::take_sent(55870).pop().expect("a SYN");
        deliver(Link::Ethernet(0), PEER_PORT, 55870, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack());
        assert_eq!(connect(Some(&peer)), Err(EISCONN));
    });
    PLACE.set((0, 0));
}

/// A handler installed with SA_RESTART can call connect too, on the same socket
/// and to the same peer: that is not the call it interrupted.
#[test]
fn a_connect_in_a_handler_leaves_the_outcome_to_the_interrupted_one() {
    use crate::errno::{EALREADY, EISCONN, RESTART_CALL};
    use crate::task::thread::PLACE;
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let sk = socket();
    sk.ops().bind(&sk, &local(55860)).unwrap();
    wait::signal_next_wait(RESTART_CALL);
    assert_eq!(sk.ops().connect(&sk, &peer, false), Err(RESTART_CALL));
    PLACE.set((1, 0));
    assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EALREADY));
    let syn = harness::take_sent(55860).pop().expect("a SYN");
    deliver(Link::Ethernet(0), PEER_PORT, 55860, 100, syn.seq.wrapping_add(1), TcpFlags::syn_ack());
    assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EISCONN));
    PLACE.set((0, 0));
    assert_eq!(sk.ops().connect(&sk, &peer, false), Ok(()));
}

/// A signal ends a blocking connect whose handshake goes on. The call made
/// again gets the outcome, whether that comes before or after, and only once.
/// Another thread's connect, and a nonblocking one, find a connection on its way.
#[test]
fn a_connect_made_again_gets_the_outcome_of_the_first() {
    use crate::errno::{EALREADY, ECONNREFUSED, EISCONN, RESTART_CALL};
    use crate::task::scheduler::CURRENT;
    let _clock = harness::lock(1000);
    let peer = SockAddr::Inet { addr: PEER_IP, port: PEER_PORT };
    let mut port = 55810;
    for refused in [false, true] {
        for before in [true, false] {
            port += 1;
            let case = format!("refused {refused}, before {before}");
            let sk = socket();
            sk.ops().bind(&sk, &local(port)).unwrap();
            wait::signal_next_wait(RESTART_CALL);
            assert_eq!(sk.ops().connect(&sk, &peer, false), Err(RESTART_CALL), "{case}");
            let syn = harness::take_sent(port).pop().expect("a SYN");
            let answer = move || {
                let ack = syn.seq.wrapping_add(1);
                let flags = if refused { TcpFlags::rst_ack() } else { TcpFlags::syn_ack() };
                deliver(Link::Ethernet(0), PEER_PORT, port, 100, ack, flags);
            };
            assert_eq!(sk.ops().connect(&sk, &peer, true), Err(EALREADY), "{case}");
            CURRENT.set(9);
            assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EALREADY), "{case}");
            CURRENT.set(1);
            // A second signal, while the call made again waits.
            wait::signal_next_wait(RESTART_CALL);
            assert_eq!(sk.ops().connect(&sk, &peer, false), Err(RESTART_CALL), "{case}");
            if before {
                answer();
            } else {
                wait::on_wait(answer);
            }
            let outcome = if refused { Err(ECONNREFUSED) } else { Ok(()) };
            assert_eq!(sk.ops().connect(&sk, &peer, false), outcome, "{case}");
            assert_eq!(sk.ops().connect(&sk, &peer, false), Err(EISCONN), "{case}");
            assert!(harness::take_sent(port).iter().all(|sent| sent.flags & 2 == 0), "{case}: one SYN only");
        }
    }
}

/// A larger SO_SNDBUF is room for another thread that waits to send, and
/// SO_OOBINLINE is an urgent byte for one that waits to read; other options, and
/// a value that is refused, tell them nothing.
#[test]
fn an_option_that_makes_a_socket_ready_wakes_its_waits() {
    let sk = socket();
    let before = sk.common.edges();
    assert_eq!(opts::setsockopt(&sk, SOL_SOCKET, SO_SNDBUF, &[1]), Err(EINVAL));
    assert_eq!(set(&sk, SOL_SOCKET, SO_KEEPALIVE, 1), Ok(()));
    assert_eq!(sk.common.edges(), before);
    assert_eq!(set(&sk, SOL_SOCKET, SO_SNDBUF, 262_144), Ok(()));
    assert_eq!(sk.common.edges(), (before.0, before.1 + 1));
    assert_eq!(set(&sk, SOL_SOCKET, SO_OOBINLINE, 1), Ok(()));
    assert_eq!(sk.common.edges(), (before.0 + 1, before.1 + 1));
}

/// A last reference that goes under PROCESS_MANAGER leaves the release to the
/// reclaim daemon, and tells it so. A pass that leaves some of them tells it again.
#[test]
fn a_release_left_to_the_reclaim_daemon_is_told_to_it() {
    use crate::process::PROCESS_MANAGER_HELD;
    use crate::socket::object::drain_release_queue;
    use crate::task::process_task::RELEASES_DEFERRED;
    drop(socket());
    assert_eq!(RELEASES_DEFERRED.get(), 0);
    let sockets: Vec<_> = (0..65).map(|_| socket()).collect();
    PROCESS_MANAGER_HELD.set(true);
    drop(sockets);
    PROCESS_MANAGER_HELD.set(false);
    assert_eq!(RELEASES_DEFERRED.get(), 65);
    drain_release_queue();
    assert_eq!(RELEASES_DEFERRED.get(), 66);
    drain_release_queue();
    assert_eq!(RELEASES_DEFERRED.get(), 66);
}
