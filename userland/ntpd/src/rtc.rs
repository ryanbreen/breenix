//! Keep the battery clock with the system clock after each step, so the next
//! boot starts close. rtc(4) keeps UTC as broken-down time with whole seconds,
//! so the write waits for the system clock's next second edge.
use std::{fs::OpenOptions, io, os::fd::AsFd, path::Path, time::Duration};

/// Seconds since the epoch as rtc(4) broken-down UTC: second, minute, hour,
/// day of the month, month from 0, year since 1900, weekday from Sunday,
/// day of the year from 0, and the daylight flag, cleared.
pub(super) fn calendar(seconds: i64) -> Option<bu_sys::klog::RtcTime> {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Civil date from a day count, in 400-year eras starting on 1 March
    // (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    const BEFORE: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let yday = BEFORE[month as usize - 1] + day - 1 + i64::from(leap && month > 2);
    let field = |v: i64| i32::try_from(v).ok();
    Some([
        field(time % 60)?,
        field(time / 60 % 60)?,
        field(time / 3600)?,
        field(day)?,
        field(month - 1)?,
        field(year - 1900)?,
        // 1 January 1970 was a Thursday.
        field((days + 4).rem_euclid(7))?,
        field(yday)?,
        0,
    ])
}

/// Write the next whole second of the system clock to `device`. On a host
/// without that device, the write is skipped.
pub(super) fn write(device: &Path) -> io::Result<()> {
    let file = match OpenOptions::new().write(true).open(device) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    std::thread::sleep(Duration::from_nanos(u64::from(
        1_000_000_000 - now.subsec_nanos(),
    )));
    let second = i64::try_from(now.as_secs()).map_err(io::Error::other)? + 1;
    let value = calendar(second).ok_or_else(|| io::Error::other("time out of the RTC's range"))?;
    bu_sys::klog::rtc_set(file.as_fd(), &value)
}

#[test]
fn calendar_dates() {
    // The epoch, a leap day, the day after it, and the last second of 2099.
    assert_eq!(calendar(0), Some([0, 0, 0, 1, 0, 70, 4, 0, 0]));
    assert_eq!(calendar(951_782_400), Some([0, 0, 0, 29, 1, 100, 2, 59, 0]));
    assert_eq!(
        calendar(951_868_799 + 1),
        Some([0, 0, 0, 1, 2, 100, 3, 60, 0])
    );
    assert_eq!(
        calendar(4_102_444_799),
        Some([59, 59, 23, 31, 11, 199, 4, 364, 0])
    );
    assert_eq!(calendar(-1), Some([59, 59, 23, 31, 11, 69, 3, 364, 0]));
}
