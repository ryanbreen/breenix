use libbui::{layout::content_rect, text::ScaledText, Rect};
use libgfx::ttf_font::CachedFont;

/// The log's lines on a grid of the user's fixed-width font, in device pixels.
pub struct Layout {
    pub text: ScaledText,
    /// How far each character moves the pen, which is not a whole number of pixels.
    pub advance: f32,
    /// The lines' area, between the tabs and the status bar.
    pub content: Rect,
    pub visible: usize,
}
impl Layout {
    /// The grid in a window of `size` that keeps `top` for tabs and `bottom` for the status
    /// bar, in logical units.
    pub fn new(font: Option<&CachedFont>, font_size: f32, scale: u32, size: (i32, i32), top: i32, bottom: i32) -> Self {
        let text = ScaledText::new(font, font_size, scale);
        let advance = font.map_or(text.cell_w as f32, |f| f.advance_width(f.glyph_index('M'), text.size)).max(1.0);
        let area = Rect::new(0, text.px(top), text.px(size.0), text.px((size.1 - top - bottom).max(0)));
        let content = content_rect(area, scale);
        let visible = (content.h / text.line_h) as usize;
        Self { text, advance, content, visible }
    }
    pub fn row_rect(&self, row: usize) -> [i32; 4] {
        [self.content.x, self.content.y + row as i32 * self.text.line_h, self.content.w, self.text.line_h]
    }
}
