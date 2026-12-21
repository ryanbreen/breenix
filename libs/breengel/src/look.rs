//! The look the desktop's settings choose (`look=` in bwm.conf, ruling DEV-543), for the
//! toolkit's widgets and the apps. bwm reads the same line for its chrome and reports a name
//! it does not know; here such a name leaves the product's look in place.

/// The look `settings` names.
fn named(settings: &str) -> Option<&str> {
    settings.lines().find_map(|line| line.strip_prefix("look="))
}

/// Select the session's look for this process, once. A window does this when it is created; an app
/// that sizes or lays itself out by the look first calls it before then.
pub fn apply() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Ok(settings) = std::fs::read_to_string(crate::font::config_file("etc/bwm.conf")) {
            if let Some(name) = named(&settings) { libbui::Theme::select(name); }
        }
    });
}
