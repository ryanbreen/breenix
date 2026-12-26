//! Gus Kit's palette of tools: the toolkit's icon buttons for the tools and the line's sizes, its slider
//! for every size between them, the color well and the texture well, for a shape its styles, and while
//! the Text tool is chosen a well for its letters in the sizes' place, the popover each of them opens,
//! and the tooltip that names what the pointer rests on. While the pointer is on a size, a card beside
//! the palette shows how wide the line is.
//!
//! What a popover holds is Gus Kit's own (`paint` draws it at `Layout`'s rectangles): the hue
//! bar and the saturation and value square, which follow a drag until its release, and the
//! swatches, which act on a release. A texture's swatch closes its popover too: the next press
//! draws. The fonts and the letters' sizes stay open, to be tried on the text. While the popover is open the pointer is its alone, so the
//! press that closes it neither chooses a tool nor draws.
use libbui::widget::{icon_button::IconButton, popover::{Popover, PopoverEvent}, slider::Slider, tooltip::{Hint, Tooltip}, Widget};
use libbui::{shortcut::Shortcut, tree::Node, InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::{color::Color, surface::Surface};
use super::canvas::{shape::{self, Style}, textures::{Paint, TEXTURES}};
use super::layout::{Layout, LINES, SIZES as LETTERS, WIDTHS};
use super::NAMES;

/// Each tool's label and key, and its drawing.
const TOOLS: [(&str, u8, fn(&mut Surface, Rect, Color)); NAMES.len()] = [
    ("Pen", b'p', |fb, r, c| icon(fb, 0, r, c)),
    ("Brush", b'b', |fb, r, c| icon(fb, 1, r, c)),
    ("Line", b'l', |fb, r, c| icon(fb, 2, r, c)),
    ("Rectangle", b'r', |fb, r, c| icon(fb, 3, r, c)),
    ("Circle", b'c', |fb, r, c| icon(fb, 4, r, c)),
    ("Fill", b'f', |fb, r, c| icon(fb, 5, r, c)),
    ("Eraser", b'e', |fb, r, c| icon(fb, 6, r, c)),
    ("Text", b't', |fb, r, c| icon(fb, 7, r, c)),
    ("Pull slime and lava", b'h', |fb, r, c| icon(fb, 8, r, c)),
    ("Polygon", b'g', |fb, r, c| icon(fb, 9, r, c)),
    ("Select, move, and resize", b'v', |fb, r, c| icon(fb, 10, r, c)),
];
const SIZES: [(&str, u8, fn(&mut Surface, Rect, Color)); 3] = [
    ("Small", b'1', |fb, r, c| dot(fb, 0, r, c)),
    ("Medium", b'2', |fb, r, c| dot(fb, 1, r, c)),
    ("Large", b'3', |fb, r, c| dot(fb, 2, r, c)),
];

/// What the tooltips call the letters' sizes.
const LETTER_NAMES: [&str; LETTERS.len()] = ["16 pixels", "24 pixels", "32 pixels", "48 pixels", "64 pixels", "96 pixels", "144 pixels", "240 pixels"];

/// The styles of a shape, by their places in `Style::ALL`.
const STYLES: [(&str, &str, fn(&mut Surface, Rect, Color)); 3] = [
    ("outline", "Outline", |fb, r, c| icon(fb, 20, r, c)),
    ("filled", "Filled", |fb, r, c| icon(fb, 21, r, c)),
    ("both", "Filled, with an outline", |fb, r, c| icon(fb, 22, r, c)),
];

/// The tool in use, the one that `width` and `style` are of, which is another while a thing that it drew is selected,
/// how wide its line is, and the style of its shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chosen { pub tool: usize, pub of: usize, pub width: i32, pub style: Style }
impl Chosen {
    /// Whether the tool draws a line.
    pub fn has_width(&self) -> bool { !matches!(self.of, 5 | super::TEXT | super::PULL | super::SELECT) }
    /// Whether the tool draws a shape that can be filled.
    pub fn has_styles(&self) -> bool { matches!(self.of, shape::RECTANGLE | shape::CIRCLE | shape::POLYGON) }
}

/// What a click, a drag, or a key chose. A width is in pixels. A swatch is one of the presets, then a recent color, and a
/// texture is one of `TEXTURES`. A font and a size of letters are the popover's, by their places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice { Tool(usize), Size(usize), Width(i32), Style(Style), Hue(u16), Shade(u8, u8), Swatch(usize), Texture(usize), Font(usize), Letters(usize) }

/// The tool or the size a letter or a digit chooses: the keys the tooltips show.
pub fn shortcut(ascii: u8) -> Option<Choice> {
    let key = ascii.to_ascii_lowercase();
    TOOLS.iter().position(|t| t.1 == key).map(Choice::Tool).or_else(|| SIZES.iter().position(|s| s.1 == key).map(Choice::Size))
}

/// The part of the popover a press holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part { Hue, Shade, Swatch(usize) }

/// Which well's popover is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Well { Color, Texture, Letters }

/// What the palette's controls show: the tool with its width and style, the letters' font and size
/// while the Text tool is chosen, the color and the texture, whose popover is open, the control the
/// pointer is on, and whether it is held down there; and the same of the slider.
#[derive(Clone, Copy, PartialEq)]
pub struct Controls { chosen: Chosen, slide: (bool, bool), pub letters: Option<(usize, usize)>, paint: Paint, open: Option<Well>, touched: Option<(usize, bool)> }
impl Controls {
    /// Whether a well's popover is open, and whether the pointer is over the well.
    pub fn well(&self, well: Well) -> (bool, bool) {
        let at = TOOLS.len() + SIZES.len() + well as usize;
        (self.open == Some(well), self.touched.is_some_and(|(i, _)| i == at))
    }
}

/// What a choice or the pointer changes on the screen: the palette's controls, and the
/// popover and the tooltip, each with the part of the window it covers in logical units.
/// `P` is the colours the popover shows.
#[derive(Clone, Copy, PartialEq)]
pub struct Look<P> { controls: Controls, popover: Option<(Rect, P, Option<usize>)>, card: Option<(Rect, i32, Paint)>, tooltip: Option<Rect> }
impl<P: Copy + PartialEq> Look<P> {
    /// What to paint again, in device pixels, once this has become `now`.
    pub fn damage(&self, now: &Self, l: &Layout) -> Option<Rect> {
        let controls = (self.controls != now.controls).then(|| l.controls());
        let popovers = (self.popover != now.popover).then(|| [self.popover, now.popover]).into_iter().flatten().flatten().map(|p| p.0);
        let tooltips = (self.tooltip != now.tooltip).then(|| [self.tooltip, now.tooltip]).into_iter().flatten().flatten();
        let cards = (self.card != now.card).then(|| [self.card, now.card]).into_iter().flatten().flatten().map(|c| c.0);
        controls.into_iter().chain(cards).chain(popovers.chain(tooltips).map(|r| l.device(r))).reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
        })
    }
}

