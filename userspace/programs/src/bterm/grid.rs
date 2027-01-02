//! One terminal's screen: the characters libvt keeps, the selection over them, and painting the
//! cells that changed. This file does not call breengel or libbreenix.
use libbui::Rect;
use libgfx::color::Color;
use libgfx::surface::Surface;
use libgfx::ttf_font::{self, CachedFont};
use libgfx::{bitmap_font, shapes};

use super::faces::{Faces, Pick};
use super::paint::{Look, Paint};
use super::selection::Selection;

pub struct TermEmu {
    pub vt: libvt::TermEmu,
    pub selection: Selection,
    pub dirty: bool,
    paint: Paint,
    /// What blinks is not shown now.
    gone: bool,
}
impl TermEmu {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self { vt: libvt::TermEmu::new_wide(cols, rows), selection: Selection::default(), dirty: true, paint: Paint::default(), gone: false }
    }
    /// Paint the whole grid the next time.
    pub fn invalidate(&mut self) {
        self.paint.invalidate();
        self.dirty = true;
    }
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.vt.resize(cols, rows);
        self.selection.clear();
        self.invalidate();
    }
    /// Show earlier rows of the history, or later ones for a negative count.
    pub fn scroll(&mut self, rows: isize) {
        self.selection.clear();
        self.vt.scroll_view(rows);
        self.dirty = true;
    }
    /// Take in a program's output. `vt.replies` then holds what the terminal answers.
    pub fn feed(&mut self, bytes: &[u8]) {
        let generation = self.vt.scroll_generation();
        let screen = self.vt.screen_generation();
        let offset = self.vt.view_offset();
        self.vt.feed(bytes);
        if self.vt.scroll_generation() != generation || self.vt.screen_generation() != screen || self.vt.view_offset() != offset {
            self.selection.clear();
        }
        self.dirty = true;
    }
    /// Paint changed cells: backgrounds as runs of one colour, then the characters
    /// at their cells' origins in as few draws as their colours allow, then lines through and
    /// under them, and the cursor. A cell is drawn only when it lies inside the clip area, edge to edge.
    /// The rest of `area` around `grid` takes the terminal's background.
    pub fn render(&mut self, fb: &mut Surface, area: Rect, grid: Rect, cell_w: usize, cell_h: usize,
                  font_size: f32, bitmap_height: bitmap_font::RasterHeight, ttf: Option<&mut CachedFont>, faces: &mut Faces) {
        if !self.dirty { return; }
        self.dirty = false;
        let (x_off, y_off) = (grid.x as usize, grid.y as usize);
        let max_x = (x_off + grid.w as usize).min(fb.width());
        let max_y = (y_off + grid.h as usize).min(fb.height());
        let rows = self.vt.size().1.min(max_y.saturating_sub(y_off) / cell_h.max(1));
        let cols = self.vt.size().0.min(max_x.saturating_sub(x_off) / cell_w.max(1));
        let geometry = (x_off, y_off, cols, rows, cell_w, cell_h, font_size.to_bits());
        let look = self.look();
        let color = |c: libvt::Color| Color::rgb(c.r, c.g, c.b);
        if self.paint.repaints(geometry, look) {
            let (right, bottom) = (grid.x + (cols * cell_w) as i32, grid.y + (rows * cell_h) as i32);
            let (edge, end) = (area.x + area.w, area.y + area.h);
            for (x, y, x1, y1) in [(area.x, area.y, edge, grid.y), (area.x, grid.y, grid.x, bottom),
                (right, grid.y, edge, bottom), (area.x, bottom, edge, end)] {
                shapes::fill_rect(fb, x, y, x1 - x, y1 - y, color(self.background()));
            }
        }
        let mut changed = self.paint.changes(&self.vt, &self.selection, look, geometry);
        if !changed.iter().any(|&cell| cell) { return; }
        // A wide character is drawn across its two cells, so neither is painted without the other.
        let wide = |col: usize, row: usize| col + 1 < cols && self.vt.view_text_char(col + 1, row).is_none();
        for at in 0..changed.len() {
            if (changed[at] || changed.get(at + 1) == Some(&true)) && wide(at % cols, at / cols) { changed[at..at + 2].fill(true); }
        }
        let cursor = look.cursor(&self.vt).filter(|cursor| cursor.at.0 < cols && cursor.at.1 < rows);
        // A cell under a cursor that is a block has its colour behind it, and hidden text stays hidden.
        let colors = |col: usize, row: usize| {
            let (fg, bg) = Paint::colors(self.vt.view_cell(col, row), self.selection.contains(col, row), look);
            match cursor {
                Some(cursor) if cursor.shape == 1 && cursor.at == (col, row) => (if fg == bg { cursor.color } else { bg }, cursor.color),
                _ => (fg, bg),
            }
        };
        let corner = |col: usize, row: usize| ((x_off + col * cell_w) as i32, (y_off + row * cell_h) as i32);
        fb.batch(|fb| {
            for row in 0..rows {
                let mut col = 0;
                while col < cols {
                    if !changed[row * cols + col] { col += 1; continue; }
                    let (start, bg) = (col, colors(col, row).1);
                    while col < cols && changed[row * cols + col] && colors(col, row).1 == bg { col += 1; }
                    let (x, y) = corner(start, row);
                    shapes::fill_rect(fb, x, y, ((col - start) * cell_w) as i32, cell_h as i32, color(bg));
                }
            }
        });
        // What blinks is not there for half a second at a time.
        let drawn: Vec<(usize, usize)> = (0..rows).flat_map(|row| (0..cols).map(move |col| (col, row)))
            .filter(|&(col, row)| changed[row * cols + col] && !(look.gone && self.vt.view_cell(col, row).blinks())).collect();
        let cell = |(col, row): (usize, usize)| self.vt.view_cell(col, row);
        let glyphs = drawn.iter().copied().filter(|&at| cell(at).display_char() != ' ');
        if let Some(font) = ttf {
            let glyph = |ch, (col, row)| {
                let (x, y) = corner(col, row);
                ttf_font::CellGlyph { ch, x, y, fg: color(colors(col, row).0) }
            };
            // The cells of each font and slant, which are drawn together.
            let mut drawings: Vec<(Pick, Vec<(usize, usize)>)> = Vec::new();
            for at in glyphs {
                let (cell, ch) = (cell(at), cell(at).display_char());
                let pick = faces.pick(ch, cell.bold, cell.italic(), ch.is_ascii() || font.glyph_index(ch) != 0);
                match drawings.iter_mut().find(|drawing| drawing.0 == pick) {
                    Some(drawing) => drawing.1.push(at),
                    None => drawings.push((pick, vec![at])),
                }
            }
            fb.push_clip(libgfx::surface::Rect::new(x_off as i32, y_off as i32,
                (max_x - x_off) as i32, (max_y - y_off) as i32));
            let baseline = |font: &CachedFont| (font.metrics(font_size).ascender + 0.5) as i32;
            let own_baseline = baseline(font);
            for (pick, places) in drawings {
                let Some(font) = (match pick.face { Some(face) => faces.font(face), None => Some(&mut *font) }) else { continue };
                if pick.is_guest() {
                    let down = own_baseline - baseline(font);
                    for at in places {
                        let (place, room) = (glyph(cell(at).display_char(), at), cell_w << usize::from(wide(at.0, at.1)));
                        let pen = font.font().centered(place.ch, font_size, room).unwrap_or(0);
                        fb.push_clip(libgfx::surface::Rect::new(place.x, place.y, room as i32, cell_h as i32));
                        ttf_font::draw_char(fb, font, place.ch, place.x + pen, place.y + down, font_size, place.fg);
                        fb.pop_clip();
                    }
                    continue;
                }
                let places: Vec<_> = places.into_iter().map(|at| glyph(cell(at).display_char(), at)).collect();
                let draw = if pick.slanted { ttf_font::draw_cells_slanted } else { ttf_font::draw_cells };
                draw(fb, font, &places, font_size, cell_w, cell_h);
            }
            for &(col, row) in &drawn {
                let ((x, y), (fg, _)) = (corner(col, row), colors(col, row));
                for &mark in self.vt.marks(cell((col, row))) {
                    let Some(pen) = font.font().centered(mark, font_size, cell_w) else { continue };
                    fb.push_clip(libgfx::surface::Rect::new(x, y, cell_w as i32, cell_h as i32));
                    ttf_font::draw_char(fb, font, mark, x + pen, y, font_size, color(fg));
                    fb.pop_clip();
                }
            }
            fb.pop_clip();
        } else {
            let (blocks, glyphs): (Vec<_>, Vec<_>) = glyphs.partition(|&at| matches!(cell(at).ch, '\u{2580}'..='\u{259f}'));
            let (slanted, glyphs): (Vec<_>, Vec<_>) = glyphs.into_iter().partition(|&at| cell(at).italic());
            fb.batch(|fb| {
                for &(col, row) in &blocks {
                    let ((x, y), (fg, bg)) = (corner(col, row), colors(col, row));
                    let (parts, quarters) = block(cell((col, row)).ch, cell_w as i32, cell_h as i32);
                    let mix = |fg: u8, bg: u8| ((u32::from(fg) * quarters + u32::from(bg) * (4 - quarters)) / 4) as u8;
                    let fg = Color::rgb(mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b));
                    for (left, top, right, bottom) in parts {
                        shapes::fill_rect(fb, x + left, y + top, right - left, bottom - top, fg);
                    }
                }
            });
            // The bitmap font's advance is the cell width: a row's characters of one colour
            // in a run are one draw.
            let shown = |at| stand_in(cell(at).display_char());
            let mut i = 0;
            while i < glyphs.len() {
                let (col, row) = glyphs[i];
                let fg = colors(col, row).0;
                let mut text = String::from(shown(glyphs[i]));
                let mut j = i + 1;
                while j < glyphs.len() && glyphs[j] == (col + (j - i), row) && colors(glyphs[j].0, row).0 == fg
                    && cell_w == bitmap_font::metrics_at(bitmap_height).char_width {
                    text.push(shown(glyphs[j]));
                    j += 1;
                }
                bitmap_font::draw_text_at(fb, text.as_bytes(), x_off + col * cell_w, y_off + row * cell_h, color(fg), bitmap_height);
                i = j;
            }
            // This font has no italics, so the upper part of a letter moves to the right.
            for at in slanted {
                let ((x, y), fg) = (corner(at.0, at.1), color(colors(at.0, at.1).0));
                let mut top = 0;
                for lean in (0..=(cell_h / 5).saturating_sub(1)).rev() {
                    let bottom = if lean == 0 { cell_h } else { cell_h - 5 * (lean + 1) + 1 };
                    fb.push_clip(libgfx::surface::Rect::new(x, y + top as i32, cell_w as i32, (bottom - top) as i32));
                    bitmap_font::draw_char_at(fb, shown(at), x as usize + lean, y as usize, fg, bitmap_height);
                    fb.pop_clip();
                    top = bottom;
                }
            }
            for &(col, row) in &drawn {
                let ((x, y), (fg, _)) = (corner(col, row), colors(col, row));
                for mark in self.vt.marks(cell((col, row))).iter().filter_map(|&mark| spacing(mark)) {
                    bitmap_font::draw_char_at(fb, mark, x as usize, y as usize, color(fg), bitmap_height);
                }
            }
        }
        fb.batch(|fb| {
            for &(col, row) in &drawn {
                let (x, y) = corner(col, row);
                for (line, height) in [(cell((col, row)).underline, cell_h - 1), (cell((col, row)).struck(), cell_h * 11 / 20)] {
                    if line { shapes::fill_rect(fb, x, y + height as i32, cell_w as i32, 1, color(colors(col, row).0)); }
                }
            }
        });
        // The cursor: a line below its character, or before it. A block is there already.
        if let Some(cursor) = cursor.filter(|cursor| cursor.shape != 1 && changed[cursor.at.1 * cols + cursor.at.0]) {
            let (x, y) = corner(cursor.at.0, cursor.at.1);
            let (cell_w, cell_h) = (cell_w as i32, cell_h as i32);
            let (y, w, h) = if cursor.shape == 3 { (y, 2.min(cell_w), cell_h) } else { (y + (cell_h - 2).max(0), cell_w, 2.min(cell_h)) };
            shapes::fill_rect(fb, x, y, w, h, color(cursor.color));
        }
    }

    fn look(&self) -> Look { Look { reversed: self.vt.reversed(), gone: self.gone } }

    /// What is behind text without a colour of its own, and around the grid.
    pub fn background(&self) -> libvt::Color { self.look().shown(libvt::BG_COLOR) }

    /// Half a second is over: what blinks goes, or comes back. When nothing on the screen blinks,
    /// nothing is drawn.
    pub fn blink(&mut self) {
        let blinks = self.paint.blinks();
        if blinks || self.gone {
            self.gone = blinks && !self.gone;
            self.dirty = true;
        }
    }
}

