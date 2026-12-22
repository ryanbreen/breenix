//! One UTF-8 locale, proleptic Gregorian dates and Unix seconds.
//! Callers supply the reference instant. No process-wide TZ changes.
#![forbid(unsafe_code)]
mod format;
mod parse;
mod zone;
pub use format::TimeStyle;
pub use parse::CalendarInput;
pub use zone::Zone;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Error {
    Date,
    Zone,
    Range,
    Style,
    Width,
}
type Result<T> = std::result::Result<T, Error>;
const DAY: i64 = 86400;
const BILLION: i128 = 1_000_000_000;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Seconds are floored, including before 1970.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp {
    sec: i64,
    nano: u32,
}
impl Timestamp {
    pub fn new(sec: i64, nano: u32) -> Result<Self> {
        // Leave room for calendar arithmetic and offsets at both endpoints.
        if sec.unsigned_abs() > 31_556_952_000_000_000 || nano >= 1_000_000_000 {
            return Err(Error::Range);
        }
        Ok(Self { sec, nano })
    }
    pub fn seconds(self) -> i64 {
        self.sec
    }
    pub fn nanoseconds(self) -> u32 {
        self.nano
    }
    fn nanos(self) -> i128 {
        i128::from(self.sec) * BILLION + i128::from(self.nano)
    }
    fn from_nanos(n: i128) -> Result<Self> {
        Self::new(
            n.div_euclid(BILLION).try_into().map_err(|_| Error::Range)?,
            n.rem_euclid(BILLION) as u32,
        )
    }
}
fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}
fn jan(y: i64) -> i64 {
    let n = y - 1;
    365 * n + n.div_euclid(4) - n.div_euclid(100) + n.div_euclid(400) - 719162
}
fn length(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + i64::from(leap(y)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
fn days(y: i64, m: i64, d: i64) -> i64 {
    jan(y) + (1..m).map(|i| length(y, i)).sum::<i64>() + d - 1
}
fn weekday(day: i64) -> i64 {
    (day + 4).rem_euclid(7)
}
fn civil(day: i64) -> (i64, i64, i64) {
    // A Gregorian 400-year cycle contains exactly 146097 days.
    let mut y = 1 + ((day + 719162) * 400).div_euclid(146097);
    while jan(y) > day {
        y -= 1
    }
    while jan(y + 1) <= day {
        y += 1
    }
    let mut d = day - jan(y);
    let mut m = 1;
    while d >= length(y, m) {
        d -= length(y, m);
        m += 1
    }
    (y, m, d + 1)
}
