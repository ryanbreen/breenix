use libbui::{layout::content_rect, text::ScaledText, Rect};
use libgfx::ttf_font::CachedFont;

pub struct Layout {
    pub text: ScaledText,
    /// The lines' area, between the tabs and the status bar, whose text it aligns too.
    pub content: Rect,
    pub status_y: i32,
    pub status_h: i32,
    pub visible: usize,
}
impl Layout {
    pub fn new(font: Option<&CachedFont>, size: f32, scale: u32, width: i32, height: i32) -> Self {
        let text = ScaledText::new(font, size, scale);
        let top = text.px(20);
        let status_h = text.px(18).max(text.line_h + text.px(4));
        let status_y = (height - status_h).max(top);
        let content = content_rect(Rect::new(0, top, width, status_y - top), scale);
        let visible = (content.h / text.line_h) as usize;
        Self { text, content, status_y, status_h, visible }
    }
    pub fn row_rect(&self, row: usize) -> [i32; 4] {
        [self.content.x, self.content.y + row as i32 * self.text.line_h, self.content.w, self.text.line_h]
    }
}
