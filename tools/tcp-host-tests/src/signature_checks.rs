//! TCP's MD5 signatures (RFC 2385): both ends of a loopback connection are this TCP.
use std::sync::Arc;

use crate::harness::{self, stat, LOOPBACK_IP};
use crate::net::interface::Link;
use crate::net::ip::Ip;
use crate::net::ipv6;
use crate::net::tcp::signature::{Key, Keys};
use crate::net::tcp::{self, Arrived, Claim, ConnectionId, Ends, ListenerId, TcpState};
use crate::process::process::ProcessId;

const SIZE: usize = tcp::DEFAULT_RCVBUF;
const KIND: u8 = 19;

fn keys(addr: Ip, prefix: Option<u8>, key: &[u8]) -> Option<Arc<Keys>> {
    Keys::with(None, Key::new(addr, prefix, key).unwrap()).ok().unwrap()
}

fn listen(at: Ip, port: u16, keys: Option<Arc<Keys>>) -> ListenerId {
    tcp::tcp_listen_signed(at, port, 4, ProcessId(1), false, 64, SIZE, 0, keys, None).unwrap()
}

fn connect(to: Ip, port: u16, server: u16, keys: Option<&Arc<Keys>>) -> ConnectionId {
    harness::take_whole();
    let ends = Ends { at: to.into(), port, from: to, remote: (to, server) };
    tcp::tcp_connect_socket(ends, ProcessId(1), 64, SIZE, Claim::default(), keys).unwrap()
}

fn deliver(at: Ip, segment: &[u8]) {
    tcp::handle_tcp(Arrived { link: Link::Loopback, src: at, dst: at }, segment);
}

fn is_signed(segment: &[u8]) -> bool {
    segment[12] >> 4 >= 10 && segment[20..24] == [1, 1, KIND, 18]
}

/// Deliver what is sent, but for the segments that `lose` takes, until nothing is. What goes to
/// another host is of the connections that other checks left.
fn settle(mut lose: impl FnMut(&[u8]) -> bool) -> usize {
    let mut count = 0;
    loop {
        let sent = harness::take_whole();
        if sent.is_empty() {
            return count;
        }
        for (_, to, segment) in sent.into_iter().filter(|(from, to, _)| from == to) {
            assert!(is_signed(&segment), "a segment without a signature: {segment:?}");
            count += 1;
            if !lose(&segment) {
                deliver(to, &segment);
            }
        }
        tcp::drain_deferred_tx();
    }
}

fn read_all(id: &ConnectionId) -> Vec<u8> {
    let mut buffer = vec![0; 1 << 20];
    let got = tcp::tcp_recv(id, &mut buffer).unwrap_or(0);
    buffer.truncate(got);
    buffer
}

