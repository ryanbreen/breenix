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

/// A peer `rtt_ms` away with `total` bytes to send, which only the window
/// holds back: each round trip it fills the window that the last ACK offered.
/// The application reads `read` of each round's bytes. Returns how many round
/// trips it took, and the largest window.
fn send_from_afar(port: u16, rtt_ms: u64, total: usize, read: impl Fn(usize) -> usize) -> (u64, usize) {
    let (mut flow, shift) = Flow::connect_far(port, rtt_ms);
    let offer = |sent: &[harness::Sent]| {
        sent.last().map(|ack| ack.ack.wrapping_add(u32::from(ack.window) << shift))
    };
    let mut right = offer(&flow.sent()).expect("the handshake's ACK");
    let (mut left, mut rounds, mut largest) = (total, 0, 0);
    while left > 0 {
        let window = right.wrapping_sub(flow.peer_next()) as usize;
        largest = largest.max(window);
        let mut round = window.min(left);
        if round == 0 {
            break;
        }
        left -= round;
        let mut unread = read(round);
        while round > 0 {
            let len = round.min(SMSS as usize);
            flow.send(len);
            round -= len;
        }
        while unread > 0 {
            unread -= flow.read(unread);
        }
        harness::advance(10);
        tcp::run_timers();
        right = offer(&flow.sent()).unwrap_or(right);
        harness::advance(rtt_ms.saturating_sub(10));
        rounds += 1;
    }
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    (rounds, largest)
}

/// A window of 104 KiB carries 3.5 MB/s over a round trip of 30 ms, whatever
/// the line takes. Where the window is all that holds a distant peer back and
/// the reader keeps up, it grows to four times that.
#[test]
fn a_distant_peer_that_fills_the_window_each_round_trip_is_offered_more() {
    let _serial = harness::lock(3_030_000);
    let everything = |bytes| bytes;
    let (rounds, largest) = send_from_afar(40321, 30, 20 << 20, everything);
    assert_eq!(largest, 4 * tcp::DEFAULT_RCVBUF);
    assert!(rounds <= 55, "20 MiB took {rounds} round trips");
}

/// The buffer grows for neither a peer close by, whose window comes back
/// before the line has emptied, nor a reader that lets its data lie.
#[test]
fn the_window_stays_for_a_near_peer_and_for_a_slow_reader() {
    let _serial = harness::lock(3_040_000);
    let (_, near) = send_from_afar(40322, 0, 4 << 20, |bytes| bytes);
    let (_, unread) = send_from_afar(40323, 30, 4 << 20, |bytes| bytes / 8);
    assert_eq!((near, unread), (tcp::DEFAULT_RCVBUF, tcp::DEFAULT_RCVBUF));
}

/// Run the retransmission timer's next expiry. Returns the instant it fired.
fn expire(flow: &Flow) -> u64 {
    let deadline = flow.info().rtx_deadline_ms;
    assert_ne!(deadline, 0, "no timer runs");
    harness::set_clock(deadline);
    tcp::run_timers();
    deadline
}

/// A flow whose peer has shut its window on 100 bytes waiting to go.
fn shut_window(local_port: u16) -> Flow {
    let mut flow = Flow::connect(local_port);
    flow.write(SMSS as usize);
    flow.set_window(0);
    flow.ack(flow.at(1));
    flow.sent();
    flow.write(100);
    assert_eq!(flow.sent(), vec![], "data left into a shut window");
    flow
}

