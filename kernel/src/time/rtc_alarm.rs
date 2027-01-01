//! The RTC alarm requests of rtc(4) on /dev/rtc0 (need K62): the decisions,
//! apart from the hardware, so host tests can check them.
//!
//! Sources:
//! - rtc(4): RTC_AIE_ON and RTC_AIE_OFF, RTC_ALM_SET and RTC_ALM_READ (struct
//!   rtc_time, of which only the hour, minute, and second are used), and
//!   RTC_WKALM_SET and RTC_WKALM_RD (struct rtc_wkalrm: the enabled and
//!   pending bytes, then struct rtc_time with its date valid as well).
//! - The request numbers ('p' 0x01, 0x02, 0x07, 0x08, 0x0f, and 0x10) are
//!   interface facts from the published ABI header linux/rtc.h, which the
//!   rust-lang libc crate does not bind; ioctl(2) gives their encoding.
//! - struct rtc_time has struct tm's fields and origins (ctime(3)).
//! - The PC RTC's alarm registers, from the Motorola MC146818A data sheet,
//!   whose register map Intel's I/O controller hub datasheets repeat for
//!   their RTC (300641-004US among them): seconds, minutes, and hours alarm
//!   bytes at 0x01, 0x03, and 0x05 in the clock's own data and hour modes,
//!   the don't-care code (any value with its top two bits set), the alarm
//!   interrupt enable in register B, and the alarm flag in register C.
//! - The ARM PrimeCell RTC (PL031) technical reference manual, DDI 0224: a
//!   32-bit match register compared with the 32-bit seconds counter.
//!
//! Breenix's choices, documented in docs/devices/watchdog-and-rtc.md:
//! - The PC RTC keeps only a time of day, so an enabled alarm must lie less
//!   than 24 hours ahead there; an alarm it cannot hold is EINVAL (ioctl(2)).
//! - Dates run from 1970 to 2105: the PL031's 32-bit count ends in 2106.
//! - An enabled alarm must lie in the future on both kinds of clock.

/// rtc(4) requests, encoded as ioctl(2) gives: no argument, write, read.
pub const RTC_AIE_ON: u64 = 0x7001;
pub const RTC_AIE_OFF: u64 = 0x7002;
pub const RTC_ALM_SET: u64 = 0x4024_7007;
pub const RTC_ALM_READ: u64 = 0x8024_7008;
pub const RTC_WKALM_SET: u64 = 0x4028_700f;
pub const RTC_WKALM_RD: u64 = 0x8028_7010;
/// linux/rtc.h: `_IOW('p', 0x13, struct rtc_param)` and 0x14, of 24 bytes.
pub const RTC_PARAM_GET: u64 = 0x4018_7013;
pub const RTC_PARAM_SET: u64 = 0x4018_7014;

/// ioctl(2) EINVAL: the argument is not valid for the request.
const EINVAL: i32 = 22;
/// read(2) EIO.
const EIO: i32 = 5;

pub const DAY: u64 = 86_400;

/// struct rtc_time: tm_sec, tm_min, tm_hour, tm_mday, tm_mon (0-11),
/// tm_year (years since 1900), tm_wday, tm_yday, and tm_isdst.
pub type Tm = [i32; 9];

/// struct rtc_wkalrm, whose struct rtc_time is aligned to 4 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WkAlrm {
    pub enabled: u8,
    pub pending: u8,
    pub pad: [u8; 2],
    pub time: Tm,
}

/// What a clock's alarm can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A time of day, matched once a day (the PC RTC).
    Daily,
    /// A 32-bit count of seconds (the PL031).
    Counter,
}

