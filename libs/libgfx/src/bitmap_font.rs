//! The anti-aliased bitmap font (docs/gui/breengel.md section 8.2): the cells of
//! `libs/console-font` drawn by `bitmap_text` from two coverage tables per size (format 1), blended
//! by section 2's coverage blend on the device.
//!
//! Each table is laid out as the contract fixes it (ruling B10): the glyphs U+0020 to U+007E in
//! order, then U+FFFD, or U+00A1 to U+017F without U+00AD, each glyph's coverage rows stacked
//! vertically, uploaded whole once per context, when a character of it is first drawn.

use alloc::vec::Vec;

use bgl::{pipeline, DeclaredFixture, Instance};
use libbreenix::gpu::{self, abi};
use console_font::FontWeight;

use crate::color::Color;
use crate::device::{self, Table};
use crate::surface::{word, Box64, Surface};
use crate::work;

/// The sizes of text here. The console's font has two more, which no window draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterHeight {
    Size16 = 16,
    Size32 = 32,
}

impl RasterHeight {
    /// The height of a cell in pixels.
    pub const fn val(self) -> usize {
        self as usize
    }

    /// The width of a cell in pixels.
    pub const fn width(self) -> usize {
        match self {
            Self::Size16 => console_font::RasterHeight::Size16.width(),
            Self::Size32 => console_font::RasterHeight::Size32.width(),
        }
    }
}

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

/// The two whole static tables of this size, in B10's order: ASCII, and the other Latin letters.
pub fn tables(height: RasterHeight) -> [&'static [u8]; 2] {
    use console_font::{ascii, latin, RasterHeight as Cells};
    match height {
        RasterHeight::Size16 => [ascii(FontWeight::Regular, Cells::Size16), latin(FontWeight::Regular, Cells::Size16)],
        RasterHeight::Size32 => [ascii(FontWeight::Regular, Cells::Size32), latin(FontWeight::Regular, Cells::Size32)],
    }
}

/// The texture of one of the size's tables in the process's context, uploaded whole the first time.
fn texture(height: RasterHeight, latin: bool) -> Result<Table, i64> {
    let first = if latin { 4 } else { 1 };
    let index = first + usize::from(height == RasterHeight::Size32);
    device::aside(|d| {
        d.table(index, |context| {
            let (w, h) = (height.width() as u32, height.val() as u32);
            let table = tables(height)[usize::from(latin)];
            let rows = table.len() as u32 / w;
            let rect = [0, 0, w, rows];
            let texture = gpu::texture_create(abi::format::R8, w, rows)?;
            match bgl::fixture_upload(DeclaredFixture::table(table), context, texture, rect, w, abi::upload_source::R8) {
                Ok(()) => Ok(Table { texture, cell_w: w, cell_h: h, uploaded: rect[2] as u64 * rect[3] as u64 }),
                Err(e) => {
                    gpu::resource_destroy(texture);
                    Err(e)
                }
            }
        })
    })
}

/// The cell at `index` of `table`, drawn at `(x, y)` as one `bitmap_text` instance over `visible`.
fn glyph(table: Table, index: usize, x: i64, y: i64, visible: Box64) -> Instance {
    let mut params = [0u32; 16];
    let values = [x, y, 0, index as i64 * table.cell_h as i64, table.cell_w as i64, table.cell_h as i64, 1, 1];
    for (slot, v) in params.iter_mut().zip(values) {
        *slot = v as i32 as u32;
    }
    Instance { rect: visible.corners(), params }
}

/// Draw a single character with its raster's top-left at (x0, y0) (docs/gui/breengel.md
/// section 8.2): each pixel is the coverage blend of `fg` over the pixel already there. A
/// character the font lacks draws the raster of '?'. Marks the raster's rectangle.
pub fn draw_char(fb: &mut Surface, ch: char, x0: usize, y0: usize, fg: Color) {
    draw_char_at(fb, ch, x0, y0, fg, RasterHeight::Size16);
}

/// Draw a single character from the raster of size `height`, as `draw_char` does at 16 px.
pub fn draw_char_at(fb: &mut Surface, ch: char, x0: usize, y0: usize, fg: Color, height: RasterHeight) {
    run(fb, core::iter::once(ch), x0, y0, fg, height);
}

/// The characters of UTF-8 `text`, with U+FFFD for what is not UTF-8. Each takes one cell.
pub fn chars(text: &[u8]) -> impl Iterator<Item = char> + '_ {
    text.utf8_chunks().flat_map(|part| {
        part.valid().chars().chain((!part.invalid().is_empty()).then_some('\u{fffd}'))
    })
}

/// Draw a string of UTF-8 at (x, y) with the given foreground color.
///
/// Characters are spaced at the font's monospace advance width (no letter spacing). Only
/// the characters whose cells meet the clip are visited (section 7).
pub fn draw_text(fb: &mut Surface, text: &[u8], x: usize, y: usize, fg: Color) {
    run(fb, chars(text), x, y, fg, RasterHeight::Size16);
}

/// Draw a string of UTF-8 from the raster of size `height`, as `draw_text` does at 16 px.
pub fn draw_text_at(fb: &mut Surface, text: &[u8], x: usize, y: usize, fg: Color, height: RasterHeight) {
    run(fb, chars(text), x, y, fg, height);
}

/// Measure the pixel width of a string of UTF-8.
pub fn text_width(text: &[u8]) -> usize {
    chars(text).count() * metrics().char_width
}

/// The visible cells of `text` advancing from `(x, y)`, in one draw for each table that has
/// some of them; each visible cell is marked.
fn run(fb: &mut Surface, text: impl Iterator<Item = char>, x: usize, y: usize, fg: Color, height: RasterHeight) {
    if x > i64::MAX as usize / 2 || y > i64::MAX as usize / 2 {
        return;
    }
    let (w, h) = (height.width() as i64, height.val() as i64);
    let (x, y, c) = (x as i64, y as i64, fb.clip_box());
    if y >= c.y1 || y + h <= c.y0 || x >= c.x1 {
        return;
    }
    // Character i covers columns [x + i·w, x + (i + 1)·w).
    let first = if x + w > c.x0 { 0 } else { (c.x0 - x - w) / w + 1 };
    let last = (c.x1 - 1 - x) / w;
    let cells: Vec<(Box64, (usize, bool))> = text
        .zip(0..=last)
        .skip(first as usize)
        .map(|(ch, i)| (Box64::wide(x + i * w, y, w, h), console_font::place(ch).unwrap_or(('?' as usize - 0x20, false))))
        .collect();
    work::add(cells.len() as u64);
    for latin in [false, true] {
        if !cells.iter().any(|&(_, (_, other))| other == latin) {
            continue;
        }
        let table = match texture(height, latin) {
            Ok(t) => t,
            Err(e) => return fb.fail(e),
        };
        let glyphs: Vec<Instance> = cells.iter()
            .filter(|&&(_, (_, other))| other == latin)
            .map(|&(cell, (index, _))| glyph(table, index, cell.x0, cell.y0, cell.intersect(&c)))
            .collect();
        fb.submit(|ctx| ctx.draw(pipeline::BITMAP_TEXT, word(fg), table.texture, 0, 0, &glyphs));
    }
    for &(cell, _) in &cells {
        fb.mark(cell);
    }
}
