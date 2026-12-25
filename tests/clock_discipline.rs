#[path = "../kernel/src/time/discipline.rs"]
mod discipline;
#[path = "../libs/libbreenix/src/clock_slew.rs"]
mod slew;
use discipline::*;

const SECOND: u64 = 1_000_000_000;
const PPM: i64 = 65536;
/// 2026-12-25 23:59:00 UTC, a minute before a midnight.
const EVE: i128 = 1_798_243_140;

/// One call: the words to set by number, and the record and state that come back.
fn call(clock: &mut Discipline, mode: i64, words: &[(usize, i64)], now: u64) -> Result<([i64; 26], i64), u64> {
    let mut tx = [0; 26];
    tx[0] = mode;
    for &(word, value) in words {
        tx[word] = value;
    }
    let state = clock.adjust(&mut tx, true, now)?;
    Ok((tx, state))
}

fn read(clock: &mut Discipline, now: u64) -> ([i64; 26], i64) {
    call(clock, 0, &[], now).unwrap()
}

#[test]
fn absolute_deadlines_follow_the_adjusted_clock() {
    for (tick, freq, delta, seconds) in [
        (11_000, 0, 0, 10),
        (10_000, 32_768_000, 0, 3600),
        (9_000, -32_768_000, 0, 10),
        (11_000, 0, 5_000_000, 2),   // During a slew.
        (11_000, 0, -1_000_000, 10), // Past its end.
    ] {
        let mut clock = Discipline::new();
        call(&mut clock, 0x4002, &[(2, freq), (11, tick)], 0).unwrap();
        let sample = WallSample {
            monotonic: 3 * SECOND,
            base_ns: 1_700_000_000_000_000_000,
            start: 2 * SECOND,
            delta,
            rate: clock.rate(),
        };
        let deadline = sample.realtime() + i128::from(seconds * SECOND);
        assert_eq!(sample.wake_ns(i128::from(i64::MAX) * i128::from(SECOND)), u64::MAX);
        assert_eq!(sample.wake_ns(sample.realtime()), sample.monotonic);
        let wake = sample.wake_ns(deadline);
        let at = WallSample { monotonic: wake, ..sample }.realtime();
        let before = WallSample { monotonic: wake - 1, ..sample }.realtime();
        assert!(before < deadline && deadline <= at,
            "tick {tick}, freq {freq}, delta {delta}: {} ns late", at - deadline);
    }
}

/// The monotonic clock starts some time before the RTC is read. That time is not
/// part of what the RTC showed.
#[test]
fn the_wall_clock_starts_at_the_rtc_read() {
    let (read, now) = (2 * SECOND, 2 * SECOND + 1_000);
    let mut clock = Discipline::new();
    clock.start_at(EVE as u64, read, now);
    let wall = |at: u64| clock.base_ns + i128::from(at) + i128::from(clock.correction(at));
    assert_eq!(wall(read), EVE * i128::from(SECOND) + i128::from(SECOND) / 2);
    assert_eq!(wall(now + SECOND) - wall(now), i128::from(SECOND));
}

#[test]
fn rate_changes_preserve_elapsed_correction_and_pending_slew() {
    let mut clock = Discipline::new();
    call(&mut clock, 0x8001, &[(1, -2000)], 0).unwrap();
    let (tx, _) = call(&mut clock, 2, &[(2, i64::MAX)], SECOND).unwrap();
    assert_eq!((tx[1], tx[2], tx[11]), (-1500, 32_768_000, 10_000));
    assert_eq!(clock.base_ns, -500_000);
    assert_eq!(clock.correction(2 * SECOND), 0);
    let (tx, _) = call(&mut clock, 0x4002, &[(2, i64::MIN), (11, 11_000)], 2 * SECOND).unwrap();
    assert_eq!(tx[2], -32_768_000);
    assert_eq!(clock.correction(3 * SECOND), 99_000_000);
    let mut tx = [-1; 26];
    tx[0] = 0xa001;
    clock.adjust(&mut tx, false, 3 * SECOND).unwrap();
    assert_eq!((tx[1], tx[2], tx[11]), (-500, -32_768_000, 11_000));
    assert_eq!(clock.start, 2 * SECOND);
    // adjtime(3) gives what was left of the slew that a new one replaces.
    let (tx, _) = call(&mut clock, 0x8001, &[(1, 9)], 3 * SECOND).unwrap();
    assert_eq!((tx[1], clock.delta), (-500, 9_000));
    // An offset for the loop is no part of either.
    call(&mut clock, 0x11, &[(1, 700), (5, 1)], 3 * SECOND).unwrap();
    assert_eq!(call(&mut clock, 0xa001, &[], 3 * SECOND).unwrap().0[1], 0);
    assert_eq!(read(&mut clock, 3 * SECOND).0[1], 700);
    assert_eq!(call(&mut clock, 0x8001, &[(1, 5)], 3 * SECOND).unwrap().0[1], 0);
}

