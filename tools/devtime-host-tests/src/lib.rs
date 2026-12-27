//! Host tests for kernel wave 2 lane 4, devices and time: the watchdog
//! status requests (K63) from `kernel/src/fs/devfs/watchdog_state.rs`, and
//! the RTC alarm requests (K62) from `kernel/src/time/rtc_alarm.rs`.
#![cfg(test)]

#[path = "../../../kernel/src/fs/devfs/watchdog_state.rs"]
mod watchdog_state;
#[path = "../../../kernel/src/time/rtc_alarm.rs"]
mod rtc_alarm;
#[path = "../../../userspace/programs/src/init_slept.rs"]
mod init_slept;

use rtc_alarm::{
    accept, calendar, clock, daily_bytes, daily_fields, daily_tm, next_after, next_from, program, program_counter, report,
    tm, wake_time, Kind, Programmed, Tm, WkAlrm, ALARM_REGISTERS, COUNTER_CLEAR, COUNTER_MASK, COUNTER_MATCH,
    COUNTER_NOW, COUNTER_STATUS, DAY, STATUS_B, STATUS_C, STATUS_D,
    RTC_AIE_OFF, RTC_AIE_ON, RTC_ALM_READ, RTC_ALM_SET, RTC_WKALM_RD, RTC_WKALM_SET,
};
use watchdog_state::{
    boot_status, info, Timer, WDIOC_GETBOOTSTATUS, WDIOC_GETSTATUS, WDIOC_GETSUPPORT, WDIOC_GETTIMELEFT,
    WDIOF_CARDRESET, WDIOF_KEEPALIVEPING, WDIOF_MAGICCLOSE, WDIOF_SETTIMEOUT,
};

/// ioctl(2)'s request encoding on x86_64 and aarch64: the direction in bits
/// 30-31 (1 write, 2 read), the argument size in bits 16-29, the type in
/// bits 8-15, and the number in bits 0-7.
fn request(dir: u64, kind: u8, nr: u8, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | u64::from(kind) << 8 | u64::from(nr)
}
const NONE: u64 = 0;
const WRITE: u64 = 1;
const READ: u64 = 2;

/// The watchdog API's requests: GETSUPPORT reads struct watchdog_info (two
/// u32 fields and a 32-byte identity), the others an int.
#[test]
fn k63_request_numbers_and_watchdog_info_layout() {
    assert_eq!(core::mem::size_of::<watchdog_state::Info>(), 40);
    assert_eq!(WDIOC_GETSUPPORT, request(READ, b'W', 0, 40));
    assert_eq!(WDIOC_GETSTATUS, request(READ, b'W', 1, 4));
    assert_eq!(WDIOC_GETBOOTSTATUS, request(READ, b'W', 2, 4));
    assert_eq!(WDIOC_GETTIMELEFT, request(READ, b'W', 10, 4));
}

/// The options name only what the backend can report: a card reset only
/// for the timer that latches one, and a keepalive reply for both.
#[test]
fn k63_support_reports_only_what_the_backend_knows() {
    let common = WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE | WDIOF_KEEPALIVEPING;
    for hardware in [false, true] {
        let info = info(hardware);
        let expected = if hardware { common | WDIOF_CARDRESET } else { common };
        assert_eq!(info.options, expected, "hardware {hardware}");
        assert_eq!(info.firmware_version, 0);
        let end = info.identity.iter().position(|&b| b == 0).expect("identity ends in NUL");
        assert!(end > 0, "identity is not empty");
        assert!(info.identity[end..].iter().all(|&b| b == 0));
        assert_eq!(watchdog_state::identity(hardware).as_bytes(), &info.identity[..end]);
    }
    assert_ne!(watchdog_state::identity(false), watchdog_state::identity(true));
    assert_eq!(boot_status(false), 0);
    assert_eq!(boot_status(true), WDIOF_CARDRESET);
}

