//! The sheet of templates that File, New from Template opens over the window: a card for each, with a small picture and its
//! name, one's own (`super::shelf`) above the built-in ones, whose pictures their own recipes drew. A click opens one, or
//! the arrow keys and Return; Escape closes the sheet. With more cards than have room, they scroll.
//!
//! What else can be done with one of one's own is in the menu under the button with three dots beside its name. A click on
//! the card itself only ever opens it.
use super::{canvas::Canvas, file_io, scene::Drawing, libgfx, shelf::{Look, Own, Shelf}, templates::{Template, TEMPLATES}, text::Faces};
use libbui::{input::{InputState, Key, KeyInput}, shortcut::Shortcut, text, tree::{Flag, Node, Role}, widget::{button::Button, context_menu::ContextMenu, dialog::{centered, draw_backdrop, draw_panel, Kind}, menu_panel::{MenuEvent, MenuItem}, scroll_bar::ScrollBar, scroll_view::ScrollView, Widget}, Rect, Theme};
use libcollab::wire::Area;
use libgfx::{blit::{self, Source, Texture}, color::Color, surface::Surface};
use std::path::PathBuf;

const TITLE: &str = "Pick a picture to start from";
const MESSAGE: &str = "You get a new copy every time, so draw all over it.";
/// The same while there are none of one's own.
const FIRST: &str = "You get a new copy every time. Save as Template adds your own.";
const YOURS: &str = "Your templates";
const BUILT_IN: &str = "From Gus Kit";
/// How wide a card's picture is at most, in logical units, and its shape: that of the stage it is drawn on.
const WIDEST: i32 = 240;
const SHAPE: (i32, i32) = (5, 3);
/// Cards that would have to be narrower than the first to be all there at once are at least as wide as the second, and
/// scroll.
const NARROWEST: i32 = 104;
const COMFORTABLE: i32 = 150;
const MOST_COLUMNS: i32 = 6;
/// How wide a template is drawn at least for its card, in pixels, before it is made smaller.
const DRAWN: usize = 640;
/// How far the ring round the chosen card is from its picture, and how wide it is.
const RING: i32 = 4;
/// The side of the button beside the name of one's own.
const MORE: i32 = 22;
const OPEN: u16 = 1;
const RENAME: u16 = 2;
const DELETE: u16 = 3;

/// What a key or the pointer did in the sheet: `Own`, `Rename`, and `Delete` are about one's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer { Stay, Close, Open(usize), Own(usize), Rename(usize), Delete(usize) }

/// What the pointer is over: a card, or the button with the dots on it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Over { Card(usize), More(usize) }

