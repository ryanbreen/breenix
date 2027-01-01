//! sock_diag(7)'s messages, filters, and closed sockets, against what a Linux
//! machine answered to the same requests.

use crate::errno::{EAGAIN, EBUSY, ECONNABORTED, EINVAL, ENOENT, EPERM};
use crate::net::diag::*;
use crate::net::ip::Ip;
use crate::net::netlink::{requests_by, Answer, Request};
use crate::net::socket_rows::{Inet, LISTEN};
use crate::netlink_checks::message;
use crate::socket::{addr::SockAddr, object::{Socket, SocketProto}, udp};
use crate::{address, endpoint, recv, send, tests::serial};
use std::sync::Arc;

const ONE: u16 = 1;
const DUMP: u16 = 0x301;
const LO: [u8; 4] = [127, 0, 0, 1];

fn request(data: &[u8]) -> Request<'_> {
    requests_by(data, |request| request.kind != DESTROY).next().unwrap()
}

/// `struct inet_diag_req_v2`.
fn wants(family: u8, protocol: u8, extensions: u8, states: u32, ends: &[u8]) -> Vec<u8> {
    let mut fixed = vec![family, protocol, extensions, 0];
    fixed.extend(states.to_ne_bytes());
    fixed.extend(ends);
    fixed.resize(48, 0);
    fixed.extend([0xff; 8]);
    fixed
}

fn errno(body: &[u8], attributes: &[(u16, &[u8])], flags: u16, privileged: bool) -> i32 {
    let data = message(BY_FAMILY, flags, body, attributes);
    Wanted::parse(&request(&data), privileged).map_or_else(|refusal| refusal.errno, |_| 0)
}

fn told(answer: Answer) -> Vec<u8> {
    answer.finish().unwrap().concat()
}

/// Attribute `kind` of one answer, after its header and a fixed part of `fixed` bytes.
fn attribute(sent: &[u8], fixed: usize, kind: u16) -> Option<&[u8]> {
    let mut rest = &sent[16 + fixed..];
    while rest.len() >= 4 {
        let len = usize::from(u16::from_ne_bytes([rest[0], rest[1]]));
        if u16::from_ne_bytes([rest[2], rest[3]]) & 0x3fff == kind {
            return Some(&rest[4..len]);
        }
        rest = &rest[len.next_multiple_of(4).min(rest.len())..];
    }
    None
}

#[test]
fn a_listener_and_its_backlog_are_where_ss_reads_them() {
    let data = message(BY_FAMILY, DUMP, &wants(2, 6, 1 << 1, 1 << LISTEN, &[]), &[]);
    let request = request(&data);
    let Ok(Wanted::Inet(wanted)) = Wanted::parse(&request, false) else { panic!() };
    let row = Inet { rx: 3, tx: 128, ..Inet::new(([10, 0, 2, 15].into(), 22), LISTEN) };
    assert!(wanted.lists(&row) && !wanted.lists(&Inet { state: 1, ..row }) && wanted.asks_info());
    for privileged in [false, true] {
        let mut answer = Answer::new(5, 1 << 16);
        let own = Traits { uid: 1000, ino: 77, mark: 9, v6only: true, ..Traits::default() };
        answer.inet(&request, &wanted, &row, Some(&own), Some(&[9; 8]), privileged);
        let sent = told(answer);
        let body = &sent[16..];
        assert_eq!((sent[4], body[0], body[1]), (20, 2, LISTEN));
        assert_eq!((&body[4..6], &body[8..12]), (&22u16.to_be_bytes()[..], &[10, 0, 2, 15][..]));
        let number = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
        assert_eq!([44, 56, 60, 64, 68].map(number), [77, 3, 128, 1000, 77]);
        assert_eq!(attribute(&sent, 72, 2), Some(&[9; 8][..]));
        // Only the privileged learn of marks, and only sockets of IPv6 have the
        // attribute for IPV6_V6ONLY. What was not asked for is left out.
        assert_eq!(attribute(&sent, 72, 15).is_some(), privileged);
        assert_eq!([1, 4, 5, 7, 11].map(|kind| attribute(&sent, 72, kind)), [None; 5]);
    }
}

