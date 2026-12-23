//! The desktop's clipboard for libbui's text fields, through the window that last had events.

use std::sync::atomic::{AtomicU64, Ordering};

use libbui::clipboard::{connect, Clipboard};

struct Desktop {
    window: AtomicU64,
}

impl Clipboard for Desktop {
    fn get(&self) -> Option<String> {
        let bytes = libclipboard::get(self.window.load(Ordering::Relaxed)).ok()?;
        // Text that is whole is taken as it is, with no second copy of it.
        Some(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
    fn set(&self, text: &str) -> bool {
        libclipboard::set(self.window.load(Ordering::Relaxed), text.as_bytes()).is_ok()
    }
}

static DESKTOP: Desktop = Desktop { window: AtomicU64::new(0) };
static CONNECTION: &dyn Clipboard = &DESKTOP;

/// The window `id` handles events now: a field's Command X, C, and V speak for it.
pub(crate) fn speak_for(id: u64) {
    DESKTOP.window.store(id, Ordering::Relaxed);
    connect(&CONNECTION);
}
