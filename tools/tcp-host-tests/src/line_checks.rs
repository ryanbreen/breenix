//! Sending over a simulated line to a distant peer: a delay each way, a rate
//! at its narrowest point with a queue before it that drops what does not fit,
//! random loss, and segments that arrive late. The peer reads at once,
//! acknowledges every segment behind a hole and otherwise what arrived within
//! one millisecond together, as receive offload does.

use crate::harness::{self, Flow};
use crate::net::tcp;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy)]
struct Line {
    rtt_ms: u64,
    /// Bytes the narrowest point passes in a millisecond, and the queue
    /// before it.
    rate: usize,
    queue: usize,
    /// One segment in this many is lost, or comes `late_ms` late. 0 is none.
    loses: u64,
    delays: u64,
    late_ms: u64,
    seed: u64,
    /// SO_SNDBUF, for a socket that sets it.
    sndbuf: Option<usize>,
}

/// 100 Mbit/s over 30 ms, with a queue of 20 ms: a cloud machine's line.
const LINE: Line = Line {
    rtt_ms: 30,
    rate: 12_500,
    queue: 250_000,
    loses: 0,
    delays: 0,
    late_ms: 0,
    seed: 1,
    sndbuf: None,
};

#[derive(Debug)]
struct Run {
    ms: u64,
    sent: usize,
    resent: usize,
    dropped: usize,
    timeouts: u64,
}

/// What the peer has: everything before `next`, and `held` behind holes, the
/// range that grew last first, as RFC 2018 section 4 orders its blocks.
struct Peer {
    next: u32,
    held: Vec<(u32, u32)>,
}

fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

impl Peer {
    /// Take a segment. True when it is out of order, which draws an ACK now.
    fn take(&mut self, seq: u32, len: usize) -> bool {
        let end = seq.wrapping_add(len as u32);
        if !before(self.next, end) {
            return true;
        }
        if before(self.next, seq) {
            let mut grown = (seq, end);
            self.held.retain(|&(left, right)| {
                let apart = before(grown.1, left) || before(right, grown.0);
                if !apart {
                    grown.0 = if before(left, grown.0) { left } else { grown.0 };
                    grown.1 = if before(grown.1, right) { right } else { grown.1 };
                }
                apart
            });
            self.held.insert(0, grown);
            return true;
        }
        self.next = end;
        let filled = !self.held.is_empty();
        while let Some(at) = self.held.iter().position(|&(left, _)| !before(self.next, left)) {
            let (_, right) = self.held.remove(at);
            if before(self.next, right) {
                self.next = right;
            }
        }
        filled
    }
}

/// Set SO_SNDBUF, as the kernel doubles it, and TCP_NODELAY.
fn set_options(flow: &Flow, sndbuf: usize, nodelay: bool) {
    tcp::tcp_set_options(&flow.id, || tcp::ConnOptions {
        rcvbuf: 2 * tcp::DEFAULT_RCVBUF,
        sndbuf,
        keepalive: None,
        nodelay,
        cork: false,
        push: false,
        reuse: false,
        device: None,
        fields: 64.into(),
        oobinline: false,
        signals_urgent: false,
    });
}

