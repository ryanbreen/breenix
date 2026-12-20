//! The desktop's look (ruling DEV-536): its colours, and the geometry of a window's rounded
//! outline, border and drop shadow. Everything here is arithmetic on rectangles, so the
//! compositor's drawing, its frame check and the host tests share one definition.
//!
//! Lengths are logical units; `s` is the UI scale, the pixels of one unit. Rectangles are
//! `(x0, y0, x1, y1)` in pixels.

use std::collections::BTreeMap;

pub type Rgb = [u8; 3];
pub type Rect = [i32; 4];

/// The radius of a window's outer corners.
pub const RADIUS: i32 = 10;
/// The length of the repeating middle of each shadow edge in the atlas, in pixels.
const REPEAT: i32 = 128;

// ─── Sizes ──────────────────────────────────────────────────────────────────

/// The title bar's height below the frame's border.
pub const TITLE_BAR_HEIGHT: usize = 26;
/// The frame beside and below the content: a one-unit border line and one unit of body.
pub const BORDER_WIDTH: usize = 2;
/// The top bar's height.
pub const TASKBAR_HEIGHT: usize = 26;
/// The bottom app bar's height.
pub const APPBAR_HEIGHT: usize = 34;

/// The em of a window's title, and of the bars' labels.
pub const TITLE_SIZE: f32 = 13.0;
pub const LABEL_SIZE: f32 = 12.0;
/// Whether text at this scale is drawn with LCD subpixels: at 2 the pixels are fine enough
/// without them, and their colours would tint muted text.
pub const fn lcd_text(s: i32) -> bool { s == 1 }
/// The height of the font's capitals, in ems: labels are centred by it.
pub const CAPITALS: f32 = 0.729;

/// The square that takes a window control's clicks, and the space beside each.
pub const CHROME_BTN_SIZE: usize = 20;
pub const CHROME_BTN_PAD: usize = 4;
/// The disc drawn for a control, and the square its glyph fills.
pub const CONTROL_DISC: i32 = 16;
pub const CONTROL_GLYPH: i32 = 7;
/// The space a title keeps clear of the frame's edge and the controls.
pub const TITLE_CLEAR: i32 = 8;

/// The top bar's text starts and ends this far from the screen's edges.
pub const BAR_INSET: i32 = 12;
/// An app bar button: its height, the space each side of its label, and the space between
/// buttons and before the first.
pub const BUTTON_HEIGHT: i32 = 24;
pub const BUTTON_PAD: i32 = 12;
pub const BUTTON_GAP: i32 = 6;
/// The focused button's underline, and its distance from the button's bottom edge.
pub const UNDERLINE: [i32; 2] = [16, 2];
pub const UNDERLINE_RISE: i32 = 1;

/// A window's content until its client's first frame.
pub const EMPTY_CONTENT: Rgb = [12, 14, 20];

/// The one accent colour, which marks the focused window's app bar button.
pub const ACCENT: Rgb = [70, 130, 220];

/// A window's colours and shadow. Focus changes tones and keeps the hue.
pub struct Style {
    pub title_top: Rgb,
    /// The title bar's last row, and the body of the frame beside and below the content.
    pub title_bottom: Rgb,
    pub title_text: Rgb,
    pub border: Rgb,
    pub control: Rgb,
    pub glyph: Rgb,
    pub shadow: Shadow,
}

pub const FOCUSED: Style = Style {
    title_top: [52, 56, 69],
    title_bottom: [42, 45, 56],
    title_text: [238, 240, 246],
    border: [88, 94, 113],
    control: [74, 79, 95],
    glyph: [214, 218, 228],
    shadow: Shadow { extent: 28, drop: 8, peak: 210 },
};

pub const UNFOCUSED: Style = Style {
    title_top: [35, 38, 48],
    title_bottom: [30, 33, 42],
    title_text: [136, 141, 156],
    border: [56, 60, 74],
    control: [48, 52, 64],
    glyph: [128, 133, 148],
    shadow: Shadow { extent: 18, drop: 4, peak: 120 },
};

pub fn style(focused: bool) -> &'static Style {
    if focused { &FOCUSED } else { &UNFOCUSED }
}

