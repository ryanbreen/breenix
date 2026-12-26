//! The sheet of templates that File, New from Template opens over the window: a card for each, with a small picture that
//! the template's own recipe drew, and its name. A click opens one, or the arrow keys and Return; Escape
//! closes the sheet.
use super::{canvas::Canvas, file_io, scene::Drawing, libgfx, templates::{Template, TEMPLATES}, text::Faces};
use libcollab::wire::Area;
use libbui::{input::{InputState, Key, KeyInput}, text, tree::{Flag, Node, Role}, widget::{button::Button, dialog::{centered, draw_backdrop, draw_panel, Kind}}, Rect, Theme};
use libgfx::{blit::{self, Texture}, color::Color, surface::Surface};

const TITLE: &str = "Pick a picture to start from";
const MESSAGE: &str = "You get a new copy every time, so draw all over it.";
/// How wide a card's picture is at most, in logical units, and its shape: that of the stage it is drawn on.
const WIDEST: i32 = 240;
const SHAPE: (i32, i32) = (5, 3);
/// How wide a template is drawn at least for its card, in pixels, before it is made smaller.
const DRAWN: usize = 640;
/// How far the ring round the chosen card is from its picture, and how wide it is.
const RING: i32 = 4;

/// What a key or the pointer did in the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer { Stay, Close, Open(usize) }

pub struct Sheet {
    window: Rect,
    panel: Rect,
    /// Where each card's picture is; its name is below it.
    cards: [Rect; TEMPLATES.len()],
    columns: usize,
    cancel: Button,
    /// The card that Return opens, which the arrow keys and the pointer move to.
    pub chosen: usize,
    /// The card that the button went down on.
    pressed: Option<usize>,
    /// Whether the last pointer event changed what shows.
    pub redraw: bool,
}
impl Sheet {
    pub fn new(window: Rect, theme: &Theme) -> Self {
        let mut sheet = Self {
            window, panel: window, cards: [window; TEMPLATES.len()], columns: 1, cancel: Button::new(window, "Cancel").kind(Kind::Cancel), chosen: 0, pressed: None, redraw: true,
        };
        sheet.lay_out(window, theme);
        sheet
    }
    /// Place the cards over a window of that size, as large as they all fit there.
    pub fn lay_out(&mut self, window: Rect, theme: &Theme) {
        let (pad, sp, count) = (theme.dialog.pad, theme.space, TEMPLATES.len() as i32);
        let (title, message, name) = (text::line_height_at(theme.text.title, theme), text::line_height_at(theme.text.body, theme), Self::name_height(theme));
        let (head, foot) = (pad + title + sp.xs + message + sp.l, sp.m + theme.dialog.button_height + pad);
        let (across, down) = (window.w - 2 * (sp.m + pad), window.h - 2 * sp.m - head - foot);
        let gap = sp.l;
        let wide = |columns: i32| {
            let rows = (count + columns - 1) / columns;
            let by_height = ((down - (rows - 1) * gap) / rows - name) * SHAPE.0 / SHAPE.1;
            ((across - (columns - 1) * gap) / columns).min(by_height).clamp(SHAPE.0, WIDEST)
        };
        let columns = (2..=5).max_by_key(|&columns| (wide(columns), columns)).unwrap_or(5);
        let (w, rows) = (wide(columns), (count + columns - 1) / columns);
        let h = w * SHAPE.1 / SHAPE.0;
        // The title is as wide as the narrowest sheet.
        let inner = (columns * w + (columns - 1) * gap).max(text::text_width_at(TITLE.as_bytes(), theme.text.title, theme) + 2).min(across);
        self.panel = centered(window, inner + 2 * pad, head + rows * (h + name) + (rows - 1) * gap + foot);
        let left = self.panel.x + (self.panel.w - columns * w - (columns - 1) * gap) / 2;
        for (i, card) in (0..count).zip(&mut self.cards) {
            *card = Rect::new(left + i % columns * (w + gap), self.panel.y + head + i / columns * (h + name + gap), w, h);
        }
        let button = self.cancel.preferred_width(theme);
        self.cancel.rect = Rect::new(self.panel.right() - pad - button, self.panel.bottom() - pad - theme.dialog.button_height, button, theme.dialog.button_height);
        (self.window, self.columns) = (window, columns as usize);
    }
    fn name_height(theme: &Theme) -> i32 { theme.space.s + text::line_height_at(theme.text.title, theme) }
    /// A card's picture and its name.
    fn whole(&self, card: Rect, theme: &Theme) -> Rect { Rect::new(card.x, card.y, card.w, card.h + Self::name_height(theme)) }
    /// How large the cards' pictures are, in device pixels.
    pub fn picture_size(&self, scale: i32) -> (usize, usize) { ((self.cards[0].w * scale) as usize, (self.cards[0].h * scale) as usize) }

