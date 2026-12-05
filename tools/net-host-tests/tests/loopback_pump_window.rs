//! The boot test `loopback_pump_does_not_busy_spin` judges one window of
//! kloopbackd's pass count with `kernel/src/net/loopback_pump_window.rs`.
//! These cases replay windows that test can open.

#[path = "../../../kernel/src/net/loopback_pump_window.rs"]
mod loopback_pump_window;

use loopback_pump_window::{judge, Sample, Verdict, QUIET_PASS_LIMIT};

fn sample(passes: u64, raises: u64, in_flight: usize) -> Sample {
    Sample {
        passes,
        raises,
        in_flight,
    }
}

/// #3579's merge gate (DEV-279), cortex-a72 serial line 746. The test before
/// this one, `loopback_recv_wake_under_load`, closes its client and its
/// server with `tcp_close`, which queues each side's FIN and does not drain.
/// Delivering the two FINs queues each side's ACK. The window opened with
/// both FINs in flight, and the four packets raised the softirq four times.
/// Each queued packet wakes kloopbackd from `enqueue_local_packet`, and
/// again from each CPU's `schedule()` while it waits, so the window held
/// passes the pump made for traffic. The failing boot printed no counters:
/// 2 in flight and 4 raises are the packets these closes queue (from the
/// code), and 5 passes is the fewest that fail the limit.
#[test]
fn the_gate_window_held_the_previous_tests_close_traffic() {
    let opened = sample(1_000, 2_000, 2);
    let closed = sample(1_000 + QUIET_PASS_LIMIT + 1, 2_004, 0);
    assert_ne!(
        judge(opened, closed),
        Verdict::BusySpin,
        "the window held the FIN exchange of the previous test's two closes, yet it was judged a busy spin"
    );
}

/// A packet queued during a window that opened with no packet in flight is
/// traffic too: its wakes make passes.
#[test]
fn a_packet_queued_during_the_window_is_traffic() {
    let opened = sample(10, 20, 0);
    let closed = sample(10 + QUIET_PASS_LIMIT + 3, 21, 0);
    assert_ne!(
        judge(opened, closed),
        Verdict::BusySpin,
        "a packet was queued during the window, yet the window was judged a busy spin"
    );
}

/// A window with traffic does not pass the test, however few its passes:
/// they cannot tell polling from traffic, so the test has to take another.
/// Both kinds of traffic are checked: a packet in flight at the opening, and
/// a raise during the window.
#[test]
fn a_window_with_traffic_does_not_pass() {
    for (opened, closed) in [
        (sample(0, 0, 1), sample(0, 0, 0)),
        (sample(0, 0, 0), sample(1, 1, 0)),
    ] {
        assert_ne!(judge(opened, closed), Verdict::Quiet);
    }
}

/// Without traffic, the limit is unchanged: one pass over it is a busy spin.
#[test]
fn a_quiet_window_one_pass_over_the_limit_is_a_busy_spin() {
    let opened = sample(7, 40, 0);
    let closed = sample(7 + QUIET_PASS_LIMIT + 1, 40, 0);
    assert_eq!(judge(opened, closed), Verdict::BusySpin);
}

/// A pump that polls makes passes in a quiet window too, and a pass counter
/// that wraps inside the window still counts them.
#[test]
fn a_polling_pump_in_a_quiet_window_is_a_busy_spin() {
    let opened = sample(u64::MAX - 100, 9, 0);
    let closed = sample((u64::MAX - 100).wrapping_add(20_000), 9, 0);
    assert_eq!(judge(opened, closed), Verdict::BusySpin);
}

/// Up to the limit, a quiet window passes.
#[test]
fn a_quiet_window_within_the_limit_is_quiet() {
    for passes in 0..=QUIET_PASS_LIMIT {
        let opened = sample(3, 5, 0);
        let closed = sample(3 + passes, 5, 0);
        let verdict = judge(opened, closed);
        assert_eq!(
            verdict,
            Verdict::Quiet,
            "{passes} passes read {}",
            verdict.as_str()
        );
    }
}