/// A control under the pointer.
pub const CLOSE_HOVER: Rgb = [226, 74, 78];
pub const HOVER_GLYPH: Rgb = [255, 255, 255];
pub const CONTROL_HOVER: Rgb = [98, 104, 124];

// ─── Bars ───────────────────────────────────────────────────────────────────

/// How much of a bar's pixel is its own tint: the wallpaper shows through the rest.
pub const BAR_ALPHA: u8 = 219;
/// Each bar's tint and the tint of its edge line, multiplied by `BAR_ALPHA`.
pub const TASKBAR: Rgb = [17, 19, 23];
pub const TASKBAR_EDGE: Rgb = [34, 37, 46];
pub const TASKBAR_TEXT: Rgb = [196, 201, 212];
pub const APPBAR: Rgb = [20, 24, 27];
pub const APPBAR_EDGE: Rgb = [44, 48, 58];

/// An app bar button.
pub struct Pill {
    pub fill: Option<Rgb>,
    pub text: Rgb,
    pub underline: bool,
}

pub const fn pill(focused: bool, minimized: bool) -> Pill {
    if minimized {
        Pill { fill: None, text: [118, 123, 138], underline: false }
    } else if focused {
        Pill { fill: Some([64, 69, 85]), text: [238, 240, 246], underline: true }
    } else {
        Pill { fill: Some([41, 45, 57]), text: [172, 177, 190], underline: false }
    }
}

/// The app bar's buttons on a `screen` of that width and height, left to right, for labels
/// `labels` pixels wide: each is its label and the same padding either side. When the
/// row is too long, the widest share what the others leave.
pub fn appbar_buttons(labels: &[i32], screen: [i32; 2], s: i32) -> Vec<Rect> {
    let (gap, height, bar) = (BUTTON_GAP * s, BUTTON_HEIGHT * s, APPBAR_HEIGHT as i32 * s);
    let mut widths: Vec<i32> = labels.iter().map(|label| label + 2 * BUTTON_PAD * s).collect();
    let mut room = screen[0] - gap * (labels.len() as i32 + 1);
    if widths.iter().sum::<i32>() > room {
        let mut narrowest = widths.clone();
        narrowest.sort_unstable();
        let mut most = 0;
        for (i, width) in narrowest.iter().enumerate() {
            most = (room / (narrowest.len() - i) as i32).max(0);
            if *width > most { break; }
            room -= width;
        }
        for width in &mut widths { *width = (*width).min(most); }
    }
    // Centred below the bar's edge line.
    let y = screen[1] - bar + s + (bar - s - height) / 2;
    let mut x = gap;
    widths.into_iter().map(|width| {
        let button = [x, y, x + width, y + height];
        x += width + gap;
        button
    }).collect()
}

// ─── Blending ───────────────────────────────────────────────────────────────

/// `x / 255`, rounded, as the GPU core's blends round it.
const fn div255(x: u32) -> u32 {
    let x = x + 128;
    (x + (x >> 8)) >> 8
}

/// The colour `alpha` leaves of `under` with the premultiplied `colour` laid over it: the
/// GPU core's OVER.
pub fn over(colour: Rgb, alpha: u8, under: Rgb) -> Rgb {
    core::array::from_fn(|i| (colour[i] as u32 + div255(under[i] as u32 * (255 - alpha as u32))).min(255) as u8)
}

/// `colour` at `coverage`, premultiplied.
fn premultiplied(colour: Rgb, coverage: u8) -> Rgb {
    colour.map(|c| div255(c as u32 * coverage as u32) as u8)
}

/// The colour of a B8G8R8A8 word.
pub const fn rgb(word: u32) -> Rgb {
    [(word >> 16) as u8, (word >> 8) as u8, word as u8]
}

/// A frame's colour on row `row`, below a title bar of `rows`: the bar's gradient, then the body.
pub fn title_row(style: &Style, row: i32, rows: i32) -> Rgb {
    let last = (rows - 1).max(1);
    core::array::from_fn(|i| {
        let (top, bottom) = (style.title_top[i] as i32, style.title_bottom[i] as i32);
        (top + (bottom - top) * row.clamp(0, last) / last) as u8
    })
}