pub struct Panel {
    tools: [IconButton; NAMES.len()],
    sizes: [IconButton; 3],
    /// Its value is a place in `WIDTHS`.
    slider: Slider,
    /// Whether the pointer is over the slider, and whether it holds the thumb.
    slide: (bool, bool),
    styles: [IconButton; 3],
    /// The wells' clicks; what they show is painted over the whole of them.
    wells: [IconButton; 3],
    /// The font and size of the letters, by their places in the popover, while the Text tool is
    /// chosen: their well then has the place of the brush sizes.
    letters: Option<(usize, usize)>,
    popover: Option<(Well, Popover)>,
    held: Option<Part>,
    /// The swatch under the pointer.
    over: Option<usize>,
    pub tooltip: Tooltip,
    /// Whether the left button is down, which motion events do not carry.
    pub down: bool,
}
impl Panel {
    pub fn new(l: &Layout) -> Self {
        let button = |(name, key, draw): (&str, u8, fn(&mut Surface, Rect, Color)), r| IconButton::new(l.logical(r), name, draw).shortcut(Shortcut::key(key));
        Self {
            tools: core::array::from_fn(|i| button(TOOLS[i], l.tools[i])),
            sizes: core::array::from_fn(|i| button(SIZES[i], l.sizes[i])),
            slider: { let mut slider = Slider::new(l.logical(l.slider), 0.0, (WIDTHS.len() - 1) as f32).named("Size"); slider.set_step(1.0); slider },
            slide: (false, false),
            styles: core::array::from_fn(|i| IconButton::new(l.logical(l.styles[i]), STYLES[i].1, STYLES[i].2)),
            wells: [(l.well, "Color"), (l.texture_well, "Texture"), (l.letters_well, "Letters")].map(|(r, name)| IconButton::new(l.logical(r), name, |_, _, _| {})),
            letters: None, popover: None, held: None, over: None, tooltip: Tooltip::new(l.client), down: false,
        }
    }
    /// Follow a new layout, the open popover with it.
    pub fn lay_out(&mut self, l: &Layout, theme: &Theme) {
        for (button, r) in self.tools.iter_mut().zip(l.tools).chain(self.sizes.iter_mut().zip(l.sizes)).chain(self.styles.iter_mut().zip(l.styles)) { button.set_rect(l.logical(r)); }
        self.slider.rect = l.logical(l.slider);
        for (well, r) in self.wells.iter_mut().zip([l.well, l.texture_well, l.letters_well]) { well.set_rect(l.logical(r)); }
        self.tooltip.set_rect(l.client);
        if let Some((well, popover)) = &mut self.popover { *popover = l.open_popover(*well, theme); }
    }
    fn buttons(&self) -> impl Iterator<Item = &IconButton> { self.tools.iter().chain(&self.sizes).chain(&self.wells).chain(&self.styles) }
    /// Show the letters' well with that font and size, or else the brush sizes.
    pub fn set_letters(&mut self, letters: Option<(usize, usize)>) {
        // What goes has the pointer no more.
        if letters.is_some() != self.letters.is_some() { self.leave(); }
        self.letters = letters;
    }