fn exchange(at: Ip, port: u16) {
    let password = [0xa7; 80];
    let any = if at.is_v4() { Ip::ANY_V4 } else { Ip::ANY_V6 };
    let listener = listen(at, port + 1, keys(any, Some(0), &password));
    let near = connect(at, port, port + 1, keys(at, None, &password).as_ref());
    settle(|_| false);
    let far = tcp::tcp_accept_socket(listener).expect("accept").expect("a connection");
    assert_eq!(tcp::tcp_get_state(&near), Some(TcpState::Established));

    // Data in several segments, of which the first is lost: the others are told of beside
    // the signature (RFC 2018), and it comes again.
    let mss = usize::from(tcp::info::segment_size(&near).unwrap());
    let bytes: Vec<u8> = (0..3 * mss as u32 + 7).map(|n| (n * 7 / 5) as u8).collect();
    let (mut lost, mut told) = (false, false);
    assert_eq!(tcp::tcp_sendmsg(&near, &bytes, false), Ok(bytes.len()));
    settle(|segment| {
        told |= segment[40..].starts_with(&[5, 10]);
        segment.len() > 1000 && !std::mem::replace(&mut lost, true)
    });
    harness::advance(2_000);
    tcp::run_timers();
    settle(|_| false);
    assert!(lost && told, "lost {lost}, told {told}");
    assert_eq!(read_all(&far), bytes);

    settle(|_| false);
    // One changed byte, or no signature, and nothing takes or answers it.
    assert_eq!(tcp::tcp_sendmsg(&near, b"signed", false), Ok(6));
    let (_, _, good) = harness::take_whole().remove(0);
    let refused = stat("signatures_refused");
    let mut changed = good.clone();
    *changed.last_mut().unwrap() ^= 1;
    let mut bare = [&good[..20], &good[40..]].concat();
    bare[12] = 5 << 4;
    for segment in [&mut changed, &mut bare] {
        segment[16..18].fill(0);
        let sum = tcp::tcp_checksum(at, at, segment);
        segment[16..18].copy_from_slice(&sum.to_be_bytes());
        deliver(at, segment);
        assert!(harness::take_whole().is_empty() && !tcp::tcp_has_data(&far));
    }
    assert_eq!(stat("signatures_refused") - refused, 2);
    deliver(at, &good);
    assert_eq!(read_all(&far), b"signed");

    // Each end's FIN, and TIME_WAIT without a socket, which answers a FIN again.
    settle(|_| false);
    tcp::tcp_close_connection(&near, false, false).unwrap();
    let mut fin = Vec::new();
    settle(|_| false);
    tcp::tcp_close_connection(&far, false, false).unwrap();
    settle(|segment| {
        if segment[13] & 1 != 0 {
            fin = segment.to_vec();
        }
        false
    });
    assert_eq!(stat("signatures_refused") - refused, 2);
    deliver(at, &fin);
    let answer = harness::take_whole();
    assert!(answer.len() == 1 && is_signed(&answer[0].2), "{answer:?}");
    tcp::tcp_unlisten(listener);
}

#[test]
fn two_ends_with_the_same_key_sign_all_they_send() {
    let _serial = harness::lock(14_000_000);
    exchange(LOOPBACK_IP.into(), 46_001);
    exchange(ipv6::LOOPBACK.into(), 46_011);
}

#[test]
fn an_end_with_another_key_or_none_gets_no_answer() {
    let _serial = harness::lock(15_000_000);
    let at = Ip::from(LOOPBACK_IP);
    let right = keys(at, None, b"right");
    let signed = listen(at, 46_021, right.clone());
    let plain = listen(at, 46_022, None);
    let refused = stat("signatures_refused");
    let calls = [(46_021, keys(at, None, b"wrong")), (46_021, None), (46_022, right.clone())];
    for (at_port, (server, keys)) in (46_023..).zip(calls) {
        let id = connect(at, at_port, server, keys.as_ref());
        for (_, to, segment) in harness::take_whole() {
            deliver(to, &segment);
        }
        assert!(harness::take_whole().is_empty(), "an answer from {server}");
        assert_eq!(tcp::tcp_get_state(&id), Some(TcpState::SynSent));
        tcp::tcp_close_connection(&id, true, false).unwrap();
    }
    assert_eq!(stat("signatures_refused") - refused, 3);
    // A key that the socket gets later signs what comes after it.
    let id = connect(at, 46_029, 46_022, None);
    for _ in 0..3 {
        harness::take_whole().iter().for_each(|(_, to, segment)| deliver(*to, segment));
    }
    let far = tcp::tcp_accept_socket(plain).unwrap().unwrap();
    let mss = tcp::info::segment_size(&id).unwrap();
    for end in [&id, &far] {
        tcp::tcp_set_keys(end, right.as_ref());
    }
    assert_eq!(tcp::info::segment_size(&id), Some(mss - 20));
    assert_eq!(tcp::tcp_sendmsg(&id, b"later", false), Ok(5));
    settle(|_| false);
    assert_eq!(read_all(&far), b"later");
    tcp::tcp_unlisten(signed);
    tcp::tcp_unlisten(plain);
}