/// Send `total` bytes, written as fast as the send buffer takes them.
fn send_over(port: u16, line: Line, total: usize) -> Run {
    let (flow, _) = Flow::connect_over(port, line.rtt_ms, true);
    flow.sent();
    if let Some(sndbuf) = line.sndbuf {
        set_options(&flow, 2 * sndbuf, false);
    }
    let start = harness::now_ms();
    let end = flow.data_start.wrapping_add(total as u32);
    let mut peer = Peer { next: flow.data_start, held: Vec::new() };
    let mut run = Run { ms: 0, sent: 0, resent: 0, dropped: 0, timeouts: 0 };
    let mut highest = flow.data_start;
    let (mut unwritten, mut credit) = (total, 0);
    let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
    let mut queued = 0;
    let mut flying: Vec<(u64, u32, usize)> = Vec::new();
    let mut acks: VecDeque<(u64, u32, Vec<(u32, u32)>)> = VecDeque::new();
    let mut random = line.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut one_in = |n: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        n != 0 && random % n == 0
    };
    while peer.next != end {
        let now = harness::now_ms();
        assert!(now - start < 600_000, "it never ends: {run:?}");
        while acks.front().is_some_and(|ack| ack.0 <= now) {
            let (_, ack, blocks) = acks.pop_front().unwrap();
            flow.ack_sacked(ack, &blocks);
        }
        // A timeout doubles this connection's RTO. The counter of all timeouts
        // also has those of connections that other checks left.
        let rto = flow.info().rto_ms;
        tcp::run_timers();
        run.timeouts += u64::from(flow.info().rto_ms > rto);
        while unwritten > 0 {
            match tcp::tcp_sendmsg(&flow.id, &vec![0x5a; unwritten.min(32_768)], false) {
                Ok(took) => unwritten -= took,
                Err(_) => break,
            }
        }
        for sent in flow.sent().into_iter().filter(|sent| sent.len != 0) {
            run.sent += 1;
            run.resent += usize::from(before(sent.seq, highest));
            if before(highest, sent.seq.wrapping_add(sent.len as u32)) {
                highest = sent.seq.wrapping_add(sent.len as u32);
            }
            if queued + sent.len > line.queue || one_in(line.loses) {
                run.dropped += 1;
            } else {
                queued += sent.len;
                queue.push_back((sent.seq, sent.len));
            }
        }
        credit = if queue.is_empty() { 0 } else { credit + line.rate };
        while queue.front().is_some_and(|&(_, len)| len <= credit) {
            let (seq, len) = queue.pop_front().unwrap();
            credit -= len;
            queued -= len;
            let late = if one_in(line.delays) { line.late_ms } else { 0 };
            flying.push((now + line.rtt_ms / 2 + late, seq, len));
        }
        let mut owes = false;
        let back = now + line.rtt_ms - line.rtt_ms / 2;
        let blocks = |peer: &Peer| peer.held.iter().copied().take(4).collect();
        let (landed, rest): (Vec<_>, Vec<_>) = flying.drain(..).partition(|f| f.0 <= now);
        flying = rest;
        for (_, seq, len) in landed {
            owes = !peer.take(seq, len);
            if !owes {
                acks.push_back((back, peer.next, blocks(&peer)));
            }
        }
        if owes {
            acks.push_back((back, peer.next, blocks(&peer)));
        }
        harness::advance(1);
    }
    run.ms = harness::now_ms() - start;
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    run
}

/// 106,496 bytes per 30 ms are 3.5 MB/s, whatever the line takes. A socket that
/// never set SO_SNDBUF gets a buffer that fills the line, and one that did
/// keeps what it asked for (tcp(7)).
#[test]
fn the_send_buffer_grows_to_what_a_distant_line_carries() {
    let _serial = harness::lock(9_000_000);
    let grown = send_over(42_001, LINE, 6_000_000);
    assert!(grown.ms < 800, "{grown:?}");
    let farther = send_over(42_002, Line { rtt_ms: 100, ..LINE }, 6_000_000);
    assert!(farther.ms < 2_000, "{farther:?}");
    let set = send_over(42_003, Line { sndbuf: Some(100_000), ..LINE }, 6_000_000);
    assert!(set.ms > 1_700, "a buffer of 100,000 bytes grew: {set:?}");
}

/// Slow start overshoots a slow line and loses a hundred segments of one
/// flight. SACK blocks name them, so they go again in a few round trips and
/// not one in each, no faster than the line empties.
#[test]
fn a_burst_of_loss_is_repaired_without_a_timeout() {
    let _serial = harness::lock(10_000_000);
    let line = Line { rate: 1_250, queue: 64_000, ..LINE };
    let run = send_over(42_011, line, 1_000_000);
    assert!(run.dropped > 50 && run.timeouts == 0, "{run:?}");
    assert!(run.ms < 1_000, "the line alone takes 800 ms: {run:?}");
}

/// Ten segments lose the first and `second`, with nothing left to send. The
/// repair of `second` leaves within a round trip of the first one's, and not
/// at the retransmission timer.
fn two_losses(port: u16, second: u32) {
    let (flow, _) = Flow::connect_over(port, 30, true);
    let one = harness::SMSS as usize;
    flow.write(10 * one);
    assert_eq!(harness::data(&flow.sent()).len(), 10);
    harness::advance(30);
    for n in (2..=10).filter(|&n| n != second + 1) {
        let below = (flow.at(1), flow.at(n.min(second)));
        let above = (flow.at(second + 1), flow.at(n));
        let blocks = if n > second { vec![above, below] } else { vec![below] };
        flow.ack_sacked(flow.at(0), &blocks);
    }
    let mut again = harness::data(&flow.sent());
    harness::advance(30);
    flow.ack_sacked(flow.at(second), &[(flow.at(second + 1), flow.at(10))]);
    for _ in 0..30 {
        harness::advance(1);
        tcp::run_timers();
    }
    again.extend(harness::data(&flow.sent()));
    assert_eq!(again, [(flow.at(0), one), (flow.at(second), one)], "second lost: {second}");
    flow.ack(flow.at(10));
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
}