    pub fn is_open(&self) -> bool { self.popover.is_some() }
    pub fn shows(&self, well: Well) -> bool { self.popover.as_ref().is_some_and(|(of, _)| *of == well) }
    /// The swatch under the pointer.
    pub fn over(&self) -> Option<usize> { self.over }
    pub fn open(&mut self, well: Well, l: &Layout, theme: &Theme) {
        // The pointer is the popover's from now on.
        self.leave();
        self.popover = Some((well, l.open_popover(well, theme)));
    }
    fn close(&mut self) {
        // A swatch's name goes with it.
        self.leave();
        self.popover = None;
    }

    /// The left button and the pointer, `at` its device pixel: the hue bar has a column for
    /// each. Returns what they chose, of what `chosen` leaves to choose.
    pub fn pointer(&mut self, chosen: Chosen, input: &InputState, at: (i32, i32), l: &Layout, theme: &Theme) -> Option<Choice> {
        if self.is_open() { return self.pick(input, at, l); }
        let mut choice = None;
        for (i, button) in self.tools.iter_mut().enumerate() { if button.update(input) == WidgetEvent::Clicked { choice = Some(Choice::Tool(i)); } }
        let text = self.letters.is_some();
        let (sizes, styles) = (chosen.has_width(), chosen.has_styles());
        for (i, button) in self.sizes.iter_mut().enumerate().filter(|_| sizes) { if button.update(input) == WidgetEvent::Clicked { choice = Some(Choice::Size(i)); } }
        for (button, style) in self.styles.iter_mut().zip(Style::ALL).filter(|_| styles) { if button.update(input) == WidgetEvent::Clicked { choice = Some(Choice::Style(style)); } }
        if sizes {
            self.slider.value = slider_value(chosen.width);
            if let WidgetEvent::ValueChanged(at) = self.slider.update(input) { choice = Some(Choice::Width(WIDTHS[(at + 0.5) as usize])); }
            let over = self.slider.rect.contains(input.mouse_x, input.mouse_y);
            self.slide = (over && (!input.mouse_down || self.slide.1 || input.mouse_pressed), input.mouse_down && (self.slide.1 || input.mouse_pressed && over));
        }
        let mut opens = None;
        for (button, well) in self.wells.iter_mut().zip([Well::Color, Well::Texture, Well::Letters]).filter(|(_, well)| text || *well != Well::Letters) { if button.update(input) == WidgetEvent::Clicked { opens = Some(well); } }
        let sizes = self.sizes.iter().filter(|_| sizes).chain(self.styles.iter().filter(|_| styles));
        self.tooltip.update(input, self.tools.iter().chain(sizes).chain(&self.wells[..if text { 3 } else { 2 }]).map(IconButton::hint));
        if let Some(well) = opens { self.open(well, l, theme); }
        choice
    }
    /// The pointer while the popover is open.
    fn pick(&mut self, input: &InputState, at: (i32, i32), l: &Layout) -> Option<Choice> {
        let (well, popover) = self.popover.as_mut()?;
        let well = *well;
        if popover.update(input) == PopoverEvent::Closed { self.close(); return None; }
        let under = |rects: &[Rect], more: &[Rect]| rects.iter().chain(more).position(|r| r.contains(at.0, at.1));
        let swatch = match well { Well::Color => under(&l.presets, &l.recent), Well::Texture => under(&l.textures, &[]), Well::Letters => under(&l.fonts, &l.letters) };
        let hint = |r: &Rect, text| Hint { control: l.logical(*r), text, shortcut: Shortcut::NONE };
        match well {
            Well::Color => {}
            Well::Texture => self.tooltip.update(input, TEXTURES.iter().zip(&l.textures).map(|(t, r)| hint(r, t.name))),
            Well::Letters => self.tooltip.update(input, LETTER_NAMES.iter().zip(&l.letters).map(|(name, r)| hint(r, name))),
        }
        if input.mouse_pressed {
            self.held = if well != Well::Color { swatch.map(Part::Swatch) } else if l.hue.contains(at.0, at.1) { Some(Part::Hue) } else if l.sv.contains(at.0, at.1) { Some(Part::Shade) } else { swatch.map(Part::Swatch) };
        }
        let held = self.held.filter(|_| input.mouse_down || input.mouse_released);
        if !input.mouse_down { self.held = None; }
        // A swatch lights up under a free pointer, or while its own press is over it.
        self.over = swatch.filter(|&i| !input.mouse_down || held == Some(Part::Swatch(i)));
        match held? {
            Part::Hue => Some(Choice::Hue(l.hue_at(at.0))),
            Part::Shade => { let (s, v) = l.sv_at(at.0, at.1); Some(Choice::Shade(s, v)) }
            Part::Swatch(i) if !input.mouse_released || swatch != Some(i) => None,
            Part::Swatch(i) => Some(match well {
                Well::Color => Choice::Swatch(i),
                Well::Texture => { self.close(); Choice::Texture(i) }
                Well::Letters => i.checked_sub(l.fonts.len()).map_or(Choice::Font(i), Choice::Letters),
            }),
        }
    }
    /// A key: Escape closes the popover. Returns whether it did.
    pub fn key(&mut self, input: &KeyInput<'_>) -> bool {
        let closed = self.popover.as_mut().is_some_and(|(_, p)| p.key(input) == PopoverEvent::Closed);
        if closed { self.close(); }
        closed
    }
    /// The pointer left the window, or something else has it now.
    pub fn leave(&mut self) {
        let outside = InputState::from_raw(-1, -1, 0, 0, 0);
        for button in self.tools.iter_mut().chain(&mut self.sizes).chain(&mut self.wells).chain(&mut self.styles) { button.update(&outside); }
        self.slider.update(&outside);
        self.slide = (false, false);
        self.tooltip.update(&outside, []);
        (self.held, self.over) = (None, None);
    }

