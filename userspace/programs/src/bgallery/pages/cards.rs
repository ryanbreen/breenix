//! Cards, badges, tiles, and avatars: libbui::widget::group.
use libbui::theme::Hue;
use libbui::tree::{Node, Role};
use libbui::widget::group::{self, BadgeKind};
use libbui::widget::text_field::TextField;
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, em, Layout, Reply};

enum Item {
    /// A group of rows with hairlines between them, each row's sample text.
    Card { rows: Vec<i32> },
    Avatar { name: &'static str, login: &'static str },
    Tile { hue: Hue, radius: i32 },
    Badge { kind: BadgeKind, text: &'static str },
}

pub struct Page {
    items: Vec<(&'static str, Rect, Item)>,
    name: TextField,
    avatar: Rect,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        // At its real size before it gets text: TextField scrolls its text for its width then.
        let mut name = TextField::new(Rect::new(0, 0, 260, Theme::active().control_height), 40);
        name.insert_str("Sample Person");
        Self { items: Vec::new(), name, avatar: Rect::new(0, 0, 0, 0), report: String::new() }
    }
}

fn badge_rect(r: Rect, text: &str, theme: &Theme) -> Rect {
    let w = group::badge_width(libbui::text::text_width_at(text.as_bytes(), theme.text.caption, theme), theme);
    Rect::new(r.x, r.y, w, theme.badge.height)
}

fn draw_avatar(fb: &mut Surface, r: Rect, name: &str, login: &str, theme: &Theme) {
    let hue = group::avatar_hue(if name.is_empty() { login } else { name }.as_bytes());
    page::round(fb, r, r.w / 2, group::hue(theme, hue));
    let initials = group::initials(name, login);
    let size = if r.w >= theme.tiles.avatar_large { theme.text.heading } else { theme.text.small };
    let w = libbui::text::text_width_at(initials.as_bytes(), size, theme);
    libbui::text::draw_text_at(fb, initials.as_bytes(), r.x + (r.w - w) / 2, r.y + (r.h - em(size)) / 2, size, theme.tiles.glyph, theme);
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Cards and badges"
    }
    fn about(&self) -> &'static str {
        "Grouped rows on a card, round avatars with initials, colored tiles, and badges."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let g = t.group;
        let mut items = Vec::new();
        l.states();
        let rows = vec![g.row_height, g.row_height, g.tall_row_height];
        items.push(("Card with rows", l.cell("Card with rows", 260, rows.iter().sum()), Item::Card { rows }));
        items.push(("Card, one row", l.cell("Card, one row", 200, g.row_height), Item::Card { rows: vec![g.row_height] }));
        let a = t.tiles.avatar;
        items.push(("Avatar", l.cell("Avatar", a, a), Item::Avatar { name: "Sample Person", login: "sample" }));
        let al = t.tiles.avatar_large;
        items.push(("Large avatar", l.cell("Large avatar", al, al), Item::Avatar { name: "Another Sample", login: "another" }));
        items.push(("Login only", l.cell("Login only", al, al), Item::Avatar { name: "", login: "sample" }));
        l.new_row();
        for (caption, side, radius, hue) in [
            ("Small tile", t.tiles.small, t.tiles.radius, Hue::Blue),
            ("Large tile", t.tiles.large, t.tiles.large_radius, Hue::Green),
            ("Hero tile", t.tiles.hero, t.tiles.hero_radius, Hue::Orange),
        ] {
            items.push((caption, l.cell(caption, side, side), Item::Tile { hue, radius }));
        }
        let accent = l.cell("Accent badge", 60, t.badge.height);
        items.push(("Accent badge", badge_rect(accent, "Sample", t), Item::Badge { kind: BadgeKind::Accent, text: "Sample" }));
        let plain = l.cell("Plain badge", 60, t.badge.height);
        items.push(("Plain badge", badge_rect(plain, "Sample", t), Item::Badge { kind: BadgeKind::Plain, text: "Sample" }));
        let long = l.cell("Long badge", 240, t.badge.height);
        let text = "A much longer sample badge text";
        items.push(("Long badge", badge_rect(long, text, t), Item::Badge { kind: BadgeKind::Plain, text }));
        l.new_row();
        let side = t.tiles.small;
        let r = l.cell("The ten hues", 10 * (side + 8) - 8, side);
        for (i, hue) in Hue::ALL.into_iter().enumerate() {
            let tile = Rect::new(r.x + i as i32 * (side + 8), r.y, side, side);
            items.push(("Hue", tile, Item::Tile { hue, radius: t.tiles.radius }));
        }
        l.new_row();
        items.push(("Very small card", l.cell("Very small card", 40, 16), Item::Card { rows: vec![16] }));
        let large = l.cell("Large card", 420, 3 * g.tall_row_height);
        items.push(("Large card", large, Item::Card { rows: vec![g.tall_row_height; 3] }));
        self.items = items;
        let area = l.try_it(al);
        self.avatar = Rect::new(area.x, area.y, al, al);
        self.name.rect = Rect::new(area.x + al + 16, area.y + (al - t.control_height) / 2, 260.min(area.w - al - 16).max(0), t.control_height);
        self.name.set_theme(t);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, r, item) in &self.items {
            match item {
                Item::Card { rows } => {
                    group::draw_group(fb, r, theme);
                    group::draw_rules(fb, r, rows, theme);
                    for i in 0..rows.len() {
                        let row = group::row_rect(r, rows, i);
                        let text = format!("Sample row {}", i + 1);
                        let y = row.y + (row.h - em(theme.text.body)) / 2;
                        let shown = page::fit(&text, row.w - 2 * theme.group.pad, theme.text.body, theme);
                        libbui::text::draw_text_at(fb, shown.as_bytes(), row.x + theme.group.pad, y, theme.text.body, theme.text_primary, theme);
                    }
                }
                Item::Avatar { name, login } => draw_avatar(fb, *r, name, login, theme),
                Item::Tile { hue, radius } => group::draw_tile(fb, r, *radius, group::hue(theme, *hue)),
                Item::Badge { kind, text } => {
                    group::draw_badge_back(fb, r, *kind, theme);
                    let (_, color) = group::badge_colors(*kind, theme);
                    let y = r.y + (r.h - em(theme.text.caption)) / 2;
                    libbui::text::draw_text_at(fb, text.as_bytes(), r.x + theme.badge.pad, y, theme.text.caption, color, theme);
                }
            }
        }
        draw_avatar(fb, self.avatar, self.name.text(), "sample", theme);
        self.name.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.name.set_focused(stop == Some(0));
        stop.map(|_| self.name.rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let before = self.name.is_focused();
        self.name.update(input);
        Reply {
            redraw: self.name.last_update_redraw() || before != self.name.is_focused(),
            pressed: (input.mouse_pressed && self.name.is_focused()).then_some(0),
        }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let before = self.name.text().to_string();
        self.name.key(key);
        if self.name.text() != before {
            let name = self.name.text();
            let hue = group::avatar_hue(if name.is_empty() { b"sample" } else { name.as_bytes() });
            self.report = format!("Initials \u{201c}{}\u{201d}, hue {hue:?}", group::initials(name, "sample"));
            return true;
        }
        self.name.last_update_redraw()
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for (i, (caption, r, item)) in self.items.iter().enumerate() {
            let role = match item {
                Item::Card { .. } => Role::List,
                Item::Badge { .. } => Role::Label,
                _ => Role::Image,
            };
            let name = match item {
                Item::Badge { text, .. } => text.to_string(),
                Item::Avatar { name, login } => group::initials(name, login),
                _ => caption.to_string(),
            };
            out.push(page::node(format!("{}-{i}", page::key(parent, caption)), parent, role, &name, *r, clip));
        }
        let initials = group::initials(self.name.text(), "sample");
        out.push(page::node(page::key(parent, "Try avatar"), parent, Role::Image, &initials, self.avatar, clip));
        out.extend(page::nodes_of([("Try name", &self.name)], parent, clip, theme));
        out
    }
}
