//! Attributed console cells as RGB pixels, sized by the console contract.

use console_font::{FontWeight, Glyph, RasterHeight};

use super::boxdraw;
use super::grid::{Cell, BOLD, UNDERLINE};

const WEIGHT: FontWeight = FontWeight::Regular;

/// Sixteen RGB colours in SGR order, as `PIO_CMAP` loads them (ioctl_kd(2)).
pub type Palette = [[u8; 3]; 16];

/// The contract's palette in SGR order: the boot default, and the one the
/// 256-colour and 24-bit mapping measures against (contract §5.2).
pub const PALETTE: Palette = [
    [15, 20, 35],
    [205, 70, 70],
    [70, 200, 120],
    [215, 180, 70],
    [70, 120, 215],
    [175, 95, 200],
    [60, 175, 185],
    [205, 215, 235],
    [90, 100, 125],
    [245, 110, 110],
    [120, 230, 160],
    [245, 215, 110],
    [120, 165, 245],
    [215, 140, 240],
    [110, 215, 225],
    [245, 248, 255],
];

pub fn nearest_colour(rgb: [u8; 3]) -> u8 {
    let mut nearest = 0;
    let mut distance = u32::MAX;
    for (index, colour) in PALETTE.iter().enumerate() {
        let squared: u32 = rgb
            .iter()
            .zip(colour)
            .map(|(&a, &b)| {
                let delta = i32::from(a) - i32::from(b);
                (delta * delta) as u32
            })
            .sum();
        if squared < distance {
            nearest = index as u8;
            distance = squared;
        }
    }
    nearest
}

pub const CURSOR_HEIGHT: usize = 2;

/// The grid the size rule asks for, and the cap on each dimension.
const MIN_COLS: usize = 128;
const MIN_ROWS: usize = 36;
pub const MAX_CELLS: usize = 255;

/// The console font at one size.
#[derive(Clone, Copy, Debug)]
pub struct Font {
    size: RasterHeight,
    bitmap_height: usize,
}

impl PartialEq for Font {
    fn eq(&self, other: &Self) -> bool {
        self.size() == other.size() && self.bitmap_height == other.bitmap_height
    }
}

impl Eq for Font {}

impl Font {
    pub const SIZES: [RasterHeight; 4] = [
        RasterHeight::Size16,
        RasterHeight::Size20,
        RasterHeight::Size24,
        RasterHeight::Size32,
    ];

    pub const fn new(size: RasterHeight) -> Self {
        Self { size, bitmap_height: 0 }
    }

    /// The largest size whose grid on a `width` x `height` display is at least
    /// 128 columns by 36 rows; size 16 when no size reaches that.
    pub fn for_display(width: usize, height: usize) -> Self {
        Self::SIZES
            .iter()
            .rev()
            .map(|&size| Self::new(size))
            .find(|font| {
                width / font.glyph_width() >= MIN_COLS && height / font.line_height() >= MIN_ROWS
            })
            .unwrap_or(Self::new(RasterHeight::Size16))
    }

    /// The font size `S`, in pixels.
    pub fn size(&self) -> usize {
        self.glyph_height()
    }

    pub fn loaded(&self) -> bool { self.bitmap_height != 0 }

    pub fn glyph_width(&self) -> usize {
        if self.bitmap_height != 0 { 8 } else { self.size.width() }
    }

    pub fn glyph_height(&self) -> usize {
        if self.bitmap_height != 0 { self.bitmap_height } else { self.size.val() }
    }

    /// A cell's height: the glyph and the cursor band under it.
    pub fn line_height(&self) -> usize {
        self.glyph_height() + CURSOR_HEIGHT
    }

    /// Font data is shared with the read-back check, including its bold weight.
    fn glyph(&self, cell: Cell) -> Glyph {
        let weight = if cell.flags & BOLD != 0 {
            FontWeight::Bold
        } else {
            WEIGHT
        };
        let character = match cell.glyph {
            0x00a0 => ' ', // Non-breaking space occupies a blank cell.
            0x00ad => '-', // A soft hyphen has the hyphen shape in this fixed grid.
            _ => cell.character(),
        };
        console_font::glyph(character, weight, self.size)
            .or_else(|| console_font::mark(character, weight, self.size))
            .or_else(|| console_font::glyph('?', weight, self.size))
            .expect("the console font has '?'")
    }
}

