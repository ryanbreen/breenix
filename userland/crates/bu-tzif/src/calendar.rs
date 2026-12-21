use super::{Result, BAD};
pub(super) const MONTHS: [&str; 12] = [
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
pub(super) const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
pub(super) const DAY: i64 = 86400;
pub(super) fn number(s: &str, min: i64, max: i64) -> Result<i64> {
    s.parse()
        .ok()
        .filter(|x| (min..=max).contains(x))
        .ok_or(BAD)
}
pub(super) fn keyword(s: &str, items: &[&str]) -> Result<i64> {
    let mut found = items.iter().enumerate().filter(|(_, word)| {
        word.get(..s.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(s))
    });
    let (i, _) = found.next().ok_or(BAD)?;
    if found.next().is_some() {
        return Err(BAD);
    }
    Ok(i as i64)
}
pub(super) fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}
fn length(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + i64::from(leap(y)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
pub(super) fn midnight(y: i64, m: i64, d: i64) -> i64 {
    let n = y - 1;
    (365 * n + n.div_euclid(4) - n.div_euclid(100) + n.div_euclid(400) - 719162
        + (1..m).map(|i| length(y, i)).sum::<i64>()
        + d
        - 1)
        * DAY
}
pub(super) fn civil(t: i64) -> (i64, i64, i64) {
    let mut y = (t.div_euclid(DAY) + 719162) * 400 / 146097 + 1;
    while midnight(y, 1, 1) > t {
        y -= 1
    }
    while midnight(y + 1, 1, 1) <= t {
        y += 1
    }
    let mut m = 1;
    while m < 12 && midnight(y, m + 1, 1) <= t {
        m += 1
    }
    (y, m, 1 + (t - midnight(y, m, 1)) / DAY)
}
pub(super) fn weekday(t: i64) -> i64 {
    (t.div_euclid(DAY) + 4).rem_euclid(7)
}
#[derive(Clone, Copy)]
pub(super) enum On {
    Exact(i64),
    Last(i64),
    Relative(i64, i64, i64),
}
impl On {
    pub(super) fn parse(s: &str) -> Result<Self> {
        let s = s.to_ascii_lowercase();
        if let Some(d) = s.strip_prefix("last") {
            return Ok(Self::Last(keyword(d, &DAYS)?));
        }
        for (op, dir) in [(">=", 1), ("<=", -1)] {
            if let Some((d, n)) = s.split_once(op) {
                return Ok(Self::Relative(number(n, 1, 31)?, keyword(d, &DAYS)?, dir));
            }
        }
        Ok(Self::Exact(number(&s, 1, 31)?))
    }
    pub(super) fn date(self, y: i64, m: i64) -> i64 {
        let (n, d, dir) = match self {
            Self::Exact(n) => return midnight(y, m, n),
            Self::Last(d) => (length(y, m), d, -1),
            Self::Relative(n, d, dir) => (n, d, dir),
        };
        let t = midnight(y, m, n);
        t + dir * DAY * ((d - weekday(t)) * dir).rem_euclid(7)
    }
}
pub(super) fn clock(s: &str) -> Result<i64> {
    if s == "-" {
        return Ok(0);
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let mut p = s.strip_prefix(['+', '-']).unwrap_or(s).split(':');
    let h = number(p.next().ok_or(BAD)?, 0, 10000)?;
    let m = number(p.next().unwrap_or("0"), 0, 59)?;
    let sec = p.next().unwrap_or("0");
    let (whole, part) = sec.split_once('.').unwrap_or((sec, "0"));
    let mut second = number(whole, 0, 60)?;
    if p.next().is_some() || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD);
    }
    let fraction = part.trim_end_matches('0');
    if fraction > "5" || fraction == "5" && second % 2 == 1 {
        second += 1
    }
    Ok(sign * (h * 3600 + m * 60 + second))
}
pub(super) fn hms(t: i64, sep: &str) -> String {
    let n = t.abs();
    let mut s = format!("{:02}", n / 3600);
    if n % 3600 != 0 || n >= 100 * 3600 {
        s.push_str(&format!("{sep}{:02}", n % 3600 / 60))
    }
    if n % 60 != 0 || n >= 100 * 3600 {
        s.push_str(&format!("{sep}{:02}", n % 60))
    }
    s
}
pub(super) fn numeric(t: i64) -> String {
    format!("{}{}", if t < 0 { '-' } else { '+' }, hms(t, ""))
}