/// SACK blocks that come once all data has left still show what is lost.
#[test]
fn a_second_loss_after_all_was_sent_goes_again_at_once() {
    let _serial = harness::lock(13_000_000);
    two_losses(42_401, 5);
    // Too little follows this one to call it lost, so time does.
    two_losses(42_402, 8);
}

/// Write segments of the lengths `lens` at once over 30 ms, and lose those that
/// `lost` names, once each. With `refuse`, IP output then takes segments in one
/// millisecond of ten only. Returns how long the peer waits for all of it, or
/// more than 500 ms where it would wait longer.
fn deliver_without(port: u16, lens: &[usize], lost: &[usize], refuse: bool) -> u64 {
    let (flow, _) = Flow::connect_over(port, 30, true);
    flow.sent();
    set_options(&flow, tcp::DEFAULT_SNDBUF, true);
    lens.iter().for_each(|&len| flow.write(len));
    let mut left = flow.sent();
    assert_eq!(left.iter().map(|sent| sent.len).collect::<Vec<_>>(), lens);
    for &at in lost {
        left[at].len = 0;
    }
    let end = flow.data_start.wrapping_add(lens.iter().sum::<usize>() as u32);
    let mut peer = Peer { next: flow.data_start, held: Vec::new() };
    let start = harness::now_ms();
    let mut flying: VecDeque<_> = left.into_iter().map(|sent| (start + 15, sent)).collect();
    let mut acks = VecDeque::new();
    while peer.next != end && harness::now_ms() - start <= 500 {
        harness::advance(1);
        let now = harness::now_ms();
        harness::refuse_output(refuse && now % 10 != 0);
        while flying.front().is_some_and(|&(at, _)| at <= now) {
            let (_, sent) = flying.pop_front().unwrap();
            if sent.len != 0 {
                peer.take(sent.seq, sent.len);
                let blocks: Vec<_> = peer.held.iter().copied().take(4).collect();
                acks.push_back((now + 15, peer.next, blocks));
            }
        }
        while acks.front().is_some_and(|ack| ack.0 <= now) {
            let (_, ack, blocks) = acks.pop_front().unwrap();
            flow.ack_sacked(ack, &blocks);
        }
        tcp::run_timers();
        flying.extend(flow.sent().into_iter().map(|sent| (now + 15, sent)));
    }
    harness::refuse_output(false);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    flow.sent();
    harness::now_ms() - start
}

/// Whichever segments of a flight are lost, and however short some are, their
/// repairs do not wait for the retransmission timer, 200 ms or more, as long
/// as one of them arrived. Nor do they when IP output refuses them at first.
#[test]
fn no_losses_of_a_flight_wait_for_the_retransmission_timer() {
    let _serial = harness::lock(14_000_000);
    const ONE: usize = harness::SMSS as usize;
    let mut slow = Vec::new();
    for lens in [
        &[100, ONE, ONE, ONE, ONE, 100][..],
        &[ONE; 8],
        &[ONE, 100, ONE, 100, ONE, 100, ONE, 100],
        &[100, 100, 100, ONE, ONE, ONE, 100, 100],
    ] {
        for set in 1u32..(1 << lens.len()) - 1 {
            let lost: Vec<usize> = (0..lens.len()).filter(|at| set >> at & 1 != 0).collect();
            for refuse in [false, true] {
                let ms = deliver_without(42_403, lens, &lost, refuse);
                if ms > 500 {
                    slow.push((lens, lost.clone(), refuse, ms));
                }
            }
        }
    }
    assert!(slow.is_empty(), "{} waited, the first {:?}", slow.len(), slow[0]);
}

/// Of a short answer, the last segments have nothing behind them that would
/// say they are lost: a probe, and the time the answer to it took, do.
#[test]
fn a_short_answer_never_waits_for_the_retransmission_timer() {
    let _serial = harness::lock(11_000_000);
    let mut lost = 0;
    for seed in 1..=100 {
        let run = send_over(42_100 + seed as u16, Line { loses: 20, seed, ..LINE }, 10_000);
        lost += usize::from(run.dropped != 0);
        assert!(run.dropped > 1 || run.timeouts == 0 && run.ms < 400, "seed {seed}: {run:?}");
    }
    assert!(lost > 20, "{lost} of 100 lost a segment");
}

