//! A CMOS calendar snapshot guarded against the RTC's asynchronous update.

const SECONDS: u8 = 0x00;
const MINUTES: u8 = 0x02;
const HOURS: u8 = 0x04;
const DAY: u8 = 0x07;
const MONTH: u8 = 0x08;
const YEAR: u8 = 0x09;
const STATUS_A: u8 = 0x0a;
const STATUS_B: u8 = 0x0b;
const UIP: u8 = 0x80;

/// One whole calendar as [seconds, minutes, hours, day, month, year, status B], or
/// no calendar when an update could have touched it. The caller serializes the
/// index/data pair and masks interrupts.
///
/// UIP clear means that no update starts for at least 244 us (MC146818A, register
/// A), which is `quiet`. So the whole calendar belongs to one second if the reads,
/// timed from before the look at UIP, end inside that window, and nothing is read
/// twice. A chip whose reads take longer than that has its seconds read again: each
/// update moves them, so if they stand as before, no update came between the two,
/// and none could touch what was read there. Both times the seconds are read inside a
/// window of their own (`settled_second`), because during an update they could read
/// as anything. The caller refuses a calendar that took so long that the seconds could
/// have come round again.
///
/// Status B holds the format bits, which an update leaves alone, so its read comes
/// after the window.
pub(crate) fn snapshot(
    now: &mut impl FnMut() -> u64,
    quiet: u64,
    mut read: impl FnMut(u8) -> u8,
) -> Option<[u8; 7]> {
    let (began, second) = settled_second(now, quiet, &mut read)?;
    let [minute, hour, day, month, year] = [MINUTES, HOURS, DAY, MONTH, YEAR].map(&mut read);
    if now().wrapping_sub(began) >= quiet && settled_second(now, quiet, &mut read)?.1 != second {
        return None;
    }
    Some([second, minute, hour, day, month, year, read(STATUS_B)])
}

/// The seconds, and the counter just before the look at UIP that vouches for them.
/// None when an update was in progress, or could have started before they were read.
fn settled_second(
    now: &mut impl FnMut() -> u64,
    quiet: u64,
    read: &mut impl FnMut(u8) -> u8,
) -> Option<(u64, u8)> {
    let began = now();
    if read(STATUS_A) & UIP != 0 {
        return None;
    }
    let second = read(SECONDS);
    (now().wrapping_sub(began) < quiet).then_some((began, second))
}

/// Live seconds and minutes after a status A read with UIP clear. UIP clear means no
/// update cycle starts for at least 244 us (MC146818A, register A). An update that
/// completes between the two reads leaves seconds and minutes each true when read; if
/// it wrapped the seconds, the minute differs from the cached one and `advance_cached`
/// refuses the pair. The pair is true only if both reads end inside those 244 us;
/// `attempt` measures that and otherwise takes a full snapshot.
pub(crate) fn live_time(mut read: impl FnMut(u8) -> u8) -> Option<(u8, u8)> {
    if read(STATUS_A) & UIP != 0 {
        return None;
    }
    let second = read(SECONDS);
    Some((second, read(MINUTES)))
}

/// Reuse the calendar when the live minute matches and the observation gap
/// is short. Seconds come from CMOS rather than the processor counter.
/// A changed minute or skipped/backwards second requests a full snapshot.
/// RTC writes must invalidate the driver's cache.
pub(crate) fn advance_cached(
    mut raw: [u8; 7],
    second: u8,
    minute: u8,
    age: u64,
    budget: u64,
) -> Option<[u8; 7]> {
    if minute != raw[1] || budget == 0 || age >= budget {
        return None;
    }
    let decode = |value: u8| {
        if raw[6] & 0x04 != 0 {
            value
        } else {
            (value >> 4) * 10 + (value & 0x0f)
        }
    };
    let previous = decode(raw[0]);
    let current = decode(second);
    if current >= 60 || current < previous || current - previous > 1 {
        return None;
    }
    raw[0] = second;
    Some(raw)
}