    pub fn controls(&self, chosen: Chosen, paint: Paint) -> Controls {
        let touched = self.buttons().map(IconButton::touched).enumerate().find(|(_, (over, _))| *over).map(|(i, (_, pressed))| (i, pressed));
        Controls { chosen, slide: self.slide, letters: self.letters, paint, open: self.popover.as_ref().map(|(well, _)| *well), touched }
    }
    /// Whether the card shows: the pointer is on a size, or drags the slider wherever it goes.
    pub fn sizing(&self, chosen: Chosen) -> bool {
        chosen.has_width() && (self.slide.0 || self.slide.1 || self.sizes.iter().any(|b| b.touched().0))
    }
    /// What shows now, with `colors` in the popover, and the size in the `card`.
    pub fn look<P: Copy + PartialEq>(&self, controls: Controls, colors: P, card: Rect, theme: &Theme) -> Look<P> {
        let card = self.sizing(controls.chosen).then_some((card, controls.chosen.width, controls.paint));
        Look { controls, card, popover: self.popover.as_ref().map(|(_, p)| (p.covers(theme), colors, self.over)), tooltip: self.tooltip.covers(theme) }
    }

    /// Draw the buttons and the slider on a surface that shows the window from `left` and `top` on.
    pub fn draw_controls(&self, fb: &mut Surface, (left, top): (i32, i32), chosen: Chosen, theme: &Theme) {
        for (_, mut button) in self.selected(chosen) {
            button.rect.x -= left;
            button.rect.y -= top;
            button.draw(fb, theme);
        }
        if let Some(mut slider) = self.slider(chosen) {
            slider.rect.x -= left;
            slider.rect.y -= top;
            slider.draw(fb, theme);
        }
    }
    /// The buttons of the tools, the sizes, and the styles, as far as the tool has them, with their
    /// keys in the tree, the ones in use selected. A tool that draws no line has its sizes greyed out.
    fn selected(&self, chosen: Chosen) -> Vec<(String, IconButton)> {
        let tools = NAMES.iter().zip(&self.tools).enumerate().map(|(i, (name, b))| (format!("tool-{name}"), b, i == chosen.tool, true));
        let line = chosen.has_width();
        let sizes = SIZES.iter().zip(&self.sizes).zip(LINES).filter(|_| self.letters.is_none())
            .map(|((s, b), width)| (format!("size-{}", s.0.to_ascii_lowercase()), b, line && width == chosen.width, line));
        let styles = STYLES.iter().zip(&self.styles).zip(Style::ALL).filter(|_| chosen.has_styles())
            .map(|((s, b), style)| (format!("style-{}", s.0), b, style == chosen.style, true));
        tools.chain(sizes).chain(styles).map(|(key, b, selected, enabled)| {
            let mut b = b.clone();
            b.set_selected(selected);
            b.set_enabled(enabled);
            (key, b)
        }).collect()
    }
    /// The slider at the width of the line, unless the letters are in its place.
    fn slider(&self, chosen: Chosen) -> Option<Slider> {
        if self.letters.is_some() { return None; }
        let mut slider = self.slider.clone();
        slider.value = slider_value(chosen.width);
        slider.set_enabled(chosen.has_width());
        Some(slider)
    }
    pub fn draw_popover(&self, fb: &mut Surface, theme: &Theme) { if let Some((_, p)) = &self.popover { p.draw(fb, theme); } }

