//! HTTP dates (RFC 9110 section 5.6.7). Reading follows the tolerant rules
//! that RFC 6265 section 5.1.1 gives for cookies, which also cover the older
//! forms. Every date is in UTC.

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

/// Days since 1970-01-01 in the Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    // Count years from March, so the leap day ends one.
    let year = if month > 2 { year } else { year - 1 };
    let shifted = (month + 9) % 12;
    365 * year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + (153 * shifted + 2) / 5
        + day
        - 719_469
}

/// Seconds since 1970, or None when the text is not a date with a time.
pub fn parse(text: &[u8]) -> Option<i64> {
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b':';
    for token in text.split(|b| !word(b)).filter(|t| !t.is_empty()) {
        let token = std::str::from_utf8(token).ok()?;
        let digits = token.bytes().take_while(u8::is_ascii_digit).count();
        let number = || token[..digits].parse::<i64>().ok();
        if time.is_none() && token.contains(':') {
            let mut parts = token.split(':').map(str::parse::<i64>);
            let (h, m) = (parts.next()?.ok()?, parts.next()?.ok()?);
            let s = parts.next().unwrap_or(Ok(0)).ok()?;
            if h > 23 || m > 59 || s > 60 || h.min(m).min(s) < 0 {
                return None;
            }
            time = Some(h * 3600 + m * 60 + s);
        } else if day.is_none() && matches!(digits, 1 | 2) {
            day = number();
        } else if month.is_none() && digits == 0 {
            let name = token.get(..3).unwrap_or_default();
            month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name));
        } else if year.is_none() && matches!(digits, 2 | 4) {
            year = number().map(|y| match y {
                0..=69 if digits == 2 => y + 2000,
                70..=99 if digits == 2 => y + 1900,
                _ => y,
            });
        }
    }
    let (year, month, day) = (year?, month? as i64 + 1, day?);
    if year < 1601 || !(1..=31).contains(&day) {
        return None;
    }
    Some(days(year, month, day) * 86400 + time?)
}

/// The preferred form, as in `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn format(seconds: i64) -> String {
    let date = seconds.div_euclid(86400);
    let time = seconds.rem_euclid(86400);
    // Years of 365 days give a first guess to correct.
    let mut year = 1970 + date.div_euclid(365);
    while days(year, 1, 1) > date {
        year -= 1;
    }
    while days(year + 1, 1, 1) <= date {
        year += 1;
    }
    let month = (1..=12).rev().find(|m| days(year, *m, 1) <= date);
    let month = month.unwrap_or(1);
    format!(
        "{}, {:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS[date.rem_euclid(7) as usize],
        date - days(year, month, 1) + 1,
        MONTHS[month as usize - 1],
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

#[test]
fn forms() {
    // RFC 9110 section 5.6.7, and the cookie form with hyphens.
    for text in [
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "Sun, 06-Nov-1994 08:49:37 GMT",
    ] {
        assert_eq!(parse(text.as_bytes()), Some(784_111_777), "{text}");
    }
    for bad in [
        "",
        "0",
        "Nov 1994",
        "Sun, 06 Nov 1994",
        "32 Nov 1994 00:00:00",
        "1 Nov 1994 24:00:00",
    ] {
        assert_eq!(parse(bad.as_bytes()), None, "{bad}");
    }
    for seconds in [
        0,
        784_111_777,
        951_782_400,
        1_767_323_045,
        4_102_444_799,
        4_102_444_800,
        -1,
    ] {
        assert_eq!(
            parse(format(seconds).as_bytes()),
            Some(seconds),
            "{}",
            format(seconds)
        );
    }
    assert_eq!(format(951_782_400), "Tue, 29 Feb 2000 00:00:00 GMT");
    assert_eq!(format(1_798_761_599), "Thu, 31 Dec 2026 23:59:59 GMT");
}
