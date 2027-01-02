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
    send_while(port, line, total, |_| true)
}

/// Send `total` bytes, written whenever `room` says so and the send buffer takes them.
fn send_while(port: u16, line: Line, total: usize, room: fn(&Flow) -> bool) -> Run {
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
        while unwritten > 0 && room(&flow) {
            match tcp::tcp_sendmsg(&flow.id, &vec![0x5a; unwritten.min(16_384)], false) {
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
    // One that waits for poll to tell of room never fills the last third.
    let room = |flow: &Flow| tcp::tcp_readiness(&flow.id).unwrap() as i16 & crate::ipc::poll::events::POLLOUT != 0;
    let polled = send_while(42_004, LINE, 6_000_000, room);
    assert!(polled.ms < 800, "{polled:?}");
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

/// A peer that answers what comes twice at once, with SACK naming it (RFC 2883), holds each
/// other acknowledgement for `hold_ms`, and is `rtt_ms` away.
struct Far {
    flow: Flow,
    rtt_ms: u64,
    hold_ms: u64,
    sack: bool,
    peer: Peer,
    flying: VecDeque<(u64, u32, usize)>,
    acks: Vec<(u64, u32, Vec<(u32, u32)>)>,
    /// Data segments that left since the last write.
    sendings: usize,
}

impl Far {
    /// A connection whose handshake takes `handshake_ms`.
    fn connect(port: u16, handshake_ms: u64, rtt_ms: u64, sack: bool) -> Self {
        let (flow, _) = Flow::connect_over(port, handshake_ms, sack);
        flow.sent();
        let peer = Peer { next: flow.data_start, held: Vec::new() };
        let (flying, acks, sendings) = (VecDeque::new(), Vec::new(), 0);
        Self { flow, rtt_ms, hold_ms: 0, sack, peer, flying, acks, sendings }
    }

    /// Write `len` bytes, and let the time pass until the peer has all and nothing is on its
    /// way. The sendings that `lost` names do not arrive. Returns how many went, and how long
    /// it took until the peer had all.
    fn deliver(&mut self, len: usize, lost: &[usize]) -> (usize, u64) {
        self.flow.write(len);
        let (start, end) = (harness::now_ms(), self.peer.next.wrapping_add(len as u32));
        self.sendings = 0;
        let mut took = None;
        while took.is_none() || !self.flying.is_empty() || !self.acks.is_empty() {
            let now = harness::now_ms();
            assert!(now - start < 200_000, "it does not arrive");
            // Of an acknowledgement and a timer in one millisecond, the timer comes first.
            tcp::run_timers();
            let batches = harness::take_batches(self.flow.id.local_port);
            let batched = batches.into_iter().flat_map(|(seq, len, mss)| {
                (0..len / usize::from(mss)).map(move |n| (seq.wrapping_add((n * usize::from(mss)) as u32), mss.into()))
            });
            let single = self.flow.sent().into_iter().filter(|sent| sent.len != 0).map(|sent| (sent.seq, sent.len));
            for (seq, len) in batched.chain(single).collect::<Vec<_>>() {
                if !lost.contains(&self.sendings) {
                    self.flying.push_back((now + self.rtt_ms / 2, seq, len));
                }
                self.sendings += 1;
            }
            while self.flying.front().is_some_and(|arrival| arrival.0 <= now) {
                let (_, seq, len) = self.flying.pop_front().unwrap();
                let to = seq.wrapping_add(len as u32);
                let had = !before(self.peer.next, to) || self.peer.held.iter().any(|h| !before(seq, h.0) && !before(h.1, to));
                let at_once = self.peer.take(seq, len) || had;
                let twice = had.then_some((seq, to));
                let blocks = twice.into_iter().chain(self.peer.held.iter().copied()).take(4);
                let blocks = blocks.filter(|_| self.sack).collect();
                let hold_ms = if at_once { 0 } else { self.hold_ms };
                self.acks.push((now + self.rtt_ms - self.rtt_ms / 2 + hold_ms, self.peer.next, blocks));
                if self.peer.next == end {
                    took.get_or_insert(now - start);
                }
            }
            let (due, later) = self.acks.drain(..).partition(|ack| ack.0 <= now);
            self.acks = later;
            for (_, ack, blocks) in Vec::from(due) {
                self.flow.ack_sacked(ack, &blocks);
            }
            harness::advance(1);
        }
        (self.sendings, took.unwrap())
    }

    /// `deliver` for one short segment. Returns how often it went again.
    fn exchange(&mut self, lost: &[usize]) -> usize {
        self.deliver(100, lost).0 - 1
    }

    fn close(self) {
        tcp::tcp_close_connection(&self.flow.id, true, false).unwrap();
        self.flow.sent();
    }
}

/// Defect: against a peer that holds its acknowledgements for longer than the timeout
/// allows, each short segment went twice for ever. The timeout doubles until a segment
/// goes once, whose time it learns (RFC 6298 section 5). A probe does not double it, so
/// there is no second one before that (RFC 8985 section 7.3).
#[test]
fn a_held_acknowledgement_costs_a_few_resends_and_then_none() {
    let _serial = harness::lock(17_000_000);
    let mut port = 42_600;
    for sack in [true, false] {
        for rtt_ms in [0, 1, 20, 80] {
            for hold_ms in [40, 200, 500] {
                let case = format!("round trip {rtt_ms}, held {hold_ms}, SACK {sack}");
                port += 1;
                let mut far = Far::connect(port, rtt_ms, rtt_ms, sack);
                (0..20).for_each(|_| assert_eq!(far.exchange(&[]), 0, "{case}"));
                let before = far.flow.info();
                far.hold_ms = hold_ms;
                let again: Vec<usize> = (0..20).map(|_| far.exchange(&[])).collect();
                let after = far.flow.info();
                let most = if hold_ms == 40 { 0 } else if sack && hold_ms == 500 && rtt_ms > 1 { 3 } else { 2 };
                assert!(again.iter().sum::<usize>() <= most, "{case}: {again:?}");
                assert!(again[3..].iter().all(|&again| again == 0), "{case}: {again:?}");
                // With SACK the peer says that they were in vain. Without it they are losses.
                if sack || hold_ms == 40 {
                    assert!(after.cwnd >= 10 * harness::SMSS, "{case}: {before:?} {after:?}");
                    assert_eq!(after.ssthresh, before.ssthresh, "{case}");
                }
                far.close();
            }
        }
    }
}

/// Ten segments after a handshake that was slower than the path, of which the last three or
/// all are lost. Defect: the answer to the one sent again came sooner than the handshake, so
/// the rest was taken for being on its way, and each segment waited for a doubled timeout.
#[test]
fn what_a_flight_lost_goes_again_in_slow_start_after_one_timeout() {
    let _serial = harness::lock(18_000_000);
    let mut port = 42_650;
    for sack in [true, false] {
        for batches in [true, false] {
            for (first, rounds) in [(7, 1), (0, 3)] {
                let case = format!("SACK {sack}, batches {batches}, lost from {first}");
                port += 1;
                harness::offer_batches(batches.then_some(64_000));
                let mut far = Far::connect(port, 60, 50, sack);
                let lost: Vec<usize> = (first..10).collect();
                let (sent, took) = far.deliver(10 * harness::SMSS as usize, &lost);
                // The first timeout is one second after the last acknowledgement. Then one
                // segment goes, and in each round trip twice as many as in the one before
                // (RFC 5681 section 3.1). The line takes a millisecond more for each.
                let since = if first == 0 { 0 } else { 50 };
                assert!(took <= since + 1_000 + 51 * rounds + 25, "{case}: {took} ms");
                assert!(sent <= 10 + lost.len() + 1, "{case}: {sent}");
                assert!(far.flow.info().ssthresh <= 10 * harness::SMSS, "{case}: {:?}", far.flow.info());
                far.close();
            }
        }
    }
    harness::offer_batches(None);
}

/// A path that gets faster, so that the answer to what was lost and went again comes sooner
/// than any before it. That is no proof that it was not lost: the window answers, and
/// nothing is timed.
#[test]
fn an_early_answer_does_not_undo_a_loss() {
    let _serial = harness::lock(18_500_000);
    for (port, sack) in [(42_671, true), (42_672, false)] {
        // The first segment is lost, and then one of a connection that has timed many.
        let mut far = Far::connect(port, 100, 20, sack);
        assert_eq!(far.exchange(&[0]), 1);
        let info = far.flow.info();
        assert_eq!((info.rto_ms, info.ssthresh), (2_000, 2 * harness::SMSS), "SACK {sack}");
        far.close();

        let mut far = Far::connect(port + 10, 100, 100, sack);
        (0..10).for_each(|_| assert_eq!(far.exchange(&[]), 0));
        let before = far.flow.info();
        far.rtt_ms = 20;
        // With SACK, the first goes again as a probe, and is lost as well.
        let lost = if sack { &[0, 1][..] } else { &[0] };
        assert_eq!(far.exchange(lost), lost.len());
        let info = far.flow.info();
        assert_eq!((info.rto_ms, info.ssthresh), (2 * before.rto_ms, 2 * harness::SMSS), "SACK {sack}");
        assert!(info.cwnd < before.cwnd);
        // The timeout falls once a segment that went once was timed.
        assert_eq!(far.exchange(&[]), 0);
        assert!(far.flow.info().rto_ms < info.rto_ms, "{:?}", far.flow.info());
        far.close();
    }
}

/// One segment of 1000 bytes that goes again by a timeout. The connection has timed round
/// trips of less than 2 ms, for which no probe goes. Returns its range.
fn timed_out(flow: &Flow) -> (u32, u32) {
    flow.write(1_000);
    let from = harness::data(&flow.sent())[0].0;
    harness::set_clock(flow.info().rtx_deadline_ms);
    tcp::run_timers();
    assert_eq!(harness::data(&flow.sent()), [(from, 1_000)]);
    (from, from.wrapping_add(1_000))
}

/// Only a report of just the range that went again undoes a timeout, once, and no later than
/// something sent after it is acknowledged. Defect: any range before the acknowledgement did,
/// so a peer could have each loss forgotten.
#[test]
fn a_timeout_is_undone_by_a_report_of_just_its_segment_and_once() {
    let _serial = harness::lock(18_800_000);
    let (flow, _) = Flow::connect_over(42_691, 1, true);
    flow.sent();
    let window = |flow: &Flow| (flow.info().cwnd, flow.info().ssthresh);
    let round = |flow: &Flow| {
        flow.write(1_000);
        harness::advance(1);
        flow.ack(flow.info().send_max);
        flow.sent();
    };
    (0..5).for_each(|_| round(&flow));

    // The acknowledgement comes first, and the report after it.
    let before = window(&flow);
    let (from, to) = timed_out(&flow);
    flow.ack(to);
    assert!(window(&flow).0 < before.0 && window(&flow).1 < before.1);
    let doubled = flow.info().rto_ms;
    flow.ack_sacked(to, &[(from, to)]);
    assert_eq!(window(&flow), before);
    assert_eq!(flow.info().rto_ms, doubled, "nothing was timed");
    let counted = (from, to);

    // After each further loss it names something else.
    let old = flow.data_start;
    for n in 0..4 {
        round(&flow);
        let before = window(&flow);
        let (from, to) = timed_out(&flow);
        let other = [(old, old + 100), (from, to - 1), (from - 1, to), counted][n];
        flow.ack_sacked(to, &[other]);
        flow.ack_sacked(to, &[counted]);
        let after = window(&flow);
        assert!(after.0 < before.0 && after.1 <= 2 * harness::SMSS, "{n}: {before:?} {after:?}");
    }

    // One that comes after something later was acknowledged comes too late.
    round(&flow);
    let (from, to) = timed_out(&flow);
    flow.ack(to);
    round(&flow);
    let before = window(&flow);
    flow.ack_sacked(flow.info().send_max, &[(from, to)]);
    assert_eq!(window(&flow), before);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    flow.sent();
}

/// The first of ten segments arrived and the others did not, nor did the answer. The report
/// brings back the threshold alone, and the others still go again, in slow start.
#[test]
fn a_timeout_in_vain_does_not_hide_what_else_was_lost() {
    let _serial = harness::lock(18_900_000);
    let (flow, _) = Flow::connect_over(42_692, 1, true);
    flow.sent();
    flow.write(10 * harness::SMSS as usize);
    let before = flow.info();
    assert_eq!(harness::data(&flow.sent()).len(), 10);
    harness::set_clock(before.rtx_deadline_ms);
    tcp::run_timers();
    assert_eq!(harness::data(&flow.sent()), [(flow.at(0), harness::SMSS as usize)]);
    flow.ack_sacked(flow.at(1), &[(flow.at(0), flow.at(1))]);
    let info = flow.info();
    assert_eq!((info.cwnd, info.ssthresh), (2 * harness::SMSS, before.cwnd), "{info:?}");
    assert_eq!(harness::data(&flow.sent()).len(), 2);
    flow.ack(flow.at(3));
    assert_eq!(harness::data(&flow.sent()).len(), 3, "one acknowledgement, so one more");
    flow.ack(flow.at(10));
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
    flow.sent();
}

/// A probe of a lone segment on a path of less than 1 ms, whose peer held an acknowledgement
/// once. Defect: the first sending's acknowledgement, which came just after the probe had
/// left, counted as a loss. It decides nothing (RFC 8985 section 7.4.2): the report does, or
/// the acknowledgement of something later.
#[test]
fn an_acknowledgement_of_just_the_probe_decides_nothing() {
    let _serial = harness::lock(18_950_000);
    let mut settled = Vec::new();
    for (port, says) in [(42_693, 0), (42_694, 1), (42_695, 2)] {
        let (flow, _) = Flow::connect_over(port, 0, true);
        flow.sent();
        flow.write(100);
        harness::advance(40);
        flow.ack(flow.info().send_max);
        flow.write(100);
        let from = harness::data(&flow.sent()).pop().unwrap().0;
        let to = from.wrapping_add(100);
        let before = flow.info();
        while harness::data(&flow.sent()).is_empty() {
            harness::advance(1);
            tcp::run_timers();
        }
        assert_eq!(flow.info().rto_ms, before.rto_ms, "a probe, and no timeout");
        flow.ack(to);
        let (cwnd, ssthresh) = (flow.info().cwnd, flow.info().ssthresh);
        assert!(cwnd >= before.cwnd && ssthresh == before.ssthresh, "{before:?} {:?}", flow.info());
        match says {
            0 => {}
            1 => flow.ack_sacked(to, &[(from, to)]),
            // A peer that does not say what came twice.
            _ => flow.ack(to),
        }
        flow.write(100);
        flow.ack(flow.info().send_max);
        settled.push(flow.info().ssthresh == ssthresh && flow.info().cwnd >= cwnd);
        tcp::tcp_close_connection(&flow.id, true, false).unwrap();
        flow.sent();
    }
    assert_eq!(settled, [false, true, true], "without a word it was a loss");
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