#[test]
fn requests_are_refused_as_by_linux() {
    let udp = wants(2, 17, 0, !0, &[]);
    assert_eq!(errno(&udp, &[], DUMP, false), 0);
    assert_eq!(errno(&udp[..40], &[], DUMP, false), EINVAL);
    assert_eq!(errno(&wants(2, 132, 0, !0, &[]), &[], DUMP, false), ENOENT);
    // A protocol as an attribute takes the place of the byte.
    assert_eq!(errno(&udp, &[(3, &[1, 1, 0, 0])], DUMP, false), ENOENT);
    assert_eq!(errno(&udp, &[(3, &[6])], DUMP, false), EINVAL);
    let packet = [&[17u8, 0, 0, 0][..], &[0; 16]].concat();
    assert_eq!(errno(&packet, &[], DUMP, false), 0);
    assert_eq!(errno(&packet, &[], ONE, false), crate::errno::EOPNOTSUPP);
    assert_eq!(errno(&[&[17u8, 3][..], &[0; 18]].concat(), &[], DUMP, false), EINVAL);
    assert_eq!(errno(&[40, 0, 0, 0], &[], DUMP, false), ENOENT);
}

// ---------------------------------------------------------------------------
// Filters

fn step(code: u8, yes: u8, no: u16, given: &[u8]) -> Vec<u8> {
    [&[code, yes][..], &no.to_ne_bytes(), given].concat()
}
/// A port stands where another step has how far on it leads.
fn port(port: u16) -> [u8; 4] {
    let [a, b] = port.to_ne_bytes();
    [0, 0, a, b]
}
fn host(family: u8, bits: u8, port: i32, address: &[u8]) -> Vec<u8> {
    [&[family, bits, 0, 0][..], &port.to_ne_bytes(), address].concat()
}
/// Whether it takes a UDP socket at 127.0.0.1 port 5002, whose port was named.
fn takes(program: &[u8]) -> Result<bool, i32> {
    let filter = Filter::check(program, false).map_err(|refusal| refusal.errno)?;
    let row = Inet::udp((LO.into(), 5002), None, 0, 0);
    Ok(filter.takes(false, &row, Some(&Traits { device: 4, ..Traits::default() })))
}

