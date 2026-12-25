// Host-side behavioral tests for the CMOS sampling and cache decisions.
#[path = "../kernel/src/time/cmos.rs"]
mod cmos;
#[path = "../kernel/src/time/rtc_tick.rs"]
mod rtc_tick;
mod rtc {
    use std::cell::Cell;
    thread_local!(pub static CLOCK: Cell<Option<u64>> = const { Cell::new(None) });
    pub fn glance() -> Option<u64> { CLOCK.get() }
}

#[test]
fn the_update_interrupt_follows_the_clock() {
    let word = std::sync::atomic::AtomicU64::new(0);
    rtc_tick::set(&word, Some(9));
    rtc::CLOCK.set(Some(9));
    assert!(!rtc_tick::ready(&word));
    rtc::CLOCK.set(Some(10));
    assert!(rtc_tick::ready(&word));
    assert_eq!(rtc_tick::take(&word), Some(0x190));
    assert_eq!(rtc_tick::take(&word), None);
}

/// MC146818A: with SET the calendar stands still, with the divider in reset the
/// second starts over, and the first update comes half a second after it runs.
#[test]
fn setting_the_calendar_starts_its_second_and_keeps_the_formats() {
    for (status, time, bytes) in [
        (0x02, [59, 8, 23, 31, 12, 26], [0x59, 0x08, 0x23, 0x31, 0x12, 0x26]),
        (0x06, [59, 8, 23, 31, 12, 26], [59, 8, 23, 31, 12, 26]),
        (0x00, [1, 2, 12, 3, 4, 27], [0x01, 0x02, 0x92, 0x03, 0x04, 0x27]),
        (0x20, [1, 2, 0, 3, 4, 27], [0x01, 0x02, 0x12, 0x03, 0x04, 0x27]),
        (0x83, [1, 2, 13, 3, 4, 27], [0x01, 0x02, 0x13, 0x03, 0x04, 0x27]),
    ] {
        let mut writes = Vec::new();
        cmos::set(time, |register, value| match (register, value) {
            (_, Some(value)) => { writes.push((register, value)); value }
            (0x0a, None) => 0x80 | 0x26, // An update in progress, and a rate of 6.
            (0x0b, None) => status,
            _ => panic!("read of {register:#x}"),
        });
        let mut expected = vec![(0x0b, status | 0x80), (0x0a, 0x76)];
        expected.extend([0x00, 0x02, 0x04, 0x07, 0x08, 0x09].into_iter().zip(bytes));
        expected.extend([(0x0a, 0x26), (0x0b, status & !0x81)]);
        assert_eq!(writes, expected, "status {status:#x}");
    }
}
