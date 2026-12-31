//! Times that come again, by "CALENDAR EVENTS" of systemd.time(7): `Mon..Fri *-*-* 09:00/30 Europe/Berlin`.
use core::fmt;

use bu_time::{Timestamp, Zone};

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
/// The years that an expression can name.
const YEARS: core::ops::RangeInclusive<i64> = 1970..=2199;
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const LONG_DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
/// A clock that is put forward skips times. So many in a row are looked at.
const SKIPS: usize = 4096;
/// The most items that a list can have.
const ITEMS: usize = 240;

/// A value, or some from one on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    from: i64,
    /// The last one, or none for as far as the field goes.
    to: Option<i64>,
    /// 0 for a value that stands alone.
    step: i64,
}

/// Values of one field. None are all of them.
type Field = Vec<Item>;

#[derive(Clone, Debug)]
enum Place {
    Local,
    Named(String, Box<Zone>),
}

#[derive(Clone, Debug)]
pub struct Calendar {
    /// A bit for each day, from Monday on.
    weekdays: u8,
    year: Field,
    month: Field,
    day: Field,
    /// Days count from the end of the month.
    from_end: bool,
    hour: Field,
    minute: Field,
    /// In microseconds.
    second: Field,
    place: Place,
}

/// A decimal number of seconds in microseconds, rounded.
fn seconds(text: &str) -> Option<i64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let digit = |n: usize| fraction.as_bytes().get(n).map_or(0, |b| i64::from(b - b'0'));
    let micro = (0..6).fold(0, |sum, n| sum * 10 + digit(n)) + i64::from(digit(6) >= 5);
    number(whole)?.checked_mul(SECOND)?.checked_add(micro)
}

fn number(text: &str) -> Option<i64> {
    let fine = (1..=18).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    if fine { text.parse().ok() } else { None }
}

/// The values of one field, which lie between `low` and `high`.
fn field(text: &str, low: i64, high: i64, read: impl Fn(&str) -> Option<i64>) -> Option<Field> {
    if text == "*" { return Some(Vec::new()); }
    let mut items = Vec::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, read(step).filter(|&step| step > 0)?),
            None => (part, 0),
        };
        let (from, to) = match range.split_once("..") {
            Some((from, to)) => (read(from)?, Some(read(to)?)),
            None => (read(range)?, None),
        };
        let fits = |value: i64| (low..=high).contains(&value);
        if !fits(from) || !to.is_none_or(|to| fits(to) && to >= from) || items.len() == ITEMS { return None; }
        // The end is the last value that is met, and what has only one value stands alone.
        let to = to.map(|to| from + (to - from) / step.max(1) * step.max(1)).filter(|&to| to > from);
        let alone = to.is_none() && (step == 0 || range.contains("..") || from + step > high);
        items.push(Item { from, to, step: if alone { 0 } else { step } });
    }
    items.sort();
    items.dedup();
    Some(items)
}

/// The first value from `at` on.
fn next_value(field: &Field, at: i64, high: i64, whole: i64) -> Option<i64> {
    if field.is_empty() {
        let at = at.div_euclid(whole) * whole + if at.rem_euclid(whole) > 0 { whole } else { 0 };
        return (at <= high).then_some(at);
    }
    let first = |item: &Item| {
        if at <= item.from { return (item.from <= high).then_some(item.from); }
        let step = match (item.step, item.to) { (0, None) => return None, (0, Some(_)) => whole, (step, _) => step };
        let value = item.from + (at - item.from + step - 1) / step * step;
        (value <= item.to.unwrap_or(high).min(high)).then_some(value)
    };
    field.iter().filter_map(first).min()
}

/// Days since 1970 of a date of the Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

fn month_length(year: i64, month: i64) -> i64 {
    let (next, first) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    days(next, first, 1) - days(year, month, 1)
}

/// Year, month, and day of a day since 1970.
fn date(day: i64) -> (i64, i64, i64) {
    let day = day + 719_468;
    let era = day.div_euclid(146_097);
    let of_era = day.rem_euclid(146_097);
    let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year + era * 400 + i64::from(month <= 2), month, of_year - (153 * shifted + 2) / 5 + 1)
}