/// Whether the built-in font or `boxdraw` has a shape for `character`.
pub fn draws(character: u16) -> bool {
    matches!(character, 0x20..=0x7e | 0xa0..=0x17f) || boxdraw::draws(character)
        || char::from_u32(character.into()).is_some_and(console_font::is_mark)
}

/// ioctl_kd(2) consolefontdesc and unipair. The unmodified 32-byte
/// slots support exact read-back, including unused scan lines.
#[derive(Default)]
pub struct Typeface {
    height: usize,
    data: alloc::vec::Vec<u8>,
    pairs: alloc::vec::Vec<[u16; 2]>,
}

impl Typeface {
    pub fn load(count: usize, height: usize, data: alloc::vec::Vec<u8>) -> Result<Self, i32> {
        if !matches!(count, 256 | 512) || !(1..=32).contains(&height) || data.len() != count * 32 {
            return Err(22);
        }
        Ok(Self { height, data, pairs: alloc::vec::Vec::new() })
    }

    pub fn bytes(&self) -> &[u8] { &self.data }
    pub fn height(&self) -> usize { self.height }
    pub fn pairs(&self) -> &[[u16; 2]] { &self.pairs }

    pub fn font(&self, width: usize, height: usize) -> Font {
        Font { bitmap_height: self.height, ..Font::for_display(width, height) }
    }

    pub fn map(&mut self, mut pairs: alloc::vec::Vec<[u16; 2]>) -> Result<(), i32> {
        let slots = if self.data.is_empty() { 512 } else { self.data.len() / 32 };
        if pairs.iter().any(|p| usize::from(p[1]) >= slots) { return Err(22); }
        pairs.sort_unstable_by_key(|p| p[0]);
        if pairs.windows(2).any(|p| p[0][0] == p[1][0]) { return Err(22); }
        self.pairs = pairs;
        Ok(())
    }

    fn position(&self, glyph: u16) -> u16 {
        self.pairs.binary_search_by_key(&glyph, |p| p[0])
            .map_or(glyph, |i| self.pairs[i][1])
    }

    pub fn bitmap(&self, glyph: u16) -> Option<&[u8]> {
        if self.data.is_empty() { return None; }
        let slot = usize::from(self.position(glyph));
        let start = if slot < self.data.len() / 32 { slot } else { usize::from(b'?') } * 32;
        Some(&self.data[start..start + self.height])
    }
}

/// A framebuffer's shape and the font drawn on it. Pixels are 3 or 4 bytes;
/// `stride_bytes` is the distance between pixel rows, and `reserved` the value
/// of a pixel's fourth byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub bytes_per_pixel: usize,
    pub stride_bytes: usize,
    pub reserved: u8,
    pub bgr: bool,
    pub font: Font,
    /// A smaller grid `VT_RESIZE` asked for (columns, rows); without one the
    /// grid is the size rule's (contract §1.5).
    pub limit: Option<(usize, usize)>,
    /// The boot runs a suite, so the status panel takes the rows at the bottom.
    pub suite_panel: bool,
}

impl Layout {
    pub fn cols(&self) -> usize {
        let cols = self.natural_cols();
        self.limit.map_or(cols, |(limit, _)| cols.min(limit))
    }

    /// The columns the display holds at this font, without `limit`.
    pub fn natural_cols(&self) -> usize {
        (self.width / self.font.glyph_width()).min(MAX_CELLS)
    }

    pub fn panel(&self) -> Option<super::status::PanelGeometry> {
        if !self.suite_panel {
            return None;
        }
        let font = Font::for_display(self.width, self.height);
        super::status::PanelGeometry::for_display(self.width, self.height,
            font.glyph_width(), font.line_height())
    }

    pub fn rows(&self) -> usize {
        let rows = self.natural_rows();
        self.limit.map_or(rows, |(_, limit)| rows.min(limit))
    }

    /// The rows the display holds at this font above a suite's panel, without `limit`.
    pub fn natural_rows(&self) -> usize {
        let height = self.panel().map_or(self.height, |g| g.panel.y);
        (height / self.font.line_height()).min(MAX_CELLS)
    }

