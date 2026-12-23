//! A look at what the compositor really shows: whether System Check's scroll bar is where the
//! view put it.
use libbui::Theme;

use super::view::{View, HEIGHT, WIDTH};

/// Read the window's first frame back with `capture`, which fills in four bytes a pixel, and
/// say how its scroll bar came out. It does not read when there is no bar, or when the window
/// is not at its starting size. Boot tests watch for the failure line.
pub fn scroll_bar<E: core::fmt::Display>(
    view: &View, size: (i32, i32), scale: i32, capture: impl FnOnce(&mut [u8]) -> Result<(), E>,
) -> Option<String> {
    let (track, _) = view.scrolled().filter(|(_, offset)| *offset == 0 && size == (WIDTH, HEIGHT))?;
    let (width, height) = (WIDTH * scale, HEIGHT * scale);
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    if let Err(e) = capture(&mut pixels) {
        return Some(format!("scrollbar layout FAILED: capture {e}"));
    }
    let theme = Theme::active();
    let (x, y) = (track.x * scale, track.y * scale);
    let exact = [(x, y, theme.scroll_track), (x + 3 * scale, y + 2 * scale, theme.scroll_thumb)].iter().all(|(x, y, want)| {
        let at = ((y * width + x) * 4) as usize;
        pixels[at..at + 3] == [want.b, want.g, want.r]
    });
    Some(if exact {
        format!("scrollbar read back: bounds={x},{y},{},{} window={width}x{height} scale={scale} 2 pixels exact",
            track.w * scale, track.h * scale)
    } else {
        "scrollbar layout FAILED: track or thumb differs".into()
    })
}