/// GETSTATUS reports a keepalive seen since it last asked, once; a status
/// read that is not GETSTATUS (the sysfs file) leaves it.
#[test]
fn k63_status_reports_each_keepalive_once() {
    let mut timer = Timer::new();
    assert_eq!(timer.status(), 0);
    assert!(timer.open(0), "open is a keepalive");
    assert_eq!(timer.status(), WDIOF_KEEPALIVEPING);
    assert_eq!(timer.take_status(), WDIOF_KEEPALIVEPING);
    assert_eq!(timer.take_status(), 0);
    timer.write(b"", 1);
    assert_eq!(timer.take_status(), 0, "an empty write is not a keepalive");
    timer.keepalive(2);
    timer.write(b"V", 3);
    assert_eq!(timer.take_status(), WDIOF_KEEPALIVEPING);
    assert!(timer.set(5, 4));
    assert_eq!(timer.take_status(), WDIOF_KEEPALIVEPING, "a new timeout restarts the count");
}

/// The time left in whole seconds, rounded down, while the timer runs; 0
/// while it is stopped. Magic close stops the count; another close
/// leaves it running.
#[test]
fn k63_time_left_and_state() {
    let mut timer = Timer::new();
    assert!(!timer.active());
    assert_eq!(timer.time_left(0), 0);
    assert!(timer.open(1_000));
    assert!(timer.active());
    assert_eq!(timer.time_left(1_000), 120);
    assert_eq!(timer.time_left(1_001), 119);
    assert_eq!(timer.time_left(120_000), 1);
    assert_eq!(timer.time_left(120_999), 0);
    assert_eq!(timer.time_left(121_000), 0);
    assert_eq!(timer.time_left(500_000), 0);
    assert!(timer.set(30, 2_000));
    assert_eq!((timer.timeout(), timer.time_left(2_500)), (30, 29));
    timer.close();
    assert!(timer.active(), "a close without the magic character leaves it running");
    let mut timer = Timer::new();
    assert!(timer.open(0));
    timer.write(b"V", 10);
    timer.close();
    assert!(!timer.active());
    assert_eq!(timer.time_left(20), 0);
}

/// rtc(4)'s requests: the alarm enables carry no argument, the h:m:s alarm
/// struct rtc_time (nine ints), and the wake alarm struct rtc_wkalrm.
#[test]
fn k62_request_numbers_and_wkalrm_layout() {
    assert_eq!(core::mem::size_of::<WkAlrm>(), 40);
    assert_eq!(core::mem::offset_of!(WkAlrm, time), 4);
    assert_eq!(RTC_AIE_ON, request(NONE, b'p', 0x01, 0));
    assert_eq!(RTC_AIE_OFF, request(NONE, b'p', 0x02, 0));
    assert_eq!(RTC_ALM_SET, request(WRITE, b'p', 0x07, 36));
    assert_eq!(RTC_ALM_READ, request(READ, b'p', 0x08, 36));
    assert_eq!(RTC_WKALM_SET, request(WRITE, b'p', 0x0f, 40));
    assert_eq!(RTC_WKALM_RD, request(READ, b'p', 0x10, 40));
}

/// struct rtc_time with struct tm's origins: a full date converts to and
/// from Unix seconds, with the weekday and day of the year filled in.
#[test]
fn k62_calendar_round_trips() {
    // 2024-02-29 23:59:58 UTC, a Thursday, day 59 of a leap year.
    let leap = [58, 59, 23, 29, 1, 124, 4, 59, 0];
    let stamp = calendar(&leap).unwrap();
    assert_eq!(stamp, 1_709_251_198);
    assert_eq!(tm(stamp), leap);
    assert_eq!(tm(0), [0, 0, 0, 1, 0, 70, 4, 0, 0]);
    // The weekday, day of the year, and DST flag are outputs only.
    assert_eq!(calendar(&[58, 59, 23, 29, 1, 124, -1, -1, -1]), Some(stamp));
    assert_eq!(calendar(&[59, 59, 23, 31, 11, 205, 0, 0, 0]), Some(4_291_747_199));
    for bad in [
        [0, 0, 0, 29, 1, 123, 0, 0, 0], // 2023 is not a leap year
        [0, 0, 0, 31, 3, 124, 0, 0, 0], // April has 30 days
        [0, 0, 0, 1, 12, 124, 0, 0, 0], // tm_mon is 0-11
        [0, 0, 0, 0, 0, 124, 0, 0, 0],  // tm_mday is 1-31
        [0, 0, 24, 1, 0, 124, 0, 0, 0],
        [0, 60, 0, 1, 0, 124, 0, 0, 0],
        [60, 0, 0, 1, 0, 124, 0, 0, 0],
        [0, 0, 0, 1, 0, 69, 0, 0, 0], // before the Unix epoch
        [0, 0, 0, 1, 0, 206, 0, 0, 0], // after 2105, past both clocks' range
        [0, 0, 0, 1, 0, i32::MAX, 0, 0, 0],
        [-1, 0, 0, 1, 0, 124, 0, 0, 0],
    ] {
        assert_eq!(calendar(&bad), None, "{bad:?}");
    }
    assert_eq!(clock(&[5, 4, 3, 0, 0, 0, 0, 0, 0]), Some(3 * 3600 + 4 * 60 + 5));
    assert_eq!(clock(&[0, 0, 24, 0, 0, 0, 0, 0, 0]), None);
}

