//! What Preferences and bprefs-helper share about the date and time settings,
//! as pure functions over bytes: the checks on a time zone name, a list of
//! time servers, and a local date and time, and the files they concern. Both
//! sides use the same checks, so the window refuses what the helper would
//! refuse. The helper's rewrites are in `timechange.rs`; the pane's readers
//! are in `bprefs/datetime.rs`.

/// The compiled time zones a zone name names.
pub const ZONEINFO: &str = "/usr/share/zoneinfo";
/// The system's zone: a link into `ZONEINFO`, or no file for UTC.
pub const LOCALTIME: &str = "/etc/localtime";
/// The site's time servers, which the time client reads (one or more names
/// per line; `#` starts a comment line).
pub const SNTP_SERVERS: &str = "/etc/breenix/sntp-servers";
/// The zone of a system without either file.
pub const UTC: &str = "UTC";
/// The zones a system has without a compiled file, each with the `TZ` value /etc/desktop-zone holds
/// for it. Images ship with the last.
pub const RULES: [(&str, &str); 2] = [(UTC, UTC), ("America/New_York", "EST5EDT,M3.2.0,M11.1.0")];
/// The longest zone name taken (the longest IANA name is 32 bytes).
pub const MAX_ZONE: usize = 128;
/// The most time servers the pane writes.
pub const MAX_TIME_SERVERS: usize = 4;
/// The longest server name (a DNS name's limit).
pub const MAX_SERVER: usize = 253;
/// The longest server list on the wire: four names and their separators.
pub const MAX_SERVERS_TEXT: usize = MAX_TIME_SERVERS * (MAX_SERVER + 1);
/// The length of a date and time as `YYYY-MM-DD HH:MM:SS`.
pub const TIME_TEXT: usize = 19;

/// A zone name the helper may look up under `ZONEINFO`: `UTC`, or a relative
/// path of portable characters whose parts are neither empty nor start with
/// a dot, so it cannot leave the directory or name a hidden file.
pub fn zone_name(field: &[u8]) -> Result<&str, &'static str> {
    const BAD: &str = "a time zone is a name under /usr/share/zoneinfo, such as Europe/Paris, or UTC";
    let portable = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'.' | b'/');
    if field.is_empty() || field.len() > MAX_ZONE || !field.iter().all(portable) || field[0] == b'-' {
        return Err(BAD);
    }
    if !field.split(|&b| b == b'/').all(|part| !part.is_empty() && part[0] != b'.') {
        return Err(BAD);
    }
    // Checked above: ASCII only.
    std::str::from_utf8(field).map_err(|_| BAD)
}

/// One time server: a DNS name or an IPv4 address, as dot-separated labels
/// of letters, digits, and hyphens that do not start or end with a hyphen.
fn server(word: &str) -> bool {
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    !word.is_empty() && word.len() <= MAX_SERVER && word.split('.').all(label)
}

/// Time servers separated by spaces or commas: up to four names or IPv4
/// addresses, each listed once. An empty list leaves the time client the
/// servers DHCP gives.
pub fn servers(field: &[u8]) -> Result<Vec<String>, &'static str> {
    if field.len() > MAX_SERVERS_TEXT {
        return Err("at most four time servers");
    }
    let text = std::str::from_utf8(field).map_err(|_| "a time server is a host name or an IPv4 address")?;
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
        if !server(word) {
            return Err("a time server is a host name or an IPv4 address");
        }
        if out.iter().any(|s| s.eq_ignore_ascii_case(word)) {
            return Err("a time server is listed twice");
        }
        out.push(word.to_string());
    }
    if out.len() > MAX_TIME_SERVERS {
        return Err("at most four time servers");
    }
    Ok(out)
}

fn leap(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in(year: u32, month: u32) -> u32 {
    match month {
        2 if leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A local date and time as `YYYY-MM-DD HH:MM` or `YYYY-MM-DD HH:MM:SS` (a
/// `T` may stand for the space), in the years 2000 to 2099, written back as
/// `YYYY-MM-DD HH:MM:SS`, the form `date -s` reads in the system's zone. With
/// AM or PM after it, the hour is 1 to 12, in one digit or two.
pub fn local_time(field: &[u8]) -> Result<String, &'static str> {
    const BAD: &str = "enter the date and time as YYYY-MM-DD HH:MM:SS, in the years 2000 to 2099";
    let mut b = std::str::from_utf8(field).map_err(|_| BAD)?.trim().as_bytes().to_vec();
    let half = [b"AM", b"PM"].iter().position(|half| b.len() > 2 && b[b.len() - 2..].eq_ignore_ascii_case(*half));
    if half.is_some() {
        b.truncate(b.len() - 2);
        b.truncate(b.trim_ascii_end().len());
        if b.get(12) == Some(&b':') {
            b.insert(11, b'0');
        }
    }
    if !(b.len() == 16 || b.len() == TIME_TEXT) || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b' ' | b'T') || b[13] != b':' || (b.len() == TIME_TEXT && b[16] != b':') {
        return Err(BAD);
    }
    let number = |at: usize, len: usize| -> Result<u32, &'static str> {
        let digits = &b[at..at + len];
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err(BAD);
        }
        Ok(digits.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
    };
    let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
    let (hour, minute) = (number(11, 2)?, number(14, 2)?);
    let hour = match half {
        None => hour,
        Some(half) if (1..=12).contains(&hour) => hour % 12 + 12 * half as u32,
        Some(_) => return Err(BAD),
    };
    let second = if b.len() == TIME_TEXT { number(17, 2)? } else { 0 };
    if !(2000..=2099).contains(&year) || !(1..=12).contains(&month) || day == 0 || day > days_in(year, month) || hour > 23 || minute > 59 || second > 59 {
        return Err(BAD);
    }
    Ok(format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"))
}

/// Whether a line of the servers file is a comment or blank, as the time
/// client reads it.
pub fn is_comment_or_blank(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii();
    trimmed.is_empty() || trimmed.starts_with(b"#")
}
