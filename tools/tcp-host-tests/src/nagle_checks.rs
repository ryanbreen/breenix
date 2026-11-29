//! Exercise real TCP output and the socket option path with a scripted peer.
//! Time only advances in the retransmission check.

use crate::harness::{self, data, Flow};
use crate::net::tcp::{self, ConnectionId};
use crate::socket::{
    object::{Socket, SocketProto},
    opts::{self, IPPROTO_TCP, TCP_NODELAY},
    tcp::TcpSock,
};
use std::sync::Arc;

#[test]
fn nagle_waits_for_the_full_ack_or_a_full_segment() {
    let _serial = harness::lock(4_000_000);
    let mss = 700;
    let flow = Flow::open(40401, mss, false);
    let start = flow.data_start;
    flow.write(20);
    assert_eq!(data(&flow.sent()), [(start, 20)]);

    flow.write(30);
    assert!(flow.sent().is_empty(), "a second short write must wait");
    flow.ack(start.wrapping_add(10));
    assert!(
        flow.sent().is_empty(),
        "a partial ACK leaves bytes in flight"
    );
    flow.ack(start.wrapping_add(20));
    assert_eq!(data(&flow.sent()), [(start.wrapping_add(20), 30)]);

    flow.write(40);
    assert!(flow.sent().is_empty());
    flow.write(usize::from(mss) - 40);
    assert_eq!(
        data(&flow.sent()),
        [(start.wrapping_add(50), usize::from(mss))]
    );
    flow.ack(start.wrapping_add(50 + u32::from(mss)));
}

#[test]
fn nagle_live_nodelay_flushes_and_two_short_writes_leave_without_an_ack() {
    let _serial = harness::lock(4_010_000);
    let flow = Flow::connect(40402);
    let socket = connected_socket(flow.id);
    let start = flow.data_start;
    flow.write(20);
    assert_eq!(data(&flow.sent()), [(start, 20)]);

    // Force a queued tail even on a sender that always tries to send short
    // writes, so this check fails at the live option update on the old code.
    harness::refuse_output(true);
    flow.write(30);
    harness::refuse_output(false);
    let set_nodelay = |on: i32| {
        opts::setsockopt(&socket, IPPROTO_TCP, TCP_NODELAY, &on.to_ne_bytes()).unwrap();
    };
    set_nodelay(1);
    assert_eq!(
        data(&flow.sent()),
        [(start.wrapping_add(20), 30)],
        "enabling NODELAY must send queued data without an ACK or a retry event"
    );

    flow.write(40);
    assert_eq!(data(&flow.sent()), [(start.wrapping_add(50), 40)]);
    flow.write(50);
    assert_eq!(data(&flow.sent()), [(start.wrapping_add(90), 50)]);
    assert_eq!(
        flow.info().send_unack,
        start,
        "the peer never ACKed either short write"
    );

    set_nodelay(0);
    flow.write(60);
    assert!(flow.sent().is_empty(), "clearing NODELAY restores Nagle");
    tcp::tcp_shutdown(&flow.id, false, true);
    let sent = flow.sent();
    assert_eq!(data(&sent), [(start.wrapping_add(140), 60)]);
    assert_eq!(
        (sent[1].seq, sent[1].flags & 1),
        (start.wrapping_add(200), 1)
    );
    flow.ack(start.wrapping_add(201));
}

#[test]
fn nagle_retransmits_the_short_flight_without_sending_queued_bytes() {
    let _serial = harness::lock(4_020_000);
    let flow = Flow::connect(40403);
    let start = flow.data_start;
    flow.write(20);
    assert_eq!(data(&flow.sent()), [(start, 20)]);
    harness::refuse_output(true);
    flow.write(30);
    harness::refuse_output(false);
    harness::set_clock(flow.info().rtx_deadline_ms);
    tcp::run_timers();
    assert_eq!(data(&flow.sent()), [(start, 20)]);
    flow.ack(start.wrapping_add(20));
    assert_eq!(data(&flow.sent()), [(start.wrapping_add(20), 30)]);
    flow.ack(start.wrapping_add(50));
}

fn connected_socket(conn: ConnectionId) -> Arc<Socket> {
    Socket::new(2, 1, 6, SocketProto::Tcp(TcpSock::connected(conn))).unwrap()
}

#[test]
fn nagle_holds_a_full_mss_that_the_peer_window_cuts_short() {
    let _serial = harness::lock(4_030_000);
    let mut flow = Flow::open(40404, 700, false);
    let start = flow.data_start;
    flow.write(20);
    assert_eq!(data(&flow.sent()), [(start, 20)]);

    // A full MSS is queued, but only 79 bytes fit after the unacked flight.
    flow.set_window(99);
    flow.ack(start);
    flow.write(700);
    assert!(flow.sent().is_empty(), "Nagle checks the on-wire length");

    flow.set_window(65_535);
    flow.ack(start);
    assert_eq!(data(&flow.sent()), [(start.wrapping_add(20), 700)]);
    flow.ack(start.wrapping_add(720));
}

#[test]
fn nagle_allows_an_urgent_short_segment_with_data_in_flight() {
    let _serial = harness::lock(4_040_000);
    let flow = Flow::connect(40405);
    let start = flow.data_start;
    flow.write(20);
    assert_eq!(data(&flow.sent()), [(start, 20)]);

    assert_eq!(tcp::tcp_sendmsg(&flow.id, b"!", true), Ok(1));
    let sent = flow.sent();
    assert_eq!(data(&sent), [(start.wrapping_add(20), 1)]);
    assert_eq!(sent[0].flags & 0x20, 0x20);
    assert_eq!(flow.info().send_unack, start);
    flow.ack(start.wrapping_add(21));
}
