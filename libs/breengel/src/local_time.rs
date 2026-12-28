//! Local time as the desktop shows it: the clock in its bar and on the login screen, and the
//! dates in Files and the file picker.
//!
//! The zone is the system's, `/etc/localtime`, read with the code `date` and `ls` use. Without that
//! file it is the one `/etc/desktop-zone` holds, as a `TZ` value: images ship US Eastern time there,
//! and Preferences writes UTC there when UTC is chosen. Without either file it is UTC. A `TZ` in an
//! app's environment does not count here, so the windows and the bar show the same time.
//!
//! Times of day have 12 hours, with AM and PM, unless `clock.24-hour=true` is in bwm.conf, where the
//! desktop keeps its settings. Preferences sets it for the whole desktop, the login screen included.

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bu_time::{Timestamp, Zone};

const SYSTEM_ZONE: &str = "/etc/localtime";
const DESKTOP_ZONE: &str = "/etc/desktop-zone";
/// How long a zone is used before the files are read again, so a new one shows without a restart.
const KEEP: Duration = Duration::from_secs(10);
/// The same for the 24-hour setting: less than the bar's second, so its next tick shows a change.
const KEEP_HOURS: Duration = Duration::from_millis(500);
/// The desktop's settings, under the configuration's root.
const SETTINGS: &str = "etc/bwm.conf";
const HOURS_24: &str = "clock.24-hour=";

/// What names the zone.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    /// `/etc/localtime`: a compiled zone.
    System(Vec<u8>),
    /// `/etc/desktop-zone`, on a system without `/etc/localtime`: a `TZ` value.
    Desktop(String),
}

impl Source {
    fn read(system: &Path, desktop: &Path) -> Self {
        match std::fs::read(system) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Self::Desktop(std::fs::read_to_string(desktop).unwrap_or_default().trim().into())
            }
            file => Self::System(file.unwrap_or_default()),
        }
    }

    fn installed() -> Self {
        Self::read(Path::new(SYSTEM_ZONE), Path::new(DESKTOP_ZONE))
    }

    fn zone(&self) -> Zone {
        match self {
            Self::System(bytes) => Zone::tzif(bytes),
            Self::Desktop(tz) => Zone::load(Some(tz)),
        }
        .unwrap_or_else(|_| Zone::utc())
    }

    /// The `TZ` a session needs for `date` and `ls` to use this zone. They read `/etc/localtime`
    /// themselves, and are in UTC without it.
    fn session(self) -> Option<String> {
        match self {
            Self::Desktop(tz) if !matches!(tz.as_str(), "" | "UTC") => Some(tz),
            _ => None,
        }
    }
}

/// The zone and the 24-hour setting in use, when each was read, and how many others came before.
struct Kept {
    read: Instant,
    source: Source,
    zone: Zone,
    hours_read: Instant,
    hours_24: bool,
    changes: u64,
}

impl Kept {
    fn new(source: Source, hours_24: bool) -> Self {
        let now = Instant::now();
        Self { read: now, zone: source.zone(), source, hours_read: now, hours_24, changes: 0 }
    }

    fn renew_hours(&mut self, hours_24: bool) {
        self.hours_read = Instant::now();
        if hours_24 != self.hours_24 {
            self.hours_24 = hours_24;
            self.changes += 1;
        }
    }