/// The parts of a cell that a block element fills, each with its left, top, right, and bottom, and
/// how many quarters of the text's colour are in them (The Unicode Standard, "Block Elements").
fn block(ch: char, w: i32, h: i32) -> (Vec<(i32, i32, i32, i32)>, u32) {
    let n = ch as i32 - 0x2580;
    let part = |whole: i32, eighths: i32| (whole * eighths + 4) / 8;
    let (middle, half) = (part(w, 4), part(h, 4));
    let quadrants = [(0, 0, middle, half), (middle, 0, w, half), (0, half, middle, h), (middle, half, w, h)];
    // The upper left, upper right, lower left, and lower right quadrants of 2596 to 259F.
    const QUADRANTS: [u8; 10] = [0b0100, 0b1000, 0b0001, 0b1101, 0b1001, 0b0111, 0b1011, 0b0010, 0b0110, 0b1110];
    let parts = match n {
        0 => vec![(0, 0, w, half)],
        1..=8 => vec![(0, h - part(h, n).max(1), w, h)],
        9..=15 => vec![(0, 0, part(w, 16 - n).max(1), h)],
        16 => vec![(middle, 0, w, h)],
        17..=19 => return (vec![(0, 0, w, h)], n as u32 - 16),
        20 => vec![(0, 0, w, part(h, 1).max(1))],
        21 => vec![(w - part(w, 1).max(1), 0, w, h)],
        _ => (0..4).filter(|i| QUADRANTS[n as usize - 22] >> i & 1 != 0).map(|i| quadrants[i]).collect(),
    };
    (parts, 4)
}