pub struct Sheet {
    window: Rect,
    panel: Rect,
    /// The files of one's own templates, whose cards come first.
    own: Vec<PathBuf>,
    /// The cards, and all that the scroll view shows, are in its content.
    scroll: ScrollView,
    /// Where each card's picture is; its name is below it.
    cards: Vec<Rect>,
    /// What stands over a group of cards.
    headings: Vec<(&'static str, Rect)>,
    cancel: Button,
    /// The card that Return opens, which the arrow keys and the pointer move to.
    pub chosen: usize,
    over: Option<Over>,
    /// What the button went down on.
    pressed: Option<Over>,
    /// The menu of one of one's own.
    menu: Option<(ContextMenu, usize)>,
    /// Whether the last event changed what shows.
    pub redraw: bool,
}
impl Sheet {
    pub fn new(window: Rect, shelf: &Shelf, theme: &Theme) -> Self {
        let mut sheet = Self {
            window, panel: window, own: Vec::new(), scroll: ScrollView::new(window), cards: Vec::new(), headings: Vec::new(), cancel: Button::new(window, "Cancel").kind(Kind::Cancel), chosen: 0, over: None, pressed: None, menu: None, redraw: true,
        };
        sheet.lay_out(window, shelf, theme);
        sheet.chosen = 0;
        sheet
    }
    /// Place the cards over a window of that size, as large as they all fit there, or else scrolling.
    pub fn lay_out(&mut self, window: Rect, shelf: &Shelf, theme: &Theme) {
        let changed = self.know(shelf);
        let (pad, sp, gap, name) = (theme.dialog.pad, theme.space, theme.space.l, Self::name_height(theme));
        let (title, message) = (text::line_height_at(theme.text.title, theme), text::line_height_at(theme.text.body, theme));
        let (head, foot) = (pad + title + sp.xs + message + sp.l, sp.m + theme.dialog.button_height + pad);
        let (across, down) = (window.w - 2 * (sp.m + pad), window.h - 2 * sp.m - head - foot);
        let own = self.own.len() as i32;
        let mut groups = vec![("", TEMPLATES.len() as i32)];
        if own > 0 { groups = vec![(YOURS, own), (BUILT_IN, TEMPLATES.len() as i32)]; }
        let heading = if own > 0 { title + sp.m } else { 0 };
        let rows = |columns: i32| groups.iter().map(|(_, count)| (count + columns - 1) / columns).sum::<i32>();
        // What every row but the last of a group has below it, a heading's group has too.
        let beside = |columns: i32| groups.len() as i32 * heading + (rows(columns) - 1) * gap + rows(columns) * name;
        let by_width = |columns: i32| (across - (columns - 1) * gap) / columns;
        let fitted = |columns: i32| by_width(columns).min((down - beside(columns)) / rows(columns) * SHAPE.0 / SHAPE.1).min(WIDEST);
        let mut columns = (2..=MOST_COLUMNS).max_by_key(|&columns| (fitted(columns), columns)).unwrap_or(MOST_COLUMNS);
        let mut w = fitted(columns);
        if w < NARROWEST {
            columns = ((across + gap) / (COMFORTABLE + gap)).clamp(2, MOST_COLUMNS);
            w = by_width(columns).min(WIDEST);
        }
        let w = w.max(SHAPE.0);
        let h = w * SHAPE.1 / SHAPE.0;
        // The title is as wide as the narrowest sheet.
        let inner = (columns * w + (columns - 1) * gap).max(text::text_width_at(TITLE.as_bytes(), theme.text.title, theme) + 2).min(across);
        let whole = beside(columns) + rows(columns) * h;
        self.panel = centered(window, inner + 2 * pad, head + whole.min(down).max(0) + foot);
        let left = (inner - columns * w - (columns - 1) * gap) / 2 + RING;
        (self.cards, self.headings) = (Vec::new(), Vec::new());
        let mut y = RING;
        for (heads, count) in groups {
            if heading > 0 { self.headings.push((heads, Rect::new(left, y, columns * w + (columns - 1) * gap, title))); }
            y += heading;
            self.cards.extend((0..count).map(|i| Rect::new(left + i % columns * (w + gap), y + i / columns * (h + name + gap), w, h)));
            y += (count + columns - 1) / columns * (h + name + gap);
        }
        // The ring round a card shows whole at the sides too, and the bar is in the panel's margin.
        self.scroll.set_rect(Rect::new(self.panel.x + pad - RING, self.panel.y + head - RING, inner + 2 * RING + ScrollBar::DEFAULT_WIDTH, whole.min(down).max(0) + 2 * RING));
        self.scroll.set_content(0, whole + 2 * RING);
        let button = self.cancel.preferred_width(theme);
        self.cancel.rect = Rect::new(self.panel.right() - pad - button, self.panel.bottom() - pad - theme.dialog.button_height, button, theme.dialog.button_height);
        self.window = window;
        self.menu = None;
        if changed { self.choose(self.chosen, theme); }
    }
    /// Take in which templates there are, and return whether they are others now. The chosen one stays so while it is there,
    /// also under a new name, and a press that is under way is none any more.
    fn know(&mut self, shelf: &Shelf) -> bool {
        let own: Vec<PathBuf> = shelf.all.iter().map(|own| own.path.clone()).collect();
        if own == self.own { return false; }
        self.chosen = match self.own.get(self.chosen) {
            Some(path) => own.iter().position(|other| other == path).or_else(|| own.iter().position(|other| own.len() == self.own.len() && !self.own.contains(other))).unwrap_or(self.chosen.min(own.len())),
            // The first card of all is the first of one's own as soon as there are any.
            None if self.chosen == 0 => 0,
            None => self.chosen - self.own.len() + own.len(),
        };
        (self.own, self.over, self.pressed) = (own, None, None);
        true
    }
    fn name_height(theme: &Theme) -> i32 { theme.space.s + text::line_height_at(theme.text.title, theme).max(MORE) }
    /// Where a card is in the window: its picture, its picture and its name, and the button of one of one's own.
    fn card(&self, i: usize) -> Rect { self.scroll.place(self.cards[i]) }
    fn whole(&self, i: usize, theme: &Theme) -> Rect { let card = self.card(i); Rect::new(card.x, card.y, card.w, card.h + Self::name_height(theme)) }
    fn more(&self, i: usize, theme: &Theme) -> Option<Rect> { let card = self.whole(i, theme); (i < self.own.len()).then(|| Rect::new(card.right() - MORE, card.bottom() - MORE, MORE, MORE)) }
    /// How large the cards' pictures are, in device pixels.
    pub fn picture_size(&self, scale: i32) -> (usize, usize) { ((self.cards[0].w * scale) as usize, (self.cards[0].h * scale) as usize) }
    fn open(&self, i: usize) -> Answer { i.checked_sub(self.own.len()).map_or(Answer::Own(i), Answer::Open) }
    fn choose(&mut self, i: usize, theme: &Theme) {
        self.chosen = i;
        let card = self.cards[i];
        // The heading above the first row comes with it.
        let top = if card.y == self.cards[0].y { 0 } else { card.y - RING };
        self.scroll.reveal(Rect::new(0, top, 1, card.bottom() + Self::name_height(theme) + RING - top));
    }
    /// The menu of one of one's own, under its button.
    fn open_menu(&mut self, i: usize, at: Rect, theme: &Theme) {
        let items = vec![MenuItem::new(b"Open", OPEN, Shortcut::NONE), MenuItem::new(b"Rename...", RENAME, Shortcut::NONE), MenuItem::separator(), MenuItem::new(b"Delete...", DELETE, Shortcut::NONE)];
        let mut menu = ContextMenu::open(items, (at.x, at.bottom()), self.window, theme);
        // The release of the button that opened it is beside it, and does not close it.
        menu.update(&InputState::from_raw(at.x, at.y, 0, 0, 0));
        self.menu = Some((menu, i));
    }
    fn chose(&mut self, event: MenuEvent, i: usize) -> Answer {
        if event == MenuEvent::None { return Answer::Stay; }
        self.menu = None;
        match event {
            MenuEvent::Activated(OPEN) => Answer::Own(i),
            MenuEvent::Activated(RENAME) => Answer::Rename(i),
            MenuEvent::Activated(DELETE) => Answer::Delete(i),
            _ => Answer::Stay,
        }
    }