/// The next time of day at or after (`next_from`) or strictly after
/// (`next_after`) a moment, across midnight.
#[test]
fn k62_next_time_of_day() {
    let midnight = 1_709_251_200; // 2024-03-01 00:00:00
    let now = midnight - 2; // 23:59:58
    assert_eq!(next_from(now, 86_398), now);
    assert_eq!(next_after(now, 86_398), now + DAY);
    assert_eq!(next_from(now, 86_399), now + 1);
    assert_eq!(next_from(now, 0), midnight);
    assert_eq!(next_after(now, 1), midnight + 1);
    assert_eq!(next_from(now, 3600), midnight + 3600);
}

/// An enabled alarm must lie ahead, less than a day ahead on a time-of-day
/// alarm (a day ahead has today's time of day) and within 32 bits on a
/// seconds counter. A disabled one only needs a valid date.
#[test]
fn k62_which_alarms_the_hardware_can_hold() {
    let now = 1_000_000;
    for kind in [Kind::Daily, Kind::Counter] {
        assert_eq!(accept(kind, now, now, true), Err(22), "{kind:?}: now is not ahead");
        assert_eq!(accept(kind, now, now - 5, true), Err(22));
        assert_eq!(accept(kind, now, now + 1, true), Ok(()));
        assert_eq!(accept(kind, now, now + DAY - 1, true), Ok(()));
        assert_eq!(accept(kind, now, now - 5, false), Ok(()));
    }
    assert_eq!(accept(Kind::Daily, now, now + DAY, true), Err(22));
    assert_eq!(accept(Kind::Counter, now, now + DAY, true), Ok(()));
    assert_eq!(accept(Kind::Counter, now, now + DAY + 1, true), Ok(()));
    assert_eq!(accept(Kind::Daily, now, u64::from(u32::MAX) + 1, false), Ok(()));
    assert_eq!(accept(Kind::Counter, now, u64::from(u32::MAX) + 1, false), Err(22));
}

const BCD_12H: u8 = 0x00;
const BINARY_24H: u8 = 0x06;
const BCD_24H: u8 = 0x02;

/// The CMOS alarm bytes in each data and hour mode, with the don't-care
/// code (top two bits set) as -1; an out-of-range field is refused.
#[test]
fn k62_cmos_alarm_bytes() {
    // [seconds, minutes, hours]
    assert_eq!(daily_bytes([5, 30, 0], BCD_12H), [0x05, 0x30, 0x12]);
    assert_eq!(daily_bytes([5, 30, 12], BCD_12H), [0x05, 0x30, 0x92]);
    assert_eq!(daily_bytes([5, 30, 23], BCD_12H), [0x05, 0x30, 0x91]);
    assert_eq!(daily_bytes([59, 59, 23], BINARY_24H), [59, 59, 23]);
    assert_eq!(daily_bytes([0, 7, 19], BCD_24H), [0x00, 0x07, 0x19]);
    assert_eq!(daily_bytes([-1, 7, -1], BCD_24H), [0xff, 0x07, 0xff]);
    for status in [BCD_12H, BINARY_24H, BCD_24H] {
        for hour in 0..24 {
            for (second, minute) in [(0, 0), (59, 1), (30, 45)] {
                let fields = [second, minute, hour];
                let raw = daily_bytes(fields, status);
                let now = 1_709_251_200; // midnight
                let at = daily_tm(raw, status, false, now);
                assert_eq!([at[0], at[1], at[2]], fields, "status {status:#x}");
                assert_eq!(calendar(&at), Some(now + (hour * 3600 + minute * 60 + second) as u64));
            }
        }
    }
    let now = 1_709_251_200 + 10 * 3600; // 10:00:00
    let earlier = daily_tm(daily_bytes([0, 0, 9], BINARY_24H), BINARY_24H, false, now);
    assert_eq!(calendar(&earlier), Some(now + 23 * 3600), "an earlier time of day is tomorrow");
    let wild = daily_tm([0xc5, 0x30, 0xff], BCD_24H, false, now);
    assert_eq!(wild, [-1, 30, -1, -1, -1, -1, -1, -1, 0], "a don't-care field has no date");
    // A day-of-month qualifier (register D on Intel's RTCs) fixes a date the
    // bytes do not give, so the date reads -1 and the time of day stays.
    let qualified = daily_tm(daily_bytes([1, 2, 3], BCD_24H), BCD_24H, true, now);
    assert_eq!(qualified, [1, 2, 3, -1, -1, -1, -1, -1, 0]);
    assert_eq!(daily_fields(&[5, 4, 3, 0, 0, 0, 0, 0, 0], true), Some([5, 4, 3]));
    assert_eq!(daily_fields(&[-1, -1, -1, 0, 0, 0, 0, 0, 0], true), Some([-1, -1, -1]));
    assert_eq!(daily_fields(&[-1, 4, 3, 0, 0, 0, 0, 0, 0], false), None);
    assert_eq!(daily_fields(&[0, 0, 24, 0, 0, 0, 0, 0, 0], true), None);
    assert_eq!(daily_fields(&[-2, 0, 0, 0, 0, 0, 0, 0, 0], true), None);
}

