//! The look: libbui::theme's colors, type sizes, spacing, and corners. These values take
//! no input, so the page has no Try it section.
use libbui::tree::{Node, Role};
use libbui::{Rect, Theme};
use libgfx::color::Color;
use libgfx::surface::Surface;

use crate::page::{self, em, Layout};

enum Item {
    Swatch(Color),
    Type(f32),
    Space(i32),
    Corner(i32),
}

pub struct Page {
    items: Vec<(String, Rect, Item)>,
}

impl Page {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }
}

fn hex(c: Color) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Theme"
    }
    fn about(&self) -> &'static str {
        "The look every part draws with: its colors, type sizes, spacing, and corners."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let mut items = Vec::new();
        l.section("Colors");
        l.begin_card();
        for (name, c) in [
            ("panel_bg", t.panel_bg),
            ("widget_bg", t.widget_bg),
            ("widget_bg_hover", t.widget_bg_hover),
            ("widget_bg_active", t.widget_bg_active),
            ("accent", t.accent),
            ("focus_ring", t.focus_ring),
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
            ("text_active", t.text_active),
            ("border", t.border),
            ("separator", t.separator),
            ("selected_soft", t.selected_soft),
            ("selected_focus", t.selected_focus),
            ("scroll_track", t.scroll_track),
            ("scroll_thumb", t.scroll_thumb),
            ("sidebar.back", t.sidebar.back),
            ("group.back", t.group.back),
            ("group.edge", t.group.edge),
            ("badge.accent_back", t.badge.accent_back),
            ("badge.plain_back", t.badge.plain_back),
        ] {
            // The swatch, and its value under it, inside the cell.
            let r = l.cell(name, 112, 54);
            items.push((name.to_string(), r, Item::Swatch(c)));
        }
        l.section("Type sizes");
        l.begin_card();
        for (name, size) in [
            ("display", t.text.display),
            ("title", t.text.title),
            ("heading", t.text.heading),
            ("body", t.text.body),
            ("small", t.text.small),
            ("caption", t.text.caption),
        ] {
            l.new_row();
            let r = l.cell(&format!("{name}, {size} units"), l.inner_width(), em(size));
            items.push((format!("{name}, {size} units"), r, Item::Type(size)));
        }
        l.section("Spacing");
        l.begin_card();
        for (name, v) in [
            ("space.xs", t.space.xs),
            ("space.s", t.space.s),
            ("space.m", t.space.m),
            ("space.l", t.space.l),
            ("space.xl", t.space.xl),
            ("space.xxl", t.space.xxl),
            ("content_inset", t.content_inset),
            ("row_inset", t.row_inset),
            ("group.pad", t.group.pad),
        ] {
            let caption = format!("{name}, {v}");
            let r = l.cell(&caption, 64, 24);
            items.push((caption, r, Item::Space(v)));
        }
        l.section("Corners and sizes");
        l.begin_card();
        for (name, radius, h) in [
            ("radius", t.radius, t.control_height),
            ("group.radius", t.group.radius, t.group.row_height),
            ("tiles.radius", t.tiles.radius, t.tiles.small),
            ("tiles.large_radius", t.tiles.large_radius, t.tiles.large),
            ("control_height", t.radius, t.control_height),
            ("row_height", 0, t.row_height),
            ("group.tall_row_height", 0, t.group.tall_row_height),
            ("sidebar.row_height", 0, t.sidebar.row_height),
        ] {
            let caption = format!("{name}, {}", if name.contains("radius") { radius } else { h });
            let r = l.cell(&caption, 96, h);
            items.push((caption, r, Item::Corner(radius)));
        }
        self.items = items;
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, r, item) in &self.items {
            match item {
                Item::Swatch(c) => {
                    let swatch = Rect::new(r.x, r.y, r.w, 36);
                    page::round(fb, swatch, theme.radius, theme.border);
                    page::round(fb, swatch.inset(1), theme.radius - 1, *c);
                    let text = hex(*c);
                    let y = r.y + 40;
                    libbui::text::draw_text_at(fb, text.as_bytes(), r.x, y, theme.text.caption, theme.text_secondary, theme);
                }
                Item::Type(size) => {
                    let text = page::fit("Sample text in this size: The quick brown fox", r.w, *size, theme);
                    libbui::text::draw_text_at(fb, text.as_bytes(), r.x, r.y, *size, theme.text_primary, theme);
                }
                Item::Space(v) => {
                    page::fill(fb, Rect::new(r.x, r.y + 4, *v, r.h - 8), theme.accent);
                    page::fill(fb, Rect::new(r.x, r.y, 1, r.h), theme.border);
                    page::fill(fb, Rect::new(r.x + v, r.y, 1, r.h), theme.border);
                }
                Item::Corner(radius) => {
                    page::round(fb, *r, *radius, theme.border);
                    page::round(fb, r.inset(1), (*radius - 1).max(0), theme.widget_bg);
                }
            }
        }
    }
    fn nodes(&self, parent: &str, clip: Rect, _theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for (i, (name, r, item)) in self.items.iter().enumerate() {
            let mut n = page::node(format!("{parent}/theme-{i}"), parent, Role::Image, name, *r, clip);
            if let Item::Swatch(c) = item {
                n.value = serde_json::Value::String(hex(*c));
            }
            out.push(n);
        }
        out
    }
}