#[test]
fn a_filter_takes_and_refuses_what_linux_does() {
    let jump = |to| step(1, 4, to, &[]);
    for (program, expected) in [
        (vec![], Err(EINVAL)),
        (vec![1, 4, 0], Err(EINVAL)),
        (step(0, 4, 0, &[]), Ok(true)),
        (step(0, 0, 4, &[]), Err(EINVAL)),
        (step(0, 8, 4, &[]), Err(EINVAL)),
        (jump(4), Ok(true)),
        (jump(8), Ok(false)),
        (jump(12), Err(EINVAL)),
        (jump(0), Err(EINVAL)),
        ([jump(6), step(0, 4, 4, &[])].concat(), Err(EINVAL)),
        (step(14, 4, 8, &[]), Err(EINVAL)),
        (step(2, 8, 12, &port(5002)), Ok(true)),
        (step(2, 8, 12, &port(5003)), Ok(false)),
        (step(3, 8, 12, &port(5001)), Ok(false)),
        (step(11, 8, 12, &port(5002)), Ok(true)),
        (step(12, 8, 12, &port(5002)), Ok(false)),
        (step(2, 4, 12, &port(5002)), Err(EINVAL)),
        (step(2, 8, 12, &[]), Err(EINVAL)),
        (step(2, 8, 16, &port(5002)), Err(EINVAL)),
        (step(6, 4, 8, &[]), Ok(false)),
        // Either of two ports.
        ([step(11, 8, 12, &port(1)), jump(12), step(11, 8, 12, &port(5002))].concat(), Ok(true)),
        // Into what another step compares.
        ([jump(8), step(11, 8, 12, &port(5001))].concat(), Err(EINVAL)),
        (step(7, 16, 20, &host(2, 32, -1, &LO)), Ok(true)),
        (step(7, 16, 20, &host(2, 31, -1, &[127, 0, 0, 0])), Ok(true)),
        (step(7, 16, 20, &host(2, 31, -1, &[127, 0, 0, 2])), Ok(false)),
        (step(7, 16, 20, &host(2, 8, 5001, &LO)), Ok(false)),
        (step(7, 12, 16, &host(0, 0, 5002, &[])), Ok(true)),
        (step(7, 12, 16, &host(0, 8, -1, &[])), Err(EINVAL)),
        (step(7, 16, 20, &host(2, 33, -1, &LO)), Err(EINVAL)),
        (step(7, 12, 16, &host(2, 8, -1, &[])), Err(EINVAL)),
        (step(7, 16, 20, &host(3, 8, -1, &LO)), Err(EINVAL)),
        (step(7, 28, 32, &host(10, 0, -1, &[0; 16])), Ok(false)),
        (step(9, 8, 12, &4u32.to_ne_bytes()), Ok(true)),
        (step(9, 8, 12, &1u32.to_ne_bytes()), Ok(false)),
        (step(9, 4, 8, &[]), Err(EINVAL)),
        (step(10, 12, 16, &[0; 8]), Err(EPERM)),
    ] {
        assert_eq!(takes(&program), expected, "{program:?}");
    }
    let (mark, zeros) = (step(10, 12, 16, &[[7, 0, 0, 0], [0xff; 4]].concat()), [0; 16]);
    let filter = Filter::check(&mark, true).unwrap();
    let row = Inet::udp((zeros.into(), 1), None, 0, 0);
    assert!(filter.takes(true, &row, Some(&Traits { mark: 7, ..Traits::default() })) && !filter.takes(true, &row, None));
    // A network of IPv4 has the sockets of IPv6 that talk to it.
    let mapped = Inet::udp((Ip::from(LO), 9), None, 0, 0);
    assert!(Filter::check(&step(7, 16, 20, &host(2, 8, -1, &LO)), false).unwrap().takes(true, &mapped, None));
}

/// Made-up programs are refused, or end: no run reads outside of one or goes back.
#[test]
fn no_made_up_filter_reads_outside_or_loops() {
    let rows = [
        Inet::udp((LO.into(), 5002), Some((LO.into(), 9)), 0, 0),
        Inet::udp(([0xfe; 16].into(), 1), None, 0, 0),
    ];
    let mut kept = 0;
    for _ in 0..200_000 {
        let mut program = [0; 48];
        crate::random::fill(&mut program);
        for (at, byte) in program.iter_mut().enumerate() {
            // Codes, lengths, and distances that may stand, mostly.
            *byte = match at % 4 {
                0 => *byte % 15,
                1 | 2 => *byte % 8 * 4,
                _ => *byte / 250,
            };
        }
        let len = usize::from(program[47]) + 4 * (1 + usize::from(program[46]) / 4);
        if let Ok(filter) = Filter::check(&program[..len], true) {
            kept += 1;
            rows.iter().for_each(|row| _ = (filter.takes(false, row, None), filter.takes(true, row, None)));
        }
    }
    assert!(kept > 1000, "{kept}");
}

// ---------------------------------------------------------------------------
// Other families