/// Preserve the PM bit before BCD conversion; 12 AM maps to 0, 12 PM to 12.
pub(crate) fn decode_hour(raw: u8, status_b: u8) -> u8 {
    let pm = raw & 0x80 != 0;
    let hour = raw & 0x7f;
    let hour = if status_b & 0x04 != 0 {
        hour
    } else {
        (hour >> 4) * 10 + (hour & 0x0f)
    };
    if status_b & 0x02 != 0 {
        hour
    } else {
        hour % 12 + if pm { 12 } else { 0 }
    }
}

/// A UTC calendar runs with update inhibition and daylight-saving disabled.
/// Preserve the selected data/hour formats and the interrupt enables.
pub(crate) fn utc_status(status: u8) -> u8 {
    status & !0x81
}

/// Set the calendar: [second, minute, hour, day, month, year in its century].
/// `port` writes a register, or reads it where there is no value.
///
/// Register B's SET bit holds the updates off meanwhile. The divider chain,
/// bits 6 to 4 of register A, is held in reset over the write and then set going
/// again at 32.768 kHz, so the clock starts a second of its own here: its first
/// update comes half a second later, and the next ones follow each second
/// (MC146818A, "Divider Stages" and register A). So a caller sets a second when
/// half of it is over. The data format, the hour mode, the periodic rate, and
/// the interrupt enables stay as they are.
pub(crate) fn set(calendar: [u8; 6], mut port: impl FnMut(u8, Option<u8>) -> u8) {
    const DIVIDER: u8 = 0x70;
    const RESET: u8 = 0x70;
    const RUN: u8 = 0x20;
    let status = port(STATUS_B, None);
    port(STATUS_B, Some(status | 0x80));
    let rate = port(STATUS_A, None) & !(UIP | DIVIDER);
    port(STATUS_A, Some(rate | RESET));
    let encode = |n: u8| if status & 0x04 != 0 { n } else { (n / 10) << 4 | (n % 10) };
    let [second, minute, hour, day, month, year] = calendar;
    let hour = if status & 0x02 != 0 {
        encode(hour)
    } else {
        encode(if hour % 12 == 0 { 12 } else { hour % 12 }) | if hour >= 12 { 0x80 } else { 0 }
    };
    let bytes = [encode(second), encode(minute), hour, encode(day), encode(month), encode(year)];
    for (register, byte) in [SECONDS, MINUTES, HOURS, DAY, MONTH, YEAR].into_iter().zip(bytes) {
        port(register, Some(byte));
    }
    port(STATUS_A, Some(rate | RUN));
    port(STATUS_B, Some(utc_status(status)));
}

/// The calendar the driver read last, and the counter just before that reading's
/// first CMOS access. `attempt` accepts a reading only when a status A read after
/// `sampled` found UIP clear.
#[derive(Clone, Copy)]
pub(crate) struct Cached {
    pub(crate) raw: [u8; 7],
    pub(crate) sampled: u64,
}

/// The driver's bounds, in counts of the processor counter.
pub(crate) struct Timing {
    /// 244 us: after a status A read with UIP clear, no update cycle starts for at
    /// least this long (MC146818A, register A), so the RTC still shows the calendar
    /// read then. A value of 0 refuses each reading.
    pub(crate) quiet: u64,
    /// A reading whose accesses span this long is refused, and a cached calendar
    /// older than this is read again whole.
    pub(crate) budget: u64,
}

