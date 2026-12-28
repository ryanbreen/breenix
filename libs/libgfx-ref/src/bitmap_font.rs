//! Anti-aliased bitmap font rendering from `libs/console-font`, the kernel console's font,
//! with alpha-blended glyphs for smooth text output.

use console_font::FontWeight;
/// The sizes; text here is 16 px or 32 px.
pub use console_font::RasterHeight;

use crate::color::Color;
use crate::framebuf::{Box64, FrameBuf};
use crate::work;

/// Font metrics for layout calculations.
#[derive(Debug, Clone, Copy)]
pub struct FontMetrics {
    /// Width of each character in pixels.
    pub char_width: usize,
    /// Height of each character in pixels.
    pub char_height: usize,
    /// Additional vertical space between lines.
    pub line_spacing: usize,
}

impl FontMetrics {
    /// Total line height (char height + line spacing).
    pub fn line_height(&self) -> usize {
        self.char_height + self.line_spacing
    }
}

/// Get the font metrics for the 16px regular console font.
pub fn metrics() -> FontMetrics {
    metrics_at(RasterHeight::Size16)
}

/// The font metrics at raster size `height`; line spacing is an eighth of the size.
pub fn metrics_at(height: RasterHeight) -> FontMetrics {
    FontMetrics {
        char_width: height.width(),
        char_height: height.val(),
        line_spacing: height.val() / 8,
    }
}

/// Draw a single character with its raster's top-left at (x0, y0) (docs/gui/breengel.md
/// section 8.2): each pixel is the coverage blend of `fg` over the pixel already there. A
/// character the font lacks draws the raster of '?'. Marks the raster's rectangle.
pub fn draw_char(fb: &mut FrameBuf, ch: char, x0: usize, y0: usize, fg: Color) {
    draw_char_at(fb, ch, x0, y0, fg, RasterHeight::Size16);
}

/// Draw a single character from the raster of size `height`, as `draw_char` does at 16 px.
pub fn draw_char_at(fb: &mut FrameBuf, ch: char, x0: usize, y0: usize, fg: Color, height: RasterHeight) {
    if x0 > i64::MAX as usize / 2 || y0 > i64::MAX as usize / 2 {return;}
    let (x0, y0) = (x0 as i64, y0 as i64);
    let glyph = |ch| console_font::glyph(ch, FontWeight::Regular, height);
    let Some(raster) = glyph(ch).or_else(|| glyph('?')) else { return };
    let cell = Box64 { x0, y0, x1: x0 + raster.width() as i64, y1: y0 + raster.height() as i64 };
    let v = cell.intersect(&fb.clip_box());
    if !v.is_empty() {
        work::add(v.height() as u64 * (1 + v.width() as u64));
        for py in v.y0..v.y1 {
            let row = raster.row((py - y0) as usize);
            for px in v.x0..v.x1 {
                let a = row[(px - x0) as usize];
                if a == 0 {
                    continue;
                }
                let c = if a == 255 { fg } else { fg.blend(fb.get_pixel(px as usize, py as usize), a) };
                let p = fb.opaque(c);
                fb.write(px as usize, py as usize, p);
            }
        }
    }
    fb.mark(cell);
}

/// The characters of UTF-8 `text`, with U+FFFD for what is not UTF-8. Each takes one cell.
pub fn chars(text: &[u8]) -> impl Iterator<Item = char> + '_ {
    text.utf8_chunks().flat_map(|part| {
        part.valid().chars().chain((!part.invalid().is_empty()).then_some('\u{fffd}'))
    })
}

/// Draw a string of UTF-8 at (x, y) with the given foreground color.
///
/// Characters are spaced at the font's monospace advance width (no letter spacing).
pub fn draw_text(fb: &mut FrameBuf, text: &[u8], x: usize, y: usize, fg: Color) {
    let m = metrics();
    for (i, ch) in chars(text).enumerate() {
        work::add(1);
        let Some(cx) = i.checked_mul(m.char_width).and_then(|dx| x.checked_add(dx)) else { return };
        draw_char(fb, ch, cx, y, fg);
    }
}

/// Draw a string of UTF-8 from the raster of size `height`, as `draw_text` does at 16 px.
pub fn draw_text_at(fb: &mut FrameBuf, text: &[u8], x: usize, y: usize, fg: Color, height: RasterHeight) {
    let advance = metrics_at(height).char_width;
    for (i, ch) in chars(text).enumerate() {
        draw_char_at(fb, ch, x.saturating_add(i.saturating_mul(advance)), y, fg, height);
    }
}

/// Measure the pixel width of a string of UTF-8.
pub fn text_width(text: &[u8]) -> usize {
    chars(text).count() * metrics().char_width
}
