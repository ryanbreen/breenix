//! When the receiver's ACK leaves for a lone segment (RFC 1122 4.2.3.2, RFC
//! 9293 3.8.6.3). A segment shorter than the connection's MSS is acknowledged
//! at once: the peer that sent it is usually a request-response protocol
//! waiting for the reply, or a sender whose Nagle algorithm holds its next
//! small segment until this one is acknowledged. Delaying that ACK for the
//! 10 ms timer stalls the peer for the whole delay; an SSH key exchange lost
//! about 9 ms per connection to it. A full-sized segment keeps the delay, so a
//! bulk stream keeps its second-segment ACKs (window_checks covers those).

use crate::harness::{self, Flow, SMSS};
use crate::net::tcp;

#[test]
fn a_short_segment_is_acknowledged_at_once() {
    let _serial = harness::lock(9_000_000);
    let mut flow = Flow::connect(40901);
    flow.sent();

    // An SSH KEXINIT-sized message, then a one-byte one: no time passes.
    // Record first and assert after the close, so a failure here leaves no
    // connection holding receive frames for the checks that follow.
    let acks = [912, 1].map(|len| {
        flow.send(len);
        let acks: Vec<u32> = flow.sent().iter().map(|ack| ack.ack).collect();
        (len, acks, flow.peer_next())
    });
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    for (len, acks, next) in acks {
        assert_eq!(acks, vec![next], "a {len}-byte segment's ACK leaves at once");
    }
}

/// "Short" is measured against the MSS this end advertised, which bounds the
/// peer's segments, not the peer's own MSS, which bounds ours: a peer offering
/// 896 may still send up to 1460, and its 912-byte segment is short.
#[test]
fn a_short_segment_is_short_against_the_mss_this_end_advertised() {
    let _serial = harness::lock(9_020_000);
    let mut flow = Flow::open(40903, 896, false);
    flow.sent();

    flow.send(912);
    let acks: Vec<u32> = flow.sent().iter().map(|ack| ack.ack).collect();
    let next = flow.peer_next();
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    assert_eq!(acks, vec![next], "a 912-byte segment under a 1460-byte receive MSS is ACKed at once");
}

/// Segments taken in one receive pass draw one ACK after the pass, not one
/// each (RFC 9293 3.10.7.4, MUST-58): two 1360-byte segments, short against
/// the 1460-byte MSS as on a 1400-byte path, then one more on its own pass.
#[test]
fn short_segments_in_one_receive_pass_draw_one_ack() {
    let _serial = harness::lock(9_030_000);
    let mut flow = Flow::connect(40904);
    flow.sent();
    let base = flow.peer_next();

    flow.send_pass(&[1360, 1360]);
    let pair: Vec<u32> = flow.sent().iter().map(|ack| ack.ack.wrapping_sub(base)).collect();
    flow.send_pass(&[1360]);
    let lone: Vec<u32> = flow.sent().iter().map(|ack| ack.ack.wrapping_sub(base)).collect();
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    assert_eq!(pair, vec![2720], "one ACK for the pass, after its last segment");
    assert_eq!(lone, vec![4080], "a lone short segment's ACK leaves when its pass ends");
}

#[test]
fn a_lone_full_sized_segment_still_waits_for_the_delayed_ack_timer() {
    let _serial = harness::lock(9_010_000);
    let mut flow = Flow::connect(40902);
    flow.sent();

    flow.send(SMSS as usize);
    let at_once = flow.sent();
    harness::advance(10);
    tcp::run_timers();
    let delayed: Vec<u32> = flow.sent().iter().map(|ack| ack.ack).collect();
    let next = flow.peer_next();
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    assert_eq!(at_once, vec![], "a full segment's ACK is delayed");
    assert_eq!(delayed, vec![next], "the delayed-ACK timer sends it");
}