// ─── The outline ────────────────────────────────────────────────────────────

/// Whether a frame has rounded corners and a shadow: one too small for its corners is a
/// plain rectangle.
pub fn rounded(frame: Rect, s: i32) -> bool {
    frame[2] - frame[0] >= 2 * RADIUS * s && frame[3] - frame[1] >= 2 * RADIUS * s
}

/// The pixels a corner cuts from row `row` of its square: those whose centres lie past the
/// middle of the border. The border's blended edge covers the step this leaves.
pub fn inset(row: i32, s: i32) -> i32 {
    let r = RADIUS * s;
    // Twice the distances from the corner's centre, so pixel centres are whole numbers.
    let dy = 2 * r - (2 * row + 1);
    let reach = (2 * r - s) * (2 * r - s);
    (0..r).find(|col| { let dx = 2 * r - (2 * col + 1); dx * dx + dy * dy <= reach }).unwrap_or(r)
}

/// The columns row `y` of a frame covers.
pub fn row(frame: Rect, s: i32, y: i32) -> Option<(i32, i32)> {
    if y < frame[1] || y >= frame[3] { return None; }
    let edge = (y - frame[1]).min(frame[3] - 1 - y);
    let cut = if rounded(frame, s) && edge < RADIUS * s { inset(edge, s) } else { 0 };
    Some((frame[0] + cut, frame[2] - cut))
}

/// Whether the frame's outline contains the pixel `(x, y)`.
pub fn contains(frame: Rect, s: i32, x: i32, y: i32) -> bool {
    row(frame, s, y).is_some_and(|(x0, x1)| x >= x0 && x < x1)
}

/// A frame's outline as disjoint rectangles, top to bottom.
pub fn outline(frame: Rect, s: i32) -> Vec<Rect> {
    if !rounded(frame, s) { return vec![frame]; }
    let r = RADIUS * s;
    let mut runs: Vec<Rect> = Vec::new();
    let mut push = |y0: i32, y1: i32, cut: i32| {
        let run = [frame[0] + cut, y0, frame[2] - cut, y1];
        match runs.last_mut() {
            Some(last) if last[0] == run[0] => last[3] = y1,
            _ => runs.push(run),
        }
    };
    for i in 0..r { push(frame[1] + i, frame[1] + i + 1, inset(i, s)); }
    push(frame[1] + r, frame[3] - r, 0);
    for i in (0..r).rev() { push(frame[3] - 1 - i, frame[3] - i, inset(i, s)); }
    runs
}

/// How much of the pixel `(col, row)` of a corner's square the border's ring covers.
fn ring(col: i32, row: i32, s: i32) -> u8 {
    let r = (RADIUS * s) as f32;
    let (dx, dy) = (r - col as f32 - 0.5, r - row as f32 - 0.5);
    let d = (dx * dx + dy * dy).sqrt();
    let within = |radius: f32| (radius - d + 0.5).clamp(0.0, 1.0);
    ((within(r) - within(r - s as f32)) * 255.0 + 0.5) as u8
}

/// The border's pixel on column `x` of row `y`, when that lies in a corner's square: a
/// premultiplied colour and its alpha. The straight edges are opaque, in the frame itself.
pub fn ring_at(frame: Rect, focused: bool, s: i32, x: i32, y: i32) -> Option<(Rgb, u8)> {
    let r = RADIUS * s;
    let col = (x - frame[0]).min(frame[2] - 1 - x);
    let row = (y - frame[1]).min(frame[3] - 1 - y);
    if !rounded(frame, s) || !(0..r).contains(&col) || !(0..r).contains(&row) { return None; }
    let coverage = ring(col, row, s);
    Some((premultiplied(style(focused).border, coverage), coverage))
}

// ─── The shadow ─────────────────────────────────────────────────────────────

/// A soft drop shadow: black, `peak` at its darkest, gone `extent` beyond the frame, which
/// it follows `drop` units lower.
pub struct Shadow {
    pub extent: i32,
    pub drop: i32,
    pub peak: u8,
}