#[test]
fn a_unix_socket_tells_its_path_its_peer_and_who_waits() {
    let body = [&[1u8, 0, 0, 0][..], &[0xff; 4], &[0; 4], &0x7fu32.to_ne_bytes(), &[0xff; 8]].concat();
    let data = message(BY_FAMILY, DUMP, &body, &[]);
    let request = request(&data);
    let Ok(Wanted::Unix(wanted)) = Wanted::parse(&request, false) else { panic!() };
    let row = UnixRow {
        kind: 1,
        state: 10,
        ino: Some(40),
        name: b"/run/x\0".to_vec(),
        // Major 259, minor 0x12345, as stat(2) has them, and a number of BreenFS, of which
        // the low 32 bits go out.
        place: Some((0x0120_0000 | 259 << 8 | 0x3_0000 << 4 | 0x45, 1 << 63 | 7 << 32 | 12)),
        peer: None,
        waiting: Some(vec![41, 0]),
        queues: (2, 5),
        shut: 1,
        uid: 1000,
        ..UnixRow::default()
    };
    let mut answer = Answer::new(5, 1 << 16);
    answer.unix(&request, &wanted, &row);
    let sent = told(answer);
    assert_eq!(&sent[16..24], &[1, 1, 10, 0, 40, 0, 0, 0]);
    let words = |kind: u16| attribute(&sent, 16, kind).map(|data| {
        data.chunks(4).map(|four| u32::from_ne_bytes(four.try_into().unwrap())).collect::<Vec<_>>()
    });
    assert_eq!(attribute(&sent, 16, 0), Some(&b"/run/x\0"[..]));
    assert_eq!(words(1), Some(vec![12, 259 << 20 | 0x0120_0000 >> 12 | 0x300 | 0x45]));
    assert_eq!((words(2), words(3), words(4), words(7)), (None, Some(vec![41, 0]), Some(vec![2, 5]), Some(vec![1000])));
    assert_eq!(attribute(&sent, 16, 6), Some(&[1][..]));
}

/// What filter a packet socket has is for the privileged alone.
#[test]
fn a_packet_socket_hides_its_filter() {
    let body = [&[17u8, 0, 0, 0][..], &[0; 4], &[0xff; 4], &[0xff; 8]].concat();
    let data = message(BY_FAMILY, DUMP, &body, &[]);
    let request = request(&data);
    let Ok(Wanted::Packet(wanted)) = Wanted::parse(&request, false) else { panic!() };
    for (filter, privileged, expected) in [
        (Some(vec![6, 0, 0, 0, 1, 0, 0, 0]), true, Some(&[6, 0, 0, 0, 1, 0, 0, 0][..])),
        (Some(vec![6, 0, 0, 0, 1, 0, 0, 0]), false, Some(&[][..])),
        (None, false, Some(&[][..])),
        (None, true, None),
    ] {
        let row = PacketRow { kind: 3, protocol: 3, ino: 9, filter, ..PacketRow::default() };
        let mut answer = Answer::new(5, 1 << 16);
        answer.packet(&request, &wanted, &row, privileged);
        assert_eq!(attribute(&told(answer), 16, 7), expected);
    }
}

// ---------------------------------------------------------------------------
// Closed sockets

