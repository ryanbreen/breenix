//! What a gallery page is, and the layout the pages share: a captioned "States" card that
//! flows its samples left to right, and a "Try it" card whose last line says what the live
//! copy last reported. Pages draw through libbui only, so the host renderer can draw them.
use libbui::tree::{Flag, Node, Role};
use libbui::widget::Widget;
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::color::Color;
use libgfx::surface::Surface;

/// A gallery page: one shared part, its states, and a live copy.
pub trait Page {
    /// The sidebar's name for the page.
    fn name(&self) -> &'static str;
    /// One line under the page's title.
    fn about(&self) -> &'static str;
    /// Build the states and place the live copy, top to bottom, through `l`.
    fn lay(&mut self, l: &mut Layout);
    /// Draw the states and the live copy (the gallery draws the captions and cards).
    fn draw(&self, fb: &mut Surface, theme: &Theme);
    /// How many live controls Tab visits.
    fn stops(&self) -> usize {
        0
    }
    /// Give the keyboard to live control `stop`, or take it away; returns that control's bounds.
    fn focus(&mut self, _stop: Option<usize>) -> Option<Rect> {
        None
    }
    /// Whether a menu the page opened is showing. It then sees each pointer event and
    /// right-press before the sidebar and scroll bars do, and a press that closes it goes no
    /// further.
    fn holds_pointer(&self) -> bool {
        false
    }
    /// A pointer event; the gallery passes each one on, and each widget hit-tests it.
    fn pointer(&mut self, _input: &InputState) -> Reply {
        Reply::default()
    }
    /// A key for the focused live control.
    fn key(&mut self, _key: &KeyInput<'_>) -> bool {
        false
    }
    /// Whether the focused live control takes Tab itself now, as an open completion field does.
    fn takes_tab(&self) -> bool {
        false
    }
    /// The secondary (right) button pressed at (`x`, `y`).
    fn secondary(&mut self, _x: i32, _y: i32) -> Reply {
        Reply::default()
    }
    /// The time, in milliseconds, of the next key.
    fn set_time(&mut self, _time_ms: u64) {}
    /// Wheel `steps` (positive up) at (`x`, `y`): true when a live control scrolled.
    fn wheel(&mut self, _x: i32, _y: i32, _steps: i32) -> bool {
        false
    }
    /// What the live copy last reported, in one line.
    fn report(&self) -> &str {
        ""
    }
    /// The states' and live copy's nodes, each under `parent`, clipped to `clip`.
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node>;
}

/// What a pointer event did to a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// Something on the page looks different.
    pub redraw: bool,
    /// A press landed on this live control, which now has the keyboard.
    pub pressed: Option<usize>,
}

/// A line of text the gallery draws for a page: a heading, a caption, or a value.
#[derive(Clone, Debug)]
pub struct Text {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub size: f32,
    pub color: Color,
    /// The width it is shortened to fit, with an ellipsis.
    pub width: i32,
}

/// Where a page's parts go. Rectangles are logical and already moved by the page's scroll.
pub struct Layout<'t> {
    pub theme: &'t Theme,
    x: i32,
    w: i32,
    y: i32,
    top: i32,
    /// The part of the window the page shows, which rectangles past it are scrolled out of.
    view: Rect,
    flow: Option<Flow>,
    pub texts: Vec<Text>,
    pub cards: Vec<Rect>,
    /// The Try it card's last line.
    pub report: Option<Rect>,
}

struct Flow {
    card: Rect,
    x: i32,
    row_top: i32,
    row_h: i32,
}

/// The space inside a card, between samples, and above a section.
pub const PAD: i32 = 16;
pub const GAP: i32 = 20;
const ROW_GAP: i32 = 18;
const SECTION_GAP: i32 = 28;

impl<'t> Layout<'t> {
    /// A column `w` wide at `x`, whose top is at `y`, in a page that shows `view`.
    pub fn new(theme: &'t Theme, x: i32, y: i32, w: i32, view: Rect) -> Self {
        Self { theme, x, w, y, top: y, view, flow: None, texts: Vec::new(), cards: Vec::new(), report: None }
    }

