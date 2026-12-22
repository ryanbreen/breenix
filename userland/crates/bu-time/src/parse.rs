use super::*;
use Error::Date as Bad;

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}
fn number(s: &str) -> Result<i64> {
    if !digits(s) {
        return Err(Bad);
    }
    s.parse().map_err(|_| Error::Range)
}
fn year(s: &str) -> Result<i64> {
    let n = number(s)?;
    Ok(if s.len() > 2 {
        n
    } else if n < 69 {
        2000 + n
    } else {
        1900 + n
    })
}
fn fraction(s: &str, negative: bool) -> Result<i128> {
    if !digits(s) {
        return Err(Bad);
    }
    let n = s.len().min(9);
    Ok(i128::from(number(&s[..n])?) * 10i128.pow(9 - n as u32)
        + i128::from(negative && s[n..].bytes().any(|b| b != b'0')))
}
fn epoch(s: &str) -> Result<Timestamp> {
    let neg = s.starts_with('-');
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (whole, part) = s.split_once(['.', ',']).unwrap_or((s, "0"));
    let n = i128::from(number(whole)?) * BILLION + fraction(part, neg)?;
    Timestamp::from_nanos(if neg { -n } else { n })
}
fn named(s: &str, names: &[&str]) -> Option<i64> {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(s) || name[..3].eq_ignore_ascii_case(s))
        .map(|i| i as i64)
}
fn month(s: &str) -> Option<i64> {
    if s == "sept" {
        Some(9)
    } else {
        named(s, &MONTHS).map(|m| m + 1)
    }
}
fn weekday_name(s: &str) -> Option<i64> {
    match s {
        "tues" => Some(2),
        "wednes" => Some(3),
        "thur" | "thurs" => Some(4),
        _ => named(s, &DAYS),
    }
}
fn ordinal(s: &str) -> Option<i64> {
    Some(match s {
        "last" => -1,
        "this" => 0,
        "next" | "first" => 1,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        _ => return None,
    })
}
fn zone_hours(s: &str) -> Option<i64> {
    Some(match s {
        "ut" | "utc" | "gmt" | "wet" | "z" => 0,
        "bst" | "west" | "cet" | "met" | "wat" => 1,
        "cest" | "mest" | "eet" | "cat" => 2,
        "eest" | "msk" | "eat" => 3,
        "jst" | "kst" => 9,
        "aest" => 10,
        "aedt" => 11,
        "nzst" => 12,
        "nzdt" => 13,
        "hst" => -10,
        "akst" => -9,
        "akdt" | "pst" => -8,
        "pdt" | "mst" => -7,
        "mdt" | "cst" => -6,
        "cdt" | "est" => -5,
        "edt" | "ast" => -4,
        "adt" => -3,
        _ if s.len() == 1 && (b'a'..=b'i').contains(&s.as_bytes()[0]) => {
            i64::from(s.as_bytes()[0] - b'a' + 1)
        }
        _ if s.len() == 1 && (b'k'..=b'm').contains(&s.as_bytes()[0]) => {
            i64::from(s.as_bytes()[0] - b'k' + 10)
        }
        _ if s.len() == 1 && (b'n'..=b'y').contains(&s.as_bytes()[0]) => {
            -i64::from(s.as_bytes()[0] - b'n' + 1)
        }
        _ => return None,
    })
}
fn tokenize(mut s: &str) -> Result<Vec<String>> {
    let mut tokens = vec![];
    while let Some(c) = s.chars().next() {
        if c.is_ascii_whitespace() {
            s = &s[1..];
            continue;
        }
        if c == '(' {
            let mut depth = 1;
            s = &s[1..];
            while depth > 0 {
                let ch = s.chars().next().ok_or(Bad)?;
                s = &s[ch.len_utf8()..];
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => (),
                }
            }
            continue;
        }
        let n = if c.is_ascii_alphabetic() {
            s.bytes()
                .take_while(|b| b.is_ascii_alphabetic() || *b == b'.')
                .count()
        } else if c.is_ascii_digit() {
            s.bytes().take_while(u8::is_ascii_digit).count()
        } else if "+-:,./".contains(c) {
            1
        } else {
            return Err(Bad);
        };
        let word = &s[..n];
        // A letter between digits may introduce an ISO time, but cannot
        // silently turn a numeric exponent into a military zone.
        if c.is_ascii_digit()
            && s.as_bytes()
                .get(n)
                .is_some_and(|c| c.eq_ignore_ascii_case(&b'e'))
            && s.as_bytes().get(n + 1).is_some_and(u8::is_ascii_digit)
        {
            return Err(Bad);
        }
        tokens.push(if c.is_ascii_alphabetic() {
            word.replace('.', "").to_ascii_lowercase()
        } else {
            word.to_string()
        });
        s = &s[n..]
    }
    Ok(tokens)
}

