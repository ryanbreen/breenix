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
    italic: bool,
    struck: bool,
    marks: [char; 2],
    /// It is the other half of the wide character before it.
    half: bool,
    /// It blinks, and this is the half of a second without it.
    gone: bool,
    selected: bool,
    cursor: Option<Cursor>,
}

/// What the cursor looks like. The shapes are those of `TermEmu::cursor_shape`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub at: (usize, usize),
    pub shape: u8,
    pub color: libvt::Color,
}

/// How the whole screen is shown now: with its default colours in each other's place (the mode
/// `?5h`), and in the half of a second without what blinks.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    pub reversed: bool,
    pub gone: bool,
}

impl Look {
    /// The colour that the text's or the background's own one is shown in.
    pub fn shown(self, color: libvt::Color) -> libvt::Color {
        match color {
            libvt::FG_COLOR if self.reversed => libvt::BG_COLOR,
            libvt::BG_COLOR if self.reversed => libvt::FG_COLOR,
            _ => color,
        }
    }

    /// The cursor, if the view shows it now.
    pub fn cursor(self, vt: &libvt::TermEmu) -> Option<Cursor> {
        let seen = vt.view_offset() == 0 && vt.cursor_visible() && !(self.gone && vt.cursor_blinks());
        let usual = if self.reversed { libvt::BG_COLOR } else { libvt::Color::rgb(255, 255, 255) };
        seen.then(|| Cursor { at: vt.cursor(), shape: vt.cursor_shape(), color: vt.cursor_color().unwrap_or(usual) })
    }
}

#[derive(Default)]
pub struct Paint {
    cells: Vec<Visual>,
    geometry: Option<(usize, usize, usize, usize, usize, usize, u32)>,
    reversed: bool,
    blinks: bool,
}
impl Paint {
    /// What lies behind selected text, whatever colours the text has of its own.
    const SELECTED: libvt::Color = libvt::Color::rgb(52, 88, 152);

    /// The colours a cell is drawn in: its text's, and its background's. The palette is legible
    /// on the terminal's own background; on any other, text is at least 4.5:1.
    pub fn colors(cell: &libvt::Cell, selected: bool, look: Look) -> (libvt::Color, libvt::Color) {
        let (own_fg, own_bg) = (look.shown(cell.fg), look.shown(cell.bg));
        // On a reversed screen the default text is dark, and a selection is dark too.
        let (fg, bg) = if selected { (if own_fg == libvt::BG_COLOR { libvt::FG_COLOR } else { own_fg }, Self::SELECTED) }
            else if cell.inverse { (own_bg, own_fg) } else { (own_fg, own_bg) };
        // Bold text stands out more from what is behind it, which is light on a reversed screen.
        let bold = |v: u8| if bg == libvt::FG_COLOR { v.saturating_sub(40) } else { v.saturating_add(40) };
        let fg = if cell.bold { libvt::Color::rgb(bold(fg.r), bold(fg.g), bold(fg.b)) } else { fg };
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

    /// Whether something in the last frame blinks.
    pub fn blinks(&self) -> bool { self.blinks }

    /// Whether the next `changes` repaints the whole grid, as for a new or resized surface.
    pub fn repaints(&self, geometry: (usize, usize, usize, usize, usize, usize, u32), look: Look) -> bool {
        self.geometry != Some(geometry) || self.reversed != look.reversed
    }

    pub fn changes(&mut self, vt: &libvt::TermEmu, selection: &Selection, look: Look,
        geometry: (usize, usize, usize, usize, usize, usize, u32)) -> Vec<bool> {
        let (_, _, cols, rows, _, _, _) = geometry;
        let reset = self.repaints(geometry, look);
        if reset { self.cells.clear(); }
        (self.geometry, self.reversed) = (Some(geometry), look.reversed);
        let cursor = look.cursor(vt);
        self.blinks = vt.view_offset() == 0 && vt.cursor_visible() && vt.cursor_blinks();
        let mut changed = Vec::with_capacity(cols * rows);
        for y in 0..rows {
            for x in 0..cols {
                let cell = vt.view_cell(x, y);
                let mut marks = ['\0'; 2];
                for (to, mark) in marks.iter_mut().zip(vt.marks(cell)) { *to = *mark; }
                self.blinks |= cell.blinks();
                let visual = Visual { ch: cell.display_char(), fg: cell.fg, bg: cell.bg,
                    bold: cell.bold, underline: cell.underline, inverse: cell.inverse,
                    italic: cell.italic(), struck: cell.struck(), marks, half: vt.view_text_char(x, y).is_none(), gone: look.gone && cell.blinks(),
                    selected: selection.contains(x, y), cursor: cursor.filter(|cursor| cursor.at == (x, y)) };
                let i = y * cols + x;
                changed.push(reset || self.cells[i] != visual);
                if reset { self.cells.push(visual); } else { self.cells[i] = visual; }
            }
        }
        changed
    }
}
