use libbui::{layout::content_rect, text::ScaledText, Rect};
use libgfx::ttf_font::CachedFont;

pub struct Layout {
    pub text: ScaledText,
    pub height: i32,
    /// What the window shows, inside its content inset.
    pub content: Rect,
    /// The list's width, left of the scroll bar.
    pub list_w: i32,
    pub row_h: i32,
    pub category_h: i32,
    pub list_y: i32,
    pub footer_h: i32,
    pub bar_y: i32,
    pub bar_h: i32,
}
impl Layout {
    pub fn new(font: Option<&CachedFont>, size: f32, scale: u32, width: i32, height: i32) -> Self {
        let mut text = ScaledText::new(font, size, scale);
        // The self-check's fallback is the existing 5x7 face, with a 6x8 cell.
        if font.is_none() { text.cell_w = text.px(6); text.line_h = text.px(8); }
        let row_h = text.px(18).max(text.line_h + text.px(2));
        let category_h = text.px(12).max(text.line_h + text.px(2));
        let content = content_rect(Rect::new(0, 0, width, height), scale);
        let bar_y = content.y + 2 * text.line_h + text.px(8);
        // libbui's progress bar with its detail line: the 6-unit track
        // (`widget::progress::TRACK`), the look's middle space, and a line of its body type
        // (`text::text_height`).
        let look = libbui::Theme::active();
        let line = if look.use_bitmap_font { 16 } else { look.text.body.ceil() as i32 };
        let bar_h = text.px(6 + look.space.m + line);
        let list_y = bar_y + bar_h + text.px(10);
        // The footer's line ends where the content does.
        let footer_h = text.px(24).max(text.line_h + text.px(4) + content.y);
        let list_w = content.w - text.px(16);
        Self { text, height, content, list_w, row_h, category_h, list_y, footer_h, bar_y, bar_h }
    }
    pub fn visible_h(&self) -> i32 { (self.height - self.list_y - self.footer_h).max(0) }
    pub fn scroll_rect(&self) -> [i32; 4] {
        [self.content.x + self.content.w - self.text.px(12), self.list_y, self.text.px(12), self.visible_h()]
    }
}