    fn renew(&mut self, source: Source) {
        self.read = Instant::now();
        if source != self.source {
            (self.zone, self.source) = (source.zone(), source);
            self.changes += 1;
        }
    }
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

fn with_kept<T>(take: impl FnOnce(&Kept) -> T) -> T {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = kept.get_or_insert_with(|| Kept::new(Source::installed(), read_hours_24()));
    if kept.read.elapsed() >= KEEP {
        kept.renew(Source::installed());
    }
    if kept.hours_read.elapsed() >= KEEP_HOURS {
        kept.renew_hours(read_hours_24());
    }
    take(kept)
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

fn clock_in(zone: &Zone, secs: i64, seconds: bool, hours_24: bool) -> String {
    let label = written(zone, secs, "%Z");
    let label = if matches!(label.as_str(), "EST" | "EDT") { "ET" } else { &label };
    let second = (secs + offset_in(zone, secs)).rem_euclid(86_400);
    format!("{} {label}", libbui::clock::time_of_day(second, seconds, hours_24))
}

/// Whether `settings`, bwm.conf's text, asks for 24 hours. As in bwm, which names the lines that it
/// passes over in its log, the first line with `true` or `false` counts.
fn asks_24(settings: &str) -> bool {
    settings.lines().filter_map(|line| line.strip_prefix(HOURS_24)).find(|value| matches!(*value, "true" | "false")) == Some("true")
}

/// bwm.conf's text with the 24-hour setting on or off, and its other lines as they were.
pub fn with_hours_24(settings: &str, on: bool) -> String {
    let mut text: String = settings.split_inclusive('\n').filter(|line| !line.starts_with(HOURS_24)).collect();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text + &format!("{HOURS_24}{on}\n")
}

/// Whether the desktop's times have 24 hours, read now.
pub fn read_hours_24() -> bool {
    std::fs::read_to_string(crate::font::config_file(SETTINGS)).is_ok_and(|text| asks_24(&text))
}

/// The same, read at most half a second ago: for what is drawn often.
pub fn hours_24() -> bool {
    with_kept(|kept| kept.hours_24)
}

/// Seconds east of UTC at `secs` after the epoch. A date in July and one in December can differ.
pub fn offset(secs: i64) -> i64 {
    with_kept(|kept| offset_in(&kept.zone, secs))
}

/// `secs` after the epoch as a clock shows it: `3:42:07 PM ET`, or `15:42:07 ET` with 24 hours.
pub fn clock(secs: i64) -> String {
    with_kept(|kept| clock_in(&kept.zone, secs, true, kept.hours_24))
}

/// The same to the minute: `3:42 PM ET`.
pub fn minute(secs: i64) -> String {
    with_kept(|kept| clock_in(&kept.zone, secs, false, kept.hours_24))
}

/// `secs` after the epoch for a file's name, with nothing in it that a share or a Mac refuses
/// there: `Dec 25, 7.32.10 PM`, or `Dec 25, 19.32.10` with 24 hours.
pub fn in_file_name(secs: i64) -> String {
    with_kept(|kept| written(&kept.zone, secs, if kept.hours_24 { "%b %-d, %H.%M.%S" } else { "%b %-d, %-I.%M.%S %p" }))
}

/// Another number once the zone is another, even one with the same offset now, or the 24-hour
/// setting is: a window that shows dates draws them again then.
pub fn zone() -> u64 {
    with_kept(|kept| kept.changes)
}

/// The time now, in seconds after the epoch.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The `TZ` that makes a desktop session's commands show the desktop's time, where they would not
/// without it.
pub fn session_zone() -> Option<String> {
    Source::installed().session()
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
        let paris = Source::System(compiled("CET-1CEST,M3.5.0,M10.5.0/3")).zone();
        let clocks = |hours_24| (clock_in(&paris, JANUARY, true, hours_24), clock_in(&paris, JULY, false, hours_24));
        assert_eq!(clocks(false), ("1:00:00 PM CET".into(), "2:00 PM CEST".into()));
        assert_eq!(clocks(true), ("13:00:00 CET".into(), "14:00 CEST".into()));
        assert_eq!((offset_in(&paris, JANUARY), offset_in(&paris, JULY)), (3600, 7200));
        assert_eq!(offset_in(&Source::System(compiled("NST3:30")).zone(), JANUARY), -(3 * 3600 + 1800));
    }

    #[test]
    fn the_24_hour_setting_reads_back_and_keeps_the_other_lines() {
        assert!(!asks_24("") && !asks_24("clock.visible=true\n"), "12 hours unless it is set");
        // bwm says of the second line that it is passed over, or of the first one that has no usable value.
        for (settings, hours_24) in [("false\nclock.24-hour=true", false), ("true\nclock.24-hour=false", true), ("on\nclock.24-hour=true", true)] {
            assert_eq!(asks_24(&format!("clock.24-hour={settings}\n")), hours_24, "{settings:?}");
        }
        let on = with_hours_24("# mine\nclock.visible=false", true);
        assert_eq!(on, "# mine\nclock.visible=false\nclock.24-hour=true\n");
        let off = with_hours_24(&on, false);
        assert_eq!((asks_24(&on), asks_24(&off)), (true, false));
        assert_eq!(off, "# mine\nclock.visible=false\nclock.24-hour=false\n");

        // Files draws its dates again when `zone()` changes.
        let mut kept = Kept::new(Source::Desktop(String::new()), false);
        for (hours_24, changes) in [(false, 0), (true, 1), (true, 1)] {
            kept.renew_hours(hours_24);
            assert_eq!((kept.hours_24, kept.changes), (hours_24, changes));
        }
    }

    /// A system through its zones: as installed, with UTC chosen in Preferences, with a zone chosen,
    /// and with neither file.
    #[test]
    fn a_system_without_a_zone_file_shows_the_desktop_s_zone_and_utc_once_chosen() {
        const EASTERN: &str = "EST5EDT,M3.2.0,M11.1.0";
        let dir = std::env::temp_dir().join(format!("breengel-local-time-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (system, desktop) = (dir.join("localtime"), dir.join("desktop-zone"));
        let clocks = |zone: &Zone| (clock_in(zone, JANUARY, true, false), clock_in(zone, JULY, true, false));

        std::fs::write(&desktop, format!("{EASTERN}\n")).unwrap();
        let mut kept = Kept::new(Source::read(&system, &desktop), false);
        assert_eq!(clocks(&kept.zone), ("7:00:00 AM ET".into(), "8:00:00 AM ET".into()));
        assert_eq!(Source::read(&system, &desktop).session().as_deref(), Some(EASTERN));
        kept.renew(Source::read(&system, &desktop));
        assert_eq!(kept.changes, 0, "the same zone, read again");

        std::fs::write(&desktop, "UTC\n").unwrap();
        kept.renew(Source::read(&system, &desktop));
        assert_eq!(clocks(&kept.zone), ("12:00:00 PM UTC".into(), "12:00:00 PM UTC".into()));
        assert_eq!((kept.changes, Source::read(&system, &desktop).session()), (1, None));

        // Lima has Eastern's offset in January and not in July.
        for (changes, tz, july) in [(2, EASTERN, -4 * 3600), (3, "PET5", -5 * 3600)] {
            std::fs::write(&system, compiled(tz)).unwrap();
            kept.renew(Source::read(&system, &desktop));
            assert_eq!((kept.changes, offset_in(&kept.zone, JANUARY), offset_in(&kept.zone, JULY)), (changes, -5 * 3600, july));
            assert_eq!(Source::read(&system, &desktop).session(), None);
        }

        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(offset_in(&Source::read(&system, &desktop).zone(), JANUARY), 0);
    }
}