/// One reading, with the CMOS index/data pair serialized and interrupts masked by the
/// caller. A VM pause or NMI lasting a full minute can hide a seconds wrap; the
/// half-second budget keeps that and multiple updates out of any accepted reading,
/// and the time is still read from the RTC.
///
/// Within `timing.quiet` of the last reading's start the RTC cannot have begun an
/// update, so that reading is returned again without touching the CMOS. On the R240 a
/// CMOS register read took about 25 us, so a caller polling RTC_RD_TIME back to back
/// kept the CMOS busy for most of its window (the model test measures that share);
/// the GT710's late raster samples and #3705's raster faults came during that polling.
pub(crate) fn attempt(
    cache: &mut Option<Cached>,
    timing: &Timing,
    now: &mut impl FnMut() -> u64,
    mut read: impl FnMut(u8) -> u8,
) -> Option<[u8; 7]> {
    let before = now();
    let raw = match *cache {
        Some(cached) if before.wrapping_sub(cached.sampled) < timing.quiet => return Some(cached.raw),
        Some(cached) if before.wrapping_sub(cached.sampled) < timing.budget => {
            live_time(&mut read).and_then(|(second, minute)| {
                let read_at = now();
                // A stall that ends the pair outside the quiet window may have put it
                // inside the update, when the calendar bytes are undefined.
                if read_at.wrapping_sub(before) >= timing.quiet {
                    return snapshot(now, timing.quiet, &mut read);
                }
                let age = read_at.wrapping_sub(cached.sampled);
                advance_cached(cached.raw, second, minute, age, timing.budget)
                    .or_else(|| snapshot(now, timing.quiet, &mut read))
            })
        }
        _ => snapshot(now, timing.quiet, &mut read),
    };
    let elapsed = now().wrapping_sub(before);
    if timing.budget != 0 && elapsed < timing.budget {
        if let Some(raw) = raw {
            *cache = Some(Cached { raw, sampled: before });
        }
        raw
    } else {
        *cache = None;
        None
    }
}

/// The attempts of one `read`. An update keeps UIP set for up to 2228 us (244 us and
/// then 1984 us; MC146818A, table 5). With the pauses of 100 us or more between them,
/// the attempts span more than four times that.
const ATTEMPTS: u32 = 100;