/// What a clock on the wall shows at `at`, in microseconds since 1970 as if the zone were UTC.
fn wall(zone: &Zone, at: i64) -> Option<i64> {
    let second = at.div_euclid(SECOND);
    let text = zone.format(Timestamp::new(second, 0).ok()?, "%Y %m %d %H %M %S").ok()?;
    let mut parts = text.split(' ').map(|part| part.parse::<i64>().ok());
    let mut next = || parts.next().flatten();
    let day = days(next()?, next()?, next()?);
    let time = (next()? * 60 + next()?) * 60 + next()?;
    Some((day * 86_400 + time) * SECOND + at.rem_euclid(SECOND))
}

impl Calendar {
    pub fn parse(text: &str) -> Option<Self> {
        let mut text = text.trim();
        let mut place = Place::Local;
        if let Some((before, last)) = text.rsplit_once(char::is_whitespace) {
            let name = last.starts_with(|c: char| c.is_ascii_alphabetic()) && days_of(last).is_none();
            if name {
                let utc = last.eq_ignore_ascii_case("utc");
                let zone = if utc { Zone::utc() } else { Zone::load(Some(last)).ok().filter(|_| known(last))? };
                place = Place::Named(if utc { "UTC".into() } else { last.into() }, Box::new(zone));
                text = before.trim_end();
            }
        }
        if let Some(second) = text.strip_prefix('@') {
            let at = number(second).filter(|&at| at < days(2200, 1, 1) * 86_400)?;
            let ((year, month, day), time) = (date(at.div_euclid(86_400)), at.rem_euclid(86_400));
            let one = |value| vec![Item { from: value, to: None, step: 0 }];
            return Some(Self {
                weekdays: 0x7f, year: one(year), month: one(month), day: one(day), from_end: false,
                hour: one(time / 3600), minute: one(time / 60 % 60), second: one(time % 60 * SECOND),
                place: Place::Named("UTC".into(), Box::new(Zone::utc())),
            });
        }
        let short = match text.to_ascii_lowercase().as_str() {
            "minutely" => "*-*-* *:*:00",
            "hourly" => "*-*-* *:00:00",
            "daily" => "*-*-* 00:00:00",
            "monthly" => "*-*-01 00:00:00",
            "weekly" => "Mon *-*-* 00:00:00",
            "yearly" | "annually" => "*-01-01 00:00:00",
            "quarterly" => "*-01,04,07,10-01 00:00:00",
            "semiannually" => "*-01,07-01 00:00:00",
            _ => "",
        };
        if !short.is_empty() { text = short; }
        let mut found = Self {
            weekdays: 0x7f, year: Vec::new(), month: Vec::new(), day: Vec::new(), from_end: false,
            hour: Vec::new(), minute: Vec::new(), second: Vec::new(), place,
        };
        let mut words = text.split_ascii_whitespace().peekable();
        words.peek()?;
        if let Some(word) = words.next_if(|word| word.starts_with(|c: char| c.is_ascii_alphabetic())) {
            found.weekdays = days_of(word.strip_suffix(',').unwrap_or(word))?;
        }
        if let Some(word) = words.next_if(|word| word.contains(['-', '~'])) { found.date(word)?; }
        match words.next() {
            Some(word) => found.time(word)?,
            None => {
                let zero = || vec![Item { from: 0, to: None, step: 0 }];
                (found.hour, found.minute, found.second) = (zero(), zero(), zero());
            }
        }
        words.next().is_none().then_some(found)
    }

    fn date(&mut self, word: &str) -> Option<()> {
        self.from_end = word.contains('~');
        let (before, day) = word.rsplit_once(['-', '~'])?;
        let (year, month) = before.split_once('-').unwrap_or(("*", before));
        let of_century = |text: &str| number(text).map(|year| match year {
            0..=69 => year + 2000,
            70..=99 => year + 1900,
            year => year,
        });
        // The step of a year is a number like any other.
        let whole = |text: &str| -> Option<Field> {
            let Some((range, step)) = text.split_once('/').filter(|(range, _)| !range.contains(',')) else {
                return field(text, *YEARS.start(), *YEARS.end(), of_century);
            };
            let mut items = field(range, *YEARS.start(), *YEARS.end(), of_century)?;
            let item = items.first_mut()?;
            item.step = number(step).filter(|&step| step > 0)?;
            Some(items)
        };
        self.year = whole(year)?;
        self.month = field(month, 1, 12, number)?;
        self.day = field(day, 1, 31, number)?;
        Some(())
    }

    fn time(&mut self, word: &str) -> Option<()> {
        let mut parts = word.split(':');
        self.hour = field(parts.next()?, 0, 23, number)?;
        self.minute = field(parts.next()?, 0, 59, number)?;
        self.second = field(parts.next().unwrap_or("0"), 0, MINUTE - 1, seconds)?;
        parts.next().is_none().then_some(())
    }