    /// The part of the window the page shows.
    pub fn view(&self) -> Rect {
        self.view
    }

    pub fn text(&mut self, text: &str, x: i32, y: i32, size: f32, color: Color, width: i32) {
        self.texts.push(Text { text: text.into(), x, y, size, color, width });
    }

    /// The page's title and its line of explanation.
    pub fn title(&mut self, title: &str, about: &str) {
        let t = self.theme;
        self.text(title, self.x, self.y, t.text.display, t.text_primary, self.w);
        self.y += em(t.text.display) + 8;
        self.text(about, self.x, self.y, t.text.body, t.text_secondary, self.w);
        self.y += em(t.text.body);
    }

    /// A section heading, closing the card before it.
    pub fn section(&mut self, title: &str) {
        self.end_card();
        let t = self.theme;
        self.y += SECTION_GAP;
        self.text(title, self.x, self.y, t.text.heading, t.text_primary, self.w);
        self.y += em(t.text.heading) + 10;
    }

    /// The "States" section: a card the samples flow into.
    pub fn states(&mut self) {
        self.section("States");
        self.begin_card();
    }

    /// Open a card that `cell` fills.
    pub fn begin_card(&mut self) {
        self.end_card();
        let card = Rect::new(self.x, self.y, self.w, 0);
        self.flow = Some(Flow { card, x: card.x + PAD, row_top: card.y + PAD, row_h: 0 });
    }

    /// A sample `w` by `h` with `caption` above it, placed after the last one or on a new row.
    pub fn cell(&mut self, caption: &str, w: i32, h: i32) -> Rect {
        if self.flow.is_none() {
            self.begin_card();
        }
        let t = self.theme;
        let caption_h = em(t.text.small) + 8;
        let advance = w.max(libbui::text::text_width_at(caption.as_bytes(), t.text.small, t));
        let flow = self.flow.as_mut().unwrap();
        let right = flow.card.x + flow.card.w - PAD;
        if flow.x > flow.card.x + PAD && flow.x + advance > right {
            flow.row_top += flow.row_h + ROW_GAP;
            flow.x = flow.card.x + PAD;
            flow.row_h = 0;
        }
        let (x, top) = (flow.x, flow.row_top);
        flow.x += advance + GAP;
        flow.row_h = flow.row_h.max(caption_h + h);
        let width = (right - x).max(0);
        self.text(caption, x, top, t.text.small, t.text_secondary, width);
        Rect::new(x, top + caption_h, w, h)
    }

    /// A sample `w` by `h` centred in a cell `room` wide, for a part that draws past its box,
    /// so what spills shows without covering its neighbours.
    pub fn roomy(&mut self, caption: &str, room: i32, w: i32, h: i32) -> Rect {
        let r = self.cell(caption, room, h);
        Rect::new(r.x + (room - w) / 2, r.y, w, h)
    }

    /// Start the next cell on a new row.
    pub fn new_row(&mut self) {
        if let Some(flow) = self.flow.as_mut() {
            if flow.x > flow.card.x + PAD {
                flow.row_top += flow.row_h + ROW_GAP;
                flow.x = flow.card.x + PAD;
                flow.row_h = 0;
            }
        }
    }

    /// The width a cell may use inside a card.
    pub fn inner_width(&self) -> i32 {
        self.w - 2 * PAD
    }

    fn end_card(&mut self) {
        if let Some(flow) = self.flow.take() {
            let bottom = flow.row_top + flow.row_h + PAD;
            self.cards.push(Rect::new(flow.card.x, flow.card.y, flow.card.w, bottom - flow.card.y));
            self.y = bottom;
        }
    }

    /// The "Try it" section: a card `h` tall for the live copy, and a last line for what it
    /// reported. Returns the live copy's area.
    pub fn try_it(&mut self, h: i32) -> Rect {
        self.section("Try it");
        let line = self.theme.control_height;
        let card = Rect::new(self.x, self.y, self.w, h + 2 * PAD + line);
        self.cards.push(card);
        self.y += card.h;
        self.report = Some(Rect::new(card.x, card.y + card.h - line, card.w, line));
        Rect::new(card.x + PAD, card.y + PAD, card.w - 2 * PAD, h)
    }