/// A UDP socket is found by its ends. One that is closed for its program loses its peer,
/// and has its next call fail once. As a Linux machine has it, it keeps a port that it asked
/// for and receives there, and loses one that the kernel chose, but not the address.
#[test]
fn a_closed_udp_socket_keeps_its_port() {
    let _serial = serial();
    let (bound, client) = (endpoint(), endpoint());
    bound.ops().bind(&bound, &address(5310)).unwrap();
    client.ops().connect(&client, &address(5310), false).unwrap();
    let (port, at) = (port_of(&client), |port| (Ip::from(LO), port));
    let any = (Ip::from([0; 4]), 0);
    let is = |found: Result<Option<Arc<_>>, i32>, sk| found.unwrap().is_some_and(|found| Arc::ptr_eq(&found, sk));
    assert!(is(udp::find(false, at(5310), any), &bound) && is(udp::find(false, at(port), at(5310)), &client));
    assert!(udp::find(false, at(port), any).unwrap().is_none() && udp::find(true, at(5310), any).unwrap().is_none());
    for sk in [&bound, &client] {
        let SocketProto::Udp(sock) = &sk.proto else { panic!() };
        sock.abort(sk);
    }
    assert_eq!((send(&client, b"x", None), send(&client, b"x", None)), (Err(ECONNABORTED), Err(crate::errno::EDESTADDRREQ)));
    assert!(is(udp::find(false, at(5310), any), &bound) && udp::find(false, at(port), at(5310)).unwrap().is_none());
    assert_eq!(recv(&bound, 9, 0).0, Err(ECONNABORTED));
    assert_eq!(send(&client, b"more", Some(address(5310))), Ok(4));
    assert_eq!(recv(&bound, 9, 0).0, Ok(4));

    // One whose program asked for any port.
    let sk = endpoint();
    sk.ops().bind(&sk, &address(0)).unwrap();
    let port = port_of(&sk);
    let SocketProto::Udp(sock) = &sk.proto else { panic!() };
    sock.abort(&sk);
    assert_eq!(sk.ops().local_name(&sk), address(0));
    assert!(udp::find(false, at(port), any).unwrap().is_none());
    assert_eq!((recv(&sk, 9, 0).0, send(&sk, b"new", Some(address(5310)))), (Err(ECONNABORTED), Ok(3)));
    assert_eq!(recv(&bound, 9, 0).1.from, Some(address(port_of(&sk))));
    assert_eq!(send(&bound, b"back", Some(address(port_of(&sk)))), Ok(4));
    assert_eq!(recv(&sk, 9, 0).0, Ok(4));
}

/// Defect: a socket closed for its program got its old address back after another thread
/// had bound it again, and heard nothing sent to another one.
#[test]
fn a_closed_udp_socket_that_is_bound_at_once_hears_all() {
    let _serial = serial();
    let (sk, other) = (endpoint(), endpoint());
    sk.ops().bind(&sk, &address(0)).unwrap();
    let again = sk.clone();
    let binds = move || {
        let _ = again.ops().bind(&again, &SockAddr::Inet { addr: [0; 4], port: 5312 });
    };
    let SocketProto::Udp(sock) = &sk.proto else { panic!() };
    crate::masked::with_pauses(binds, || sock.abort(&sk));
    assert_eq!(sk.ops().local_name(&sk), SockAddr::Inet { addr: [0; 4], port: 5312 });
    assert_eq!(recv(&sk, 9, 0).0, Err(ECONNABORTED));
    for addr in [[127, 0, 0, 1], [127, 0, 0, 2]] {
        assert_eq!(send(&other, b"x", Some(SockAddr::Inet { addr, port: 5312 })), Ok(1));
        assert_eq!(recv(&sk, 9, 0).0, Ok(1), "{addr:?}");
    }
}

/// The ports that the kernel chose are told from those that a program named.
#[test]
fn a_port_that_the_kernel_chose_is_automatic() {
    let _serial = serial();
    let sockets = [(5311, false), (0, true)].map(|(port, automatic)| {
        let sk = endpoint();
        sk.ops().bind(&sk, &address(port)).unwrap();
        (sk, automatic)
    });
    for (sk, automatic) in &sockets {
        let SocketProto::Udp(sock) = &sk.proto else { panic!() };
        assert_eq!(sock.traits(), (*automatic, 0));
    }
}

/// A raw socket's row has its protocol for a port. Closed for its program, it is in no list
/// and has no peer and no number any more, as on a Linux machine.
#[test]
fn a_closed_raw_socket_forgets_its_peer() {
    let _serial = serial();
    let raw = crate::socket::icmp::open(3, 89).unwrap();
    raw.ops().connect(&raw, &address(0), false).unwrap();
    let SocketProto::Icmp(sock) = &raw.proto else { panic!() };
    let (row, _) = sock.row(&raw);
    assert_eq!((row.local, row.peer.0, row.state), ((Ip::from(LO), 89), Ip::from(LO), 1));
    let is_listed = || {
        let listed = crate::socket::icmp::raw_sockets().unwrap();
        listed.iter().any(|one| one.as_ptr() == Arc::as_ptr(&raw))
    };
    assert!(is_listed());
    sock.abort(&raw);
    assert!(!is_listed() && raw.ops().peer_name(&raw).is_err());
    assert_eq!(raw.ops().local_name(&raw), SockAddr::Inet { addr: [0; 4], port: 0 });
    assert_eq!((raw.common.take_error(), raw.common.take_error()), (ECONNABORTED, 0));
}

