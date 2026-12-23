use libbui::text::ScaledText;
use libgfx::ttf_font::CachedFont;

pub struct Layout {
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
    pub visible_count: usize,
}
impl Layout {
    pub fn new(font: Option<&CachedFont>, size: f32, scale: u32, width: i32, _height: i32) -> Self {
        let text = ScaledText::new(font, size, scale);
        let w = text.px(500).min(width);
        let x = (width - w) / 2;
        let (padding, top) = (text.px(16), text.px(24));
        // Whole logical units, which the list measures in.
        let units = |v: i32| (v + text.px(1) - 1) / text.px(1) * text.px(1);
        let search_h = units(text.px(44).max(text.line_h + text.px(8)));
        let item_h = units(text.px(36).max(2 * text.line_h + text.px(4)));
        Self { text, x, y: 0, w, h: 0, search_x: x + padding, search_y: top,
            search_w: w - 2 * padding, search_h, list_y: top + search_h + text.px(8),
            item_h, visible_count: 0 }
    }
    pub fn panel(mut self, count: usize) -> Self {
        self.visible_count = count.min(12);
        self.h = self.list_y + self.visible_count.max(1) as i32 * self.item_h + self.text.px(32);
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