/// Attempt a reading until there is one. The caller holds neither the port pair nor
/// masked interrupts during `pause`, which lasts at least 100 us.
///
/// The limit counts attempts and not time, so a machine that is descheduled inside an
/// attempt loses that attempt and no other.
pub(crate) fn read(
    mut attempt: impl FnMut() -> Option<[u8; 7]>,
    mut pause: impl FnMut(),
) -> Option<[u8; 7]> {
    (0..ATTEMPTS).find_map(|n| {
        if n != 0 {
            pause();
        }
        attempt()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: [u8; 7] = [0x59, 0x59, 0x23, 0x31, 0x12, 0x26, 0x02];
    const NEW: [u8; 7] = [0x00, 0x00, 0x00, 0x01, 0x01, 0x27, 0x02];

    fn register(time: [u8; 7], reg: u8) -> u8 {
        match reg {
            0x00 => time[0],
            0x02 => time[1],
            0x04 => time[2],
            0x07 => time[3],
            0x08 => time[4],
            0x09 => time[5],
            STATUS_B => time[6],
            STATUS_A => 0,
            _ => panic!("unexpected CMOS register"),
        }
    }

    #[test]
    fn utc_calendar_runs_without_hardware_daylight_saving() {
        // Firmware can leave both SET and the legacy daylight adjustment set.
        // Keep binary/24-hour mode and the three interrupt enables intact.
        let status = utc_status(0xf7);
        assert_eq!(status & 0x80, 0);
        assert_eq!(status & 0x01, 0);
        assert_eq!(status & 0x06, 0x06);
        assert_eq!(status & 0x70, 0x70);
        assert_eq!(utc_status(0), 0); // BCD and 12-hour configuration stays selected.
    }

    #[test]
    fn cached_calendar_tracks_live_seconds_but_never_crosses_a_minute() {
        let mut raw = OLD;
        raw[0] = 0x09;
        let next = advance_cached(raw, 0x10, raw[1], 1, 10).unwrap();
        assert_eq!(next[0], 0x10);
        assert_eq!(next[1..], raw[1..]);
        assert_eq!(advance_cached(OLD, NEW[0], NEW[1], 1, 10), None);
        assert_eq!(advance_cached(raw, 0x08, raw[1], 1, 10), None);
        assert_eq!(advance_cached(raw, 0x11, raw[1], 1, 10), None);
        assert_eq!(advance_cached(raw, raw[0], raw[1], 10, 10), None);
        assert_eq!(advance_cached(raw, raw[0], raw[1], 1, 0), None);
        raw[6] |= 0x04;
        raw[0] = 9;
        assert_eq!(advance_cached(raw, 10, raw[1], 1, 10).unwrap()[0], 10);
        raw[0] = 59;
        assert_eq!(advance_cached(raw, 0, raw[1], 1, 10), None);
    }

    #[test]
    fn changed_minute_rejects_a_cache_even_when_tsc_and_seconds_match() {
        let raw = [0x10, 0x20, 0x12, 0x10, 0x10, 0x26, 0x02];
        assert_eq!(advance_cached(raw, 0x10, 0x21, 0, 10), None);
        assert_eq!(advance_cached(raw, 0x11, 0x22, 1, 10), None);
    }

    #[test]
    fn live_time_rejects_uip_and_never_advances_a_cache_to_a_torn_time() {
        let mut accesses = 0;
        assert_eq!(live_time(|reg| { accesses += 1; register(OLD, reg) }), Some((OLD[0], OLD[1])));
        assert_eq!(accesses, 3);
        assert_eq!(
            live_time(|reg| if reg == STATUS_A { UIP } else { OLD[0] }),
            None
        );
        // An update completing at each of the reads' boundaries, the minute rolling
        // over (OLD to NEW) or not (10 to 11 seconds): the cache advances only to a
        // time the RTC showed, or refuses and a full snapshot follows.
        let mut tick = OLD;
        tick[0] = 0x10;
        let mut tock = tick;
        tock[0] = 0x11;
        for (before, after) in [(OLD, NEW), (tick, tock)] {
            for boundary in 0..=3 {
                let mut accesses = 0;
                let advanced = live_time(|reg| {
                    let time = if accesses < boundary { before } else { after };
                    accesses += 1;
                    register(time, reg)
                })
                .and_then(|(second, minute)| advance_cached(before, second, minute, 1, 10));
                assert!(
                    advanced.is_none() || advanced == Some(before) || advanced == Some(after),
                    "boundary {boundary}: {advanced:?}"
                );
            }
        }
    }

    #[test]
    fn decodes_midnight_noon_and_pm_in_bcd_and_binary_modes() {
        for binary in [false, true] {
            let status = if binary { 0x04 } else { 0 };
            let twelve = if binary { 12 } else { 0x12 };
            assert_eq!(decode_hour(twelve, status), 0);
            assert_eq!(decode_hour(twelve | 0x80, status), 12);
            assert_eq!(decode_hour(0x81, status), 13);
            assert_eq!(
                decode_hour(if binary { 23 } else { 0x23 }, status | 0x02),
                23
            );
        }
    }

    #[test]
    fn reads_one_stable_calendar() {
        let mut accesses = 0;
        assert_eq!(
            snapshot(&mut || 0, UIP_LEAD, |reg| {
                accesses += 1;
                register(OLD, reg)
            }),
            Some(OLD)
        );
        assert_eq!(accesses, 8);
    }

    #[test]
    fn rejects_an_update_already_in_progress() {
        assert_eq!(
            snapshot(&mut || 0, UIP_LEAD, |reg| if reg == STATUS_A {
                UIP
            } else {
                register(OLD, reg)
            }),
            None
        );
    }

    #[test]
    fn a_read_past_the_quiet_window_counts_only_if_the_seconds_were_read_inside_one() {
        // An update could have garbled seconds that came late. What came late after them
        // stands, since the seconds read the same again.
        for spent in [UIP_LEAD - 1, UIP_LEAD, SECOND / 4] {
            for slow in [STATUS_A, SECONDS, MINUTES, HOURS, DAY, MONTH, YEAR, STATUS_B] {
                let late = spent >= UIP_LEAD && matches!(slow, STATUS_A | SECONDS);
                let expected = (!late).then_some(OLD);
                // A counter about to wrap.
                let now = core::cell::Cell::new(u64::MAX - 5);
                let read = |reg| {
                    if reg == slow {
                        now.set(now.get().wrapping_add(spent));
                    }
                    register(OLD, reg)
                };
                assert_eq!(snapshot(&mut || now.get(), UIP_LEAD, read), expected, "{spent} ns in {slow:#x}");
            }
        }
        assert_eq!(snapshot(&mut || 0, 0, |reg| register(OLD, reg)), None);
    }

    #[test]
    fn a_read_outlasts_an_update_and_gives_up_on_a_clock_that_never_answers() {
        // One attempt with a pause of 100 us takes at least that long.
        let now = core::cell::Cell::new(0u64);
        let pause = || now.set(now.get() + 100_000);
        let update = UIP_LEAD + UPDATE;
        assert_eq!(read(|| (now.get() >= update).then_some(OLD), pause), Some(OLD));
        assert!(now.get() < 2 * update);
        now.set(0);
        assert_eq!(read(|| None, pause), None);
        assert!((4 * update..SECOND / 50).contains(&now.get()));
    }

    /// A CMOS RTC beside a counter of one count a nanosecond. Each second's update
    /// cycle starts at `phase` past the second and completes `UPDATE` later, when the
    /// calendar advances; UIP is set from 244 us before the update starts until it
    /// completes (MC146818A, register A). A register read takes `cost` and sees
    /// the RTC as it is when the read starts.
    struct Rtc {
        now: core::cell::Cell<u64>,
        cost: u64,
        phase: u64,
        busy: core::cell::Cell<u64>,
    }

    const SECOND: u64 = 1_000_000_000;
    const UPDATE: u64 = 1_984_000;
    const UIP_LEAD: u64 = 244_000;
    /// Binary data and 24-hour mode.
    const BINARY_24H: u8 = 0x06;

    impl Rtc {
        /// The seconds since midnight the RTC shows at `t`.
        fn shown(&self, t: u64) -> u64 {
            (t + SECOND - self.phase - UPDATE) / SECOND
        }
        fn uip(&self, t: u64) -> bool {
            let into = (t + SECOND - self.phase) % SECOND;
            into >= SECOND - UIP_LEAD || into < UPDATE
        }
        fn read(&self, reg: u8) -> u8 {
            let t = self.now.get();
            self.now.set(t + self.cost);
            self.busy.set(self.busy.get() + self.cost);
            let s = self.shown(t);
            match reg {
                SECONDS => (s % 60) as u8,
                MINUTES => (s / 60 % 60) as u8,
                0x04 => (s / 3600 % 24) as u8,
                0x07 => 10,
                0x08 => 12,
                0x09 => 26,
                STATUS_A => if self.uip(t) { UIP | 0x26 } else { 0x26 },
                STATUS_B => BINARY_24H,
                _ => panic!("unexpected CMOS register {reg:#x}"),
            }
        }
    }

    #[test]
    fn a_slow_read_stands_only_if_no_update_came_during_it() {
        // Each register read takes `cost`. The calendar is read from each point of a
        // second whose update ends a year, and a register read during the update
        // gives the next second's value, the most plausible wrong one.
        for cost in [35_000, 60_000, 110_000] {
            let mut read_whole = 0;
            for start in (0..SECOND).step_by(37_003) {
                let now = core::cell::Cell::new(start);
                // The update runs from half a second on.
                let (from, to) = (SECOND / 2, SECOND / 2 + UPDATE);
                let raw = snapshot(&mut || now.get(), UIP_LEAD, |reg| {
                    let t = now.get();
                    now.set(t + cost);
                    match reg {
                        STATUS_A => if (from - UIP_LEAD..to).contains(&t) { UIP } else { 0 },
                        _ => register(if t < from { OLD } else { NEW }, reg),
                    }
                });
                match raw {
                    Some(raw) => {
                        assert_eq!(raw, if start < from { OLD } else { NEW }, "cost {cost} start {start}");
                        read_whole += 1;
                    }
                    // Only an update that comes within the nine reads refuses one.
                    None => assert!((from - 9 * cost - UIP_LEAD..to).contains(&start), "cost {cost} start {start}"),
                }
            }
            assert!(read_whole > 0);
        }
    }

    /// The driver's bounds on a 1 GHz counter, as `rtc.rs` sets them.
    fn timing() -> Timing {
        Timing { quiet: UIP_LEAD, budget: SECOND / 2 }
    }

    /// Call `read` back to back for four seconds against an RTC whose register reads
    /// take `cost`, as the time suite's clocks/rate-counter polls RTC_RD_TIME. Each
    /// call returns the calendar the RTC showed at some instant inside the call. With
    /// reads that fit the quiet window, the RTC's registers are idle at least half of
    /// the time.
    fn poll_back_to_back(cost: u64, phase: u64) {
        let rtc = Rtc { now: core::cell::Cell::new(57 * SECOND + 400_000_000), cost, phase, busy: core::cell::Cell::new(0) };
        let timing = timing();
        let mut cache = None;
        let started = rtc.now.get();
        let mut calls = 0u64;
        while rtc.now.get() - started < 4 * SECOND {
            let entered = rtc.now.get();
            let mut clock = || { let t = rtc.now.get(); rtc.now.set(t + 20); t };
            let raw = read(
                || attempt(&mut cache, &timing, &mut clock, |reg| rtc.read(reg)),
                || rtc.now.set(rtc.now.get() + 100_000)).expect("the RTC reads");
            let left = rtc.now.get();
            let seconds = u64::from(raw[2]) * 3600 + u64::from(raw[1]) * 60 + u64::from(raw[0]);
            assert!(seconds == rtc.shown(entered) || seconds == rtc.shown(left),
                "cost {cost} phase {phase}: call {calls} over {entered}..{left} read {seconds}, the RTC showed {}..{}",
                rtc.shown(entered), rtc.shown(left));
            assert_eq!(raw[6], BINARY_24H);
            calls += 1;
            // The caller's own time between calls.
            rtc.now.set(rtc.now.get() + 1_000);
        }
        let elapsed = rtc.now.get() - started;
        assert!(7 * cost > UIP_LEAD || rtc.busy.get() * 2 <= elapsed,
            "cost {cost} phase {phase}: {calls} calls kept the RTC's registers busy {} of {elapsed} ns",
            rtc.busy.get());
    }

    #[test]
    fn a_back_to_back_reader_gets_exact_seconds_and_leaves_the_cmos_idle_half_the_time() {
        // 28 us a register read is slower than the R240's (#3705). At 35 us and more the
        // seven reads outlast the quiet window.
        for cost in [1_000, 28_000, 35_000, 60_000, 100_000] {
            for phase in [0, 123_456_789, 999_000_000 - UPDATE] {
                poll_back_to_back(cost, phase);
            }
        }
    }

    #[test]
    fn a_stall_after_the_uip_read_never_publishes_calendar_bytes_read_during_the_update() {
        // Status A reads clear 1 us before UIP rises, then a 550 us stall pushes the
        // seconds and minutes reads into the update, when the calendar RAM is
        // disconnected (MC146818A register A; Intel C240 28.5.1) and its bytes are
        // undefined: here they look valid and one second ahead of the cache.
        let timing = timing();
        let mut cache = Some(Cached { raw: [10, 7, 8, 10, 12, 26, 6], sampled: 0 });
        let now = core::cell::Cell::new(300_000);
        let raw = attempt(&mut cache, &timing, &mut || now.get(), |reg| {
            let t = now.get();
            match reg {
                STATUS_A => {
                    now.set(t + 550_000);
                    if (301_000..2_773_000).contains(&t) { UIP | 0x26 } else { 0x26 }
                }
                SECONDS | MINUTES => {
                    assert!((789_000..2_773_000).contains(&t));
                    now.set(t + 28_000);
                    if reg == SECONDS { 11 } else { 7 }
                }
                _ => panic!("unexpected register {reg:#x}"),
            }
        });
        assert_eq!(raw, None);
    }

    #[test]
    fn completed_rollover_at_every_read_boundary_never_returns_a_torn_date() {
        // A year rollover completes just before each of the eight reads. It starts no
        // sooner than UIP_LEAD after a clear UIP, so the counter has moved that far, and
        // a rollover before the last of them has the seconds read again.
        for boundary in 0..=8 {
            let now = core::cell::Cell::new(0);
            let mut accesses = 0;
            let result = snapshot(&mut || now.get(), UIP_LEAD, |reg| {
                if accesses == boundary {
                    now.set(UIP_LEAD);
                }
                let time = if accesses < boundary { OLD } else { NEW };
                accesses += 1;
                register(time, reg)
            });
            // From the read of status B on, the calendar is already complete.
            assert_eq!(result, (boundary >= 7).then_some(OLD), "boundary {boundary}");
        }
    }
}