    /// The nodes of the buttons, `tool-<name>`, `size-<name>`, and `style-<name>`, and of the slider,
    /// `size-slider`, whose value is a place in `WIDTHS`; and the popover's and the tooltip's while they
    /// show, in logical units.
    pub fn nodes(&self, chosen: Chosen, window: Rect, theme: &Theme) -> Vec<Node> {
        let mut nodes: Vec<Node> = self.selected(chosen).into_iter().map(|(key, b)| b.tree_node(&key, Some("root"), window)).collect();
        nodes.extend(self.slider(chosen).map(|s| s.tree_node("size-slider", Some("root"), window)));
        if let Some((well, p)) = &self.popover { nodes.push(p.tree_node(["color-popover", "texture-popover", "letters-popover"][*well as usize], Some("root"), window)); }
        nodes.extend(self.tooltip.tree_nodes("tooltip", Some("root"), window, theme));
        nodes
    }
}

/// Where the slider's thumb is for a width, or for the next one that it stops at.
fn slider_value(width: i32) -> f32 {
    WIDTHS.partition_point(|&w| w < width).min(WIDTHS.len() - 1) as f32 / (WIDTHS.len() - 1) as f32
}

/// The dot that a line of that size leaves, at the image's scale, in the middle of `r`.
fn dot(fb: &mut Surface, size: usize, r: Rect, color: Color) {
    let s = fb.ui_scale() as i32;
    let d = LINES[size] * s;
    libgfx::smooth::disc(fb, r.x * s + (r.w * s - d) / 2, r.y * s + (r.h * s - d) / 2, d, color);
}