#[test]
fn tick_limits_and_refused_calls_change_nothing() {
    let mut clock = Discipline::new();
    for mode in [1, 2, 0x10, 0x100, 0x4000, 0x4002, 0x8001] {
        let mut tx = [0; 26];
        tx[0] = mode;
        tx[11] = 11_000;
        assert_eq!(clock.adjust(&mut tx, false, 10), Err(1));
    }
    // adjtimex(2): 900000/HZ to 1100000/HZ, with the USER_HZ of 100.
    for tick in [8_999, 11_001, 1_000] {
        assert!(matches!(call(&mut clock, 0x4002, &[(2, 123), (11, tick)], 10), Err(22)));
    }
    // An unknown mode, both resolutions, a status bit that is none, and a time
    // whose microseconds are not normalized.
    for (mode, words) in [(0x40, vec![]), (0x3000, vec![]), (0x12, vec![(5, 0x1_0000), (2, 5)]),
        (0x102, vec![(2, 5), (10, -1)]), (0x102, vec![(2, 5), (10, 1_000_000)]),
        (0x100, vec![(9, -1)])] {
        assert!(matches!(call(&mut clock, mode, &words, 10), Err(22)), "{mode:#x} {words:?}");
    }
    let (tx, state) = read(&mut clock, 10);
    assert_eq!((tx[1], tx[2], tx[5], tx[11], state), (0, 0, 0x40, 10_000, 5));
    call(&mut clock, 0x4000, &[(11, 9_000)], 10).unwrap();
    assert_eq!(clock.correction(SECOND + 10), -100_000_000);
}

#[test]
fn a_read_fills_the_record_and_errors_grow_until_the_clock_is_not_synchronized() {
    let mut clock = Discipline::new();
    clock.set(EVE * i128::from(SECOND) + 250_123_456, SECOND);
    // Never synchronized: TIME_ERROR, STA_UNSYNC, and an error of 16 s.
    let (tx, state) = read(&mut clock, SECOND);
    assert_eq!((state, tx[5], tx[3], tx[4]), (5, 0x40, 16_000_000, 16_000_000));
    assert_eq!((tx[7], tx[8]), (1, 32_768_000));
    assert_eq!((i128::from(tx[9]), tx[10]), (EVE, 250_123));
    // What a client of a time server sets.
    let (tx, state) = call(&mut clock, 0x1c, &[(3, 5_000), (4, 700), (5, 0xff00)], SECOND).unwrap();
    assert_eq!((state, tx[3], tx[4], tx[5]), (0, 5_000, 700, 0)); // Read-only bits stay clear.
    // 500 ppm: 500 us more each second, up to 16 s.
    let (tx, state) = read(&mut clock, 11 * SECOND);
    assert_eq!((state, tx[3], tx[4]), (0, 10_000, 700));
    let (tx, state) = read(&mut clock, 40_000 * SECOND);
    assert_eq!((state, tx[3], tx[5]), (5, 16_000_000, 0x40));
    // Nanoseconds, and the time constant, which 4 is added to in microseconds.
    let (tx, _) = call(&mut clock, 0x20, &[(6, 2)], 41_000 * SECOND).unwrap();
    assert_eq!(tx[6], 6);
    let (tx, _) = call(&mut clock, 0x2020, &[(6, 3)], 41_000 * SECOND).unwrap();
    assert_eq!((tx[6], tx[5] & 0x2000, tx[10]), (3, 0x2000, 250_123_456));
    let (tx, _) = call(&mut clock, 0x1080, &[(6, 37)], 41_000 * SECOND).unwrap();
    assert_eq!((tx[20], tx[6], tx[5] & 0x2000), (37, 3, 0));
    // A pulse-per-second discipline without a signal is an error too.
    call(&mut clock, 0x14, &[(3, 0), (5, 2)], 41_000 * SECOND).unwrap();
    assert_eq!(read(&mut clock, 41_000 * SECOND).1, 5);
    // A step says nothing of the new time's error.
    call(&mut clock, 0x14, &[(3, 0)], 41_000 * SECOND).unwrap();
    assert_eq!(read(&mut clock, 41_000 * SECOND).1, 0);
    clock.set(0, 41_000 * SECOND);
    assert_eq!(read(&mut clock, 41_000 * SECOND).1, 5);
}

