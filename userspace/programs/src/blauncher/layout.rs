//! Where the launcher's parts go, in logical units.
use libbui::Rect;

/// The most rows the panel shows; a longer list scrolls.
const MAX_ROWS: i32 = 12;
/// Two lines of text at the largest size they are drawn at.
const ROW_H: i32 = 40;
const WIDTH: i32 = 520;
const SEARCH_H: i32 = 36;
const LINE_H: i32 = 20;
/// Between the panel's edge and what is in it, and between the parts.
const PAD: i32 = 16;
const GAP: i32 = 8;
/// Room for the desktop's bottom bar (at most 42 units), which covers windows and takes their
/// clicks.
const BAR_ROOM: i32 = 48;

/// The window for a display `screen_h` tall and a catalog with `errors` bad lines. bwm puts
/// its top a fifth of the way down, and the rest has to hold it, clear of the bar.
pub fn window(screen_h: i32, errors: usize) -> (i32, i32) {
    let rest = PAD + SEARCH_H + GAP + GAP + (errors as i32 + 1) * LINE_H + PAD;
    let room = screen_h - screen_h / 5 - BAR_ROOM;
    (WIDTH, rest + ((room - rest) / ROW_H).clamp(1, MAX_ROWS) * ROW_H)
}

pub struct Layout {
    pub search: Rect,
    /// The rows' highlights, which the list insets, line up with the search field's sides.
    pub list: Rect,
    pub row_h: i32,
    /// A line for each bad catalog line, over the hint.
    pub errors: Vec<Rect>,
    pub hint: Rect,
}

impl Layout {
    pub fn new((w, h): (i32, i32), errors: usize) -> Self {
        let inside = |y: i32, h: i32| Rect::new(PAD, y, (w - 2 * PAD).max(0), h.max(0));
        let search = inside(PAD, SEARCH_H);
        let hint = inside(h - PAD - LINE_H, LINE_H);
        let foot = hint.y - errors as i32 * LINE_H;
        let top = search.bottom() + GAP;
        Self {
            search,
            list: Rect::new(PAD - 4, top, search.w + 8, (foot - GAP - top).max(0)),
            row_h: ROW_H,
            errors: (0..errors).map(|i| inside(foot + i as i32 * LINE_H, LINE_H)).collect(),
            hint,
        }
    }
}