type Shape = Vec<[f32; 2]>;

/// The icon of a tool, or of a style after those, on a sixteen-unit grid in the logical square `r`.
fn icon(fb: &mut Surface, tool: usize, r: Rect, color: Color) {
    let s = fb.ui_scale() as i32;
    let side = r.w * s;
    let k = side as f32 / 16.0;
    let key = 0x6C5A_0000_0000_0000u64 | (tool as u64) << 32 | side as u64;
    libgfx::smooth::outline(fb, key, r.x * s, r.y * s, side, side, || {
        drawing(tool).into_iter().map(|c| c.into_iter().map(|[x, y]| [x * k, y * k]).collect()).collect()
    }, color);
}

/// A tool's shapes: those wound one way join, and a `hole` cuts into them.
fn drawing(tool: usize) -> Vec<Shape> {
    // A point `t` along the diagonal from the bottom left corner up, and `u` to its right.
    let slant = |points: &[[f32; 2]]| -> Shape {
        const D: f32 = core::f32::consts::FRAC_1_SQRT_2;
        solid(points.iter().map(|&[t, u]| [1.6 + (t + u) * D, 14.4 - (t - u) * D]).collect())
    };
    match tool {
        // Pen: a pencil, its point and its end.
        0 => vec![
            slant(&[[0.0, 0.0], [4.4, -2.1], [12.2, -2.1], [12.2, 2.1], [4.4, 2.1]]),
            slant(&[[13.3, -2.1], [15.6, -2.1], [16.6, -1.1], [16.6, 1.1], [15.6, 2.1], [13.3, 2.1]]),
        ],
        // Brush: a tapering handle and a head of bristles.
        1 => vec![
            slant(&[[0.0, -0.9], [1.4, -2.1], [3.2, -2.9], [5.2, -2.7], [6.8, -1.7], [6.8, 1.7], [5.4, 2.6], [3.6, 2.5], [2.2, 1.6], [1.2, 0.2]]),
            slant(&[[7.8, -1.5], [16.6, -0.9], [17.2, 0.0], [16.6, 0.9], [7.8, 1.5]]),
        ],
        2 => vec![stroke([2.6, 13.4], [13.4, 2.6], 1.7)],
        3 => vec![round(1.6, 3.0, 12.8, 10.0, 1.4), hole(round(3.1, 4.5, 9.8, 7.0, 0.3))],
        4 => vec![circle(8.0, 8.0, 6.5), hole(circle(8.0, 8.0, 5.0))],
        // Fill: a tipped pail, half full, and the drop it pours.
        5 => vec![
            solid(vec![[6.9, 2.4], [12.7, 8.2], [6.9, 14.0], [1.1, 8.2]]),
            hole(vec![[6.9, 4.7], [10.1, 7.9], [3.7, 7.9]]),
            stroke([4.0, 1.4], [7.4, 4.8], 1.5),
            circle(13.9, 12.7, 1.5),
            solid(vec![[13.9, 9.4], [15.2, 12.0], [12.6, 12.0]]),
        ],
        // Text: a capital with its serifs.
        7 => vec![
            solid(vec![[2.2, 2.2], [13.8, 2.2], [13.8, 5.6], [12.5, 5.6], [11.9, 3.8], [8.9, 3.8], [8.9, 12.7], [10.7, 12.9], [10.7, 13.9],
                [5.3, 13.9], [5.3, 12.9], [7.1, 12.7], [7.1, 3.8], [4.1, 3.8], [3.5, 5.6], [2.2, 5.6]]),
        ],
        // Pull: an open hand.
        8 => vec![
            stroke([5.1, 9.0], [4.5, 4.4], 1.8), stroke([7.3, 8.0], [7.1, 2.6], 1.8), stroke([9.5, 8.0], [9.9, 2.8], 1.8), stroke([11.7, 9.0], [12.5, 4.9], 1.8),
            round(4.2, 7.4, 8.4, 7.0, 2.6), stroke([1.9, 8.9], [5.6, 12.4], 1.9),
        ],
        // Polygon: five sides, none like another.
        9 => {
            const CORNERS: [[f32; 2]; 5] = [[7.4, 2.2], [13.9, 6.0], [11.7, 13.4], [4.0, 12.6], [2.0, 6.6]];
            (0..5).map(|i| stroke(CORNERS[i], CORNERS[(i + 1) % 5], 1.6)).collect()
        }
        // Select: the pointer's arrow.
        10 => vec![solid(vec![[3.2, 1.2], [3.2, 12.6], [5.9, 10.2], [7.7, 14.6], [9.9, 13.7], [8.1, 9.4], [11.7, 9.2]])],
        // Outline, filled, and both.
        20 => vec![round(1.8, 1.8, 12.4, 12.4, 2.0), hole(round(3.5, 3.5, 9.0, 9.0, 0.6))],
        21 => vec![round(1.8, 1.8, 12.4, 12.4, 2.0)],
        22 => vec![round(1.8, 1.8, 12.4, 12.4, 2.0), hole(round(3.3, 3.3, 9.4, 9.4, 0.8)), round(4.8, 4.8, 6.4, 6.4, 0.4)],
        // Eraser: a block, its rubber end bare, on the line it clears.
        _ => vec![
            slant(&[[1.9, -3.1], [13.1, -3.1], [14.1, -2.1], [14.1, 2.1], [13.1, 3.1], [1.9, 3.1], [0.9, 2.1], [0.9, -2.1]]),
            hole(slant(&[[2.4, -1.7], [5.4, -1.7], [5.4, 1.7], [2.4, 1.7]])),
            stroke([8.6, 14.3], [14.4, 14.3], 1.4),
        ],
    }
}