/// Defect: the timeout came before the probe where a flight of one segment allows for a
/// delayed acknowledgement, and set the congestion window back to one segment.
#[test]
fn a_probe_goes_no_later_than_the_timeout_and_in_its_place() {
    let _serial = harness::lock(16_000_000);
    let (flow, _) = Flow::connect_over(42_501, 30, true);
    flow.write(100);
    harness::advance(30);
    flow.ack(flow.data_start.wrapping_add(100));
    flow.sent();
    flow.write(100);
    let first = flow.sent();
    let before = flow.info();
    harness::set_clock(before.rtx_deadline_ms);
    tcp::run_timers();
    assert_eq!(flow.sent()[0].seq, first[0].seq);
    let after = flow.info();
    assert_eq!((after.rto_ms, after.cwnd), (before.rto_ms, before.cwnd));
    assert_eq!(after.rtx_deadline_ms, before.rtx_deadline_ms + before.rto_ms);
    // Nobody answers that either, so the neighbor on the way is asked.
    let doubts = harness::DOUBTS.load(Ordering::SeqCst);
    harness::set_clock(after.rtx_deadline_ms);
    tcp::run_timers();
    assert_eq!(flow.info().rto_ms, 2 * before.rto_ms);
    assert!(harness::DOUBTS.load(Ordering::SeqCst) > doubts);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    flow.sent();
}

/// Write one short segment to a peer `rtt_ms` away that holds its acknowledgement for
/// `hold_ms`, and answers one that comes again at once, with SACK as a repetition (RFC 2883).
/// The first `lost` sendings do not arrive. Returns how often it went again, and when first.
fn exchange(flow: &Flow, (rtt_ms, sack): (u64, bool), hold_ms: u64, lost: usize) -> (usize, u64) {
    let begin = flow.info().send_max;
    let end = begin.wrapping_add(100);
    flow.write(100);
    let start = harness::now_ms();
    let mut sendings = Vec::new();
    let mut arrivals: VecDeque<u64> = VecDeque::new();
    let mut acks: Vec<(u64, bool)> = Vec::new();
    let (mut has, mut answered) = (false, false);
    while !answered {
        let now = harness::now_ms();
        assert!(now - start < 5_000, "nothing arrives");
        // Of an acknowledgement and a timer in one millisecond, the timer comes first.
        tcp::run_timers();
        for sent in flow.sent().into_iter().filter(|sent| sent.len != 0) {
            assert_eq!(sent.seq, begin);
            sendings.push(now - start);
            if sendings.len() > lost {
                arrivals.push_back(now + rtt_ms / 2);
            }
        }
        while arrivals.front().is_some_and(|&at| at <= now) {
            arrivals.pop_front();
            let back = now + rtt_ms - rtt_ms / 2;
            acks.push(if has { (back, true) } else { (back + hold_ms, false) });
            has = true;
        }
        if let Some(&(_, repeated)) = acks.iter().find(|ack| ack.0 <= now) {
            let blocks = [(begin, end)];
            flow.ack_sacked(end, if sack && repeated { &blocks } else { &[] });
            answered = true;
        }
        harness::advance(1);
    }
    // What the peer still says has nothing new.
    harness::advance(hold_ms + 2 * rtt_ms);
    tcp::run_timers();
    assert!(flow.sent().iter().all(|sent| sent.len == 0));
    (sendings.len() - 1, sendings.get(1).copied().unwrap_or(0))
}