#[test]
fn setoffset_steps_by_a_normalized_time() {
    let mut clock = Discipline::new();
    clock.set(EVE * i128::from(SECOND), 0);
    let (tx, _) = call(&mut clock, 0x100, &[(9, -1), (10, 999_999)], 0).unwrap();
    assert_eq!((i128::from(tx[9]), tx[10]), (EVE - 1, 999_999));
    let (tx, _) = call(&mut clock, 0x2100, &[(9, 1), (10, 1_000)], 0).unwrap();
    assert_eq!((i128::from(tx[9]), tx[10]), (EVE + 1, 0));
}

#[test]
fn the_loop_takes_offsets_only_with_sta_pll_and_learns_the_frequency() {
    let mut clock = Discipline::new();
    // Without STA_PLL an offset does nothing.
    let (tx, _) = call(&mut clock, 1, &[(1, 1000)], 0).unwrap();
    assert_eq!(tx[1], 0);
    // With it, half a second is the most, and the first one starts the loop.
    let (tx, _) = call(&mut clock, 0x15, &[(1, 2_000_000), (3, 100), (5, 1)], 0).unwrap();
    assert_eq!((tx[1], tx[2]), (500_000, 0));
    assert_eq!(clock.correction(2 * SECOND), 1_000_000);
    // RFC 5905, A.5.5.6, with a poll of 64 s: 1 ms * 64 s / (4 * 16 * 64 s)^2 is
    // 3.8e-9, or 250 of these units, here 16 times that.
    let (tx, _) = call(&mut clock, 1, &[(1, 1000)], 64 * SECOND).unwrap();
    assert_eq!((tx[1], tx[2]), (1000, 4000));
    // Undersampling counts one poll interval, and STA_FREQHOLD holds the frequency.
    let (tx, _) = call(&mut clock, 1, &[(1, -1000)], 1000 * SECOND).unwrap();
    assert_eq!(tx[2], 0);
    let (tx, _) = call(&mut clock, 0x11, &[(1, 1000), (5, 0x81)], 1100 * SECOND).unwrap();
    assert_eq!(tx[2], 0);
    // The frequency-locked loop: 1 ms over 1500 s and 12 is 55 ppb.
    let (tx, _) = call(&mut clock, 0x11, &[(1, 0), (5, 9)], 1200 * SECOND).unwrap();
    assert_eq!((tx[2], tx[5] & 0x4000), (0, 0x4000));
    let (tx, _) = call(&mut clock, 1, &[(1, 1000)], 2000 * SECOND).unwrap();
    assert_eq!(tx[2], 65_536 / 18);
}

