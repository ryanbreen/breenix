//! Local time as the desktop shows it: the clock in its bar and on the login screen, and the
//! dates in Files and the file picker.
//!
//! The zone is the system's, `/etc/localtime`, read with the code `date` and `ls` use. Without that
//! file it is the one `/etc/desktop-zone` holds, as a `TZ` value: images ship US Eastern time there,
//! and Preferences writes UTC there when UTC is chosen. Without either file it is UTC. A `TZ` in an
//! app's environment does not count here, so the windows and the bar show the same time.

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bu_time::{Timestamp, Zone};

const SYSTEM_ZONE: &str = "/etc/localtime";
const DESKTOP_ZONE: &str = "/etc/desktop-zone";
/// How long a zone is used before the files are read again, so a new one shows without a restart.
const KEEP: Duration = Duration::from_secs(10);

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

/// The zone in use, when its source was read, and how many other zones came before it.
struct Kept {
    read: Instant,
    source: Source,
    zone: Zone,
    changes: u64,
}

impl Kept {
    fn new(source: Source) -> Self {
        Self { read: Instant::now(), zone: source.zone(), source, changes: 0 }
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
    let kept = kept.get_or_insert_with(|| Kept::new(Source::installed()));
    if kept.read.elapsed() >= KEEP {
        kept.renew(Source::installed());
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

fn clock_in(zone: &Zone, secs: i64) -> String {
    let label = written(zone, secs, "%Z");
    let label = if matches!(label.as_str(), "EST" | "EDT") { "ET" } else { &label };
    format!("{} {label}", written(zone, secs, "%H:%M:%S"))
}

/// Seconds east of UTC at `secs` after the epoch. A date in July and one in December can differ.
pub fn offset(secs: i64) -> i64 {
    with_kept(|kept| offset_in(&kept.zone, secs))
}

/// `secs` after the epoch as a clock shows it: `15:42:07 ET`.
pub fn clock(secs: i64) -> String {
    with_kept(|kept| clock_in(&kept.zone, secs))
}

/// Another number once the zone is another, even one with the same offset now: a window that shows
/// dates draws them again then.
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
        assert_eq!((clock_in(&paris, JANUARY), clock_in(&paris, JULY)), ("13:00:00 CET".into(), "14:00:00 CEST".into()));
        assert_eq!((offset_in(&paris, JANUARY), offset_in(&paris, JULY)), (3600, 7200));
        assert_eq!(offset_in(&Source::System(compiled("NST3:30")).zone(), JANUARY), -(3 * 3600 + 1800));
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
        let clocks = |zone: &Zone| (clock_in(zone, JANUARY), clock_in(zone, JULY));

        std::fs::write(&desktop, format!("{EASTERN}\n")).unwrap();
        let mut kept = Kept::new(Source::read(&system, &desktop));
        assert_eq!(clocks(&kept.zone), ("07:00:00 ET".into(), "08:00:00 ET".into()));
        assert_eq!(Source::read(&system, &desktop).session().as_deref(), Some(EASTERN));
        kept.renew(Source::read(&system, &desktop));
        assert_eq!(kept.changes, 0, "the same zone, read again");

        std::fs::write(&desktop, "UTC\n").unwrap();
        kept.renew(Source::read(&system, &desktop));
        assert_eq!(clocks(&kept.zone), ("12:00:00 UTC".into(), "12:00:00 UTC".into()));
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