    pub fn key(&mut self, input: &KeyInput<'_>, theme: &Theme) -> Answer {
        if let Some((menu, i)) = &mut self.menu { let (event, i) = (menu.key(input), *i); return self.chose(event, i); }
        let (at, last) = (self.chosen, self.cards.len() - 1);
        // The card that is nearest to the present one in the next row that way.
        let row = |down: bool| {
            let y = self.cards[at].y;
            let rows = self.cards.iter().map(|card| card.y);
            let next = if down { rows.filter(|&other| other > y).min() } else { rows.filter(|&other| other < y).max() };
            (0..=last).filter(|&i| Some(self.cards[i].y) == next).min_by_key(|&i| (self.cards[i].x - self.cards[at].x).abs()).unwrap_or(at)
        };
        let to = match input.key {
            Key::Escape => return Answer::Close,
            Key::Enter | Key::Space => return self.open(at),
            Key::Delete | Key::Backspace if at < self.own.len() => return Answer::Delete(at),
            Key::Left => at.saturating_sub(1),
            Key::Tab if input.shift => at.checked_sub(1).unwrap_or(last),
            Key::Tab => if at == last { 0 } else { at + 1 },
            Key::Right => (at + 1).min(last),
            Key::Up | Key::PageUp => row(false),
            Key::Down | Key::PageDown => row(true),
            Key::Home => 0,
            Key::End => last,
            _ => return Answer::Stay,
        };
        self.choose(to, theme);
        Answer::Stay
    }
    /// The left button and the pointer. A card opens when the button goes up on the one it went down on.
    pub fn pointer(&mut self, input: &InputState, theme: &Theme) -> Answer {
        if let Some((menu, i)) = &mut self.menu {
            let (event, i) = (menu.update(input), *i);
            self.redraw = menu.last_update_redraw();
            return self.chose(event, i);
        }
        let cancelled = self.cancel.clicked(input);
        self.redraw = self.cancel.last_update_redraw();
        if cancelled { return Answer::Close; }
        let barred = self.scroll.update(input);
        self.redraw |= self.scroll.last_update_redraw();
        let (x, y) = (input.mouse_x, input.mouse_y);
        let over = (0..self.cards.len()).find(|&i| !barred && self.scroll.view().contains(x, y) && self.whole(i, theme).contains(x, y))
            .map(|i| if self.more(i, theme).is_some_and(|more| more.contains(x, y)) { Over::More(i) } else { Over::Card(i) });
        self.redraw |= over != self.over;
        self.over = over;
        if let Some(Over::Card(i) | Over::More(i)) = over {
            self.redraw |= i != self.chosen;
            self.chosen = i;
        }
        if input.mouse_pressed {
            self.pressed = over;
            if let Some(Over::More(i)) = over { if let Some(at) = self.more(i, theme) { self.open_menu(i, at, theme); } }
        }
        if input.mouse_released { if let Some(Over::Card(card)) = self.pressed.take().filter(|&pressed| over == Some(pressed)) { return self.open(card); } }
        Answer::Stay
    }
    /// The wheel. Returns whether that changed anything.
    pub fn wheel(&mut self, dx: i32, dy: i32) -> bool {
        let moved = self.menu.is_none() && self.scroll.wheel(dx, dy);
        // Another card is under the pointer now, which the next event of the pointer tells.
        if moved { (self.over, self.pressed) = (None, None); }
        moved
    }
    /// The timer of a held press on the scroll bar's track: how long until the next one, and what that does.
    pub fn wake(&mut self) -> Option<u64> { self.scroll.wake() }
    pub fn tick(&mut self, now_ms: u64) -> bool { self.scroll.tick(now_ms) }