#[test]
fn repeated_offsets_correct_a_skewed_clock() {
    // The clock gains 20 ppm. A client measures it each 64 s against the truth.
    let mut clock = Discipline::new();
    call(&mut clock, 0x14, &[(3, 0), (5, 1)], 0).unwrap();
    let mut last = 0;
    for round in 1..=2_000u64 {
        let now = round * 64 * SECOND;
        let mut tx = [0; 26];
        clock.adjust(&mut tx, true, now).unwrap();
        let shown = i128::from(tx[9]) * i128::from(SECOND) + i128::from(tx[10]) * 1000;
        let skew = i128::from(now) * 20 / 1_000_000;
        last = (i128::from(now) - shown - skew) as i64 / 1000;
        call(&mut clock, 1, &[(1, last)], now).unwrap();
    }
    let (tx, _) = read(&mut clock, 128_000 * SECOND);
    assert!((tx[2] + 20 * PPM).abs() < PPM / 10, "learned {} of -20 ppm", tx[2] as f64 / PPM as f64);
    assert!(last.abs() < 20, "still {last} us off");
}

/// The wall clock's second and TAI offset at `now`.
fn shown(clock: &mut Discipline, now: u64) -> (i128, i64, i64) {
    let (tx, state) = read(clock, now);
    (i128::from(tx[9]) - EVE, tx[20], state)
}

#[test]
fn a_leap_second_repeats_or_skips_the_last_second_of_the_day() {
    let mut clock = Discipline::new();
    clock.set(EVE * i128::from(SECOND), 0);
    assert_eq!(clock.leap(0), (false, None));
    call(&mut clock, 0x14, &[(3, 0), (5, 0x10)], 0).unwrap();
    assert_eq!(shown(&mut clock, 0), (0, 0, 1));
    assert_eq!(clock.leap(0), (false, Some(60 * SECOND)));
    assert_eq!(clock.leap(59 * SECOND), (false, Some(SECOND)));
    assert_eq!(clock.leap(60 * SECOND), (true, Some(SECOND)));
    assert_eq!(shown(&mut clock, 60 * SECOND), (59, 1, 3)); // TIME_OOP
    assert_eq!(clock.leap(60 * SECOND + SECOND / 2), (false, Some(SECOND / 2)));
    // The next one comes a day later, while the flag stays set.
    assert_eq!(clock.leap(61 * SECOND), (false, Some(86_400 * SECOND)));
    assert_eq!(shown(&mut clock, 61 * SECOND), (60, 1, 4)); // TIME_WAIT
    assert_eq!(clock.leap(86_461 * SECOND), (true, Some(SECOND)));
    // Only clearing both flags ends TIME_WAIT.
    clock.leap(86_462 * SECOND);
    call(&mut clock, 0x14, &[(3, 0), (5, 0x20)], 86_462 * SECOND).unwrap();
    assert_eq!(read(&mut clock, 86_462 * SECOND).1, 4);
    call(&mut clock, 0x10, &[], 86_462 * SECOND).unwrap();
    assert_eq!(read(&mut clock, 86_462 * SECOND).1, 0);
    assert!(!clock.leaps());

    // Deleting one: 23:59:58 is followed by midnight.
    clock.set(EVE * i128::from(SECOND), 0);
    call(&mut clock, 0x94, &[(3, 0), (5, 0x20), (6, 37)], 0).unwrap();
    assert_eq!(shown(&mut clock, 0), (0, 37, 2));
    assert_eq!(clock.leap(0), (false, Some(59 * SECOND)));
    assert_eq!(clock.leap(59 * SECOND), (true, Some(86_399 * SECOND)));
    assert_eq!(shown(&mut clock, 59 * SECOND), (60, 36, 4));
    // A clock that is set to another day has its leap second at that day's end.
    clock.set((EVE + 86_400) * i128::from(SECOND), 0);
    assert_eq!(clock.leap(0), (false, Some(59 * SECOND)));
    call(&mut clock, 0x10, &[], 0).unwrap();
    assert_eq!(clock.leap(59 * SECOND), (false, None));
    let asks = |mode, status| { let mut tx = [0; 26]; (tx[0], tx[5]) = (mode, status); asks_leap(&tx) };
    assert!(asks(0x10, 0x10) && asks(0x110, 0x20) && !asks(0x100, 0x10) && !asks(0x10, 1));
}