/// Defect: against a peer that holds its acknowledgements for longer than the timeout
/// allows, each short segment went twice for ever, and each time the window shrank.
#[test]
fn a_held_acknowledgement_is_no_loss_for_long() {
    let _serial = harness::lock(17_000_000);
    let mut port = 42_600;
    for sack in [true, false] {
        for rtt_ms in [1, 20, 80] {
            for hold_ms in [40, 200, 500] {
                let line = (rtt_ms, sack);
                let case = format!("round trip {rtt_ms}, held {hold_ms}, SACK {sack}");
                port += 1;
                let (flow, _) = Flow::connect_over(port, rtt_ms, sack);
                flow.sent();
                (0..20).for_each(|_| assert_eq!(exchange(&flow, line, 0, 0).0, 0, "{case}"));
                let before = flow.info();
                let again: Vec<usize> = (0..20).map(|_| exchange(&flow, line, hold_ms, 0).0).collect();
                let after = flow.info();
                assert!(again[6..].iter().all(|&again| again == 0), "{case}: {again:?}");
                if hold_ms == 40 {
                    assert_eq!(again, [0; 20], "{case}");
                }
                // Without SACK, the answer to a repetition looks like the one to a repair.
                if sack || hold_ms != 500 {
                    // After a pause it begins again from the initial window, of ten segments.
                    assert!(after.cwnd >= 10 * harness::SMSS, "{case}: {before:?} {after:?}");
                    assert_eq!(after.ssthresh, before.ssthresh, "{case}");
                }
                tcp::tcp_close_connection(&flow.id, true, false).unwrap();
                flow.sent();
            }
        }
    }
}

/// The acknowledgement comes just after a timeout, sooner than any round trip: it is of the
/// first sending, so the window comes back and the timeout learns how long it took. A segment
/// that is lost goes again as soon as before, and then the window answers.
#[test]
fn a_timeout_in_vain_is_undone_and_a_real_loss_is_not() {
    let _serial = harness::lock(18_000_000);
    for (port, sack) in [(42_651, true), (42_652, false)] {
        let line = (20, sack);
        let (flow, _) = Flow::connect_over(port, 20, sack);
        flow.sent();
        (0..20).for_each(|_| _ = exchange(&flow, line, 0, 0));
        let before = flow.info();
        assert_eq!(exchange(&flow, line, 205, 0), (1, before.rto_ms));
        let after = flow.info();
        assert!((after.cwnd, after.ssthresh) >= (before.cwnd, before.ssthresh), "{before:?} {after:?}");
        assert!((226..2 * before.rto_ms).contains(&after.rto_ms), "{before:?} {after:?}");
        assert_eq!(exchange(&flow, line, 205, 0).0, 0, "SACK {sack}");

        let before = flow.info();
        let (again, at) = exchange(&flow, line, 0, 1);
        assert!(again == 1 && at <= before.rto_ms, "{at} {before:?}");
        assert!(flow.info().cwnd < before.cwnd, "SACK {sack}: {before:?} {:?}", flow.info());
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        flow.sent();
    }
    // The handshake alone says how near this peer is: it holds the first acknowledgement.
    let (flow, _) = Flow::connect_over(42_653, 0, false);
    flow.sent();
    exchange(&flow, (0, false), 40, 0);
    let before = flow.info();
    assert_eq!(exchange(&flow, (0, false), 0, 1).0, 1);
    assert!(flow.info().cwnd < before.cwnd, "{before:?} {:?}", flow.info());
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    flow.sent();
}

/// All connections together may grow by two megabytes, and what one gave back
/// another gets.
#[test]
fn grown_send_buffers_share_a_limit() {
    let _serial = harness::lock(12_000_000);
    let flows: Vec<Flow> =
        (0..5).map(|n| Flow::connect_over(42_300 + n, 30, true).0).collect();
    let mut written = [0; 5];
    let mut fill = |n: usize| {
        // Round trips in which the peer takes all but the last segment.
        let flow = &flows[n];
        for _ in 0..100 {
            while let Ok(took) = tcp::tcp_sendmsg(&flow.id, &[0x5a; 32_768], false) {
                written[n] += took as u32;
            }
            harness::advance(30);
            let info = flow.info();
            flow.ack(info.send_max.wrapping_sub(harness::SMSS));
        }
        while let Ok(took) = tcp::tcp_sendmsg(&flow.id, &[0x5a; 32_768], false) {
            written[n] += took as u32;
        }
        let taken = flow.info().send_unack.wrapping_sub(flow.data_start);
        (written[n] - taken) as usize
    };
    let first = tcp::DEFAULT_SNDBUF;
    let held: Vec<usize> = (0..5).map(&mut fill).collect();
    assert_eq!(held[..2], [8 * first, 8 * first]);
    assert_eq!(held[4], 2 * first, "the limit is near: {held:?}");
    assert!(held.iter().sum::<usize>() <= 5 * first + (2 << 20), "{held:?}");
    let info = flows[0].info();
    flows[0].ack(info.send_max);
    flows[0].ack(flows[0].info().send_max);
    assert_eq!(fill(4), 8 * first, "once the first is done, the last may grow");
    for flow in &flows {
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        flow.sent();
    }
}