    /// The first time after `after`. Both are microseconds since 1970, and `local` is the zone of the system.
    pub fn next(&self, after: i64, local: &Zone) -> Option<i64> {
        let zone = match &self.place { Place::Local => local, Place::Named(_, zone) => zone };
        let mut from = wall(zone, after)? + 1;
        for _ in 0..SKIPS {
            let shown = self.next_shown(from)?;
            // The clock is put forward and back between two days. A time that it shows twice comes
            // once, and one that it skips does not come.
            let offsets = [shown - 86_400 * SECOND, shown + 86_400 * SECOND]
                .map(|at| wall(zone, at).map(|wall| wall - at));
            let real = offsets.iter().flatten().map(|offset| shown - offset)
                .filter(|&at| at > after && wall(zone, at) == Some(shown)).min();
            if real.is_some() { return real; }
            from = shown + 1;
        }
        None
    }

    /// The first time from `from` on that the clock on the wall has to show.
    fn next_shown(&self, from: i64) -> Option<i64> {
        let from = from.max(0);
        let day = from.div_euclid(86_400 * SECOND);
        let (year, month, today) = date(day);
        let time = from.rem_euclid(86_400 * SECOND);
        let mut y = year;
        loop {
            y = next_value(&self.year, y, *YEARS.end(), 1)?;
            let mut m = if y == year { month } else { 1 };
            while let Some(found) = next_value(&self.month, m, 12, 1) {
                m = found;
                let mut d = if (y, m) == (year, month) { today } else { 1 };
                while let Some(found) = self.next_day(y, m, d) {
                    d = found;
                    let this = days(y, m, d);
                    if let Some(time) = self.next_time(if this == day { time } else { 0 }) {
                        return Some(this * 86_400 * SECOND + time);
                    }
                    d += 1;
                }
                m += 1;
            }
            y += 1;
        }
    }

    fn next_day(&self, year: i64, month: i64, from: i64) -> Option<i64> {
        let length = month_length(year, month);
        let mut day = from;
        while day <= length {
            // From the end, 1 is the last day, and a step goes on toward it.
            day = if self.from_end && !self.day.is_empty() {
                let first = |item: &Item| {
                    let (start, end) = match (item.to, item.step) {
                        (None, 0) => (item.from, item.from),
                        (None, _) => (item.from, 1),
                        (Some(to), _) => (to, item.from),
                    };
                    let (start, end) = (length + 1 - start, length + 1 - end);
                    let step = item.step.max(1);
                    (0..=(end - start) / step).map(|n| start + n * step).find(|&found| found >= day)
                };
                self.day.iter().filter_map(first).min()?
            } else {
                next_value(&self.day, day, length, 1)?
            };
            // 1970 began on a Thursday.
            let weekday = (days(year, month, day) + 3).rem_euclid(7);
            if self.weekdays >> weekday & 1 == 1 { return Some(day); }
            day += 1;
        }
        None
    }

    fn next_time(&self, from: i64) -> Option<i64> {
        let mut hour = from / (60 * MINUTE);
        let mut minute = from / MINUTE % 60;
        let mut second = from % MINUTE;
        loop {
            let h = next_value(&self.hour, hour, 23, 1)?;
            if h > hour { (minute, second) = (0, 0); }
            hour = h;
            while let Some(m) = next_value(&self.minute, minute, 59, 1) {
                if m > minute { second = 0; }
                minute = m;
                if let Some(s) = next_value(&self.second, second, MINUTE - 1, SECOND) {
                    return Some((hour * 60 + minute) * MINUTE + s);
                }
                (minute, second) = (minute + 1, 0);
            }
            (hour, minute, second) = (hour + 1, 0, 0);
        }
    }
}

/// Whether the system has a zone of this name. One that it lacks would stand for UTC.
fn known(name: &str) -> bool {
    let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b)) && !name.contains("..");
    plain && std::path::Path::new("/usr/share/zoneinfo").join(name).is_file()
}

/// The days of `Mon..Fri,Sun`, a bit each.
fn days_of(text: &str) -> Option<u8> {
    let day = |name: &str| (0..7).find(|&n| [DAYS[n], LONG_DAYS[n]].iter().any(|day| day.eq_ignore_ascii_case(name)));
    text.split(',').try_fold(0, |bits, part| {
        let (from, to) = part.split_once("..").unwrap_or((part, part));
        let (from, to) = (day(from)?, day(to)?);
        (from <= to).then(|| (from..=to).fold(bits, |bits, n| bits | 1 << n))
    })
}