    /// The framebuffer's size in bytes.
    pub fn bytes(&self) -> usize {
        self.stride_bytes * self.height
    }

    /// The pixel rows text row `row` covers.
    pub fn band(&self, row: usize) -> core::ops::Range<usize> {
        let line_height = self.font.line_height();
        let start = (row * line_height).min(self.height);
        start..(start + line_height).min(self.height)
    }

    /// The bytes of pixel row `y` that hold its `width` pixels.
    pub fn line(&self, y: usize) -> core::ops::Range<usize> {
        let start = y * self.stride_bytes;
        start..start + self.width * self.bytes_per_pixel
    }

    fn put_pixel(&self, pixel: &mut [u8], rgb: [u8; 3]) {
        let [r, g, b] = rgb;
        pixel[..3].copy_from_slice(&if self.bgr { [b, g, r] } else { rgb });
        pixel[3..].fill(self.reserved);
    }

    pub fn fill(&self, pixels: &mut [u8], colour: [u8; 3]) {
        for pixel in pixels.chunks_exact_mut(self.bytes_per_pixel) {
            self.put_pixel(pixel, colour);
        }
    }

    pub fn pixel_is(&self, pixel: &[u8], rgb: [u8; 3]) -> bool {
        let [r, g, b] = rgb;
        pixel[..3] == if self.bgr { [b, g, r] } else { rgb }
            && pixel[3..].iter().all(|&byte| byte == self.reserved)
    }
}

pub fn clear(frame: &mut [u8], layout: &Layout) {
    clear_to(frame, layout, PALETTE[0])
}

/// Fill the frame with `background`, colour 0 of the palette it is drawn with.
pub fn clear_to(frame: &mut [u8], layout: &Layout, background: [u8; 3]) {
    for y in 0..layout.height {
        layout.fill(&mut frame[layout.line(y)], background);
    }
}

fn blend(fg: [u8; 3], bg: [u8; 3], coverage: u8) -> [u8; 3] {
    let a = u32::from(coverage);
    core::array::from_fn(|i| {
        ((u32::from(fg[i]) * a + u32::from(bg[i]) * (255 - a) + 127) / 255) as u8
    })
}

/// Rasterize cells into the shadow. Box glyphs span the cell's whole height,
/// so a vertical stroke joins the next text row through the cursor band.
pub fn draw_row(
    frame: &mut [u8],
    layout: &Layout,
    row: usize,
    text: &[Cell],
    cursor: Option<usize>,
) {
    draw_text(frame, layout, row, text, cursor, &Typeface::default(), &PALETTE)
}

pub fn draw_text(frame: &mut [u8], layout: &Layout, row: usize, text: &[Cell],
                 cursor: Option<usize>, face: &Typeface, palette: &Palette) {
    let font = layout.font;
    let band = layout.band(row);
    let bpp = layout.bytes_per_pixel;
    let width = font.glyph_width();
    for y in band.clone() {
        layout.fill(&mut frame[layout.line(y)], palette[0]);
    }
    for (col, &cell) in text.iter().take(layout.cols()).enumerate() {
        let (fg, bg) = cell.displayed_colours();
        let bits = face.bitmap(cell.glyph);
        let glyph = face.position(cell.glyph);
        let raster = bits.is_none().then(|| font.glyph(Cell { glyph, ..cell }));
        for y in band.clone() {
            let dy = y - band.start;
            let start = layout.line(y).start + col * width * bpp;
            for (dx, pixel) in frame[start..start + width * bpp]
                .chunks_exact_mut(bpp)
                .enumerate()
            {
                let coverage = if (cursor == Some(col) && dy >= font.glyph_height())
                    || (cell.flags & UNDERLINE != 0 && dy == font.glyph_height())
                {
                    255
                } else if let Some(bits) = bits {
                    if dy < font.glyph_height() && bits[dy * bits.len() / font.glyph_height()]
                        & (0x80 >> (dx * 8 / width)) != 0 { 255 } else { 0 }
                } else if boxdraw::draws(glyph) {
                    boxdraw::coverage(glyph, width, font.line_height(), dx, dy)
                } else if dy < font.glyph_height() {
                    let image = raster.as_ref().unwrap();
                    image.row(dy * image.height() / font.glyph_height())[dx * image.width() / width]
                } else {
                    0
                };
                layout.put_pixel(pixel, blend(palette[fg], palette[bg], coverage));
            }
        }
    }
}

