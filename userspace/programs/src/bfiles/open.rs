//! Which app opens a file: drawings, and pictures that Gus Kit can read, open in Gus Kit, text
//! opens in the pager in a Terminal window, and a program runs in a Terminal window.

use libbui::widget::file_browser::{Entry, Kind};

pub const GUS_KIT: &str = "/usr/bin/guskit";
pub const TERMINAL: &str = "/usr/bin/bterm";
pub const PAGER: &str = "/usr/bin/less";

/// The argument vector that opens `path`, or why no app opens it.
pub fn command(path: &str, entry: &Entry) -> Result<Vec<String>, String> {
    let name = String::from_utf8_lossy(&entry.name);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match entry.kind() {
        Kind::Folder => Err(format!("\u{201c}{name}\u{201d} is a folder.")),
        Kind::Image if matches!(ext.as_str(), "gus" | "png" | "bmp") => Ok(vec![GUS_KIT.into(), path.into()]),
        Kind::Image => Err(format!("Gus Kit opens drawings, and PNG and BMP pictures; \u{201c}{name}\u{201d} is a {} picture.", ext.to_ascii_uppercase())),
        Kind::Text => Ok(vec![TERMINAL.into(), "-e".into(), PAGER.into(), path.into()]),
        Kind::Program => Ok(vec![TERMINAL.into(), "-e".into(), path.into()]),
        Kind::Other if entry.size == 0 => Ok(vec![TERMINAL.into(), "-e".into(), PAGER.into(), path.into()]),
        Kind::Other => Err(format!("There is no app that opens \u{201c}{name}\u{201d}.")),
    }
}

/// The kind of item, in words, for Get Info.
pub fn describe(entry: &Entry) -> &'static str {
    match entry.kind() {
        Kind::Folder => "Folder",
        Kind::Image if entry.name.to_ascii_lowercase().ends_with(b".gus") => "Gus Kit drawing",
        Kind::Image => "Picture",
        Kind::Text => "Text document",
        Kind::Program => "Program",
        Kind::Other => "Document",
    }
}