#[derive(Default)]
struct Items {
    date: Option<(Option<i64>, i64, i64)>,
    clock: Option<(i64, i128)>,
    weekday: Option<(i64, i64)>,
    offset: Option<i64>,
    dst: Option<bool>,
    months: i128,
    days: i128,
    elapsed: i128,
    relative: bool,
}
fn once<T>(field: &mut Option<T>, value: T) -> Result<()> {
    if field.replace(value).is_some() {
        Err(Bad)
    } else {
        Ok(())
    }
}
fn unit(s: &str) -> Option<&str> {
    let s = s.strip_suffix('s').unwrap_or(s);
    matches!(
        s,
        "year"
            | "month"
            | "fortnight"
            | "week"
            | "day"
            | "hour"
            | "minute"
            | "min"
            | "second"
            | "sec"
    )
    .then_some(s)
}
struct Input<'a>(&'a [String]);
impl<'a> Input<'a> {
    fn get(&self, i: usize) -> &'a str {
        self.0.get(i).map_or("", String::as_str)
    }
    fn pop(&mut self) -> Result<&'a str> {
        let (a, b) = self.0.split_first().ok_or(Bad)?;
        self.0 = b;
        Ok(a)
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.get(0) == s {
            self.0 = &self.0[1..];
            true
        } else {
            false
        }
    }
    fn num(&mut self) -> Result<i64> {
        number(self.pop()?)
    }
    fn decimal(&mut self, negative: bool) -> Result<i128> {
        if self.eat(".") || self.eat(",") {
            fraction(self.pop()?, negative)
        } else {
            Ok(0)
        }
    }
    fn zone_number(&mut self) -> Result<i64> {
        let sign = if self.eat("-") {
            -1
        } else if self.eat("+") {
            1
        } else {
            return Err(Bad);
        };
        let s = self.pop()?;
        let n = number(s)?;
        let (h, m) = match s.len() {
            1 | 2 => (n, if self.eat(":") { self.num()? } else { 0 }),
            3 | 4 => (n / 100, n % 100),
            _ => return Err(Bad),
        };
        if h > 24 || m > 59 || h == 24 && m != 0 {
            return Err(Bad);
        }
        Ok(sign * (h * 3600 + m * 60))
    }
    fn relative(&mut self, x: &mut Items) -> Result<bool> {
        let signed = matches!(self.get(0), "+" | "-");
        let mut i = usize::from(signed);
        let n = self.get(i);
        let numeric = digits(n);
        if numeric || ordinal(n).is_some() {
            i += 1
        } else if signed {
            return Ok(false);
        }
        let decimal = numeric && matches!(self.get(i), "." | ",") && digits(self.get(i + 1));
        if decimal {
            i += 2
        }
        let Some(u) = unit(self.get(i)) else {
            return Ok(false);
        };
        let neg = self.eat("-");
        self.eat("+");
        let count = if numeric {
            self.num()?
        } else if let Some(k) = ordinal(n) {
            self.pop()?;
            k
        } else {
            1
        };
        let extra = if decimal {
            if !matches!(u, "second" | "sec") {
                return Err(Bad);
            }
            self.decimal(neg)?
        } else {
            0
        };
        self.pop()?;
        let ago = self.eat("ago");
        if !ago {
            self.eat("hence");
        }
        let sign = if neg ^ ago { -1 } else { 1 };
        let value = i128::from(count) * sign;
        match u {
            "year" => x.months += value * 12,
            "month" => x.months += value,
            "fortnight" => x.days += value * 14,
            "week" => x.days += value * 7,
            "day" => x.days += value,
            "hour" => x.elapsed += value * 3600 * BILLION,
            "minute" | "min" => x.elapsed += value * 60 * BILLION,
            _ => x.elapsed += value * BILLION + extra * sign,
        }
        x.relative = true;
        Ok(true)
    }
    fn time(&mut self, x: &mut Items, hour: i64) -> Result<()> {
        let mut h = hour;
        let mut min = 0;
        let mut sec = 0;
        let mut ns = 0;
        if self.eat(":") {
            min = self.num()?;
            if self.eat(":") {
                sec = self.num()?;
                ns = self.decimal(false)?
            }
        }
        if matches!(self.get(0), "am" | "pm") {
            if !(1..=12).contains(&h) {
                return Err(Bad);
            }
            h = h % 12 + if self.pop()? == "pm" { 12 } else { 0 };
        } else if x.offset.is_none()
            && x.dst.is_none()
            && matches!(self.get(0), "+" | "-")
            && digits(self.get(1))
            && !matches!(self.get(2), "." | ",")
        {
            // A signed integer immediately after a clock belongs to the
            // clock, even if a bare relative unit follows the offset.
            x.offset = Some(self.zone_number()?);
        }
        if h > 23 || min > 59 || sec > 59 {
            return Err(Bad);
        }
        once(&mut x.clock, (h * 3600 + min * 60 + sec, ns))
    }
    fn date(&mut self, x: &mut Items) -> Result<bool> {
        let a = self.get(0);
        if let Some(m) = month(a) {
            self.pop()?;
            let d = self.num()?;
            let y = if self.eat(",") {
                Some(year(self.pop()?)?)
            } else {
                self.optional_year()?
            };
            once(&mut x.date, (y, m, d))?;
        } else if digits(a) {
            let n = number(a)?;
            let b = self.get(1);
            if b == "/" {
                self.pop()?;
                self.pop()?;
                let mid = self.num()?;
                let date = if self.eat("/") {
                    let last = self.pop()?;
                    if a.len() >= 4 {
                        (Some(n), mid, number(last)?)
                    } else {
                        (Some(year(last)?), n, mid)
                    }
                } else {
                    (None, n, mid)
                };
                once(&mut x.date, date)?;
            } else if b == "-" && digits(self.get(2)) && self.get(3) == "-" && digits(self.get(4)) {
                let date = (Some(year(a)?), number(self.get(2))?, number(self.get(4))?);
                self.0 = &self.0[5..];
                once(&mut x.date, date)?;
            } else if let Some(m) = month(self.get(1 + usize::from(b == "-"))) {
                self.pop()?;
                self.eat("-");
                self.pop()?;
                let date = if a.len() >= 4 {
                    self.eat("-");
                    (Some(n), m, self.num()?)
                } else {
                    let y = if self.eat("-") {
                        Some(year(self.pop()?)?)
                    } else {
                        self.optional_year()?
                    };
                    (y, m, n)
                };
                once(&mut x.date, date)?;
            } else {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }
    fn optional_year(&mut self) -> Result<Option<i64>> {
        if digits(self.get(0))
            && !matches!(self.get(1), ":" | "am" | "pm")
            && unit(self.get(1)).is_none()
            && (self.get(0).len() >= 4 || self.get(0).len() == 2)
        {
            Ok(Some(year(self.pop()?)?))
        } else {
            Ok(None)
        }
    }

    fn items(&mut self, z: &Zone, now: i64) -> Result<Items> {
        let mut x = Items::default();
        while !self.0.is_empty() {
            if self.relative(&mut x)? {
                continue;
            }
            let a = self.get(0);
            if matches!(a, "today" | "now" | "tomorrow" | "yesterday") {
                self.pop()?;
                x.relative = true;
                x.days += match a {
                    "tomorrow" => 1,
                    "yesterday" => -1,
                    _ => 0,
                };
                continue;
            }
            let prefix = ordinal(a).is_some() || digits(a);
            if let Some(w) = weekday_name(self.get(usize::from(prefix))) {
                let nth = if prefix {
                    self.pop()?;
                    if digits(a) {
                        number(a)?
                    } else {
                        ordinal(a).unwrap()
                    }
                } else {
                    0
                };
                self.pop()?;
                self.eat(",");
                once(&mut x.weekday, (w, nth))?;
                continue;
            }
            if self.date(&mut x)? {
                continue;
            }
            if a == "t" && x.date.is_some() && self.get(2) == ":" {
                self.pop()?;
                continue;
            }
            if matches!(a, "+" | "-") {
                let off = self.zone_number()?;
                if x.clock.is_none() && x.offset.is_none() {
                    return Err(Bad);
                }
                if let Some(base) = x.offset.as_mut() {
                    *base += off
                } else {
                    x.offset = Some(off)
                }
                continue;
            }
            self.pop()?;
            if digits(a) {
                let n = number(a)?;
                if matches!(self.get(0), ":" | "am" | "pm") {
                    self.time(&mut x, n)?
                } else if let Some((y @ None, _, _)) = &mut x.date {
                    if x.clock.is_some() || a.len() == 4 {
                        *y = Some(year(a)?)
                    } else {
                        self.time(&mut x, n)?
                    }
                } else if a.len() > 4 {
                    once(
                        &mut x.date,
                        (Some(year(&a[..a.len() - 4])?), n / 100 % 100, n % 100),
                    )?
                } else if a.len() <= 2 {
                    self.time(&mut x, n)?
                } else {
                    if n / 100 > 23 || n % 100 > 59 {
                        return Err(Bad);
                    }
                    once(&mut x.clock, (n / 100 * 3600 + n % 100 * 60, 0))?
                }
            } else if matches!(a, "utc" | "ut" | "gmt" | "z") {
                once(&mut x.offset, 0)?;
            } else if let Some(dst) = z.abbreviation(a, now) {
                once(&mut x.dst, dst || self.eat("dst"))?;
            } else if let Some(h) = zone_hours(a) {
                let summer = self.eat("dst");
                once(&mut x.offset, h * 3600 + i64::from(summer) * 3600)?
            } else {
                return Err(Bad);
            }
        }
        if x.dst.is_some() && x.offset.is_some() {
            return Err(Bad);
        }
        Ok(x)
    }
}

impl Items {
    fn resolve(self, z: &Zone, now: Timestamp) -> Result<Timestamp> {
        let base = now.sec + z.at(now.sec).east;
        let today = base.div_euclid(DAY);
        let (cy, cm, cd) = civil(today);
        let (year, m, d) = self.date.unwrap_or((None, cm, cd));
        let y = year.unwrap_or(cy);
        if y > 1_000_002_000 || !(1..=12).contains(&m) || !(1..=length(y, m)).contains(&d) {
            return Err(Bad);
        }
        let mut day = days(y, m, d);
        if let Some((w, n)) = self.weekday.filter(|_| self.date.is_none()) {
            if n > 100_000_000 {
                return Err(Error::Range);
            }
            let delta = (w - weekday(day)).rem_euclid(7);
            let weeks = if n > 0 && delta != 0 { n - 1 } else { n };
            day += delta + weeks * 7;
        }
        let keep = self.date.is_none() && self.weekday.is_none() && self.relative;
        let (clock, nano) = self.clock.unwrap_or(if keep {
            (base.rem_euclid(DAY), i128::from(now.nano))
        } else {
            (0, 0)
        });
        let wall = day * DAY + clock;
        let initial = if let Some(off) = self.offset {
            wall - off
        } else if keep && self.clock.is_none() && self.dst.is_none() {
            now.sec
        } else {
            z.local(wall, self.dst)?
        };
        let sec = if self.months == 0 && self.days == 0 {
            initial
        } else {
            let (y, m, d) = civil(day);
            let month = i128::from(y * 12 + m - 1) + self.months;
            if month.abs() > 13_000_000_000 || self.days.abs() > 400_000_000_000 {
                return Err(Error::Range);
            }
            let month = month as i64;
            let new_day =
                days(month.div_euclid(12), month.rem_euclid(12) + 1, d) + self.days as i64;
            let target = new_day * DAY + clock;
            if self.offset.is_some() || self.dst.is_some() {
                // Preserve the explicit zone's resolved offset across the shift.
                target - (wall - initial)
            } else {
                z.shifted(target)?
            }
        };
        Timestamp::from_nanos(i128::from(sec) * BILLION + nano + self.elapsed)
    }
}
/// Calendar fields before validation, for diagnostics on rejected dates.
pub struct CalendarInput {
    pub date: (i64, i64, i64),
    pub clock: Option<i64>,
}

impl CalendarInput {
    /// Carry excess months and days into the following year or month.
    pub fn normalized(&self) -> Option<(i64, i64, i64)> {
        let (year, month, day) = self.date;
        if year > 1_000_002_000 || month > i32::MAX as i64 || day > i32::MAX as i64 {
            return None;
        }
        let y = year + (month - 1).div_euclid(12);
        Some(civil(days(y, (month - 1).rem_euclid(12) + 1, day)))
    }
}

impl Zone {
    /// Parse the fixed-width calendar syntax for touch -t (year first)
    /// or a date clock-setting operand (year last). Reuse the free-form
    /// parser's year pivot, range checks and zone transition handling.
    pub fn parse_numeric(
        &self,
        input: &str,
        now: Timestamp,
        year_first: bool,
    ) -> Result<Timestamp> {
        let (fields, seconds) = input.split_once('.').unwrap_or((input, "00"));
        if !matches!(fields.len(), 8 | 10 | 12)
            || seconds.len() != 2
            || !digits(fields)
            || !digits(seconds)
        {
            return Err(Bad);
        }
        let (year, date) = if year_first {
            fields.split_at(fields.len() - 8)
        } else {
            let (date, year) = fields.split_at(8);
            (year, date)
        };
        let current;
        let year = if year.is_empty() {
            current = self.format(now, "%Y")?;
            &current
        } else {
            year
        };
        self.parse(
            &format!(
                "{year}-{}-{} {}:{}:{seconds}",
                &date[..2],
                &date[2..4],
                &date[4..6],
                &date[6..]
            ),
            now,
        )
    }

    /// Parse a GNU date input relative to a caller-supplied instant.
    /// A leading TZ="..." changes only the interpretation of this input.
    pub fn parse(&self, input: &str, now: Timestamp) -> Result<Timestamp> {
        self.parse_with_calendar(input, now, |_| {})
    }

    /// Report explicit calendar fields even when resolution fails.
    pub fn parse_with_calendar(
        &self,
        input: &str,
        now: Timestamp,
        report: impl FnOnce(CalendarInput),
    ) -> Result<Timestamp> {
        let s = input.trim();
        let override_zone;
        let (zone, s) = if let Some(rest) = s.strip_prefix("TZ=\"") {
            let (name, body) = rest.split_once('"').ok_or(Bad)?;
            // Use the same UTC fallback as the TZ environment setting.
            override_zone = Self::load(Some(name)).unwrap_or_else(|_| Self::utc());
            (&override_zone, body.trim())
        } else {
            (self, s)
        };
        if let Some(s) = s.strip_prefix('@') {
            return epoch(s);
        }
        let words = tokenize(s)?;
        let items = Input(&words).items(zone, now.sec)?;
        if let Some((Some(y), m, d)) = items.date {
            report(CalendarInput {
                date: (y, m, d),
                clock: items.clock.map(|c| c.0),
            });
        }
        items.resolve(zone, now)
    }
}