    /// The height laid out so far, with the bottom margin.
    pub fn finish(&mut self) -> i32 {
        self.end_card();
        self.y - self.top + SECTION_GAP
    }
}

/// A logical em rounded up to whole units.
pub fn em(size: f32) -> i32 {
    size.ceil() as i32
}

/// `text` shortened with an ellipsis, at a character boundary, to fit `width` at `size`.
pub fn fit(text: &str, width: i32, size: f32, theme: &Theme) -> String {
    let wide = |s: &str| libbui::text::text_width_at(s.as_bytes(), size, theme);
    if wide(text) <= width {
        return text.into();
    }
    let mut end = text.len();
    while end > 0 {
        end -= 1;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let cut = format!("{}\u{2026}", text[..end].trim_end());
        if wide(&cut) <= width {
            return cut;
        }
    }
    String::new()
}

/// Draw a gallery text line, shortened to its width.
pub fn draw(fb: &mut Surface, t: &Text, theme: &Theme) {
    let shown = fit(&t.text, t.width, t.size, theme);
    libbui::text::draw_text_at(fb, shown.as_bytes(), t.x, t.y, t.size, t.color, theme);
}

/// Pointer snapshots that set a sample's state through its own `update`.
pub fn hover(r: Rect) -> InputState {
    InputState::from_raw(r.x + r.w / 2, r.y + r.h / 2, 0, 0, 0)
}
pub fn press(r: Rect) -> InputState {
    InputState::from_raw(r.x + r.w / 2, r.y + r.h / 2, 1, 0, 0)
}
pub fn press_at(x: i32, y: i32) -> InputState {
    InputState::from_raw(x, y, 1, 0, 0)
}
pub fn hover_at(x: i32, y: i32) -> InputState {
    InputState::from_raw(x, y, 0, 0, 0)
}

/// Each widget's nodes, keyed `parent/<caption>`, under `parent`.
pub fn nodes_of<'a, W: Widget + 'a>(
    shown: impl IntoIterator<Item = (&'a str, &'a W)>,
    parent: &str,
    clip: Rect,
    theme: &Theme,
) -> Vec<Node> {
    let mut out = Vec::new();
    for (caption, w) in shown {
        out.extend(w.tree_nodes(&key(parent, caption), Some(parent), clip, theme));
    }
    out
}

/// A child key: the parent's, a slash, and the caption in lower case with dashes.
pub fn key(parent: &str, caption: &str) -> String {
    let mut out = String::from(parent);
    out.push('/');
    let mut dash = false;
    for c in caption.chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !out.ends_with('/') {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else {
            dash = true;
        }
    }
    out
}

/// A node the page draws itself (a swatch, an avatar), reported as `role`.
pub fn node(key: String, parent: &str, role: Role, name: &str, bounds: Rect, clip: Rect) -> Node {
    let shown = bounds.intersection(clip);
    let mut flags = vec![Flag::Enabled];
    if shown.w > 0 && shown.h > 0 {
        flags.push(Flag::Visible);
    }
    Node {
        key,
        parent: Some(parent.into()),
        role,
        name: name.into(),
        value: serde_json::Value::Null,
        bounds: bounds.as_tree_rect(),
        clip: shown.as_tree_rect(),
        flags,
    }
}

/// Fill a logical rectangle.
pub fn fill(fb: &mut Surface, r: Rect, color: Color) {
    let s = fb.ui_scale() as i32;
    libgfx::shapes::fill_rect(fb, r.x * s, r.y * s, r.w * s, r.h * s, color);
}

/// Fill a logical rectangle with rounded corners.
pub fn round(fb: &mut Surface, r: Rect, radius: i32, color: Color) {
    libbui::widget::group::draw_tile(fb, &r, radius, color);
}

/// Clip drawing to a logical rectangle until the matching `pop_clip`.
pub fn clip(fb: &mut Surface, r: Rect) {
    let s = fb.ui_scale() as i32;
    fb.push_clip(libgfx::surface::Rect::new(r.x * s, r.y * s, r.w * s, r.h * s));
}