/// The registers of a PC RTC, and register B as each write left it.
struct Cmos {
    registers: [u8; 14],
    status_b: Vec<u8>,
    /// A register whose bytes do not hold.
    stuck: Option<u8>,
}

impl Cmos {
    fn new(status_b: u8, matched: bool) -> Self {
        let mut registers = [0; 14];
        registers[usize::from(STATUS_B)] = status_b;
        registers[usize::from(STATUS_C)] = if matched { 0xa0 } else { 0 };
        Self { registers, status_b: Vec::new(), stuck: None }
    }

    fn program(&mut self, fields: Option<[i32; 3]>, enable: Option<bool>) -> Programmed {
        program(&mut |register, value| {
            let held = &mut self.registers[usize::from(register)];
            match value {
                Some(value) => {
                    if register == STATUS_B {
                        self.status_b.push(value);
                    }
                    if self.stuck != Some(register) {
                        *held = value;
                    }
                    value
                }
                // MC146818A: reading register C clears its flags.
                None if register == STATUS_C => std::mem::take(held),
                None => *held,
            }
        }, fields, enable)
    }

    fn alarm(&self) -> [u8; 3] {
        ALARM_REGISTERS.map(|register| self.registers[usize::from(register)])
    }
}

/// Setting a PC RTC's alarm again leaves its interrupt on throughout, and a match that
/// came before the change is counted.
#[test]
fn k62_a_new_alarm_time_loses_no_match_and_never_looks_off() {
    const ON: u8 = BCD_24H | 0x20;
    let done = |matched, held| Programmed { matched, held };
    for matched in [false, true] {
        for enable in [None, Some(true)] {
            let mut cmos = Cmos::new(ON, matched);
            cmos.registers[usize::from(STATUS_D)] = 0x92; // The 12th of the month, in BCD.
            assert_eq!(cmos.program(Some([5, 30, 23]), enable), done(matched, true));
            assert_eq!((cmos.alarm(), cmos.registers[usize::from(STATUS_D)]), ([0x05, 0x30, 0x23], 0));
            assert!(cmos.status_b.iter().all(|&status| status == ON), "{:x?}", cmos.status_b);
        }
        // The flag of an alarm that was off is nobody's match, and is gone when it is turned on.
        let mut cmos = Cmos::new(BCD_24H, matched);
        assert_eq!(cmos.program(None, Some(true)), done(false, true));
        assert_eq!((cmos.status_b, cmos.registers[usize::from(STATUS_C)]), (vec![ON], 0));
        let mut cmos = Cmos::new(BCD_24H, matched);
        assert_eq!(cmos.program(Some([1, 2, 3]), None), done(false, true));
        assert_eq!((cmos.alarm(), cmos.registers[usize::from(STATUS_B)]), ([1, 2, 3], BCD_24H));
        let mut cmos = Cmos::new(ON, matched);
        assert_eq!(cmos.program(None, Some(false)), done(matched, true));
        assert_eq!(cmos.registers[usize::from(STATUS_B)], BCD_24H);
        // An alarm that is off is not turned on for bytes that did not hold.
        let mut cmos = Cmos { stuck: Some(ALARM_REGISTERS[1]), ..Cmos::new(BCD_24H, matched) };
        assert_eq!(cmos.program(Some([5, 30, 23]), Some(true)), done(false, false));
        assert_eq!(cmos.registers[usize::from(STATUS_B)], BCD_24H);
    }
}

