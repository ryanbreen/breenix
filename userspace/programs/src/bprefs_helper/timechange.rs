//! The date and time changes bprefs-helper makes, and the files it writes for
//! them, as pure functions over bytes. The values written come from the
//! checked values (`timeconf`), not from the request's bytes.
use crate::timeconf::is_comment_or_blank;

/// One date and time change bprefs-helper makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimeChange {
    /// Point /etc/localtime at a zone, or remove it and write the zone's rule
    /// to /etc/desktop-zone.
    Zone(String),
    /// Turn network time on with these servers (an empty list: the
    /// servers DHCP gives), or off.
    NetworkTime { on: bool, servers: Vec<String> },
    /// Set the clock to a local date and time, `YYYY-MM-DD HH:MM:SS`.
    Time(String),
    /// Write the desktop's times with 24 hours, or with 12.
    Hours24(bool),
    /// Make the desktop a light one, or a dark one. It is a line of the file that has the
    /// hours, so it is written as they are.
    Light(bool),
}

impl TimeChange {
    /// What the authentication log names as the change's target: one word.
    pub fn target(&self) -> String {
        match self {
            TimeChange::Zone(name) => name.clone(),
            TimeChange::NetworkTime { on: true, .. } => "on".into(),
            TimeChange::NetworkTime { on: false, .. } => "off".into(),
            TimeChange::Time(text) => text.replace(' ', "T"),
            TimeChange::Hours24(on) => if *on { "24" } else { "12" }.into(),
            TimeChange::Light(on) => if *on { "light" } else { "dark" }.into(),
        }
    }
}

/// bwm.conf's text for a light desktop or a dark one, with its other lines as they were.
pub fn with_appearance(settings: &str, light: bool) -> String {
    let mut text: String = settings.split_inclusive('\n').filter(|line| !line.starts_with("appearance=")).collect();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text + if light { "appearance=light\n" } else { "appearance=dark\n" }
}

/// The network time setting's file for `on`.
pub fn flag_file(on: bool) -> &'static [u8] {
    if on {
        b"on\n"
    } else {
        b"off\n"
    }
}

/// The servers file with its server lines replaced by `servers`, one to a
/// line, where the first one stood (or at the end). Comments and blank lines
/// keep their bytes.
pub fn servers_file(file: &[u8], servers: &[String]) -> Vec<u8> {
    let new: String = servers.iter().map(|s| format!("{s}\n")).collect();
    let mut out = Vec::with_capacity(file.len() + new.len());
    let mut placed = false;
    for line in file.split_inclusive(|&b| b == b'\n') {
        if !is_comment_or_blank(line) {
            if !placed {
                out.extend_from_slice(new.as_bytes());
                placed = true;
            }
            continue;
        }
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    if !placed {
        out.extend_from_slice(new.as_bytes());
    }
    out
}
