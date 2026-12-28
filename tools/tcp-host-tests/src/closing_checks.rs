//! The end of a connection, where the last segments have nothing behind them
//! that would say what became of them.

use crate::harness::{self, stat, Flow, Sent, FIN};
use crate::net::tcp::{self, TcpState};

fn close(flow: &Flow) {
    tcp::tcp_close_connection(&flow.id, false, false).unwrap();
}

fn fins(sent: &[Sent]) -> usize {
    sent.iter().filter(|sent| sent.flags & FIN != 0).count()
}

/// Let `ms` pass a millisecond at a time, and return what the timers send.
fn pass(flow: &Flow, ms: u64) -> Vec<Sent> {
    for _ in 0..ms {
        harness::advance(1);
        tcp::run_timers();
    }
    flow.sent()
}

/// Both ends close at once. A peer whose FIN crossed ours can send it again to
/// carry its acknowledgement of ours (the user network of QEMU does), and the
/// connection is over: no timer runs out.
#[test]
fn a_fin_that_comes_again_acknowledges_ours() {
    let _serial = harness::lock(20_000_000);
    let flow = Flow::connect(44_001);
    let (seq, ours) = (flow.peer_next(), flow.data_start);
    close(&flow);
    assert_eq!(fins(&flow.sent()), 1);
    flow.fin(seq, ours);
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(TcpState::Closing));
    flow.sent();
    flow.fin(seq, ours.wrapping_add(1));
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(TcpState::TimeWait));
    let answer = flow.sent();
    assert_eq!((answer.len(), answer[0].ack), (1, seq.wrapping_add(1)), "{answer:?}");
    assert_eq!(pass(&flow, 2_000), []);
}

/// A segment that ends where the next one begins brings nothing new, but its
/// acknowledgement counts. One that is older says nothing, as Linux has it.
#[test]
fn the_last_segment_again_acknowledges_new_data() {
    let _serial = harness::lock(21_000_000);
    for (port, old, takes) in [(44_002, 100, true), (44_003, 200, false)] {
        let mut flow = Flow::connect(port);
        let start = flow.peer_next();
        flow.send(100);
        flow.send(100);
        flow.write(50);
        flow.sent();
        flow.send_acking(start.wrapping_add(200 - old), flow.at(0).wrapping_add(50), &[0xa5; 100]);
        let info = flow.info();
        assert_eq!(info.send_unack == info.send_max, takes, "{old} bytes back");
        assert_eq!(info.rtx_deadline_ms == 0, takes);
        let answer = flow.sent();
        assert_eq!((answer.len(), answer[0].ack), (1, flow.peer_next()), "{answer:?}");
        assert_eq!(flow.read(1_000), 200, "no byte twice");
        flow.ack(flow.at(0).wrapping_add(50));
        close(&flow);
    }
}

/// A FIN with nothing behind it that is lost goes again after two round trips
/// and what a peer may delay its answer, not after the retransmission timer.
#[test]
fn a_lost_fin_is_probed_for() {
    let _serial = harness::lock(22_000_000);
    let (flow, _) = Flow::connect_over(44_004, 30, true);
    flow.write(100);
    harness::advance(30);
    flow.ack(flow.at(0).wrapping_add(100));
    flow.sent();
    let timeouts = stat("retransmit_timeouts");
    close(&flow);
    assert_eq!(fins(&flow.sent()), 1);
    let again = pass(&flow, 300);
    assert_eq!(fins(&again), 1, "{again:?}");
    flow.ack(flow.at(0).wrapping_add(101));
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(TcpState::FinWait2));
    assert_eq!(pass(&flow, 2_000), []);
    assert_eq!(stat("retransmit_timeouts"), timeouts);
}

/// A peer that went away is a timeout each time, and the counters say what it
/// was: a SYN+ACK that a scanner leaves unanswered, or a close.
#[test]
fn the_counters_tell_an_unanswered_handshake_from_the_rest() {
    let _serial = harness::lock(23_000_000);
    let counts = || ["retransmit_timeouts", "syn_retransmits", "window_probes", "timeout_aborts"].map(stat);
    // What other checks left unanswered runs out first.
    harness::advance(4_000_000);
    (0..40).for_each(|_| { harness::advance(200_000); tcp::run_timers(); });
    let before = counts();
    let flow = Flow::start(44_005, harness::PEER_IP).unwrap();
    (0..200).for_each(|_| { harness::advance(1_000); tcp::run_timers(); });
    let now = counts();
    let grown: Vec<u64> = now.iter().zip(before).map(|(now, before)| now - before).collect();
    assert_eq!(grown, [6, 6, 0, 1], "six tries, and the end");
    tcp::tcp_close_connection(&flow, true, false).unwrap();
    harness::take_sent(44_005);
}
