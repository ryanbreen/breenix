//! The Size and Modified columns' text.

use alloc::format;
use alloc::vec::Vec;

/// A size as people read it, in powers of 1000 (`1 byte`, `512 bytes`, `1.2 KB`, `34 KB`,
/// `5.6 MB`, `1.1 GB`): one decimal below ten units, whole units from ten up.
pub fn size(bytes: u64) -> Vec<u8> {
    match bytes {
        0 => b"Zero bytes".to_vec(),
        1 => b"1 byte".to_vec(),
        2..=999 => format!("{bytes} bytes").into_bytes(),
        _ => {
            let mut unit = 0;
            let mut scaled = bytes;
            // Tenths of the unit, rounded half up.
            let mut tenths = bytes;
            while scaled >= 1000 && unit < 4 {
                tenths = (scaled * 10 + 500) / 1000;
                scaled /= 1000;
                unit += 1;
            }
            let name = ["", "KB", "MB", "GB", "TB"][unit];
            if tenths < 100 {
                format!("{}.{} {name}", tenths / 10, tenths % 10).into_bytes()
            } else {
                format!("{} {name}", (tenths + 5) / 10).into_bytes()
            }
        }
    }
}

/// The date and time a file was changed, `secs` after the epoch, in local time (`offset` gives
/// the seconds east of UTC at a time) as of `now`: `Today at 3:42 PM`, `Yesterday at 9:05 AM`,
/// or `Dec 12, 2026 at 3:42 PM`.
pub fn modified(secs: i64, now: i64, offset: fn(i64) -> i64) -> Vec<u8> {
    let local = secs + offset(secs);
    let (day, second) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let today = (now + offset(now)).div_euclid(86_400);
    let hour = second / 3600;
    let minute = second % 3600 / 60;
    let (h12, half) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    let time = format!("{h12}:{minute:02} {half}");
    let text = if day == today {
        format!("Today at {time}")
    } else if day == today - 1 {
        format!("Yesterday at {time}")
    } else {
        let (y, m, d) = civil(day);
        const MONTHS: [&str; 12] =
            ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        format!("{} {d}, {y} at {time}", MONTHS[(m - 1) as usize])
    };
    text.into_bytes()
}

/// The proleptic Gregorian (year, month, day) of `days` after 1970-01-01, by the published
/// days-from-civil inverse (eras of 400 years, March-based years).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_and_dates_read_as_people_write_them() {
        assert_eq!(super::size(0), b"Zero bytes");
        assert_eq!(super::size(999), b"999 bytes");
        assert_eq!(super::size(1_234), b"1.2 KB");
        assert_eq!(super::size(9_960), b"10 KB");
        assert_eq!(super::size(34_400), b"34 KB");
        assert_eq!(super::size(5_600_000), b"5.6 MB");
        // 2026-12-22 15:42 UTC, and the day before.
        let now = 1_797_954_120;
        assert_eq!(super::modified(now, now, |_| 0), b"Today at 3:42 PM");
        assert_eq!(super::modified(now - 86_400, now, |_| 0), b"Yesterday at 3:42 PM");
        assert_eq!(super::modified(0, now, |_| 0), b"Jan 1, 1970 at 12:00 AM");
        // Five hours behind UTC, and four before November 2026: 10:42 AM on the same day.
        let eastern = |secs| if secs < 1_793_512_800 { -4 * 3600 } else { -5 * 3600 };
        let midnight = now - (10 * 3600 + 42 * 60);
        assert_eq!(super::modified(midnight, now, eastern), b"Today at 12:00 AM");
        assert_eq!(super::modified(midnight - 60, now, eastern), b"Yesterday at 11:59 PM");
        // 2026-07-15 16:00 UTC is noon there in summer time, whatever the season now.
        assert_eq!(super::modified(1_784_131_200, now, eastern), b"Jul 15, 2026 at 12:00 PM");
    }
}