/// The clock can reach a new second at any step of a change that something holds up.
/// Only a second that the whole old or the whole new alarm names sets the flag, however
/// the two are mixed, and the old alarm's match is never left for the new one.
#[test]
fn k62_no_half_written_alarm_matches() {
    const ON: u8 = BCD_24H | 0x20;
    const ANY: i32 = -1;
    let alarms = [[10, 20, 3], [11, 21, 4], [ANY, 20, 4], [11, ANY, 3], [10, ANY, ANY], [ANY, ANY, ANY]];
    let hits = |alarm: [i32; 3], now: [i32; 3]| alarm.iter().zip(now).all(|(&byte, at)| byte == ANY || byte == at);
    let seconds = (0..8).map(|mix| [10 + (mix & 1), 20 + (mix >> 1 & 1), 3 + (mix >> 2)]);
    for (old, new, now, was_on, day) in seconds.flat_map(|now| alarms.into_iter().flat_map(move |old| {
        alarms.into_iter().flat_map(move |new| [(false, 0), (true, 0), (true, 0x15)].map(|(on, day)| (old, new, now, on, day)))
    })) {
        // The step after which the clock shows `now`, a day that the old alarm's day is not.
        for at in 0..12 {
            let mut registers = [0; 14];
            let status = if was_on { ON } else { BCD_24H };
            registers[usize::from(STATUS_B)] = status;
            registers[usize::from(STATUS_D)] = 0x80 | day;
            for (register, byte) in ALARM_REGISTERS.into_iter().zip(daily_bytes(old, status)) {
                registers[usize::from(register)] = byte;
            }
            let (mut step, shown) = (0, daily_bytes(now, status));
            let done = program(&mut |register, value| {
                let held = &mut registers[usize::from(register)];
                let answer = match value {
                    Some(value) => { *held = value; value }
                    None if register == STATUS_C => std::mem::take(held),
                    None => *held,
                };
                if step == at && registers[usize::from(STATUS_D)] & 0x3f == 0
                    && ALARM_REGISTERS.into_iter().zip(shown).all(|(register, byte)| {
                        let alarm = registers[usize::from(register)];
                        alarm & 0xc0 == 0xc0 || alarm == byte
                    }) {
                    registers[usize::from(STATUS_C)] = 0xa0;
                }
                step += 1;
                answer
            }, Some(new), Some(true));
            let told = done.matched || registers[usize::from(STATUS_C)] != 0;
            let whole = (was_on && day == 0 && hits(old, now)) || hits(new, now);
            assert!(whole || !told, "{old:?} to {new:?}, on {was_on}, day {day:#x}: {now:?} at step {at} counts");
            // An alarm that is set again to its own time has it throughout.
            let kept = was_on && day == 0 && old == new && hits(new, now) && at < step;
            assert!(!kept || told, "{new:?} set again, {now:?} at step {at}: the match is lost");
        }
    }
}

