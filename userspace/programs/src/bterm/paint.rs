//! Visual cell history for the window's retained terminal pixels, and the colours cells take.
use super::selection::Selection;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visual {
    ch: char,
    fg: libvt::Color,
    bg: libvt::Color,
    bold: bool,
    underline: bool,
    inverse: bool,
    selected: bool,
    cursor: bool,
}

#[derive(Default)]
pub struct Paint {
    cells: Vec<Visual>,
    geometry: Option<(usize, usize, usize, usize, usize, usize, u32)>,
}
impl Paint {
    /// What lies behind selected text, whatever colours the text has of its own.
    const SELECTED: libvt::Color = libvt::Color::rgb(52, 88, 152);

    /// The colours a cell is drawn in: its text's, and its background's. The palette is legible
    /// on the terminal's own background; on any other, text is at least 4.5:1.
    pub fn colors(cell: &libvt::Cell, selected: bool) -> (libvt::Color, libvt::Color) {
        let (fg, bg) = if selected { (cell.fg, Self::SELECTED) }
            else if cell.inverse { (cell.bg, cell.fg) } else { (cell.fg, cell.bg) };
        let bright = |c: libvt::Color| libvt::Color::rgb(c.r.saturating_add(40), c.g.saturating_add(40), c.b.saturating_add(40));
        let fg = if cell.bold { bright(fg) } else { fg };
        // Block, line, and Braille characters are pictures, and text of its background's colour is hidden.
        let drawn = matches!(cell.ch, '\u{2500}'..='\u{259f}' | '\u{2800}'..='\u{28ff}' | '\u{e0a0}'..='\u{e0d7}');
        if bg == libvt::BG_COLOR || drawn || (fg == bg && !selected) { (fg, bg) } else { (Self::readable(fg, bg), bg) }
    }

    /// `fg`, or the nearest colour to it toward white or black that is 4.5:1 against `bg`:
    /// a lighter one for text that is lighter than `bg` already, when that is enough.
    fn readable(fg: libvt::Color, bg: libvt::Color) -> libvt::Color {
        /// The sRGB curve, from a channel's value to its light.
        static LINEAR: std::sync::LazyLock<[f64; 256]> = std::sync::LazyLock::new(|| std::array::from_fn(|v| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        }));
        let linear = &*LINEAR;
        // Relative luminance, with the ratio's 0.05.
        let luminance = |c: libvt::Color| 0.2126 * linear[usize::from(c.r)] + 0.7152 * linear[usize::from(c.g)]
            + 0.0722 * linear[usize::from(c.b)] + 0.05;
        let under = luminance(bg);
        // White or black is at least 4.58:1 on any colour, so the search below finds one.
        let legible = |c: libvt::Color| { let over = luminance(c); over.max(under) >= over.min(under) * 4.51 };
        let toward = |end: u8, step: i32| {
            let part = |v: u8| (i32::from(v) + (i32::from(end) - i32::from(v)) * step / 8) as u8;
            libvt::Color::rgb(part(fg.r), part(fg.g), part(fg.b))
        };
        let ends = if luminance(fg) >= under { [255, 0] } else { [0, 255] };
        ends.into_iter().flat_map(|end| (0..=8).map(move |step| (end, step)))
            .map(|(end, step)| toward(end, step)).find(|&c| legible(c)).unwrap_or(fg)
    }

    pub fn invalidate(&mut self) { self.geometry = None; }

    /// Whether the next `changes` repaints the whole grid, as for a new or resized surface.
    pub fn repaints(&self, geometry: (usize, usize, usize, usize, usize, usize, u32)) -> bool {
        self.geometry != Some(geometry)
    }

    pub fn changes(&mut self, vt: &libvt::TermEmu, selection: &Selection,
        geometry: (usize, usize, usize, usize, usize, usize, u32)) -> Vec<bool> {
        let (_, _, cols, rows, _, _, _) = geometry;
        let reset = self.geometry != Some(geometry);
        if reset { self.cells.clear(); }
        self.geometry = Some(geometry);
        let cursor = (vt.view_offset() == 0 && vt.cursor_visible()).then(|| vt.cursor());
        let mut changed = Vec::with_capacity(cols * rows);
        for y in 0..rows {
            for x in 0..cols {
                let cell = vt.view_cell(x, y);
                let visual = Visual { ch: cell.display_char(), fg: cell.fg, bg: cell.bg,
                    bold: cell.bold, underline: cell.underline, inverse: cell.inverse,
                    selected: selection.contains(x, y), cursor: cursor == Some((x, y)) };
                let i = y * cols + x;
                changed.push(reset || self.cells[i] != visual);
                if reset { self.cells.push(visual); } else { self.cells[i] = visual; }
            }
        }
        changed
    }
}
