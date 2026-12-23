use libbui::text::ScaledText;
use libgfx::ttf_font::CachedFont;

/// The most rows the panel shows; a longer list scrolls.
const MAX_ROWS: usize = 12;
/// Room for the desktop's bottom bar (at most 42 units), which covers windows and takes their
/// clicks.
const BAR_ROOM: i32 = 48;

pub struct Layout {
    /// The height the panel has to fit in.
    room: i32,
    pub text: ScaledText,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub search_x: i32,
    pub search_y: i32,
    pub search_w: i32,
    pub search_h: i32,
    pub list_y: i32,
    pub item_h: i32,
    /// What lies below the rows: a gap, the hint, a line for each catalog error, and a line
    /// for a program that did not start.
    pub foot: i32,
    /// From the hint's top to the next line's.
    pub foot_line: i32,
    pub visible_count: usize,
}
impl Layout {
    /// The panel as it opens on a display `screen_h` tall, which sizes the window. bwm puts the
    /// window's top a fifth of the way down, and the rest has to hold it, clear of the bar.
    pub fn opening(font: Option<&CachedFont>, size: f32, scale: u32, width: i32, screen_h: i32, errors: usize) -> Self {
        Self::new(font, size, scale, width, screen_h - screen_h / 5 - BAR_ROOM * scale as i32).panel(MAX_ROWS, errors)
    }
    /// For a panel at most `height` tall, in a window `width` wide.
    pub fn new(font: Option<&CachedFont>, size: f32, scale: u32, width: i32, height: i32) -> Self {
        let text = ScaledText::new(font, size, scale);
        let w = text.px(500).min(width);
        let x = (width - w) / 2;
        let (padding, top) = (text.px(16), text.px(24));
        // Whole logical units, which the list measures in.
        let units = |v: i32| (v + text.px(1) - 1) / text.px(1) * text.px(1);
        let search_h = units(text.px(44).max(text.line_h + text.px(8)));
        let item_h = units(text.px(36).max(2 * text.line_h + text.px(4)));
        // The hint and the errors are in the smaller size.
        let foot_line = units(text.px(20).max((text.line_h * 85 + 99) / 100));
        Self { room: height, text, x, y: 0, w, h: 0, search_x: x + padding, search_y: top,
            search_w: w - 2 * padding, search_h, list_y: top + search_h + text.px(8),
            item_h, foot: 0, foot_line, visible_count: 0 }
    }
    /// With `count` programs listed, over the lines for `errors` catalog errors.
    pub fn panel(mut self, count: usize, errors: usize) -> Self {
        let px = |n| self.text.px(n);
        self.foot = px(8) + self.foot_line + errors as i32 * self.text.line_h + px(24).max(self.foot_line + px(4));
        let fit = (self.room - self.list_y - self.foot) / self.item_h;
        self.visible_count = count.min(MAX_ROWS).min(fit.max(1) as usize);
        self.h = self.list_y + self.visible_count.max(1) as i32 * self.item_h + self.foot;
        self
    }
    /// The list's view, in device pixels: the rows that show, or one row's room when the
    /// list is empty. Its highlights, inset 4 units, line up with the search field's border.
    pub fn list_rect(&self) -> [i32; 4] {
        [self.search_x - self.text.px(5), self.list_y, self.search_w + self.text.px(10),
            self.visible_count.max(1) as i32 * self.item_h]
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}
