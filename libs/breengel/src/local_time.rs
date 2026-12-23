//! Local time as the desktop shows it: the clock in its bar and on the login screen, and the
//! dates in Files and the file picker.
//!
//! The zone is the system's, `/etc/localtime`, read with the code `date` and `ls` use. A system
//! without that file shows US Eastern time. A `TZ` in an app's environment does not count here, so
//! the windows and the bar show the same time.

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bu_time::{Timestamp, Zone};

const SYSTEM_ZONE: &str = "/etc/localtime";
/// The zone of a system without `/etc/localtime`, as a `TZ` value.
const DEFAULT_ZONE: &str = "EST5EDT,M3.2.0,M11.1.0";
/// How long a zone is used before the file is read again, so a new one shows without a restart.
const KEEP: Duration = Duration::from_secs(10);

static ZONE: Mutex<Option<(Instant, Zone)>> = Mutex::new(None);

fn zone_of(file: io::Result<Vec<u8>>) -> Zone {
    file.ok().and_then(|bytes| Zone::tzif(&bytes).ok())
        .or_else(|| Zone::posix(DEFAULT_ZONE).ok())
        .unwrap_or_else(Zone::utc)
}

fn with_zone<T>(take: impl FnOnce(&Zone) -> T) -> T {
    let mut kept = ZONE.lock().unwrap_or_else(PoisonError::into_inner);
    if kept.as_ref().is_some_and(|(read, _)| read.elapsed() >= KEEP) {
        *kept = None;
    }
    let (_, zone) = kept.get_or_insert_with(|| (Instant::now(), zone_of(std::fs::read(SYSTEM_ZONE))));
    take(zone)
}

/// `secs` after the epoch in `zone`, in one of `date`'s formats; empty outside the calendar.
fn written(zone: &Zone, secs: i64, format: &str) -> String {
    Timestamp::new(secs, 0).and_then(|t| zone.format(t, format)).unwrap_or_default()
}

fn offset_in(zone: &Zone, secs: i64) -> i64 {
    // "+HH:MM:SS"
    let text = written(zone, secs, "%::z");
    let east = text.get(1..).unwrap_or("").split(':').fold(0, |sum, part| sum * 60 + part.parse::<i64>().unwrap_or(0));
    if text.starts_with('-') { -east } else { east }
}

fn clock_in(zone: &Zone, secs: i64) -> String {
    let label = written(zone, secs, "%Z");
    let label = if matches!(label.as_str(), "EST" | "EDT") { "ET" } else { &label };
    format!("{} {label}", written(zone, secs, "%H:%M:%S"))
}

/// Seconds east of UTC at `secs` after the epoch. A date in July and one in December can differ.
pub fn offset(secs: i64) -> i64 {
    with_zone(|zone| offset_in(zone, secs))
}

/// `secs` after the epoch as a clock shows it: `15:42:07 ET`.
pub fn clock(secs: i64) -> String {
    with_zone(|zone| clock_in(zone, secs))
}

/// The time now, in seconds after the epoch.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The `TZ` that makes a desktop session's commands show the desktop's time, on a system without
/// `/etc/localtime`. `date` and `ls` read that file where it exists.
pub fn session_zone() -> Option<&'static str> {
    (!Path::new(SYSTEM_ZONE).exists()).then_some(DEFAULT_ZONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-15 and 2026-07-15, each 12:00:00 UTC.
    const JANUARY: i64 = 1_768_478_400;
    const JULY: i64 = 1_784_116_800;

    /// A compiled zone with no changes of its own, only the rule `tz` (RFC 9636).
    fn compiled(tz: &str) -> Vec<u8> {
        let mut file = Vec::new();
        for _ in 0..2 {
            file.extend_from_slice(b"TZif2");
            file.extend_from_slice(&[0; 15]);
            for count in [0u32, 0, 0, 0, 1, 4] {
                file.extend_from_slice(&count.to_be_bytes());
            }
            file.extend_from_slice(&[0; 6]);
            file.extend_from_slice(b"UTC\0");
        }
        file.extend_from_slice(format!("\n{tz}\n").as_bytes());
        file
    }

    #[test]
    fn the_system_s_zone_sets_the_clock_and_the_offset_of_each_date() {
        let paris = zone_of(Ok(compiled("CET-1CEST,M3.5.0,M10.5.0/3")));
        assert_eq!((clock_in(&paris, JANUARY), clock_in(&paris, JULY)), ("13:00:00 CET".into(), "14:00:00 CEST".into()));
        assert_eq!((offset_in(&paris, JANUARY), offset_in(&paris, JULY)), (3600, 7200));

        let none = zone_of(Err(io::ErrorKind::NotFound.into()));
        assert_eq!((clock_in(&none, JANUARY), clock_in(&none, JULY)), ("07:00:00 ET".into(), "08:00:00 ET".into()));
        assert_eq!((offset_in(&none, JANUARY), offset_in(&none, JULY)), (-5 * 3600, -4 * 3600));
        assert_eq!(offset_in(&zone_of(Ok(compiled("NST3:30"))), JANUARY), -(3 * 3600 + 1800));
    }
}