/// The PL031 counts on while its alarm changes. A match of an alarm that was off is not
/// told of, one of an alarm that was on is told of once, and the new alarm's own match is
/// lost only if the clock was there before the change ended, when the request is refused.
#[test]
fn k62_a_counter_alarm_leaves_no_match_to_the_next() {
    const NOW: u32 = 1_000;
    // What `program_counter` said, and whether the interrupt status is set afterwards,
    // when the clock begins second NOW + 1 after step `at`.
    let change = |was_on: bool, old: u32, new: u32, enable: Option<bool>, at: u32| {
        let (mut count, mut alarm, mut mask, mut status, mut step) = (NOW, old, u32::from(was_on), 0, 0);
        let told = program_counter(&mut |register, value| {
            let answer = match (register, value) {
                (COUNTER_MATCH, Some(value)) => { alarm = value; value }
                (COUNTER_MASK, Some(value)) => { mask = value; value }
                (COUNTER_CLEAR, Some(1)) => { status = 0; 1 }
                (COUNTER_MASK, None) => mask,
                (COUNTER_NOW, None) => count,
                (COUNTER_STATUS, None) => status,
                other => panic!("{other:x?}"),
            };
            if step == at {
                count += 1;
                status |= u32::from(count == alarm);
            }
            step += 1;
            answer
        }, Some(new), enable);
        assert_eq!((alarm, mask), (new, u32::from(enable.unwrap_or(was_on))));
        (told, status != 0)
    };
    for at in 0..8 {
        for enable in [None, Some(true)] {
            assert_eq!(change(false, NOW + 1, NOW + 20, enable, at), (false, false), "a match while off, at step {at}");
            // Step 1 writes the match register, so the old alarm can match before that only,
            // and step 3 is the last one of a change that found no match.
            assert_eq!(change(true, NOW + 1, NOW + 20, enable, at), (at == 0, false), "at step {at}");
            let (told, set) = change(true, NOW + 20, NOW + 1, enable, at);
            assert_eq!(told as u32 + set as u32, u32::from((1..4).contains(&at)), "the new alarm's match at step {at}");
        }
        // An alarm that is replaced by one that is off is told of if it matched before that:
        // step 1 reads the clock, and step 2 takes the old time out of the match register.
        let (told, _) = change(true, NOW + 20, NOW + 1, Some(false), at);
        assert!(!told, "the match of an alarm that is off, at step {at}");
        assert_eq!(change(true, NOW + 1, NOW + 20, Some(false), at), (at < 2, false), "the old alarm's match at step {at}");
    }
}

/// sysfs `wakealarm`: the moment an enabled alarm will next match, absent for
/// a disabled alarm or one whose moment has passed, and an error for an
/// enabled alarm whose date the clock does not fix.
#[test]
fn k62_the_sysfs_wake_time() {
    let now = 1_709_251_200;
    assert_eq!(wake_time(true, &tm(now + 60), now), Ok(Some(now + 60)));
    assert_eq!(wake_time(false, &tm(now + 60), now), Ok(None));
    assert_eq!(wake_time(true, &tm(now - 1), now), Ok(None), "a counter's match has passed");
    let wild = daily_tm([0xc5, 0x30, 0xff], BCD_24H, false, now);
    assert_eq!(wake_time(true, &wild, now), Err(5));
    assert_eq!(wake_time(false, &wild, now), Ok(None));
}

/// A sleep of 53 minutes moves the wall clock by as much. A look that comes late, a second that begins early
/// or late in the interval, and a clock that is set back or corrected by a second do not.
#[test]
fn the_wall_clock_follows_a_sleep_and_nothing_else() {
    const S: u64 = 1_000_000_000;
    use init_slept::slept;
    assert_eq!(slept(3181, S), Some(3180 * S));
    assert_eq!(slept(4, S + S / 2), Some(2 * S + S / 2));
    for (began, awake) in [(0, S), (1, S), (2, S), (2, S + 1), (30, 29 * S), (31, 29 * S + 1), (1, 40 * S)] {
        assert_eq!(slept(began, awake), None, "{began} seconds began in {awake} ns");
    }
}

/// `/proc/driver/rtc`: a field that matches any value has no number to show.
#[test]
fn the_clock_file_shows_the_time_and_the_alarm() {
    let now = tm(1_798_283_045); // 2026-12-26 11:04:05
    let shown = |alarm: Option<(&Tm, bool, bool)>| {
        let mut out = String::new();
        report(&mut out, &now, alarm).unwrap();
        out
    };
    let clock = "rtc_time\t: 11:04:05\nrtc_date\t: 2026-12-26\n";
    assert_eq!(shown(None), format!("{clock}24hr\t\t: yes\n"));
    assert_eq!(shown(Some((&tm(1_798_283_065), true, false))),
        format!("{clock}alrm_time\t: 11:04:25\nalrm_date\t: 2026-12-26\nalarm_IRQ\t: yes\nalrm_pending\t: no\n24hr\t\t: yes\n"));
    let wild = [-1, 30, -1, -1, -1, -1, -1, -1, 0];
    assert_eq!(shown(Some((&wild, false, true))),
        format!("{clock}alrm_time\t: **:30:**\nalrm_date\t: ****-**-**\nalarm_IRQ\t: no\nalrm_pending\t: yes\n24hr\t\t: yes\n"));
}