/// Defect: after the error a raw socket received again. As on a Linux machine it still
/// sends, and nothing comes to it, also once it has an address and a peer again.
#[test]
fn a_closed_raw_socket_receives_nothing_more() {
    let _serial = serial();
    let to = |v6: bool| if v6 {
        SockAddr::Inet6 { addr: crate::net::ipv6::LOOPBACK, port: 0, scope_id: 0 }
    } else {
        address(0)
    };
    for v6 in [false, true] {
        let open = || if v6 { crate::socket::icmp6::open_raw(58) } else { crate::socket::icmp::open(3, 1) };
        let (raw, other) = (open().unwrap(), open().unwrap());
        let echo = [if v6 { 128 } else { 8 }, 0, 0, 0, 0, 1, 0, 1];
        let exchange = || {
            assert_eq!(send(&other, &echo, Some(to(v6))), Ok(8));
            assert!(recv(&other, 100, 0).0.is_ok());
            recv(&raw, 100, 0).0
        };
        assert!(exchange().is_ok());
        while recv(&raw, 100, 0).0.is_ok() {}
        match &raw.proto {
            SocketProto::Icmp(sock) => sock.abort(&raw),
            SocketProto::Icmp6(sock) => sock.abort(&raw),
            _ => panic!(),
        }
        assert_eq!((exchange(), exchange()), (Err(ECONNABORTED), Err(EAGAIN)));
        assert_eq!(send(&raw, &echo, Some(to(v6))), Ok(8));
        raw.ops().bind(&raw, &to(v6)).unwrap();
        raw.ops().connect(&raw, &to(v6), false).unwrap();
        assert_eq!(exchange(), Err(EAGAIN));
    }
}

// ---------------------------------------------------------------------------
// Lists

const DONE: u16 = 3;
const ERROR: u16 = 2;

/// What a list tells: the kind of each message, and the local port of each socket.
fn read_on(sk: &Arc<Socket>, cap: usize, kinds: &mut Vec<u16>, ports: &mut Vec<u16>) -> Option<usize> {
    let (len, msg) = recv(sk, cap, 0);
    assert_eq!((len.ok()?, msg.out_flags), (msg.data.len(), 0), "it fits");
    let mut rest = &msg.data[..];
    while !rest.is_empty() {
        let len = u32::from_ne_bytes(rest[..4].try_into().unwrap()) as usize;
        let kind = u16::from_ne_bytes([rest[4], rest[5]]);
        match kind {
            BY_FAMILY => ports.push(u16::from_be_bytes([rest[20], rest[21]])),
            ERROR => assert_eq!(i32::from_ne_bytes(rest[16..20].try_into().unwrap()), -EBUSY),
            _ => {}
        }
        kinds.push(kind);
        rest = &rest[len.next_multiple_of(4)..];
    }
    Some(msg.data.len())
}

