//! Whether anything of a window can be seen, by what the compositor says of it.
use libbreenix::error::Error;
use libbreenix::window::abi::{win_flags, Plain, WinInfo};

/// Whether window `id` is minimized, or shows nothing on the screen. `list` fills a buffer with
/// the desktop's windows and returns how many there are, which can be more than the buffer
/// holds. A window that it does not have shows.
pub fn hidden(id: u64, mut list: impl FnMut(&mut [WinInfo]) -> Result<usize, Error>) -> Result<bool, Error> {
    let mut windows = vec![WinInfo::ZERO; 32];
    loop {
        let total = list(&mut windows)?;
        if let Some(own) = windows.iter().take(total).find(|w| w.id == id) {
            let shown = own.flags & (win_flags::VISIBLE | win_flags::MINIMIZED | win_flags::COVERED);
            return Ok(shown != win_flags::VISIBLE);
        }
        if total <= windows.len() { return Ok(false); }
        windows = vec![WinInfo::ZERO; total + 8];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_hidden_by_its_own_flags_however_many_windows_there_are() {
        let look = |id, windows: &[WinInfo]| hidden(id, |out| {
            let n = out.len().min(windows.len());
            out[..n].copy_from_slice(&windows[..n]);
            Ok(windows.len())
        }).unwrap();
        let shown = win_flags::REGISTERED | win_flags::VISIBLE;
        for count in [1, 32, 33, 64, 65, 200] {
            let mut windows: Vec<_> = (1..=count).map(|id| WinInfo { id, flags: shown, ..WinInfo::ZERO }).collect();
            let own = windows.len() - 1;
            assert!(!look(count, &windows));
            assert!(!look(count + 1, &windows), "a window that is not listed shows");
            for flags in [win_flags::REGISTERED | win_flags::MINIMIZED, shown | win_flags::COVERED] {
                windows[own].flags = flags;
                assert!(look(count, &windows), "{count} windows, flags {flags:#x}");
            }
        }
    }
}