/// RFC 9293 3.8.6.1: a shut window is probed with an octet at intervals that
/// double, for as long as the peer answers, and all the data goes once the
/// window opens. The timeout of a lost segment does not grow meanwhile.
#[test]
fn a_shut_window_is_probed_while_the_peer_answers_and_then_filled() {
    let _serial = harness::lock(3_100_000);
    let mut flow = shut_window(40311);
    let rto = flow.info().rto_ms;
    for probe in 1..=tcp::MAX_RETRIES + 3 {
        let fired = expire(&flow);
        let sent = flow.sent();
        assert_eq!(sent.len(), 1, "probe {probe}: {sent:?}");
        assert_eq!((sent[0].seq, sent[0].len), (flow.at(1), 1), "probe {probe}");
        let interval = (rto << probe).min(120_000);
        assert_eq!(flow.info().rtx_deadline_ms, fired + interval, "the wait after probe {probe}");
        flow.ack(flow.at(1));
    }
    assert_eq!(flow.info().rto_ms, rto, "probes backed off the retransmission timeout");
    flow.set_window(65535);
    // The byte the shut window dropped goes again, and the short rest, which
    // is new data, waits for its ACK (RFC 9293 3.7.4).
    for (acked, seq, len) in [(0, 0, 1), (1, 1, 99)] {
        flow.ack(flow.at(1) + acked);
        let sent = flow.sent();
        assert_eq!(sent.len(), 1, "after the window opened: {sent:?}");
        assert_eq!((sent[0].seq, sent[0].len), (flow.at(1) + seq, len));
    }
    flow.ack(flow.at(1) + 100);
    assert_eq!(flow.info().rtx_deadline_ms, 0, "a timer runs with nothing outstanding");
}

/// RFC 9293 3.8.3: a peer that answers no probe is given up with ETIMEDOUT.
#[test]
fn a_shut_window_whose_peer_is_gone_ends_with_etimedout() {
    let _serial = harness::lock(3_200_000);
    let flow = shut_window(40312);
    for probe in 1..=tcp::MAX_RETRIES {
        expire(&flow);
        assert_eq!(flow.sent().len(), 1, "probe {probe}");
    }
    expire(&flow);
    assert_eq!(flow.sent(), vec![]);
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(tcp::TcpState::Closed));
    assert_eq!(tcp::tcp_take_error(&flow.id), Some(crate::syscall::errno::ETIMEDOUT));
}

/// Defect: a sender with more window than a card's send queue holds offered it a frame
/// after each that left, to be thrown away, about as many as it sent. Data and a FIN wait
/// for room, go in order when there is some, and not at all once the far end is gone.
#[test]
fn data_waits_for_room_in_the_device() {
    let _serial = harness::lock(3_950_000);
    for batches in [None, Some(60_000)] {
        harness::offer_batches(batches);
        for gone in [false, true] {
            let flow = Flow::connect(40314 + u16::from(gone) + 2 * u16::from(batches.is_some()));
            harness::fill_device(true);
            flow.write(3 * SMSS as usize);
            tcp::tcp_shutdown(&flow.id, false, true);
            for _ in 0..100 {
                tcp::drain_deferred_tx();
            }
            assert_eq!(flow.sent(), vec![]);
            if gone {
                flow.reset();
            }
            harness::fill_device(false);
            tcp::drain_deferred_tx();
            let sent: usize = harness::take_batches(flow.id.local_port).iter().map(|batch| batch.1).sum();
            let rest = flow.sent();
            assert_eq!(sent + rest.iter().map(|s| s.len).sum::<usize>(), if gone { 0 } else { 3 * SMSS as usize });
            assert_eq!(rest.last().is_some_and(|s| s.flags & harness::FIN != 0), !gone);
        }
    }
}

/// Output that IP refused goes when the timer finds room for it, as new data:
/// the timeout stays, since nothing was lost.
#[test]
fn the_timer_sends_what_ip_output_refused() {
    let _serial = harness::lock(3_900_000);
    let flow = Flow::connect(40313);
    let rto = flow.info().rto_ms;
    harness::refuse_output(true);
    flow.write(100);
    for refusal in 1..=3 {
        let fired = expire(&flow);
        assert_eq!(flow.info().rtx_deadline_ms, fired + (rto << refusal), "the wait after refusal {refusal}");
    }
    harness::refuse_output(false);
    let fired = expire(&flow);
    let sent = flow.sent();
    assert_eq!(sent.len(), 1, "after the refusals: {sent:?}");
    assert_eq!((sent[0].seq, sent[0].len), (flow.data_start, 100));
    assert_eq!((flow.info().rto_ms, flow.info().rtx_deadline_ms), (rto, fired + rto));
    flow.ack(flow.data_start + 100);
}