fn leap(year: u64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn month_days(month: u64, year: u64) -> u64 {
    match month {
        1 => if leap(year) { 29 } else { 28 },
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

/// Seconds since midnight for `tm`'s hour, minute, and second.
pub fn clock(tm: &Tm) -> Option<u32> {
    let [second, minute, hour, ..] = *tm;
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }
    Some(hour as u32 * 3600 + minute as u32 * 60 + second as u32)
}

/// The Unix time `tm` names, a full UTC date from 1970 on; tm_wday,
/// tm_yday, and tm_isdst are ignored.
pub fn calendar(tm: &Tm) -> Option<u64> {
    let of_day = clock(tm)?;
    let (day, month, year) = (tm[3], tm[4], tm[5]);
    if !(0..12).contains(&month) || !(70..=205).contains(&year) {
        return None;
    }
    let (month, year) = (month as u64, year as u64 + 1900);
    if !(1..=month_days(month, year) as i32).contains(&day) {
        return None;
    }
    let mut days = (1970..year).map(|y| if leap(y) { 366 } else { 365 }).sum::<u64>();
    days += (0..month).map(|m| month_days(m, year)).sum::<u64>() + day as u64 - 1;
    Some(days * DAY + u64::from(of_day))
}

/// struct rtc_time for the Unix time `stamp`, with the weekday and day of
/// the year filled in and tm_isdst 0 (UTC).
pub fn tm(stamp: u64) -> Tm {
    let mut days = stamp / DAY;
    let of_day = stamp % DAY;
    let weekday = (days + 4) % 7; // 1 January 1970 was a Thursday.
    let mut year = 1970;
    loop {
        let length = if leap(year) { 366 } else { 365 };
        if days < length {
            break;
        }
        days -= length;
        year += 1;
    }
    let year_day = days;
    let mut month = 0;
    while days >= month_days(month, year) {
        days -= month_days(month, year);
        month += 1;
    }
    [
        (of_day % 60) as i32, (of_day / 60 % 60) as i32, (of_day / 3600) as i32,
        days as i32 + 1, month as i32, (year - 1900) as i32, weekday as i32, year_day as i32, 0,
    ]
}

/// The first moment at or after `now` whose time of day is `of_day` seconds.
pub fn next_from(now: u64, of_day: u32) -> u64 {
    let midnight = now - now % DAY;
    let at = midnight + u64::from(of_day);
    if at >= now { at } else { at + DAY }
}

/// The first moment after `now` whose time of day is `of_day` seconds.
pub fn next_after(now: u64, of_day: u32) -> u64 {
    next_from(now + 1, of_day)
}

/// Whether a clock of `kind` can hold an alarm at `at`, given the clock reads
/// `now`: an enabled alarm must lie ahead, and less than a day ahead on a
/// time-of-day alarm, whose match a day ahead is also today's; a counter
/// holds only 32 bits.
pub fn accept(kind: Kind, now: u64, at: u64, enabled: bool) -> Result<(), i32> {
    if enabled && (at <= now || (kind == Kind::Daily && at >= now + DAY)) {
        return Err(EINVAL);
    }
    if kind == Kind::Counter && at > u64::from(u32::MAX) {
        return Err(EINVAL);
    }
    Ok(())
}

/// sysfs `wakealarm`: when an alarm whose time reads `time` will next match,
/// given the clock reads `now`. Absent when it is off, or when a counter's
/// match has passed; EIO when the alarm is on but its date is not fixed (a
/// don't-care byte or a day-of-month qualifier), so there is no one time.
pub fn wake_time(enabled: bool, time: &Tm, now: u64) -> Result<Option<u64>, i32> {
    if !enabled {
        return Ok(None);
    }
    let at = calendar(time).ok_or(EIO)?;
    Ok((at >= now).then_some(at))
}

/// MC146818A: the alarm bytes, register A's update-in-progress flag,
/// register B's alarm interrupt enable, and register C's alarm flag (reading
/// register C clears its flags). Intel's RTCs add a day-of-month alarm in
/// register D's low six bits, 0 meaning any day (Intel 300641-004US, RTC
/// register D); on an RTC without it those bits read 0.
pub const ALARM_REGISTERS: [u8; 3] = [0x01, 0x03, 0x05];
pub const STATUS_A: u8 = 0x0a;
pub const STATUS_B: u8 = 0x0b;
pub const STATUS_C: u8 = 0x0c;
pub const STATUS_D: u8 = 0x0d;
pub const UIP: u8 = 0x80;
pub const AIE: u8 = 0x20;
pub const AF: u8 = 0x20;
pub const DATE_ALARM: u8 = 0x3f;

/// What `program` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Programmed {
    /// The alarm was on and had matched, and register C no longer says so.
    pub matched: bool,
    /// The alarm bytes read back as they were written. Otherwise the alarm's
    /// interrupt is as it was, or off if that was asked for.
    pub held: bool,
}

/// A seconds byte that no clock shows, in binary or in BCD, and that is no don't-care
/// code: an alarm with it matches nothing.
const NEVER: u8 = 0x7f;

/// Change the PC RTC's alarm: its time (`daily_fields`), then its interrupt; an
/// absent argument keeps its setting. `cmos` reads a register, or writes it. The
/// caller has the registers to itself for the whole change, so nobody sees an alarm
/// that stays on as off.
///
/// An update of the clock can come at any step, when something such as a system
/// management interrupt holds the caller up. The seconds byte is `NEVER` while the
/// others change, so a match is the whole old alarm's before the flag is read, or the
/// whole new one's after it. Bytes that have the new time already stay as they are, so
/// that an alarm which is set again to its own time matches at each step.
pub fn program(
    cmos: &mut dyn FnMut(u8, Option<u8>) -> u8,
    fields: Option<[i32; 3]>,
    enable: Option<bool>,
) -> Programmed {
    let status = cmos(STATUS_B, None);
    let was_on = status & AIE != 0;
    let on = enable.unwrap_or(was_on);
    if !on {
        cmos(STATUS_B, Some(status & !AIE));
    }
    let changed = fields.filter(|&fields| {
        ALARM_REGISTERS.map(|register| cmos(register, None)) != daily_bytes(fields, status)
            || cmos(STATUS_D, None) & DATE_ALARM != 0
    });
    if changed.is_some() {
        cmos(ALARM_REGISTERS[0], Some(NEVER));
    }
    // The flag is set while the interrupt is off too, and is then nobody's match.
    let matched = cmos(STATUS_C, None) & AF != 0 && was_on;
    let mut held = true;
    if let Some(fields) = changed {
        if cmos(STATUS_D, None) & DATE_ALARM != 0 {
            // Intel 300641-004US: bits 7 and 6 are written as 0.
            cmos(STATUS_D, Some(0));
        }
        let bytes = daily_bytes(fields, status);
        for (register, byte) in ALARM_REGISTERS.into_iter().zip(bytes).rev() {
            cmos(register, Some(byte));
        }
        held = ALARM_REGISTERS.map(|register| cmos(register, None)) == bytes;
    }
    if on && held {
        cmos(STATUS_B, Some(status | AIE));
    }
    Programmed { matched, held }
}

/// PL031 TRM, the offsets of the clock's count and of its alarm's registers: the match
/// register, the interrupt mask (bit 0 enables the interrupt), the raw interrupt status,
/// which a match sets whether or not the interrupt is on, and the interrupt clear register.
pub const COUNTER_NOW: usize = 0x000;
pub const COUNTER_MATCH: usize = 0x004;
pub const COUNTER_MASK: usize = 0x010;
pub const COUNTER_STATUS: usize = 0x014;
pub const COUNTER_CLEAR: usize = 0x01c;

/// Change the PL031's alarm: its time, then its interrupt; an absent argument keeps its
/// setting. `pl031` reads a register, or writes it. Returns whether the alarm was on
/// and had matched.
///
/// The clock counts on meanwhile. The status is read once the match register has its
/// new value, from when on the old alarm cannot match, so no match of an alarm that was
/// off is left for the new one. It is cleared only if it was set, so a match that the new
/// alarm has just after the read stays.
///
/// A new alarm that is off has no match to tell of. So before one the match register has the
/// second that has just passed, which does not come again for 136 years, and the status
/// is then the old alarm's alone.
pub fn program_counter(
    pl031: &mut dyn FnMut(usize, Option<u32>) -> u32,
    at: Option<u32>,
    enable: Option<bool>,
) -> bool {
    let was_on = pl031(COUNTER_MASK, None) & 1 != 0;
    let on = enable.unwrap_or(was_on);
    if let Some(at) = at {
        let next = if on { at } else { pl031(COUNTER_NOW, None).wrapping_sub(1) };
        pl031(COUNTER_MATCH, Some(next));
    }
    let matched = pl031(COUNTER_STATUS, None) & 1 != 0;
    if matched {
        pl031(COUNTER_CLEAR, Some(1));
    }
    if let Some(at) = at.filter(|_| !on) {
        pl031(COUNTER_MATCH, Some(at));
    }
    pl031(COUNTER_MASK, Some(u32::from(on)));
    was_on && matched
}

/// The don't-care code in a PC RTC alarm byte: its top two bits set.
const DONT_CARE: u8 = 0xc0;
/// Register B: binary data mode, and 24-hour mode.
const BINARY: u8 = 0x04;
const HOURS_24: u8 = 0x02;
/// The PM flag of a 12-hour hour byte.
const PM: u8 = 0x80;

fn encode(value: u8, status_b: u8) -> u8 {
    if status_b & BINARY != 0 { value } else { (value / 10) << 4 | value % 10 }
}

fn decode(raw: u8, status_b: u8) -> u8 {
    if status_b & BINARY != 0 { raw } else { (raw >> 4) * 10 + (raw & 0x0f) }
}

/// The hour byte for `hour` (0-23) in register B's data and hour modes.
pub fn encode_hour(hour: u8, status_b: u8) -> u8 {
    if status_b & HOURS_24 != 0 {
        return encode(hour, status_b);
    }
    let twelve = if hour % 12 == 0 { 12 } else { hour % 12 };
    encode(twelve, status_b) | if hour >= 12 { PM } else { 0 }
}

fn decode_hour(raw: u8, status_b: u8) -> u8 {
    if status_b & HOURS_24 != 0 {
        return decode(raw, status_b);
    }
    decode(raw & !PM, status_b) % 12 + if raw & PM != 0 { 12 } else { 0 }
}

/// The alarm fields RTC_ALM_SET or RTC_WKALM_SET gives a time-of-day alarm,
/// [second, minute, hour]. RTC_ALM_SET (`wild`) may give -1 for a field the
/// alarm should not compare, the PC RTC's don't-care code, as RTC_ALM_READ
/// reports one.
pub fn daily_fields(tm: &Tm, wild: bool) -> Option<[i32; 3]> {
    let fields = [tm[0], tm[1], tm[2]];
    let limits = [60, 60, 24];
    let valid = fields.iter().zip(limits).all(|(&v, limit)| (0..limit).contains(&v) || (wild && v == -1));
    valid.then_some(fields)
}

/// The PC RTC alarm bytes for `fields` from `daily_fields`, in the clock's
/// own modes; -1 becomes the don't-care code.
pub fn daily_bytes(fields: [i32; 3], status_b: u8) -> [u8; 3] {
    let byte = |value: i32, hour: bool| match value {
        -1 => 0xff,
        v if hour => encode_hour(v as u8, status_b),
        v => encode(v as u8, status_b),
    };
    [byte(fields[0], false), byte(fields[1], false), byte(fields[2], true)]
}

/// struct rtc_time for the PC RTC's alarm bytes [seconds, minutes, hours]:
/// the next time at or after `now` that matches them. A don't-care field
/// reads -1, and then so does the date, which the bytes no longer fix; so
/// does the date when a day-of-month qualifier (`qualified`) restricts it.
pub fn daily_tm(raw: [u8; 3], status_b: u8, qualified: bool, now: u64) -> Tm {
    let wild = |byte: u8| byte & DONT_CARE == DONT_CARE;
    if qualified || raw.iter().any(|&byte| wild(byte)) {
        let field = |i: usize, value: u8| if wild(raw[i]) { -1 } else { i32::from(value) };
        return [
            field(0, decode(raw[0], status_b)), field(1, decode(raw[1], status_b)),
            field(2, decode_hour(raw[2], status_b)), -1, -1, -1, -1, -1, 0,
        ];
    }
    let of_day = u32::from(decode_hour(raw[2], status_b)) * 3600
        + u32::from(decode(raw[1], status_b)) * 60
        + u32::from(decode(raw[0], status_b));
    tm(next_from(now, of_day))
}

/// `/proc/driver/rtc`: the clock's time and date, and the alarm's with whether it is
/// on and whether it has matched. A field of the alarm that matches any value, which
/// `RTC_ALM_READ` gives as -1, is shown as stars.
pub fn report(
    out: &mut impl core::fmt::Write,
    now: &Tm,
    alarm: Option<(&Tm, bool, bool)>,
) -> core::fmt::Result {
    struct Field(i32, usize);
    impl core::fmt::Display for Field {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            let Self(value, width) = *self;
            if value < 0 { write!(f, "{:*<width$}", "") } else { write!(f, "{value:0width$}") }
        }
    }
    let mut moment = |name: &str, tm: &Tm| {
        let [second, minute, hour, day, month, year, ..] = *tm;
        writeln!(out, "{name}_time\t: {}:{}:{}", Field(hour, 2), Field(minute, 2), Field(second, 2))?;
        // struct tm counts months from 0 and years from 1900.
        let (month, year) = (if month < 0 { -1 } else { month + 1 }, if year < 0 { -1 } else { year + 1900 });
        writeln!(out, "{name}_date\t: {}-{}-{}", Field(year, 4), Field(month, 2), Field(day, 2))
    };
    moment("rtc", now)?;
    if let Some((at, on, matched)) = alarm {
        moment("alrm", at)?;
        let yes = |is| if is { "yes" } else { "no" };
        writeln!(out, "alarm_IRQ\t: {}\nalrm_pending\t: {}", yes(on), yes(matched))?;
    }
    out.write_str("24hr\t\t: yes\n")
}
