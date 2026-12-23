use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;

/// A non-interactive text display widget.
pub struct Label {
    pub rect: Rect,
    pub text: &'static [u8],
    pub color: Option<Color>,
}

impl Label {
    pub fn new(rect: Rect, text: &'static [u8]) -> Self {
        Self {
            rect,
            text,
            color: None,
        }
    }

    /// Create a label with a custom text color.
    pub fn with_color(rect: Rect, text: &'static [u8], color: Color) -> Self {
        Self {
            rect,
            text,
            color: Some(color),
        }
    }

    /// Draw the label text at the widget's position.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let color = self.color.unwrap_or(theme.text_primary);
        crate::drawing::push_clip(fb, libgfx::surface::Rect::new(self.rect.x, self.rect.y, self.rect.w, self.rect.h));
        let line = alloc::string::String::from_utf8_lossy(self.text);
        // A box too short for a line of the look's text shows a smaller one whole.
        let size = if theme.radius > 0 { text::size_in(theme.text.body, self.rect.h, theme) } else { theme.text.body };
        // Three dots, as this widget's approved picture has. A box too narrow for them shows
        // what it can of them.
        let mut line = text::fit_with(&line, self.rect.w, size, theme, "...");
        if line.is_empty() && !self.text.is_empty() { line = "...".into(); }
        text::draw_text_at(fb, line.as_bytes(), self.rect.x, self.rect.y, size, color, theme);
        fb.pop_clip();
    }
}

impl super::Widget for Label {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Label::draw(self, fb, theme); }
    fn update(&mut self, _input: &crate::InputState) -> Self::Event { crate::WidgetEvent::None }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let n = super::node(key, parent, Role::Label, &super::name(self.text), self.rect, clip);
        n
    }
}
