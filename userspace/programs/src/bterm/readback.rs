//! A look at what the compositor really shows: whether the selected tab is where the strip put
//! it.
use libbui::Theme;

/// Read the window's first frame back with `capture`, which fills in four bytes a pixel, and say
/// how the first tab's highlight came out. Boot tests watch for the failure line.
pub fn tab_strip<E: core::fmt::Display>(
    size: (i32, i32), scale: i32, capture: impl FnOnce(&mut [u8]) -> Result<(), E>,
) -> String {
    let (width, height) = (size.0 * scale, size.1 * scale);
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    if let Err(e) = capture(&mut pixels) {
        return format!("tab layout FAILED: capture {e}");
    }
    let theme = Theme::active();
    let strip = &theme.strip;
    // Inside the pill's left end, clear of its label.
    let (x, y) = ((strip.margin + strip.side + 4) * scale, strip.height / 2 * scale);
    let want = if theme.radius > 0 { strip.active } else { theme.widget_bg_active };
    let at = (y * width + x) as usize * 4;
    let got = &pixels[at..at + 3];
    if got != [want.b, want.g, want.r] {
        return format!("tab layout FAILED: highlight at ({x},{y}) is {got:?}");
    }
    format!("tabs read back: bounds=0,0,{width},{} window={width}x{height} scale={scale} highlight exact", strip.height * scale)
}