/// Defect: a list was made whole when it was asked for, in room for all that four of them
/// shared. Whoever left four unread kept everybody else's from working.
#[test]
fn lists_left_unread_keep_nobody_from_another() {
    let _serial = serial();
    let bound = || {
        let sk = endpoint();
        sk.ops().bind(&sk, &address(0)).unwrap();
        sk
    };
    let stays: Vec<_> = (0..3_000).map(|_| bound()).collect();
    let mut goes: Vec<_> = (0..200).map(|_| bound()).collect();
    let ask = |sk: &Arc<Socket>, body: &[u8]| send(sk, &message(BY_FAMILY, DUMP, body, &[]), None).unwrap();
    let all = wants(2, 17, 0, !0, &[]);
    let readers: Vec<_> = (0..12).map(|_| crate::socket::netlink::open(3, 4).unwrap()).collect();
    for sk in &readers {
        ask(sk, &all);
        assert_eq!(sk.common.peek_error(), 0);
        let (.., held) = crate::socket::netlink::proc_state(sk).unwrap();
        assert!((1..=4096).contains(&held), "{held} bytes wait for a reader");
    }
    // A socket has one list at a time.
    ask(&readers[0], &all);
    let mut new = Vec::new();
    for (at, sk) in readers.iter().enumerate() {
        let (cap, mut kinds, mut ports) = (if at % 2 == 0 { 32_768 } else { 4_096 }, Vec::new(), Vec::new());
        // Others close and open while it is read.
        while read_on(sk, cap, &mut kinds, &mut ports).is_some() {
            goes.pop();
            new.push(bound());
        }
        assert_eq!(kinds.pop(), Some(DONE));
        assert_eq!(kinds.iter().filter(|kind| **kind == ERROR).count(), usize::from(at == 0));
        assert!(!kinds.contains(&DONE));
        let listed: std::collections::HashSet<_> = ports.iter().copied().collect();
        assert!(stays.iter().all(|sk| listed.contains(&port_of(sk))), "one of those that stay is missing");
        assert_eq!(sk.common.take_error(), 0);
    }
    // Short ones are over at once, and one datagram may ask for several.
    let one = |sk: &Arc<Socket>| wants(2, 17, 0, !0, &port_of(sk).to_be_bytes());
    let both = [&stays[0], &stays[1]].map(|sk| message(BY_FAMILY, DUMP, &one(sk), &[])).concat();
    send(&readers[1], &both, None).unwrap();
    let (mut kinds, mut ports) = (Vec::new(), Vec::new());
    while read_on(&readers[1], 4096, &mut kinds, &mut ports).is_some() {}
    assert_eq!((kinds, ports), (vec![BY_FAMILY, DONE, BY_FAMILY, DONE], vec![port_of(&stays[0]), port_of(&stays[1])]));
}

/// Defect: a thread that asked for a list while another's first part was made got a first
/// part too, and no end of it.
#[test]
fn a_list_asked_for_meanwhile_is_refused() {
    let _serial = serial();
    let _bound: Vec<_> = (0..200)
        .map(|_| {
            let sk = endpoint();
            sk.ops().bind(&sk, &address(0)).unwrap();
            sk
        })
        .collect();
    let ask = |sk: &Arc<Socket>| {
        send(sk, &message(BY_FAMILY, DUMP, &wants(2, 17, 0, !0, &[]), &[]), None).unwrap();
    };
    // The second asks at each place in turn where the first one lets another thread in.
    for place in 0.. {
        let sk = crate::socket::netlink::open(3, 4).unwrap();
        let (again, left) = (sk.clone(), Arc::new(std::sync::atomic::AtomicIsize::new(place)));
        let count = left.clone();
        let meanwhile = move || {
            if count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                ask(&again);
            }
        };
        crate::masked::with_pauses(meanwhile, || ask(&sk));
        if left.load(std::sync::atomic::Ordering::Relaxed) >= 0 {
            assert!(place > 3);
            break;
        }
        let (mut kinds, mut ports) = (Vec::new(), Vec::new());
        while read_on(&sk, 4096, &mut kinds, &mut ports).is_some() {}
        assert_eq!(sk.common.take_error(), 0, "place {place}");
        let of = |kind| kinds.iter().filter(|one| **one == kind).count();
        assert_eq!((of(DONE), of(ERROR)), (1, 1), "place {place}");
        let listed: std::collections::HashSet<_> = ports.iter().copied().collect();
        assert!(listed.len() == ports.len() && listed.len() >= 200, "place {place}");
    }
}

fn port_of(sk: &Arc<Socket>) -> u16 {
    match sk.ops().local_name(sk) {
        SockAddr::Inet { port, .. } => port,
        _ => panic!(),
    }
}
