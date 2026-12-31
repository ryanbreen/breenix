//! Spans of time in microseconds, by "PARSING TIME SPANS" of systemd.time(7).

/// A span without an end.
pub const INFINITY: u64 = u64::MAX;
pub const MS: u64 = 1_000;
pub const SECOND: u64 = 1_000_000;
pub const MINUTE: u64 = 60 * SECOND;
const DAY: u64 = 86_400 * SECOND;

const UNITS: [(&[&str], u64); 9] = [
    (&["us", "usec", "\u{b5}s", "\u{3bc}s"], 1),
    (&["ms", "msec"], MS),
    (&["s", "sec", "second", "seconds"], SECOND),
    (&["m", "min", "minute", "minutes"], MINUTE),
    (&["h", "hr", "hour", "hours"], 3_600 * SECOND),
    (&["d", "day", "days"], DAY),
    (&["w", "week", "weeks"], 7 * DAY),
    (&["M", "month", "months"], 2_629_800 * SECOND),
    (&["y", "year", "years"], 31_557_600 * SECOND),
];

/// The span that `text` says. A number without a unit counts `bare` microseconds each.
pub fn parse_in(text: &str, bare: u64) -> Option<u64> {
    let mut rest = text.trim();
    if rest == "infinity" { return Some(INFINITY); }
    if rest.is_empty() { return None; }
    let mut sum: u64 = 0;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let (whole, mut after) = rest.split_at(end);
        let mut fraction = "";
        if let Some(tail) = after.strip_prefix('.') {
            let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
            (fraction, after) = tail.split_at(end);
            if fraction.is_empty() { return None; }
        }
        if whole.is_empty() && fraction.is_empty() { return None; }
        let after = after.trim_start();
        let end = after.find(|c: char| !c.is_alphabetic()).unwrap_or(after.len());
        let (name, tail) = after.split_at(end);
        let unit = if name.is_empty() { bare } else { UNITS.iter().find(|(names, _)| names.contains(&name))?.1 };
        let whole: u64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
        sum = sum.checked_add(whole.checked_mul(unit)?)?;
        let mut place = unit;
        for digit in fraction.bytes() {
            place /= 10;
            sum = sum.checked_add(place * u64::from(digit - b'0'))?;
        }
        rest = tail.trim_start();
    }
    (sum != INFINITY).then_some(sum)
}

/// The span that `text` says, where a number alone means seconds.
pub fn parse(text: &str) -> Option<u64> {
    parse_in(text, SECOND)
}

/// The span as systemctl(1) shows it, as `1min 30s`.
pub fn show(span: u64) -> String {
    if span == INFINITY { return "infinity".into(); }
    if span == 0 { return "0".into(); }
    let mut left = span;
    let mut out = Vec::new();
    for (names, unit) in UNITS.iter().rev() {
        if left < *unit { continue; }
        let name = match names[0] { "m" => "min", "M" => "month", name => name };
        let (count, below) = (left / unit, left % unit);
        // From a second down, what is left is a fraction of the last unit.
        if *unit <= SECOND && below > 0 {
            let digits = if *unit == SECOND { 6 } else { 3 };
            out.push(format!("{count}.{below:0digits$}{name}"));
            break;
        }
        out.push(format!("{count}{name}"));
        left = below;
        if left == 0 { break; }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_as_debian_reads_and_shows_them() {
        for (text, span, shown) in [
            ("5", 5_000_000, "5s"), ("1h 30min", 5_400_000_000, "1h 30min"), ("2h30m", 9_000_000_000, "2h 30min"),
            ("100ms", 100_000, "100ms"), ("1.5s", 1_500_000, "1.500000s"), ("1y 2month", 36_817_200_000_000, "1y 2month"),
            ("1M", 2_629_800_000_000, "1month"), ("1w3d", 864_000_000_000, "1w 3d"), ("infinity", INFINITY, "infinity"),
            ("5 s", 5_000_000, "5s"), ("1us", 1, "1us"), ("55s500ms", 55_500_000, "55.500000s"),
            ("300ms20s 5day", 432_020_300_000, "5d 20.300000s"), ("0", 0, "0"), ("1hr", 3_600_000_000, "1h"),
            ("2months", 5_259_600_000_000, "2month"), ("1.5h", 5_400_000_000, "1h 30min"), ("5 min 3", 303_000_000, "5min 3s"),
            (" 7", 7_000_000, "7s"), ("1 2 3", 6_000_000, "6s"), ("0.0001ms", 0, "0"), ("3\u{b5}s", 3, "3us"),
            (".5s", 500_000, "500ms"),
        ] {
            assert_eq!(parse(text), Some(span), "{text}");
            assert_eq!(show(span), shown, "{text}");
        }
        for text in ["", "3 foo", "-1", "1e3", "99999999999999y", "infinity 1", "5.s", ".", "s"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