    pub fn draw(&self, fb: &mut Surface, pictures: &Pictures, theme: &Theme) {
        let pad = theme.dialog.pad;
        draw_backdrop(fb, self.window, theme);
        draw_panel(fb, self.panel, theme);
        let (x, y, room) = (self.panel.x + pad, self.panel.y + pad, self.panel.w - 2 * pad);
        text::draw_text_medium_at(fb, text::fit(TITLE, room, theme.text.title, theme).as_bytes(), x, y, theme.text.title, theme.text_primary, theme);
        let y = y + text::line_height_at(theme.text.title, theme) + theme.space.xs;
        let message = if self.own.is_empty() { FIRST } else { MESSAGE };
        text::draw_text_at(fb, text::fit(message, room, theme.text.body, theme).as_bytes(), x, y, theme.text.body, theme.text_secondary, theme);
        self.scroll.draw_with(fb, theme, |fb| {
            for &(name, at) in &self.headings {
                let at = self.scroll.place(at);
                text::draw_text_medium_at(fb, name.as_bytes(), at.x, at.y, theme.text.title, theme.text_secondary, theme);
            }
            let view = self.scroll.view();
            for i in 0..self.cards.len() {
                let card = self.whole(i, theme);
                if card.bottom() + RING > view.y && card.y - RING < view.bottom() { self.draw_card(fb, i, pictures, theme); }
            }
        });
        self.cancel.draw(fb, theme);
        if let Some((menu, _)) = &self.menu { menu.draw(fb, theme); }
    }
    fn draw_card(&self, fb: &mut Surface, i: usize, pictures: &Pictures, theme: &Theme) {
        use libbui::drawing as shapes;
        let (card, scale) = (self.card(i), fb.ui_scale() as i32);
        let (out, color) = if i == self.chosen { (RING, theme.accent) } else { (theme.border_width, theme.border) };
        shapes::fill_rect(fb, card.x - out, card.y - out, card.w + 2 * out, card.h + 2 * out, color);
        let own = pictures.own.all.get(i).filter(|_| i < self.own.len());
        let (name, picture, damaged) = match own {
            Some(Own { name, look, .. }) => (name.as_str(), if let Look::Drawn(picture) = look { Some(picture) } else { None }, matches!(look, Look::Damaged)),
            None => { let i = i - self.own.len(); (TEMPLATES[i].name, pictures.textures.get(i), false) }
        };
        // Paper, until its picture is there, and what one of another shape leaves of the card.
        shapes::fill_rect(fb, card.x, card.y, card.w, card.h, if damaged || picture.is_some() { theme.widget_bg } else { Color::rgb(255, 255, 255) });
        if damaged { text::draw_in(fb, "Damaged", &card, text::Align::Center, theme.text.body, theme.text_secondary, theme); }
        if let Some(picture) = picture {
            let (w, h) = (picture.width() as i32, picture.height() as i32);
            blit::blit(fb, picture, card.x * scale + (card.w * scale - w) / 2, card.y * scale + (card.h * scale - h) / 2);
        }
        let mut room = Rect::new(card.x, card.bottom() + theme.space.s, card.w, Self::name_height(theme) - theme.space.s);
        if let Some(more) = self.more(i, theme) {
            room.w -= MORE;
            if self.over == Some(Over::More(i)) || self.menu.as_ref().is_some_and(|(_, of)| *of == i) { shapes::rounded_rect(fb, more.x, more.y, more.w, more.h, theme.radius, theme.widget_bg_hover); }
            for dot in [-6, 0, 6] { libgfx::smooth::disc(fb, (more.x + MORE / 2 + dot) * scale - 3 * scale / 2, (more.y + MORE / 2) * scale - 3 * scale / 2, 3 * scale, theme.text_primary); }
        }
        text::draw_in(fb, name, &room, text::Align::Center, theme.text.title, theme.text_primary, theme);
    }
    /// The sheet, `templates`; its cards, `template-` and `own-` with their numbers, each with whether its picture is there;
    /// `own-` with a number and `-more`, the buttons beside the names; its button; the scroll bar; and the open menu, in
    /// device pixels.
    pub fn nodes(&self, pictures: &Pictures, theme: &Theme, scale: i32) -> Vec<Node> {
        let node = |key: String, parent: &str, role: Role, name: &str, r: Rect, clip: Rect| Node {
            key, parent: Some(parent.into()), role, name: name.into(), value: serde_json::Value::Null, bounds: [r.x, r.y, r.w, r.h].map(i64::from), clip: [clip.x, clip.y, clip.w, clip.h].map(i64::from), flags: vec![Flag::Enabled, Flag::Visible],
        };
        let mut nodes = vec![node("templates".into(), "root", Role::Dialog, TITLE, self.panel, self.panel)];
        let view = self.scroll.view();
        for i in 0..self.cards.len() {
            let own = pictures.own.all.get(i).filter(|_| i < self.own.len());
            let (key, name, drawn, damaged) = match own {
                Some(own) => (format!("own-{i}"), own.name.as_str(), matches!(own.look, Look::Made(_) | Look::Drawn(_)), matches!(own.look, Look::Damaged)),
                None => { let i = i - self.own.len(); (format!("template-{i}"), TEMPLATES[i].name, i < pictures.textures.len(), false) }
            };
            let mut card = node(key, "templates", Role::Button, name, self.whole(i, theme), view);
            card.value = serde_json::json!({"drawn": drawn, "damaged": damaged});
            if i == self.chosen { card.flags.push(Flag::Selected); }
            nodes.push(card);
            if let Some(more) = self.more(i, theme) { nodes.push(node(format!("own-{i}-more"), "templates", Role::Button, "More", more, view)); }
        }
        nodes.push(node("templates-cancel".into(), "templates", Role::Button, "Cancel", self.cancel.rect, self.cancel.rect));
        nodes.extend(self.scroll.bar_nodes("templates", self.panel, theme));
        if let Some((menu, _)) = &self.menu { nodes.extend(menu.tree_nodes("templates-menu", Some("templates"), self.window, theme)); }
        for node in &mut nodes { (node.bounds, node.clip) = (node.bounds.map(|v| v * i64::from(scale)), node.clip.map(|v| v * i64::from(scale))); }
        nodes
    }
}

/// The cards' pictures, kept from one use of the sheet to the next, and one's own templates.
#[derive(Default)]
pub struct Pictures {
    size: (usize, usize),
    /// Those of the built-in ones that are drawn, in the templates' order.
    textures: Vec<Texture>,
    pub own: Shelf,
}
impl Pictures {
    /// Whether all of the built-in ones are there in that size.
    pub fn ready(&self, size: (usize, usize)) -> bool { self.size == size && self.textures.len() == TEMPLATES.len() }
    /// Draw one more. One at a time, so that the sheet is there at once and the pointer never waits.
    pub fn draw_one(&mut self, size: (usize, usize), faces: &Faces) -> Result<(), String> {
        if self.size != size { (self.size, self.textures) = (size, Vec::new()); }
        if let Some(template) = TEMPLATES.get(self.textures.len()) {
            let image = libimg::Decoded::png(&small(template, size, faces)?).map_err(|e| format!("template picture: {e:?}"))?;
            self.textures.push(Texture::from_decoded(image).map_err(|e| format!("template picture: {e}"))?);
        }
        Ok(())
    }
}
/// A template's picture in that size, as a PNG: drawn larger, as it opens, and then each pixel the mean of the ones it stands for.
fn small(template: &Template, (w, h): (usize, usize), faces: &Faces) -> Result<Vec<u8>, String> {
    let by = DRAWN.div_ceil(w);
    let (from_w, from_h) = (w * by, h * by);
    let still = picture(template, (from_w, from_h), faces).part(Area::new(0, 0, from_w as i32, from_h as i32)).still();
    shrink(&still, (from_w, from_h), (w, h)).ok_or("template picture: size")?
}
/// Those pixels in a smaller size, or a larger one, each the mean of the ones it stands for, as a PNG.
pub fn shrink(still: &[u8], (from_w, from_h): (usize, usize), (w, h): (usize, usize)) -> Option<Result<Vec<u8>, String>> {
    let span = |i: usize, from: usize, to: usize| { let start = i * from / to; start..((i + 1) * from / to).max(start + 1) };
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let (rows, columns) = (span(y, from_h, h), span(x, from_w, w));
            let mut sums = [0; 3];
            for j in rows.clone() { for pixel in still.get((j * from_w + columns.start) * 3..(j * from_w + columns.end) * 3)?.as_chunks::<3>().0 { for part in 0..3 { sums[part] += usize::from(pixel[part]); } } }
            rgb.extend(sums.map(|sum| (sum / (rows.len() * columns.len())) as u8));
        }
    }
    let small = Drawing::of_picture(Canvas::from_pixels(w, h, &rgb)?.into())?;
    Some(file_io::encode("small.png", &small, file_io::Look::default()))
}
/// A template on a piece of paper of that size.
pub fn picture(template: &Template, (w, h): (usize, usize), faces: &Faces) -> Drawing {
    let mut drawing = Drawing::default();
    for op in template.ops(Area::new(0, 0, w as i32, h as i32), faces) { drawing.act_alone(&op); }
    drawing
}
