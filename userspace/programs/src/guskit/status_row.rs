//! The row over the image: the file's name, then how the last thing went. Logical units
//! throughout; this file does not call breengel or libbreenix, so the host tests draw exactly
//! what the app draws.
use std::borrow::Cow;

use libbui::widget::status_line::{StatusKind, StatusLine};
use libbui::{text, Rect, Theme};
use libgfx::surface::Surface;

pub struct StatusRow {
    row: Rect,
    /// The space between the name and the status.
    gap: i32,
    /// Its text is empty while there is no status.
    status: StatusLine,
}

impl StatusRow {
    pub fn new(row: Rect, gap: i32, kind: StatusKind, status: &str) -> Self {
        let mut line = StatusLine::new(row);
        if !status.is_empty() {
            line.show(kind, status, 0);
        }
        Self { row, gap, status: line }
    }
    /// `name` as the row shows it, ending in `mark` if it is shortened: the status has its whole
    /// width first, so a long name does not hide a failure. It is empty if the status needs the
    /// row. `measure` gives a text's width in the font the name is drawn in.
    pub fn name<'a>(&self, name: &'a str, mark: &str, theme: &Theme, measure: impl FnMut(&str) -> i32) -> Cow<'a, str> {
        let status = if self.status.text().is_empty() { 0 } else { self.gap + self.status.width(theme) };
        text::fit_measured(name, self.row.w - status, mark, measure)
    }
    /// Draw the status after a name `name_w` wide.
    pub fn draw(&self, fb: &mut Surface, name_w: i32, theme: &Theme) {
        let taken = if name_w > 0 { name_w + self.gap } else { 0 };
        let mut status = self.status.clone();
        status.set_rect(Rect::new(self.row.x + taken, self.row.y, (self.row.w - taken).max(0), self.row.h));
        status.draw(fb, theme);
    }
}
