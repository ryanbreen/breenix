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

/// One whole calendar as [seconds, minutes, hours, day, month, year, status B],
/// or no calendar when an update could have touched it. The caller serializes the
/// index/data pair and masks interrupts.
///
/// UIP clear means that no update starts for at least 244 us (MC146818A, register
/// A). A stalled reader can still meet a whole update inside its reads, with UIP
/// clear on both sides. Each update advances the seconds, so the seconds are read
/// again last: if they did not change, no update came between.
pub(crate) fn snapshot(mut read: impl FnMut(u8) -> u8) -> Option<[u8; 7]> {
    if read(STATUS_A) & UIP != 0 {
        return None;
    }
    let raw = [SECONDS, MINUTES, HOURS, DAY, MONTH, YEAR, STATUS_B].map(&mut read);
    let updating = read(STATUS_A) & UIP != 0;
    let updated = read(SECONDS) != raw[0];
    if updating || updated {
        None
    } else {
        Some(raw)
    }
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
    /// read then. A value of 0 turns the reuse and the live seconds/minutes pair off.
    pub(crate) quiet: u64,
    /// A reading whose accesses span this long is refused, and a cached calendar
    /// older than this is read again whole.
    pub(crate) budget: u64,
    /// The pause between two attempts, in which the caller holds neither the
    /// port pair nor masked interrupts.
    pub(crate) gap: u64,
    /// The limit of `read`. An update keeps UIP set for up to 2228 us (244 us and
    /// then 1984 us; MC146818A, table 5), so a quarter of this must exceed that.
    pub(crate) timeout: u64,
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
                    return snapshot(&mut read);
                }
                let age = read_at.wrapping_sub(cached.sampled);
                advance_cached(cached.raw, second, minute, age, timing.budget)
                    .or_else(|| snapshot(&mut read))
            })
        }
        _ => snapshot(&mut read),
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

/// Attempt a reading until there is one, or until `timing.timeout` has passed.
///
/// One round, an attempt and its pause, uses up at most a quarter of the timeout.
/// A machine that is descheduled inside an attempt loses that attempt, and still has
/// time to wait out an update.
pub(crate) fn read(
    timing: &Timing,
    mut now: impl FnMut() -> u64,
    mut attempt: impl FnMut() -> Option<[u8; 7]>,
    mut pause: impl FnMut(),
) -> Option<[u8; 7]> {
    let mut spent = 0u64;
    let mut began = now();
    loop {
        if let Some(raw) = attempt() {
            return Some(raw);
        }
        if spent >= timing.timeout {
            return None;
        }
        pause();
        let ended = now();
        spent += ended.wrapping_sub(began).min(timing.timeout / 4);
        began = ended;
    }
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
            snapshot(|reg| {
                accesses += 1;
                register(OLD, reg)
            }),
            Some(OLD)
        );
        assert_eq!(accesses, 10);
    }

    #[test]
    fn rejects_an_update_already_in_progress() {
        assert_eq!(
            snapshot(|reg| if reg == STATUS_A {
                UIP
            } else {
                register(OLD, reg)
            }),
            None
        );
    }

    #[test]
    fn rejects_an_update_still_in_progress_after_calendar_reads() {
        let mut statuses = 0;
        assert_eq!(
            snapshot(|reg| {
                if reg == STATUS_A {
                    statuses += 1;
                    if statuses == 2 {
                        UIP
                    } else {
                        0
                    }
                } else {
                    register(OLD, reg)
                }
            }),
            None
        );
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

    /// The driver's bounds on a 1 GHz counter, as `rtc.rs` sets them.
    fn timing() -> Timing {
        Timing { quiet: UIP_LEAD, budget: SECOND / 2, gap: 100_000, timeout: SECOND / 100 }
    }

    /// Call `read` back to back for four seconds against an RTC whose register reads
    /// take `cost`, as the time suite's clocks/rate-counter polls RTC_RD_TIME. Each
    /// call returns the calendar the RTC showed at some instant inside the call, and
    /// the RTC's registers are idle at least half of the time.
    fn poll_back_to_back(cost: u64, phase: u64) {
        let rtc = Rtc { now: core::cell::Cell::new(57 * SECOND + 400_000_000), cost, phase, busy: core::cell::Cell::new(0) };
        let timing = timing();
        let mut cache = None;
        let started = rtc.now.get();
        let mut calls = 0u64;
        while rtc.now.get() - started < 4 * SECOND {
            let entered = rtc.now.get();
            let mut clock = || { let t = rtc.now.get(); rtc.now.set(t + 20); t };
            let raw = read(&timing, || rtc.now.get(),
                || attempt(&mut cache, &timing, &mut clock, |reg| rtc.read(reg)),
                || rtc.now.set(rtc.now.get() + timing.gap)).expect("the RTC reads");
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
        assert!(rtc.busy.get() * 2 <= elapsed,
            "cost {cost} phase {phase}: {calls} calls kept the RTC's registers busy {} of {elapsed} ns",
            rtc.busy.get());
    }

    #[test]
    fn a_back_to_back_reader_gets_exact_seconds_and_leaves_the_cmos_idle_half_the_time() {
        // 28 us a register read: the R240's ~259 us for a full snapshot (#3705).
        for cost in [1_000, 28_000] {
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
        let timing = Timing { quiet: UIP_LEAD, budget: SECOND / 2, gap: 100_000, timeout: SECOND / 100 };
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
        // Exercise 11 read boundaries around a completed year rollover,
        // including updates whose UIP indication is missed.
        for boundary in 0..=10 {
            let mut accesses = 0;
            let result = snapshot(|reg| {
                let time = if accesses < boundary { OLD } else { NEW };
                accesses += 1;
                register(time, reg)
            });
            assert!(
                result.is_none() || result == Some(OLD) || result == Some(NEW),
                "boundary {boundary}: {result:?}"
            );
        }
    }
}
