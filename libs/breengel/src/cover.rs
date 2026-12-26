//! Whether anything of a window can be seen, by the desktop's list of windows.
use libbreenix::window::abi::{win_flags, WinInfo};

/// The most that a style rounds a window's corners by, in device pixels: what is under a
/// corner shows past it.
const CORNER: i32 = 28;
/// A window in more pieces than this is taken to show.
const PIECES: usize = 64;

/// Whether window `id` is minimized, or lies wholly under others. The user's own windows are
/// all that a program is told of; without an entry for `id`, it shows.
pub fn hidden(id: u64, windows: &[WinInfo]) -> bool {
    let up = |w: &WinInfo| w.flags & win_flags::VISIBLE != 0 && w.flags & win_flags::MINIMIZED == 0;
    let Some(own) = windows.iter().find(|w| w.id == id) else { return false };
    if !up(own) {
        return true;
    }
    let mut left = parts(own).to_vec();
    for above in windows.iter().filter(|w| w.id != id && w.z > own.z && up(w)) {
        for cover in parts(above) {
            left = left.into_iter().flat_map(|r| without(r, cover)).collect();
        }
        if left.len() > PIECES {
            return false;
        }
    }
    left.is_empty()
}

/// What of a window is opaque whatever its corners are, `[x0, y0, x1, y1]` each: all but the
/// corners' squares.
fn parts(w: &WinInfo) -> [[i32; 4]; 3] {
    let [x0, y0, x1, y1] = [w.x, w.y, w.x + w.width as i32, w.y + w.height as i32];
    let c = CORNER.min(w.width as i32 / 2).min(w.height as i32 / 2);
    [[x0, y0 + c, x1, y1 - c], [x0 + c, y0, x1 - c, y0 + c], [x0 + c, y1 - c, x1 - c, y1]]
}

/// What `cover` leaves of `r`.
fn without(r: [i32; 4], cover: [i32; 4]) -> impl Iterator<Item = [i32; 4]> {
    let [x0, y0, x1, y1] = [r[0].max(cover[0]), r[1].max(cover[1]), r[2].min(cover[2]), r[3].min(cover[3])];
    let pieces = if x0 < x1 && y0 < y1 {
        [[r[0], r[1], r[2], y0], [r[0], y1, r[2], r[3]], [r[0], y0, x0, y1], [x1, y0, r[2], y1]]
    } else {
        [r, [0; 4], [0; 4], [0; 4]]
    };
    pieces.into_iter().filter(|p| p[0] < p[2] && p[1] < p[3])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, z: u32, [x, y, width, height]: [i32; 4]) -> WinInfo {
        WinInfo { id, z, x, y, width: width as u32, height: height as u32,
            flags: win_flags::REGISTERED | win_flags::VISIBLE, ..<WinInfo as libbreenix::window::abi::Plain>::ZERO }
    }

    #[test]
    fn a_window_is_hidden_when_minimized_or_wholly_covered() {
        let own = window(1, 5, [100, 100, 800, 600]);
        let under = window(2, 4, [0, 0, 4000, 4000]);
        assert!(!hidden(1, &[own, under]), "what lies under it hides nothing");
        assert!(hidden(1, &[under, own, window(3, 6, [100, 100, 800, 600])]), "one of its own size in its place");
        assert!(!hidden(1, &[own, window(3, 6, [110, 100, 800, 600])]), "ten columns show");
        let halves = [window(3, 6, [0, 0, 500, 900]), window(4, 7, [440, 0, 600, 900])];
        assert!(hidden(1, &[own, halves[0], halves[1]]), "two that overlap cover it together");
        assert!(!hidden(1, &[own, halves[0]]));
        let mut small = halves;
        small[1].flags |= win_flags::MINIMIZED;
        assert!(!hidden(1, &[own, small[0], small[1]]), "a minimized window covers nothing");
        let mut away = own;
        away.flags |= win_flags::MINIMIZED;
        assert!(hidden(1, &[away]));
        assert!(!hidden(9, &[own]), "a window that is not listed shows");
    }
}