/// The character of its own that looks like a mark, for the bitmap font, which has no marks.
fn spacing(mark: char) -> Option<char> {
    Some(match mark {
        '\u{300}' => '`',
        '\u{301}' => '\u{b4}',
        '\u{302}' => '^',
        '\u{304}' | '\u{305}' => '\u{af}',
        '\u{308}' => '\u{a8}',
        '\u{30a}' => '\u{b0}',
        '\u{327}' => '\u{b8}',
        '\u{331}' | '\u{332}' => '_',
        '\u{334}' => '~',
        '\u{335}' | '\u{336}' => '-',
        '\u{337}' | '\u{338}' => '/',
        _ => return None,
    })
}

/// What the bitmap font draws for a character. It has no lines or symbols, so these get
/// the ASCII that curses uses on a terminal without them (curs_addch(3), "Line Graphics").
fn stand_in(ch: char) -> char {
    match ch {
        '\u{2500}' | '\u{2501}' | '\u{2550}' | '\u{2574}' | '\u{2576}' | '\u{23ba}'..='\u{23bc}' => '-',
        '\u{2502}' | '\u{2503}' | '\u{2551}' | '\u{2575}' | '\u{2577}' => '|',
        '\u{23bd}' => '_',
        '\u{2500}'..='\u{257f}' | '\u{25c6}' => '+',
        '\u{2409}'..='\u{240d}' | '\u{2424}' => '#',
        '\u{2264}' => '<',
        '\u{2265}' => '>',
        '\u{2260}' => '!',
        '\u{3c0}' => '*',
        _ => ch,
    }
}