/// Read-back oracle: derive an RGB pixel from the retained cell and the font
/// or box geometry, independently of the scanline writer and pixel encoding.
pub fn expected_colour(
    font: Font,
    text: &[Cell],
    cursor: Option<usize>,
    x: usize,
    y: usize,
) -> [u8; 3] {
    expected_text(font, text, cursor, x, y, &Typeface::default(), &PALETTE)
}

pub fn expected_text(font: Font, text: &[Cell], cursor: Option<usize>, x: usize, y: usize,
                     face: &Typeface, palette: &Palette) -> [u8; 3] {
    let col = x / font.glyph_width();
    let Some(&cell) = text.get(col) else {
        return palette[0];
    };
    let (fg, bg) = cell.displayed_colours();
    let coverage = if y >= font.glyph_height()
        && (cursor == Some(col) || (cell.flags & UNDERLINE != 0 && y == font.glyph_height()))
    {
        255
    } else if let Some(bits) = face.bitmap(cell.glyph) {
        let line = y * bits.len() / font.glyph_height();
        let bit = (x % font.glyph_width()) * 8 / font.glyph_width();
        if bits.get(line).is_some_and(|byte| (byte >> (7 - bit)) & 1 != 0) { 255 } else { 0 }
    } else if boxdraw::draws(face.position(cell.glyph)) {
        boxdraw::coverage(
            face.position(cell.glyph),
            font.glyph_width(),
            font.line_height(),
            x % font.glyph_width(),
            y,
        )
    } else if y < font.glyph_height() {
        let glyph = font.glyph(Cell { glyph: face.position(cell.glyph), ..cell });
        glyph.row(y * glyph.height() / font.glyph_height())
            [(x % font.glyph_width()) * glyph.width() / font.glyph_width()]
    } else {
        0
    };
    let mut colour = [0; 3];
    for i in 0..3 {
        colour[i] = ((u32::from(palette[fg][i]) * u32::from(coverage)
            + u32::from(palette[bg][i]) * (255 - u32::from(coverage))
            + 127)
            / 255) as u8;
    }
    colour
}

/// Draw clipped, scaled status text with the panel's exact RGB colours.
pub fn panel_text(frame: &mut [u8], layout: &Layout, rect: super::status::Rect,
    font: Font, scale: usize, text: &[char]) {
    for (col, &ch) in text.iter().enumerate() {
        let glyph = font.glyph(Cell { glyph: ch as u16, ..super::grid::BLANK });
        for (dy, row) in glyph.rows().enumerate() {
            for (dx, &coverage) in row.iter().enumerate() {
                let rgb = blend(super::status::TEXT, super::status::BACKGROUND, coverage);
                for sy in 0..scale {
                    let y = rect.y + dy * scale + sy;
                    for sx in 0..scale {
                        let x = rect.x + (col * font.glyph_width() + dx) * scale + sx;
                        if rect.contains(x, y) && x < layout.width && y < layout.height {
                            let at = layout.line(y).start + x * layout.bytes_per_pixel;
                            layout.put_pixel(&mut frame[at..at + layout.bytes_per_pixel], rgb);
                        }
                    }
                }
            }
        }
    }
}

/// Independently locate the glyph sample for a status-text pixel.
pub fn panel_text_colour(font: Font, scale: usize, text: &[char], x: usize, y: usize) -> [u8; 3] {
    let (x, y) = (x / scale, y / scale);
    let Some(&ch) = text.get(x / font.glyph_width()) else { return super::status::BACKGROUND; };
    let coverage = if y < font.glyph_height() {
        font.glyph(Cell { glyph: ch as u16, ..super::grid::BLANK }).coverage(x % font.glyph_width(), y)
    } else { 0 };
    blend(super::status::TEXT, super::status::BACKGROUND, coverage)
}
