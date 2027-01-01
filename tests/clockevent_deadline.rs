#[path = "../kernel/src/time/deadlines.rs"]
pub mod deadlines;
mod time { pub use crate::deadlines; }
// Clock-event scheduling preserves regular ticks while inserting fine wakes.
#[path = "../kernel/src/arch_impl/x86_64/apic/clockevent.rs"]
mod clockevent;
use clockevent::ClockEvent;
const MS: u64 = 1_000_000;
#[test]
fn fine_wake_preserves_the_existing_tick_and_restores_periodic_mode() {
    let mut event = ClockEvent::new();
    assert_eq!(event.request(10 * MS, 3 * MS, 10 * MS + 250_000).unwrap(), 10 * MS + 250_000);
    assert_eq!(event.wake_deadline(), 10 * MS + 250_000);
    assert_eq!(event.interrupt(10 * MS + 250_000, 5 * MS), (false, true, Some(13 * MS)));
    assert_eq!(event.interrupt(13 * MS, 5 * MS), (true, false, None));
    assert_eq!(event.request(20 * MS, 4 * MS, 20 * MS + 100_000).unwrap(), 20 * MS + 100_000);
}
#[test]
fn overlapping_requests_expire_without_waiter_cleanup() {
    let mut event = ClockEvent::new();
    event.request(0, 5 * MS, 250_000).unwrap();
    event.request(100_000, 4 * MS, 350_000).unwrap();
    assert_eq!(event.interrupt(250_000, 5 * MS), (false, true, Some(350_000)));
    assert_eq!(event.interrupt(350_000, 5 * MS), (false, true, Some(5 * MS)));
    assert_eq!(event.interrupt(5 * MS, 5 * MS), (true, false, None));
}
#[test]
fn earlier_requests_win_and_late_interrupts_do_not_repeat_old_ticks() {
    let mut event = ClockEvent::new();
    event.request(0, 5 * MS, MS).unwrap();
    assert_eq!(event.request(10, 999, 500_000).unwrap(), 500_000);
    assert_eq!(event.interrupt(400_000, 5 * MS), (false, false, Some(500_000)));
    assert_eq!(event.interrupt(16 * MS, 5 * MS), (true, true, None));
}
#[test]
fn regular_ticks_continue_during_a_long_fine_deadline() {
    let mut event = ClockEvent::new();
    assert_eq!(event.request(0, 2 * MS, 20 * MS).unwrap(), 2 * MS);
    assert_eq!(event.interrupt(2 * MS, 5 * MS), (true, false, Some(7 * MS)));
    assert_eq!(event.interrupt(7 * MS, 5 * MS), (true, false, Some(12 * MS)));
    assert_eq!(event.interrupt(12 * MS, 5 * MS), (true, false, Some(17 * MS)));
    assert_eq!(event.interrupt(17 * MS, 5 * MS), (true, false, Some(20 * MS)));
    assert_eq!(event.interrupt(20 * MS, 5 * MS), (false, true, Some(22 * MS)));
    assert_eq!(event.interrupt(22 * MS, 5 * MS), (true, false, None));
}

/// A sleep on a busy CPU ends at its deadline, between two ticks that stay where they
/// were. A later deadline takes an earlier one's place with no interrupt for that one.
#[test]
fn a_busy_cpu_is_interrupted_at_its_earliest_deadline() {
    let mut event = ClockEvent::new();
    assert_eq!(event.sleep(10 * MS, 3 * MS, 14 * MS), None, "the tick comes first and asks again");
    assert!(!event.is_active());
    assert_eq!(event.sleep(10 * MS, 3 * MS, 11 * MS), Some(11 * MS));
    assert_eq!(event.sleep(10 * MS, 0, 11 * MS), None);
    assert_eq!(event.interrupt(11 * MS, 5 * MS), (false, true, Some(13 * MS)));
    assert_eq!(event.sleep(11 * MS, 0, 12 * MS), Some(12 * MS));
    assert_eq!(event.sleep(11 * MS, 0, 12 * MS + 500_000), None, "programmed for sooner already");
    assert_eq!(event.interrupt(12 * MS, 5 * MS), (false, false, Some(12 * MS + 500_000)));
    assert_eq!(event.interrupt(12 * MS + 500_000, 5 * MS), (false, true, Some(13 * MS)));
    assert_eq!(event.interrupt(13 * MS, 5 * MS), (true, false, None));
}

/// Idle CPUs with sleepers at many rates: no deadline is late, no two ticks are two
/// periods apart, and there are no more interrupts than one in each period.
#[test]
fn an_idle_cpu_meets_deadlines_without_more_interrupts() {
    const PERIOD: u64 = 5 * MS;
    for mean in [700_000, 3 * MS, 5 * MS, 11 * MS, 37 * MS, 400 * MS] {
        let mut event = ClockEvent::new();
        let mut seed = mean;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            seed >> 33
        };
        let (mut now, mut next_periodic, mut interrupts, mut slept) = (0, PERIOD, 0u64, 0u64);
        let mut deadline = mean;
        while now < 20_000 * MS {
            if let Some(at) = event.idle(now, next_periodic - now, deadline, PERIOD) { next_periodic = at; }
            assert!(next_periodic <= deadline.max(now + 50_000) || deadline > now + PERIOD,
                    "{} ns late", next_periodic - deadline);
            assert!(next_periodic - now < 2 * PERIOD, "ticks {} ns apart", next_periodic - now);
            now = next_periodic;
            interrupts += 1;
            let (tick, _, next) = event.interrupt(now, PERIOD);
            assert!(tick);
            next_periodic = next.unwrap_or(now + PERIOD);
            if now >= deadline {
                slept += 1;
                deadline = now + 1 + random() % (2 * mean);
            }
        }
        // With no deadline at all, the ticks soon have given back what they took.
        for _ in 0..3 {
            if let Some(at) = event.idle(now, next_periodic - now, u64::MAX, PERIOD) { next_periodic = at; }
            now = next_periodic;
            next_periodic = event.interrupt(now, PERIOD).2.unwrap_or(now + PERIOD);
        }
        assert!(event.is_regular());
        // Sleeps shorter than a period each need their own.
        let most = (now / PERIOD).max(slept);
        assert!(interrupts <= most + most / 8, "{interrupts} interrupts for {slept} sleeps in {} periods", now / PERIOD);
    }
}

#[test]
fn distant_deadline_does_not_create_unrequested_poll_interrupts() {
    let mut event = ClockEvent::new();
    event.request(0, 5 * MS, 250_000).unwrap();
    event.request(0, 5 * MS, 1_000 * MS).unwrap();
    assert_eq!(event.interrupt(250_000, 5 * MS),
               (false, true, Some(5 * MS)));
    let mut wakes = 1;
    for now in (5..=1000).step_by(5) {
        let (_, wake, _) = event.interrupt(now * MS, 5 * MS);
        wakes += usize::from(wake);
    }
    assert_eq!(wakes, 2);
}

#[test]
fn capacity_refuses_new_deadlines_without_losing_accepted_ones() {
    let mut deadlines = deadlines::Deadlines::new();
    for n in (1..=64).rev() { assert!(deadlines.insert(n)); }
    assert!(deadlines.insert(32));
    assert!(!deadlines.insert(65));
    for n in 1..=64 { assert_eq!(deadlines.next(), n); deadlines.expire(n); }
    assert_eq!(deadlines.next(), u64::MAX);
}