impl Shadow {
    /// The pixels the shadow may darken.
    pub fn area(&self, frame: Rect, s: i32) -> Rect {
        let (e, d) = (self.extent * s, self.drop * s);
        [frame[0] - e, frame[1] + d - e, frame[2] + e, frame[3] + d + e]
    }

    /// The side of the squares at the shadow's corners.
    const fn corner(&self, s: i32) -> i32 { (RADIUS + self.extent) * s }

    /// The shadow's alpha at distances `dx` and `dy` beyond the edge of its flat middle.
    fn alpha(&self, dx: f32, dy: f32, s: i32) -> u8 {
        let left = (1.0 - (dx * dx + dy * dy).sqrt() / self.corner(s) as f32).max(0.0);
        (self.peak as f32 * left * left + 0.5) as u8
    }

    /// How far position `p` of `lo..hi` lies beyond the shadow's flat middle.
    fn beyond(&self, p: i32, lo: i32, hi: i32, s: i32) -> f32 {
        let t = self.corner(s);
        ((lo + t - p).max(p + 1 - (hi - t)) as f32 - 0.5).max(0.0)
    }

    /// The shadow's alpha at the pixel `(x, y)` around `frame`.
    pub fn at(&self, frame: Rect, s: i32, x: i32, y: i32) -> u8 {
        let a = self.area(frame, s);
        if x < a[0] || x >= a[2] || y < a[1] || y >= a[3] { return 0; }
        self.alpha(self.beyond(x, a[0], a[2], s), self.beyond(y, a[1], a[3], s), s)
    }
}

/// The bounds of a frame and the widest shadow either style gives it.
pub fn reach(frame: Rect, s: i32) -> Rect {
    if !rounded(frame, s) { return frame; }
    let (a, b) = (FOCUSED.shadow.area(frame, s), UNFOCUSED.shadow.area(frame, s));
    [a[0].min(b[0]), a[1].min(b[1]).min(frame[1]), a[2].max(b[2]), a[3].max(b[3]).max(frame[3])]
}

// ─── The atlas ──────────────────────────────────────────────────────────────
// One premultiplied texture holds each style's shadow, its edges `REPEAT` long, and below
// them the ring its border draws through four corner squares.

/// A rectangle of the screen and the atlas texel its first pixel reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub rect: Rect,
    pub source: [i32; 2],
}

const fn cell(s: i32) -> i32 {
    2 * FOCUSED.shadow.corner(s) + REPEAT
}

/// The atlas's size in pixels.
pub const fn atlas_size(s: i32) -> [i32; 2] {
    [2 * cell(s), cell(s) + 2 * RADIUS * s]
}

/// The atlas as solid rectangles by colour word, for the GPU to fill.
pub fn atlas(s: i32) -> BTreeMap<u32, Vec<Rect>> {
    let mut fills: BTreeMap<u32, Vec<Rect>> = BTreeMap::new();
    for (index, style) in [&UNFOCUSED, &FOCUSED].into_iter().enumerate() {
        let left = index as i32 * cell(s);
        let t = style.shadow.corner(s);
        let side = 2 * t + REPEAT;
        // The rows, or columns, of the repeating middle are alike.
        let steps: Vec<(i32, i32)> = (0..t).map(|i| (i, i + 1)).chain([(t, t + REPEAT)])
            .chain((t + REPEAT..side).map(|i| (i, i + 1))).collect();
        for &(y0, y1) in &steps {
            let dy = style.shadow.beyond(y0, 0, side, s);
            let mut run: Option<(u8, Rect)> = None;
            for &(x0, x1) in &steps {
                let alpha = style.shadow.alpha(style.shadow.beyond(x0, 0, side, s), dy, s);
                match &mut run {
                    Some((a, rect)) if *a == alpha => rect[2] = left + x1,
                    _ => {
                        if let Some((a, rect)) = run { fills.entry((a as u32) << 24).or_default().push(rect); }
                        run = Some((alpha, [left + x0, y0, left + x1, y1]));
                    }
                }
            }
            if let Some((a, rect)) = run { fills.entry((a as u32) << 24).or_default().push(rect); }
        }
        let r = RADIUS * s;
        for y in 0..2 * r {
            for x in 0..2 * r {
                let coverage = ring(x.min(2 * r - 1 - x), y.min(2 * r - 1 - y), s);
                let [red, green, blue] = premultiplied(style.border, coverage).map(u32::from);
                let colour = (coverage as u32) << 24 | red << 16 | green << 8 | blue;
                fills.entry(colour).or_default().push([left + x, cell(s) + y, left + x + 1, cell(s) + y + 1]);
            }
        }
    }
    // A new target is already transparent.
    fills.remove(&0);
    fills
}