impl fmt::Display for Calendar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.weekdays != 0x7f {
            let mut parts = Vec::new();
            let mut n = 0;
            while n < 7 {
                let end = (n..7).find(|day| self.weekdays >> day & 1 == 0).unwrap_or(7);
                match end - n {
                    0 => {}
                    1 | 2 => parts.extend(DAYS[n..end].iter().map(|day| day.to_string())),
                    _ => parts.push(format!("{}..{}", DAYS[n], DAYS[end - 1])),
                }
                n = end + 1;
            }
            write!(f, "{} ", parts.join(","))?;
        }
        let whole = |field: &Field, width: usize| list(field, |value| format!("{value:0width$}"), |step| step.to_string());
        let second = |value: i64, width: usize| match value % SECOND {
            0 => format!("{:0width$}", value / SECOND),
            micro => format!("{:0width$}.{micro:06}", value / SECOND),
        };
        write!(f, "{}-{}{}{} {}:{}:{}", whole(&self.year, 1), whole(&self.month, 2), if self.from_end { '~' } else { '-' },
            whole(&self.day, 2), whole(&self.hour, 2), whole(&self.minute, 2),
            list(&self.second, |value| second(value, 2), |step| second(step, 1)))?;
        match &self.place { Place::Local => Ok(()), Place::Named(name, _) => write!(f, " {name}") }
    }
}

fn list(field: &Field, value: impl Fn(i64) -> String, step: impl Fn(i64) -> String) -> String {
    if field.is_empty() { return "*".into(); }
    let items = field.iter().map(|item| {
        let mut text = value(item.from);
        if let Some(to) = item.to { text += &format!("..{}", value(to)); }
        if item.step > 0 { text += &format!("/{}", step(item.step)); }
        text
    });
    items.collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> i64 {
        let numbers: Vec<i64> = text.split([' ', '-', ':']).map(|n| n.parse().unwrap()).collect();
        (days(numbers[0], numbers[1], numbers[2]) * 86_400 + (numbers[3] * 60 + numbers[4]) * 60 + numbers[5]) * SECOND
    }

    /// What Debian's systemd-analyze(1) says for each expression: the form that it takes, and the times after the
    /// one that the last `base` line names, in UTC, in New York.
    #[test]
    fn times_as_debian_has_them() {
        // In the macOS and Linux hosts of the tests, as on Breenix, the zones are below /usr/share/zoneinfo.
        let zone = Zone::load(Some("America/New_York")).unwrap();
        let mut base = 0;
        let mut seen = 0;
        for line in include_str!("../tests/calendar.tsv").lines() {
            let mut parts = line.split('\t');
            let (text, form, times) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap_or(""));
            if text == "base" { base = at(form); continue; }
            seen += 1;
            let found = Calendar::parse(text);
            if form == "!" { assert!(found.is_none(), "{text}"); continue; }
            let found = found.unwrap_or_else(|| panic!("{text}"));
            assert_eq!(found.to_string(), form, "{text}");
            assert_eq!(Calendar::parse(form).unwrap().to_string(), form, "{text}");
            if times == "never" { assert_eq!(found.next(base, &zone), None, "{text}"); continue; }
            let mut now = base;
            for time in times.split(',') {
                now = found.next(now, &zone).unwrap_or_else(|| panic!("{text}: nothing after {now}"));
                assert_eq!(now.div_euclid(SECOND) * SECOND, at(time), "{text}: {time}");
            }
        }
        assert!(seen > 70);
    }

    #[test]
    fn no_text_is_a_trouble() {
        let mut seed = 7_u64;
        let mut random = |n: usize| { seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407); (seed >> 33) as usize % n };
        let parts = ["*", "-", ":", "/", "..", ",", "~", " ", "1", "31", "59", "2027", "0", "Mon", "Sun", ".", "UTC", "@", "999999999999999999", "\u{e9}"];
        for _ in 0..20_000 {
            let text: String = (0..random(14)).map(|_| parts[random(parts.len())]).collect();
            if let Some(found) = Calendar::parse(&text) {
                let next = found.next(1_800_000_000 * SECOND, &Zone::utc());
                assert!(next.is_none_or(|next| next > 1_800_000_000 * SECOND), "{text}");
            }
        }
    }
}
