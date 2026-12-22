//! Whether network time is on: the setting Preferences' Date & Time pane
//! changes and the time client (`ntp_client`) obeys. It lives in
//! `/etc/breenix/network-time`, one word, `on` or `off`. A system without the
//! file, or with anything but `off` in it, keeps network time on, as systems
//! did before the setting existed.

pub const FLAG: &str = "/etc/breenix/network-time";

/// What the flag file's bytes say, absent for a missing or unreadable file.
pub fn enabled(file: Option<&[u8]>) -> bool {
    let Some(file) = file else { return true };
    let word = file
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|line| !line.is_empty() && !line.starts_with(b"#"));
    word != Some(&b"off"[..])
}

/// Whether network time is on now, as the flag file says.
pub fn is_on() -> bool {
    enabled(std::fs::read(FLAG).ok().as_deref())
}
