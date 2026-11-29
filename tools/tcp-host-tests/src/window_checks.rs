//! The receiver's window update after a read (RFC 9293 3.8.6.2.2): once the
//! reader frees a segment's worth or more of a nearly full buffer, the update
//! leaves at once, even when a delayed ACK is pending. Waiting for the
//! delayed-ACK timer holds the peer at the shrunken window for that timer's
//! 10 ms each time the window fills.

use crate::harness::{self, Flow, SMSS};
use crate::net::tcp;

#[test]
fn a_read_that_reopens_the_window_sends_the_update_without_waiting_for_the_delayed_ack() {
    let _serial = harness::lock(3_000_000);
    let mut flow = Flow::connect(40301);
    flow.sent();

    // Full segments in order, within the window the receiver advertises:
    // segments 2, 4, 6 and so on are acknowledged at once. Stop on an odd segment, whose
    // ACK is delayed, once the advertised window is below three segments.
    let mut segments = 0;
    let shrunk = loop {
        flow.send(SMSS as usize);
        segments += 1;
        let acks = flow.sent();
        let window = acks.last().map(|ack| ack.window);
        if segments % 2 == 0 {
            let ack = acks.last().expect("every second segment is acknowledged at once");
            assert_eq!(ack.ack, flow.peer_next(), "segment {segments}'s ACK");
        } else {
            assert_eq!(acks, vec![], "segment {segments}'s ACK is delayed");
        }
        if let Some(window) = window {
            if u32::from(window) < 3 * SMSS {
                flow.send(SMSS as usize);
                segments += 1;
                assert_eq!(flow.sent(), vec![], "segment {segments}'s ACK is delayed");
                break window;
            }
        }
        assert!(segments < 200, "the window never shrank");
    };

    // The application reads what arrived. No time passes.
    let mut read = 0;
    while read < segments * SMSS as usize {
        let n = flow.read(65536);
        assert_ne!(n, 0, "the data is readable");
        read += n;
    }
    let update = flow.sent();
    assert_eq!(update.len(), 1, "one window update after the read: {update:?}");
    assert_eq!(update[0].ack, flow.peer_next(), "it acknowledges the last segment");
    assert!(update[0].window > shrunk, "it reopens the window: {} after {shrunk}", update[0].window);
}

/// RFC 1122 4.2.3.3: a window the byte limit closed stays closed until the
/// reader frees a full MSS. Reads shorter than that send no update.
#[test]
fn a_byte_full_window_reopens_only_after_a_segment_worth_of_reads() {
    let _serial = harness::lock(3_010_000);
    // connect() keeps half of SO_RCVBUF for data, below the unscaled 65,535.
    let rcv_cap = tcp::DEFAULT_RCVBUF / 2;
    let updates = [
        (Flow::connect(40302), SMSS as usize, 512),
        (Flow::loopback(40303), usize::from(tcp::LOOPBACK_MSS), 4096),
    ]
    .map(|(mut flow, mss, short_read)| {
        let mut remaining = rcv_cap;
        while remaining > 0 {
            let len = remaining.min(mss);
            flow.send(len);
            remaining -= len;
        }
        let closed = flow.sent().pop().unwrap();
        assert_eq!((closed.ack, closed.window), (flow.peer_next(), 0), "the bytes close it");
        assert_eq!(flow.read(short_read), short_read);
        let short_update = flow.sent().pop().map(|ack| ack.window);
        assert_eq!(flow.read(mss - short_read), mss - short_read);
        let full_update = flow.sent().pop().map(|ack| ack.window);
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        (short_update, full_update)
    });

    assert_eq!(updates, [(None, Some(SMSS as u16)), (None, Some(tcp::LOOPBACK_MSS))]);
}

/// The fragment-cap exemption: when the byte limit still has an MSS free and
/// only the per-connection fragment cap holds the window closed, one freed
/// slot reopens it by that slot's bytes.
#[test]
fn a_window_the_fragment_cap_closed_reopens_by_one_slot() {
    const SMALL_SEGMENT: usize = 64;
    const FRAGMENT_CAP: usize = 96;
    const SLOT: u16 = 4096;

    let _serial = harness::lock(3_020_000);
    let mut flow = Flow::loopback(40304);
    for _ in 0..FRAGMENT_CAP {
        flow.send(SMALL_SEGMENT);
    }
    let closed = flow.sent().pop().unwrap();
    assert_eq!(flow.read(SMALL_SEGMENT), SMALL_SEGMENT);
    let reopened = flow.sent().pop().map(|ack| ack.window);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();

    assert_eq!((closed.ack, closed.window), (flow.peer_next(), 0), "the fragment cap closes it");
    assert_eq!(reopened, Some(SLOT));
}