/// `shape`, wound clockwise on the screen.
fn solid(mut shape: Shape) -> Shape {
    let area: f32 = (0..shape.len()).map(|i| { let (a, b) = (shape[i], shape[(i + 1) % shape.len()]); a[0] * b[1] - b[0] * a[1] }).sum();
    if area < 0.0 { shape.reverse(); }
    shape
}
fn hole(shape: Shape) -> Shape { let mut shape = solid(shape); shape.reverse(); shape }
fn arc(x: f32, y: f32, r: f32, from: f32, degrees: f32) -> impl Iterator<Item = [f32; 2]> {
    (0..=12).map(move |i| { let a = (from + degrees * i as f32 / 12.0).to_radians(); [x + r * a.cos(), y + r * a.sin()] })
}
fn circle(x: f32, y: f32, r: f32) -> Shape { solid(arc(x, y, r, 0.0, 180.0).chain(arc(x, y, r, 180.0, 180.0)).collect()) }
/// A rectangle with corners of radius `r`.
fn round(x: f32, y: f32, w: f32, h: f32, r: f32) -> Shape {
    let (right, bottom) = (x + w - r, y + h - r);
    solid(arc(right, y + r, r, -90.0, 90.0).chain(arc(right, bottom, r, 0.0, 90.0)).chain(arc(x + r, bottom, r, 90.0, 90.0)).chain(arc(x + r, y + r, r, 180.0, 90.0)).collect())
}
/// A line `w` wide with round ends.
fn stroke([x0, y0]: [f32; 2], [x1, y1]: [f32; 2], w: f32) -> Shape {
    let along = (y1 - y0).atan2(x1 - x0).to_degrees();
    solid(arc(x0, y0, w / 2.0, along + 90.0, 180.0).chain(arc(x1, y1, w / 2.0, along - 90.0, 180.0)).collect())
}
