//! One terminal's screen: the characters libvt keeps, the selection over them, and painting the
//! cells that changed. This file does not call breengel or libbreenix.
use libbui::Rect;
use libgfx::color::Color;
use libgfx::surface::Surface;
use libgfx::ttf_font::{self, CachedFont};
use libgfx::{bitmap_font, shapes};

use super::paint::Paint;
use super::selection::Selection;

pub struct TermEmu {
    pub vt: libvt::TermEmu,
    pub selection: Selection,
    pub dirty: bool,
    paint: Paint,
}
impl TermEmu {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self { vt: libvt::TermEmu::new_wide(cols, rows), selection: Selection::default(), dirty: true, paint: Paint::default() }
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
    /// at their cells' origins in as few draws as their colours allow, then the cursor's
    /// underline. A cell is drawn only when it lies inside the clip area, edge to edge.
    /// The rest of `area` around `grid` takes the terminal's background.
    pub fn render(&mut self, fb: &mut Surface, area: Rect, grid: Rect, cell_w: usize, cell_h: usize,
                  font_size: f32, bitmap_height: bitmap_font::RasterHeight, ttf: Option<&mut CachedFont>) {
        if !self.dirty { return; }
        self.dirty = false;
        let (x_off, y_off) = (grid.x as usize, grid.y as usize);
        let max_x = (x_off + grid.w as usize).min(fb.width());
        let max_y = (y_off + grid.h as usize).min(fb.height());
        let rows = self.vt.size().1.min(max_y.saturating_sub(y_off) / cell_h.max(1));
        let cols = self.vt.size().0.min(max_x.saturating_sub(x_off) / cell_w.max(1));
        let geometry = (x_off, y_off, cols, rows, cell_w, cell_h, font_size.to_bits());
        if self.paint.repaints(geometry) {
            let (right, bottom) = (grid.x + (cols * cell_w) as i32, grid.y + (rows * cell_h) as i32);
            let (edge, end) = (area.x + area.w, area.y + area.h);
            let bg = libvt::BG_COLOR;
            for (x, y, x1, y1) in [(area.x, area.y, edge, grid.y), (area.x, grid.y, grid.x, bottom),
                (right, grid.y, edge, bottom), (area.x, bottom, edge, end)] {
                shapes::fill_rect(fb, x, y, x1 - x, y1 - y, Color::rgb(bg.r, bg.g, bg.b));
            }
        }
        let changed = self.paint.changes(&self.vt, &self.selection, geometry);
        if !changed.iter().any(|&cell| cell) { return; }
        let fg_of = |cell: &libvt::Cell, selected: bool| {
            let (c, _) = Paint::colors(cell, selected);
            Color::rgb(c.r, c.g, c.b)
        };
        let bg_of = |cell: &libvt::Cell, selected: bool| Paint::colors(cell, selected).1;
        fb.batch(|fb| {
            for row in 0..rows {
                let py = y_off + row * cell_h;
                let mut col = 0;
                while col < cols {
                    if !changed[row * cols + col] { col += 1; continue; }
                    let bg = bg_of(self.vt.view_cell(col, row), self.selection.contains(col, row));
                    let start = col;
                    while col < cols && changed[row * cols + col] && bg_of(self.vt.view_cell(col, row), self.selection.contains(col, row)) == bg {
                        col += 1;
                    }
                    shapes::fill_rect(fb, (x_off + start * cell_w) as i32, py as i32,
                        ((col - start) * cell_w) as i32, cell_h as i32, Color::rgb(bg.r, bg.g, bg.b));
                }
            }
        });
        let glyphs: Vec<(usize, usize, Color)> = (0..rows)
            .flat_map(|row| (0..cols).map(move |col| (col, row)))
            .filter(|&(col, row)| changed[row * cols + col] && self.vt.view_cell(col, row).display_char() != ' ')
            .map(|(col, row)| (col, row, fg_of(self.vt.view_cell(col, row), self.selection.contains(col, row))))
            .collect();
        if let Some(font) = ttf {
            let cells: Vec<_> = glyphs.iter().map(|&(col, row, fg)| ttf_font::CellGlyph {
                ch: self.vt.view_cell(col, row).display_char(),
                x: (x_off + col * cell_w) as i32,
                y: (y_off + row * cell_h) as i32,
                fg,
            }).collect();
            fb.push_clip(libgfx::surface::Rect::new(x_off as i32, y_off as i32,
                (max_x - x_off) as i32, (max_y - y_off) as i32));
            ttf_font::draw_cells(fb, font, &cells, font_size, cell_w, cell_h);
            fb.pop_clip();
        } else {
            // The bitmap font's advance is the cell width: a row's characters of one colour
            // in a run are one draw.
            let shown = |col, row| stand_in(self.vt.view_cell(col, row).display_char());
            let mut i = 0;
            while i < glyphs.len() {
                let (col, row, fg) = glyphs[i];
                let mut text = String::from(shown(col, row));
                let mut j = i + 1;
                while j < glyphs.len() && glyphs[j].1 == row && glyphs[j].2 == fg
                    && glyphs[j].0 == col + (j - i) && cell_w == bitmap_font::metrics_at(bitmap_height).char_width {
                    text.push(shown(glyphs[j].0, row));
                    j += 1;
                }
                bitmap_font::draw_text_at(fb, text.as_bytes(), x_off + col * cell_w, y_off + row * cell_h, fg, bitmap_height);
                i = j;
            }
        }
        fb.batch(|fb| {
            for row in 0..rows {
                for col in 0..cols {
                    let cell = self.vt.view_cell(col, row);
                    if changed[row * cols + col] && cell.underline {
                        shapes::fill_rect(fb, (x_off + col * cell_w) as i32,
                            (y_off + (row + 1) * cell_h - 1) as i32,
                            cell_w as i32, 1, fg_of(cell, self.selection.contains(col, row)));
                    }
                }
            }
        });
        // Cursor underline
        let (cursor_x, cursor_y) = self.vt.cursor();
        if self.vt.view_offset() == 0 && self.vt.cursor_visible() && cursor_y < rows && cursor_x < cols
            && changed[cursor_y * cols + cursor_x] {
            let cx = x_off + cursor_x * cell_w;
            let cy = y_off + cursor_y * cell_h + cell_h - 2;
            let w = cell_w.min(max_x.saturating_sub(cx));
            let h = 2usize.min(max_y.saturating_sub(cy));
            if w > 0 && h > 0 {
                shapes::fill_rect(fb, cx as i32, cy as i32, w as i32, h as i32, Color::WHITE);
            }
        }
    }
}

/// What the bitmap font draws for a character. It has no lines, blocks, or symbols, so these get
/// the ASCII that curses uses on a terminal without them (curs_addch(3), "Line Graphics").
fn stand_in(ch: char) -> char {
    match ch {
        '\u{2500}' | '\u{2501}' | '\u{2550}' | '\u{2574}' | '\u{2576}' | '\u{23ba}'..='\u{23bc}' => '-',
        '\u{2502}' | '\u{2503}' | '\u{2551}' | '\u{2575}' | '\u{2577}' => '|',
        '\u{23bd}' => '_',
        '\u{2500}'..='\u{257f}' | '\u{25c6}' => '+',
        '\u{2591}'..='\u{2593}' => ':',
        '\u{2588}' | '\u{2409}'..='\u{240d}' | '\u{2424}' => '#',
        '\u{2264}' => '<',
        '\u{2265}' => '>',
        '\u{2260}' => '!',
        '\u{3c0}' => '*',
        _ => ch,
    }
}
