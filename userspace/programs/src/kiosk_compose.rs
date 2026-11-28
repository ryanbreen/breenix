//! Placement and damage composition for the automatic kiosk.
use super::{abi, custody, window, Kiosk};

pub(super) fn place_session_windows() -> Result<(), libbreenix::error::Error> {
    let mut infos = vec![abi::WinInfo::default(); 64];
    loop {
        let count = window::list(&mut infos)?;
        if count > infos.len() {
            infos.resize(count, abi::WinInfo::default());
            continue;
        }
        for info in &infos[..count] {
            // Ordinary kiosk callers place their own windows. Session callers
            // launch apps without a placement command; show each new window once.
            if info.flags & abi::win_flags::REGISTERED != 0
                && info.flags & (abi::win_flags::VISIBLE | abi::win_flags::MINIMIZED) == 0
            {
                window::set_geometry(info.id, 0, 0, 0, abi::geometry_flags::VISIBLE)?;
            }
        }
        return Ok(());
    }
}

pub(super) fn compose_damage(kiosk: &mut Kiosk) {
    if kiosk.session && place_session_windows().is_err() { return; }
    // Automatic composition takes display custody once some window is visible with a commit.
    if kiosk.compositor.is_none() {
        let mut infos = vec![abi::WinInfo::default(); 64];
        let shown = window::list(&mut infos).is_ok_and(|n| {
            infos.iter().take(n.min(infos.len())).any(|i| i.flags & abi::win_flags::VISIBLE != 0 && i.commit_id != 0)
        });
        if !shown {
            return;
        }
    }
    custody();
    let Ok(c) = kiosk.compositor() else { return };
    let Ok(mut c) = c.lock() else { return };
    if c.pending() == Ok(true) {
        if let Ok(frame) = c.compose() {
            kiosk.last = frame.serial;
        }
    }
}
