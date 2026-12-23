//! Text in the desktop's display font: libbui::text's `draw_in`, `fit`, and `wrap`.
use libbui::text::{self, Align};
use libbui::tree::{Node, Role};
use libbui::widget::slider::Slider;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const PARAGRAPH: &str = "Text wraps at spaces to the width you give it. Drag the slider, \
    or choose another display font or size in the Font Picker, and it is laid out again.";
const MIN_W: f32 = 160.0;
const MAX_W: f32 = 480.0;

/// A sample in a visible box: one line placed by `draw_in`, or a wrapped block.
struct Sample {
    caption: &'static str,
    text: &'static str,
    rect: Rect,
    align: Option<Align>,
    size: f32,
}

pub struct Page {
    samples: Vec<Sample>,
    width: Slider,
    live: Rect,
    room: i32,
    report: String,
}

/// The height of `n` lines of body text.
fn lines(n: usize, theme: &Theme) -> i32 {
    n as i32 * text::line_height_at(theme.text.body, theme)
}

fn draw_block(fb: &mut Surface, words: &str, r: Rect, theme: &Theme) {
    let (size, step) = (theme.text.body, text::line_height_at(theme.text.body, theme));
    for (i, line) in text::wrap(words, r.w, size, theme).iter().enumerate() {
        text::draw_text_at(fb, line.as_bytes(), r.x, r.y + i as i32 * step, size, theme.text_primary, theme);
    }
}

impl Page {
    pub fn new() -> Self {
        let mut width = Slider::new(Rect::new(0, 0, 0, 0), MIN_W, MAX_W);
        width.set_step(10.0);
        width.value = 0.4;
        Self { samples: Vec::new(), width, live: Rect::new(0, 0, 0, 0), room: 0, report: String::new() }
    }
    fn live_width(&self) -> i32 {
        (self.width.mapped_value() as i32).min(self.room)
    }
    fn changed(&mut self) {
        self.live.w = self.live_width();
        self.report = format!("Wrapped at {} units", self.live.w);
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Text"
    }
    fn about(&self) -> &'static str {
        "Words in the desktop's display font, kept inside their boxes."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let (h, body) = (t.control_height, t.text.body);
        l.states();
        let mut samples = Vec::new();
        for (caption, words, w, align, size) in [
            ("Left", "Sample", 140, Align::Left, body),
            ("Center", "Sample", 140, Align::Center, body),
            ("Right", "Sample", 140, Align::Right, body),
            ("Shortened", "A name much longer than its box.png", 140, Align::Left, body),
            ("Accented, shortened", "Cr\u{e8}me br\u{fb}l\u{e9}e \u{e0} la vanille", 100, Align::Left, body),
            ("Symbols a font may lack", "\u{2191} \u{2193} \u{2192} \u{2713} \u{3b1}\u{3b2}\u{3b3}", 140, Align::Left, body),
            ("Heading", "Hxgp\u{c9}", 100, Align::Center, t.text.heading),
            ("Small", "Hxgp\u{c9}", 100, Align::Center, t.text.small),
            ("Caption", "Hxgp\u{c9}", 100, Align::Center, t.text.caption),
        ] {
            samples.push(Sample { caption, text: words, rect: l.cell(caption, w, h), align: Some(align), size });
        }
        l.new_row();
        let w = 200.min(l.inner_width());
        for (caption, words) in [
            ("Wrapped at 200", "A message breaks between words, and a new line\nstarts where the text has one."),
            ("A word wider than its line", "averylongfilenamewithoutanyspacesinitatall.png"),
        ] {
            let n = text::wrap(words, w, body, t).len();
            samples.push(Sample { caption, text: words, rect: l.cell(caption, w, lines(n, t)), align: None, size: body });
        }
        self.samples = samples;
        // Room for the narrowest setting, so the card keeps its height as the slider moves.
        let block = lines(text::wrap(PARAGRAPH, (MIN_W as i32).min(l.inner_width()), body, t).len(), t);
        let area = l.try_it(h + 12 + block);
        self.width.rect = Rect::new(area.x, area.y, 240.min(area.w), 20);
        self.room = area.w;
        self.live = Rect::new(area.x, area.y + h + 12, self.live_width(), block);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for s in &self.samples {
            // The box, so that text's place in it can be seen.
            if let Some(align) = s.align {
                page::round(fb, s.rect, theme.radius, theme.widget_bg_hover);
                text::draw_in(fb, s.text, &s.rect.inset(theme.space.s), align, s.size, theme.text_primary, theme);
            } else {
                draw_block(fb, s.text, s.rect, theme);
            }
        }
        self.width.draw(fb, theme);
        page::fill(fb, Rect::new(self.live.right() + 3, self.live.y, 1, self.live.h), theme.accent);
        draw_block(fb, PARAGRAPH, self.live, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.width.set_focused(stop == Some(0));
        stop.map(|_| self.width.rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        if let WidgetEvent::ValueChanged(_) = self.width.update(input) {
            self.changed();
        }
        reply.redraw = self.width.last_update_redraw();
        if input.mouse_pressed && self.width.rect.contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let WidgetEvent::ValueChanged(_) = self.width.key(key) {
            self.changed();
            return true;
        }
        false
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let label = |caption: &str, name: &str, r: Rect| page::node(page::key(parent, caption), parent, Role::Label, name, r, clip);
        let mut out: Vec<Node> = self.samples.iter().map(|s| label(s.caption, s.text, s.rect)).collect();
        out.extend(page::nodes_of([("Try width", &self.width)], parent, clip, theme));
        out.push(label("Try text", PARAGRAPH, self.live));
        out
    }
}