    pub fn key(&mut self, input: &KeyInput<'_>) -> Answer {
        let (at, last) = (self.chosen, TEMPLATES.len() - 1);
        self.chosen = match input.key {
            Key::Escape => return Answer::Close,
            Key::Enter | Key::Space => return Answer::Open(at),
            Key::Left => at.saturating_sub(1),
            Key::Tab if input.shift => at.checked_sub(1).unwrap_or(last),
            Key::Tab => if at == last { 0 } else { at + 1 },
            Key::Right => (at + 1).min(last),
            Key::Up => at.checked_sub(self.columns).unwrap_or(at),
            // From above a gap in the last row it goes to the last card.
            Key::Down if at / self.columns < last / self.columns => (at + self.columns).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => at,
        };
        Answer::Stay
    }
    /// The left button and the pointer. A card opens when the button goes up on the one it went down on.
    pub fn pointer(&mut self, input: &InputState, theme: &Theme) -> Answer {
        let cancelled = self.cancel.clicked(input);
        self.redraw = self.cancel.last_update_redraw();
        if cancelled { return Answer::Close; }
        let over = self.cards.iter().position(|&card| self.whole(card, theme).contains(input.mouse_x, input.mouse_y));
        if let Some(over) = over {
            self.redraw |= over != self.chosen;
            self.chosen = over;
        }
        if input.mouse_pressed { self.pressed = over; }
        if input.mouse_released { if let Some(card) = self.pressed.take().filter(|&card| over == Some(card)) { return Answer::Open(card); } }
        Answer::Stay
    }

    pub fn draw(&self, fb: &mut Surface, pictures: &Pictures, theme: &Theme) {
        use libbui::drawing as shapes;
        let (pad, line, scale) = (theme.dialog.pad, theme.border_width, fb.ui_scale() as i32);
        draw_backdrop(fb, self.window, theme);
        draw_panel(fb, self.panel, theme);
        let (x, y, room) = (self.panel.x + pad, self.panel.y + pad, self.panel.w - 2 * pad);
        text::draw_text_medium_at(fb, text::fit(TITLE, room, theme.text.title, theme).as_bytes(), x, y, theme.text.title, theme.text_primary, theme);
        let y = y + text::line_height_at(theme.text.title, theme) + theme.space.xs;
        text::draw_text_at(fb, text::fit(MESSAGE, room, theme.text.body, theme).as_bytes(), x, y, theme.text.body, theme.text_secondary, theme);
        for (i, card) in self.cards.into_iter().enumerate() {
            let chosen = i == self.chosen;
            let (out, color) = if chosen { (RING, theme.accent) } else { (line, theme.border) };
            shapes::fill_rect(fb, card.x - out, card.y - out, card.w + 2 * out, card.h + 2 * out, color);
            // Paper, until its picture is there.
            match pictures.textures.get(i) {
                Some(picture) => blit::blit(fb, picture, card.x * scale, card.y * scale),
                None => shapes::fill_rect(fb, card.x, card.y, card.w, card.h, Color::rgb(255, 255, 255)),
            }
            let name = Rect::new(card.x, card.y + card.h + theme.space.s, card.w, text::line_height_at(theme.text.title, theme));
            text::draw_in(fb, TEMPLATES[i].name, &name, text::Align::Center, theme.text.title, theme.text_primary, theme);
        }
        self.cancel.draw(fb, theme);
    }
    /// The sheet, `templates`, its cards, `template-` and their numbers, each with whether its picture is there, and its
    /// button, in device pixels.
    pub fn nodes(&self, pictures: &Pictures, theme: &Theme, scale: i32) -> Vec<Node> {
        let node = |key: &str, parent: &str, role: Role, name: &str, r: Rect| {
            let bounds = [r.x, r.y, r.w, r.h].map(|v| i64::from(v * scale));
            Node { key: key.into(), parent: Some(parent.into()), role, name: name.into(), value: serde_json::Value::Null, bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible] }
        };
        let mut nodes = vec![node("templates", "root", Role::Dialog, TITLE, self.panel)];
        nodes.extend(TEMPLATES.iter().zip(self.cards).enumerate().map(|(i, (template, card))| {
            let mut card = node(&format!("template-{i}"), "templates", Role::Button, template.name, self.whole(card, theme));
            card.value = serde_json::json!({"drawn": i < pictures.textures.len()});
            if i == self.chosen { card.flags.push(Flag::Selected); }
            card
        }));
        nodes.push(node("templates-cancel", "templates", Role::Button, "Cancel", self.cancel.rect));
        nodes
    }
}

/// The cards' pictures, kept from one use of the sheet to the next.
#[derive(Default)]
pub struct Pictures {
    size: (usize, usize),
    /// Those that are drawn, in the templates' order.
    textures: Vec<Texture>,
}
impl Pictures {
    /// Whether all of them are there in that size.
    pub fn ready(&self, size: (usize, usize)) -> bool { self.size == size && self.textures.len() == TEMPLATES.len() }
    /// Draw one more. One at a time, so that the sheet is there at once and the pointer never waits.
    pub fn draw_one(&mut self, size: (usize, usize), faces: &Faces) -> Result<(), String> {
        if self.size != size { *self = Self { size, ..Self::default() }; }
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
    let still = picture(template, (w * by, h * by), faces).part(Area::new(0, 0, (w * by) as i32, (h * by) as i32)).still();
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            for part in 0..3 {
                let sum: usize = (0..by * by).map(|i| usize::from(still[((y * by + i / by) * w * by + x * by + i % by) * 3 + part])).sum();
                rgb.push((sum / (by * by)) as u8);
            }
        }
    }
    let small = Canvas::from_pixels(w, h, &rgb).and_then(|small| Drawing::of_picture(small.into())).ok_or("template picture: size")?;
    file_io::encode("template.png", &small, file_io::Look::default())
}
/// A template on a piece of paper of that size.
pub fn picture(template: &Template, (w, h): (usize, usize), faces: &Faces) -> Drawing {
    let mut drawing = Drawing::default();
    for op in template.ops(Area::new(0, 0, w as i32, h as i32), faces) { drawing.act_alone(&op); }
    drawing
}
