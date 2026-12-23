//! A look at what the compositor really shows: whether System Check's scroll bar is where the
//! view put it.
use libbui::{Rect, Theme};

use super::view::{View, HEIGHT, WIDTH};

/// Read the window's first frame back with `capture`, which fills in four bytes a pixel, and
/// say how its scroll bar came out. It does not read when there is no bar, or when the window
/// is not at its starting size. Boot tests watch for the failure line.
pub fn scroll_bar<E: core::fmt::Display>(
    view: &View, size: (i32, i32), scale: i32, capture: impl FnOnce(&mut [u8]) -> Result<(), E>,
) -> Option<String> {
    let (track, thumb, _) = view.scrolled().filter(|(_, _, offset)| *offset == 0 && size == (WIDTH, HEIGHT))?;
    let (width, height) = (WIDTH * scale, HEIGHT * scale);
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    if let Err(e) = capture(&mut pixels) {
        return Some(format!("scrollbar layout FAILED: capture {e}"));
    }
    let theme = Theme::active();
    let (x, y) = (track.x * scale, track.y * scale);
    // The middle of the thumb, and of the track below it: both have rounded ends.
    let below = Rect::new(track.x, thumb.bottom(), track.w, track.bottom() - thumb.bottom());
    let exact = [(below, theme.scroll_track), (thumb, theme.scroll_thumb)].iter().all(|(part, want)| {
        let at = ((part.center_y() * scale * width + part.center_x() * scale) * 4) as usize;
        pixels[at..at + 3] == [want.b, want.g, want.r]
    });
    Some(if exact {
        format!("scrollbar read back: bounds={x},{y},{},{} window={width}x{height} scale={scale} 2 pixels exact",
            track.w * scale, track.h * scale)
    } else {
        "scrollbar layout FAILED: track or thumb differs".into()
    })
}
