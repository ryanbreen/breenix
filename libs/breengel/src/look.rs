//! The look the desktop's settings choose, for the toolkit's widgets and the apps: the one that `look=` in
//! bwm.conf names (ruling DEV-543), or else the product's for a dark desktop or for a light one
//! (`appearance=light`). bwm reads the same lines for its chrome and reports a name it does not know; here
//! such a name leaves the look as it is. A window hears of another appearance as `Event::AppearanceChanged`.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// How long the appearance is used before the settings are looked at again.
const KEEP: Duration = Duration::from_millis(250);

/// The value of the first line that `settings` has for `key`.
fn value<'a>(settings: &'a str, key: &str) -> Option<&'a str> {
    settings.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}
fn is_dark(settings: &str) -> bool {
    value(settings, "appearance") != Some("light")
}

/// The appearance in use: when the settings were looked at, which file that was, and how many others came before.
struct Kept {
    looked: Instant,
    file: Option<(SystemTime, u64)>,
    dark: bool,
    changes: u64,
}
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

fn settings() -> String {
    std::fs::read_to_string(crate::font::config_file("etc/bwm.conf")).unwrap_or_default()
}

fn kept<T>(take: impl FnOnce(&Kept) -> T) -> T {
    let file = || std::fs::metadata(crate::font::config_file("etc/bwm.conf")).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = kept.get_or_insert_with(|| Kept { looked: Instant::now(), file: file(), dark: is_dark(&settings()), changes: 0 });
    if kept.looked.elapsed() >= KEEP {
        kept.looked = Instant::now();
        let now = file();
        if now != kept.file {
            kept.file = now;
            let dark = is_dark(&settings());
            kept.changes += u64::from(dark != kept.dark);
            kept.dark = dark;
        }
    }
    take(kept)
}

/// Whether the desktop is a dark one, by what its settings said a quarter of a second ago at most.
pub fn dark() -> bool {
    kept(|kept| kept.dark)
}

/// Another number once the desktop is a light one and was dark, or the other way around.
pub(crate) fn changes() -> u64 {
    kept(|kept| kept.changes)
}

/// Draw with the look that the settings ask for now.
pub(crate) fn follow() {
    let settings = settings();
    libbui::Theme::select(value(&settings, "look").unwrap_or(if dark() { "current" } else { "light" }));
}

/// Select the session's look for this process, if it does not have it yet. A window does this when it is
/// created; an app that sizes or lays itself out by the look first calls it before then.
pub fn apply() {
    static AT: Mutex<Option<u64>> = Mutex::new(None);
    let now = Some(changes());
    let mut at = AT.lock().unwrap_or_else(PoisonError::into_inner);
    if *at != now {
        *at = now;
        follow();
    }
}