/// `lo..hi` of a shadow edge within `from..to`, as (start, end, atlas position) spans: its
/// two corners, and its middle in repeats.
fn spans(lo: i32, hi: i32, t: i32, from: i32, to: i32) -> Vec<(i32, i32, i32)> {
    let mut out = Vec::new();
    let mut add = |a: i32, b: i32, source: i32| {
        let (x0, x1) = (a.max(from), b.min(to));
        if x0 < x1 { out.push((x0, x1, source + x0 - a)); }
    };
    add(lo, lo + t, 0);
    let first = ((from - lo - t).max(0) / REPEAT) * REPEAT;
    for start in (lo + t + first..(hi - t).min(to)).step_by(REPEAT as usize) {
        add(start, (start + REPEAT).min(hi - t), t);
    }
    add(hi - t, hi, t + REPEAT);
    out
}

/// The shadow of `frame` within `clip`, outside its outline: groups of disjoint pieces, each
/// group narrow enough to blend in one draw.
pub fn shadow_pieces(frame: Rect, focused: bool, s: i32, clip: Rect) -> Vec<Vec<Piece>> {
    if !rounded(frame, s) { return Vec::new(); }
    let shadow = &style(focused).shadow;
    let (a, r, t) = (shadow.area(frame, s), RADIUS * s, shadow.corner(s));
    let left = if focused { cell(s) } else { 0 };
    let [x0, y0, x1, y1] = frame;
    let groups: [&[Rect]; 6] = [
        &[[a[0], a[1], a[2], y0]],
        &[[a[0], y0, x0, y1]],
        &[[x1, y0, a[2], y1]],
        &[[a[0], y1, a[2], a[3]]],
        &[[x0, y0, x0 + r, y0 + r], [x1 - r, y0, x1, y0 + r]],
        &[[x0, y1 - r, x0 + r, y1], [x1 - r, y1 - r, x1, y1]],
    ];
    groups.into_iter().filter_map(|strips| {
        let mut pieces = Vec::new();
        for strip in strips {
            let rows = spans(a[1], a[3], t, strip[1].max(clip[1]), strip[3].min(clip[3]));
            for (from, to, sx) in spans(a[0], a[2], t, strip[0].max(clip[0]), strip[2].min(clip[2])) {
                pieces.extend(rows.iter().map(|&(top, bottom, sy)| Piece { rect: [from, top, to, bottom], source: [left + sx, sy] }));
            }
        }
        (!pieces.is_empty()).then_some(pieces)
    }).collect()
}

/// The border's corners within `clip`: the top pair, then the bottom pair.
pub fn ring_pieces(frame: Rect, focused: bool, s: i32, clip: Rect) -> Vec<Vec<Piece>> {
    if !rounded(frame, s) { return Vec::new(); }
    let r = RADIUS * s;
    let left = if focused { cell(s) } else { 0 };
    [(frame[1], 0), (frame[3] - r, r)].into_iter().filter_map(|(y, sy)| {
        let pieces: Vec<Piece> = [(frame[0], 0), (frame[2] - r, r)].into_iter().filter_map(|(x, sx)| {
            let rect = [x.max(clip[0]), y.max(clip[1]), (x + r).min(clip[2]), (y + r).min(clip[3])];
            (rect[0] < rect[2] && rect[1] < rect[3]).then_some(Piece {
                rect, source: [left + sx + rect[0] - x, cell(s) + sy + rect[1] - y],
            })
        }).collect();
        (!pieces.is_empty()).then_some(pieces)
    }).collect()
}
