//! The desktop's look (ruling DEV-536): the colours and sizes of bwm's chrome, and the
//! geometry of a window's rounded outline, border and drop shadow. Everything here is
//! arithmetic on rectangles, so the compositor's drawing, its frame check and the host tests
//! share one definition.
//!
//! A `Look` is a value, and this file holds the only ones: the product's, the same for a light
//! desktop, a fixture that the tests of drawing primitives render with, and an alternate unlike
//! the product's. bwm chooses one at start from `look=` in bwm.conf (ruling DEV-543), or else
//! from `appearance=`, which it follows while it runs. So a chrome colour or size belongs in
//! this file.
//!
//! Lengths are logical units; `s` is the UI scale, the pixels of one unit. Rectangles are
//! `(x0, y0, x1, y1)` in pixels.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

pub type Rgb = [u8; 3];
pub type Rect = [i32; 4];

/// The length of the repeating middle of each shadow edge in the atlas, in pixels.
const REPEAT: i32 = 128;

// ─── Tokens ─────────────────────────────────────────────────────────────────

/// The style values of the desktop's chrome.
pub struct Look {
    /// What `look=` in bwm.conf calls it.
    pub name: &'static str,
    /// The radius of a window's outer corners.
    pub radius: i32,
    /// The title bar's height below the frame's border.
    pub title_bar_height: usize,
    /// The frame beside and below the content: the border line and the body inside it.
    pub border_width: usize,
    /// The border line's own width, at most `border_width`.
    pub border_line: i32,
    /// The top bar's height, the bottom app bar's, and the edge line each includes.
    pub taskbar_height: usize,
    pub appbar_height: usize,
    pub bar_line: usize,

    /// The em of a window's title, and of the bars' labels.
    pub title_size: f32,
    pub label_size: f32,
    /// Whether titles are drawn in a medium weight.
    pub title_medium: bool,

    /// The square that takes a window control's clicks, and the space beside each.
    pub control_size: usize,
    pub control_gap: usize,
    /// The disc drawn for a control, the square its glyph fills, and the glyph's stroke in
    /// half units.
    pub control_disc: i32,
    pub control_glyph: i32,
    pub control_stroke: i32,
    /// The space a title keeps clear of the frame's edge and the controls.
    pub title_clear: i32,

    /// The top bar's text starts and ends this far from the screen's edges.
    pub bar_inset: i32,
    /// An app bar button: its height, the space each side of its label, and the space between
    /// buttons and before the first.
    pub button_height: i32,
    pub button_pad: i32,
    pub button_gap: i32,
    /// The focused button's underline, and its distance from the button's bottom edge.
    pub underline: [i32; 2],
    pub underline_rise: i32,

    /// The one accent colour, which marks the focused window's app bar button.
    pub accent: Rgb,
    /// A window's content until its client's first frame.
    pub empty_content: Rgb,
    pub focused: Style,
    pub unfocused: Style,
    /// A control under the pointer.
    pub close_hover: Rgb,
    pub control_hover: Rgb,
    pub hover_glyph: Rgb,

    /// How much of a bar's pixel is its own tint: the wallpaper shows through the rest.
    pub bar_alpha: u8,
    /// Each bar's tint and the tint of its edge line, multiplied by `bar_alpha`.
    pub taskbar: Rgb,
    pub taskbar_edge: Rgb,
    pub taskbar_text: Rgb,
    pub appbar: Rgb,
    pub appbar_edge: Rgb,
    /// The app bar's buttons, by their window's state.
    pub button_focused: Pill,
    pub button_idle: Pill,
    pub button_minimized: Pill,

    pub wallpaper: Wallpaper,
    /// The pointer's fill and its outline. Every look keeps them white on black, legible on
    /// any wallpaper and window.
    pub pointer: [Rgb; 2],
}

/// A window's colours and shadow. Focus changes tones and keeps the hue.
#[derive(Clone, Copy)]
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

/// A soft drop shadow: black, `peak` at its darkest, gone `extent` beyond the frame, which
/// it follows `drop` units lower.
#[derive(Clone, Copy)]
pub struct Shadow {
    pub extent: i32,
    pub drop: i32,
    pub peak: u8,
}

/// An app bar button.
#[derive(Clone, Copy)]
pub struct Pill {
    pub fill: Option<Rgb>,
    pub text: Rgb,
    pub underline: bool,
}

/// The desktop behind the windows: a vertical gradient with a grid over it.
pub struct Wallpaper {
    /// The first row's colour. Down the screen's 255 steps, each channel brightens by one
    /// after `ramp` of them.
    pub top: Rgb,
    pub ramp: Rgb,
    /// The grid's step, and what its lines add.
    pub grid: usize,
    pub line: Rgb,
}

impl Look {
    /// The product's look.
    pub const CURRENT: Look = Look {
        name: "current",
        radius: 10,
        title_bar_height: 26,
        border_width: 2,
        border_line: 1,
        taskbar_height: 26,
        appbar_height: 34,
        bar_line: 1,
        title_size: 13.0,
        label_size: 12.0,
        title_medium: true,
        control_size: 20,
        control_gap: 4,
        control_disc: 16,
        control_glyph: 7,
        control_stroke: 3,
        title_clear: 8,
        bar_inset: 12,
        button_height: 24,
        button_pad: 12,
        button_gap: 6,
        underline: [16, 2],
        underline_rise: 1,
        accent: [70, 130, 220],
        empty_content: [12, 14, 20],
        focused: Style {
            title_top: [52, 56, 69],
            title_bottom: [42, 45, 56],
            title_text: [238, 240, 246],
            border: [88, 94, 113],
            control: [74, 79, 95],
            glyph: [214, 218, 228],
            shadow: Shadow { extent: 28, drop: 8, peak: 210 },
        },
        unfocused: Style {
            title_top: [35, 38, 48],
            title_bottom: [30, 33, 42],
            title_text: [136, 141, 156],
            border: [56, 60, 74],
            control: [48, 52, 64],
            glyph: [128, 133, 148],
            shadow: Shadow { extent: 18, drop: 4, peak: 120 },
        },
        close_hover: [226, 74, 78],
        control_hover: [98, 104, 124],
        hover_glyph: [255, 255, 255],
        bar_alpha: 219,
        taskbar: [17, 19, 23],
        taskbar_edge: [34, 37, 46],
        taskbar_text: [196, 201, 212],
        appbar: [20, 24, 27],
        appbar_edge: [44, 48, 58],
        button_focused: Pill { fill: Some([64, 69, 85]), text: [238, 240, 246], underline: true },
        button_idle: Pill { fill: Some([41, 45, 57]), text: [172, 177, 190], underline: false },
        button_minimized: Pill { fill: None, text: [118, 123, 138], underline: false },
        wallpaper: Wallpaper { top: [12, 16, 38], ramp: [12, 20, 6], grid: 64, line: [6, 8, 12] },
        pointer: [[255, 255, 255], [0, 0, 0]],
    };

    /// The product's look on a light desktop: its sizes and the reach of its shadows, so that bwm can
    /// change between the two while windows are open, in colours that are light where they were dark.
    pub const LIGHT: Look = Look {
        name: "light",
        empty_content: [250, 250, 252],
        focused: Style {
            title_top: [236, 238, 243],
            title_bottom: [224, 227, 234],
            title_text: [24, 27, 36],
            border: [150, 156, 172],
            control: [205, 209, 219],
            glyph: [58, 63, 78],
            shadow: Shadow { peak: 150, ..Look::CURRENT.focused.shadow },
        },
        unfocused: Style {
            title_top: [244, 245, 248],
            title_bottom: [238, 239, 243],
            title_text: [120, 125, 140],
            border: [188, 192, 204],
            control: [222, 225, 232],
            glyph: [134, 139, 153],
            shadow: Shadow { peak: 80, ..Look::CURRENT.unfocused.shadow },
        },
        control_hover: [150, 156, 174],
        taskbar: [238, 239, 243],
        taskbar_edge: [206, 209, 217],
        taskbar_text: [44, 48, 60],
        appbar: [234, 236, 240],
        appbar_edge: [200, 204, 213],
        button_focused: Pill { fill: Some([255, 255, 255]), text: [18, 21, 29], underline: true },
        button_idle: Pill { fill: Some([214, 217, 225]), text: [70, 75, 90], underline: false },
        button_minimized: Pill { fill: None, text: [112, 117, 132], underline: false },
        wallpaper: Wallpaper { top: [176, 190, 216], ramp: [8, 10, 14], grid: 64, line: [6, 8, 12] },
        ..Look::CURRENT
    };

    /// Saturated and deliberately unlike the product: what tests of drawing primitives render,
    /// so that no change of the product's look reaches them.
    pub const FIXTURE: Look = Look {
        name: "fixture",
        radius: 6,
        title_bar_height: 24,
        border_width: 3,
        border_line: 2,
        taskbar_height: 22,
        appbar_height: 30,
        bar_line: 2,
        title_size: 14.0,
        label_size: 10.0,
        title_medium: false,
        control_size: 18,
        control_gap: 2,
        control_disc: 12,
        control_glyph: 6,
        control_stroke: 2,
        title_clear: 5,
        bar_inset: 10,
        button_height: 20,
        button_pad: 8,
        button_gap: 4,
        underline: [12, 3],
        underline_rise: 2,
        accent: [255, 0, 160],
        empty_content: [0, 64, 0],
        focused: Style {
            title_top: [0, 96, 255],
            title_bottom: [0, 48, 160],
            title_text: [255, 255, 0],
            border: [255, 128, 0],
            control: [0, 160, 64],
            glyph: [255, 0, 255],
            shadow: Shadow { extent: 16, drop: 6, peak: 240 },
        },
        unfocused: Style {
            title_top: [128, 0, 64],
            title_bottom: [80, 0, 40],
            title_text: [0, 255, 255],
            border: [0, 128, 128],
            control: [160, 80, 0],
            glyph: [128, 255, 0],
            shadow: Shadow { extent: 12, drop: 3, peak: 160 },
        },
        close_hover: [255, 0, 0],
        control_hover: [0, 255, 0],
        hover_glyph: [0, 0, 0],
        bar_alpha: 128,
        taskbar: [96, 0, 0],
        taskbar_edge: [0, 96, 0],
        taskbar_text: [255, 240, 0],
        appbar: [0, 0, 112],
        appbar_edge: [112, 112, 0],
        button_focused: Pill { fill: Some([224, 0, 224]), text: [0, 32, 0], underline: true },
        button_idle: Pill { fill: Some([0, 96, 96]), text: [255, 192, 192], underline: false },
        button_minimized: Pill { fill: None, text: [64, 224, 255], underline: false },
        wallpaper: Wallpaper { top: [64, 0, 0], ramp: [9, 2, 4], grid: 48, line: [0, 16, 48] },
        pointer: [[255, 255, 255], [0, 0, 0]],
    };

    /// A light look with other colours and sizes than the product's. The two share which states of
    /// an app bar button have a fill and an underline. A behaviour test that fails
    /// only under this one has a style value written into it.
    pub const ALT: Look = Look {
        name: "alt",
        radius: 14,
        title_bar_height: 30,
        border_width: 4,
        border_line: 2,
        taskbar_height: 32,
        appbar_height: 42,
        bar_line: 2,
        title_size: 15.0,
        label_size: 13.0,
        title_medium: false,
        control_size: 24,
        control_gap: 6,
        control_disc: 18,
        control_glyph: 9,
        control_stroke: 4,
        title_clear: 10,
        bar_inset: 16,
        button_height: 28,
        button_pad: 16,
        button_gap: 9,
        underline: [22, 3],
        underline_rise: 2,
        accent: [200, 90, 20],
        empty_content: [236, 232, 224],
        focused: Style {
            title_top: [250, 246, 238],
            title_bottom: [232, 226, 214],
            title_text: [24, 20, 12],
            border: [150, 138, 116],
            control: [206, 198, 182],
            glyph: [60, 52, 38],
            shadow: Shadow { extent: 22, drop: 10, peak: 150 },
        },
        unfocused: Style {
            title_top: [222, 218, 210],
            title_bottom: [212, 207, 198],
            title_text: [120, 112, 98],
            border: [184, 176, 160],
            control: [198, 192, 180],
            glyph: [132, 124, 110],
            shadow: Shadow { extent: 14, drop: 6, peak: 80 },
        },
        close_hover: [190, 30, 60],
        control_hover: [170, 158, 134],
        hover_glyph: [255, 250, 240],
        bar_alpha: 240,
        taskbar: [226, 220, 208],
        taskbar_edge: [176, 168, 150],
        taskbar_text: [40, 34, 24],
        appbar: [218, 212, 198],
        appbar_edge: [166, 158, 140],
        button_focused: Pill { fill: Some([250, 246, 236]), text: [30, 24, 14], underline: true },
        button_idle: Pill { fill: Some([200, 193, 177]), text: [84, 76, 60], underline: false },
        button_minimized: Pill { fill: None, text: [136, 128, 112], underline: false },
        wallpaper: Wallpaper { top: [120, 150, 130], ramp: [7, 11, 9], grid: 80, line: [14, 12, 10] },
        pointer: [[255, 255, 255], [0, 0, 0]],
    };

    /// What `bwm --greeter` runs with, whatever look is set: no bars, and the splash's field
    /// behind the login screen, so the two read as one (ruling DEV-657).
    pub const LOGIN: Look = Look {
        name: "login",
        taskbar_height: 0,
        appbar_height: 0,
        bar_line: 0,
        wallpaper: Wallpaper { top: [15, 20, 35], ramp: [255; 3], grid: 64, line: [0; 3] },
        ..Look::CURRENT
    };

    /// The look a setting names.
    pub fn named(name: &str) -> Option<&'static Look> {
        match name {
            "current" => Some(&Look::CURRENT),
            "fixture" => Some(&Look::FIXTURE),
            "alt" => Some(&Look::ALT),
            "light" => Some(&Look::LIGHT),
            _ => None,
        }
    }
}

/// The desktop's name, at the left of the top bar.
pub const NAME: &[u8] = b"Breenix";
/// The text the chrome itself draws, whose glyphs startup prepares with the windows' titles:
/// the desktop's name, and the characters of a clock.
pub const CHROME_TEXT: [&[u8]; 2] = [NAME, b"0123456789: ET"];

/// Whether text at this scale is drawn with LCD subpixels: at 2 the pixels are fine enough
/// without them, and their colours would tint muted text.
pub const fn lcd_text(s: i32) -> bool { s == 1 }

/// The height of the font's capitals, in ems: labels are centred by it.
pub const CAPITALS: f32 = 0.729;

/// Each look, for `ACTIVE`, which has the place of the one in use, counted from 1.
static ALL: [&Look; 5] = [&Look::CURRENT, &Look::LIGHT, &Look::FIXTURE, &Look::ALT, &Look::LOGIN];
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Use `look` from here on.
pub fn select(look: &'static Look) {
    if let Some(i) = ALL.iter().position(|l| l.name == look.name) { ACTIVE.store(i + 1, Ordering::Relaxed); }
}

/// The look in use. A process that has not selected one, as a host test has not, takes the
/// one `BREENIX_LOOK` names in its environment, then the one it named while this program
/// compiled (an image built for the alternate-look boot), then the product's.
pub fn active() -> &'static Look {
    if let Some(look) = ACTIVE.load(Ordering::Relaxed).checked_sub(1).and_then(|i| ALL.get(i)) { return look; }
    let look = std::env::var("BREENIX_LOOK").ok().and_then(|name| Look::named(&name))
        .or_else(|| option_env!("BREENIX_LOOK").and_then(Look::named))
        .unwrap_or(&Look::CURRENT);
    select(look);
    look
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

/// A control's colour while it is held down: a quarter darker.
pub fn pressed(colour: Rgb) -> Rgb { over([0; 3], 64, colour) }

/// `colour` at `coverage`, premultiplied.
fn premultiplied(colour: Rgb, coverage: u8) -> Rgb {
    colour.map(|c| div255(c as u32 * coverage as u32) as u8)
}

/// The colour of a B8G8R8A8 word.
pub const fn rgb(word: u32) -> Rgb {
    [(word >> 16) as u8, (word >> 8) as u8, word as u8]
}

impl Style {
    /// A frame's colour on row `row`, below a title bar of `rows`: the bar's gradient, then
    /// the body.
    pub fn title_row(&self, row: i32, rows: i32) -> Rgb {
        let last = (rows - 1).max(1);
        core::array::from_fn(|i| {
            let (top, bottom) = (self.title_top[i] as i32, self.title_bottom[i] as i32);
            (top + (bottom - top) * row.clamp(0, last) / last) as u8
        })
    }
}

impl Wallpaper {
    /// The gradient's colour on row `y` of `h`, before the grid.
    pub fn row(&self, y: usize, h: usize) -> Rgb {
        let t = (y * 255 / h) as u8;
        core::array::from_fn(|i| self.top[i].saturating_add(t / self.ramp[i]))
    }

    /// A grid line's colour over the gradient's `row`.
    pub fn line(&self, row: Rgb) -> Rgb {
        core::array::from_fn(|i| row[i].saturating_add(self.line[i]))
    }
}

/// A rectangle of the screen and the atlas texel its first pixel reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub rect: Rect,
    pub source: [i32; 2],
}

impl Look {
    pub const fn style(&self, focused: bool) -> &Style {
        if focused { &self.focused } else { &self.unfocused }
    }

    /// The app bar button of a window in that state.
    pub const fn pill(&self, focused: bool, minimized: bool) -> Pill {
        if minimized { self.button_minimized } else if focused { self.button_focused } else { self.button_idle }
    }

    /// The app bar's buttons on a `screen` of that width and height, left to right, for labels
    /// `labels` pixels wide: each is its label and the same padding either side. When the
    /// row is too long, the widest share what the others leave.
    pub fn appbar_buttons(&self, labels: &[i32], screen: [i32; 2], s: i32) -> Vec<Rect> {
        let (gap, height, bar) = (self.button_gap * s, self.button_height * s, self.appbar_height as i32 * s);
        let mut widths: Vec<i32> = labels.iter().map(|label| label + 2 * self.button_pad * s).collect();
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
        let line = self.bar_line as i32 * s;
        let y = screen[1] - bar + line + (bar - line - height) / 2;
        let mut x = gap;
        widths.into_iter().map(|width| {
            let button = [x, y, x + width, y + height];
            x += width + gap;
            button
        }).collect()
    }

    // ─── The outline ────────────────────────────────────────────────────────

    /// Whether a frame has rounded corners and a shadow: one too small for its corners is a
    /// plain rectangle.
    pub fn rounded(&self, frame: Rect, s: i32) -> bool {
        frame[2] - frame[0] >= 2 * self.radius * s && frame[3] - frame[1] >= 2 * self.radius * s
    }

    /// The pixels a corner cuts from row `row` of its square: those whose centres lie past the
    /// middle of the border line. The border's blended edge covers the step this leaves.
    pub fn inset(&self, row: i32, s: i32) -> i32 {
        let r = self.radius * s;
        // Twice the distances from the corner's centre, so pixel centres are whole numbers.
        let dy = 2 * r - (2 * row + 1);
        let reach = 2 * r - self.border_line * s;
        (0..r).find(|col| { let dx = 2 * r - (2 * col + 1); dx * dx + dy * dy <= reach * reach }).unwrap_or(r)
    }

    /// The columns row `y` of a frame covers.
    pub fn row(&self, frame: Rect, s: i32, y: i32) -> Option<(i32, i32)> {
        if y < frame[1] || y >= frame[3] { return None; }
        let edge = (y - frame[1]).min(frame[3] - 1 - y);
        let cut = if self.rounded(frame, s) && edge < self.radius * s { self.inset(edge, s) } else { 0 };
        Some((frame[0] + cut, frame[2] - cut))
    }

    /// Whether the frame's outline contains the pixel `(x, y)`.
    pub fn contains(&self, frame: Rect, s: i32, x: i32, y: i32) -> bool {
        self.row(frame, s, y).is_some_and(|(x0, x1)| x >= x0 && x < x1)
    }

    /// A frame's outline as disjoint rectangles, top to bottom.
    pub fn outline(&self, frame: Rect, s: i32) -> Vec<Rect> {
        if !self.rounded(frame, s) { return vec![frame]; }
        let r = self.radius * s;
        let mut runs: Vec<Rect> = Vec::new();
        let mut push = |y0: i32, y1: i32, cut: i32| {
            let run = [frame[0] + cut, y0, frame[2] - cut, y1];
            match runs.last_mut() {
                Some(last) if last[0] == run[0] => last[3] = y1,
                _ => runs.push(run),
            }
        };
        for i in 0..r { push(frame[1] + i, frame[1] + i + 1, self.inset(i, s)); }
        push(frame[1] + r, frame[3] - r, 0);
        for i in (0..r).rev() { push(frame[3] - 1 - i, frame[3] - i, self.inset(i, s)); }
        runs
    }

    /// How much of the pixel `(col, row)` of a corner's square the border's ring covers.
    fn ring(&self, col: i32, row: i32, s: i32) -> u8 {
        let r = (self.radius * s) as f32;
        let (dx, dy) = (r - col as f32 - 0.5, r - row as f32 - 0.5);
        let d = (dx * dx + dy * dy).sqrt();
        let within = |radius: f32| (radius - d + 0.5).clamp(0.0, 1.0);
        ((within(r) - within(r - (self.border_line * s) as f32)) * 255.0 + 0.5) as u8
    }

    /// The border's pixel on column `x` of row `y`, when that lies in a corner's square: a
    /// premultiplied colour and its alpha. The straight edges are opaque, in the frame itself.
    pub fn ring_at(&self, frame: Rect, focused: bool, s: i32, x: i32, y: i32) -> Option<(Rgb, u8)> {
        let r = self.radius * s;
        let col = (x - frame[0]).min(frame[2] - 1 - x);
        let row = (y - frame[1]).min(frame[3] - 1 - y);
        if !self.rounded(frame, s) || !(0..r).contains(&col) || !(0..r).contains(&row) { return None; }
        let coverage = self.ring(col, row, s);
        Some((premultiplied(self.style(focused).border, coverage), coverage))
    }

    // ─── The shadow ─────────────────────────────────────────────────────────

    /// The side of the squares at a shadow's corners.
    const fn corner(&self, focused: bool, s: i32) -> i32 {
        (self.radius + self.style(focused).shadow.extent) * s
    }

    /// The shadow's alpha at distances `dx` and `dy` beyond the edge of its flat middle.
    fn shade(&self, focused: bool, dx: f32, dy: f32, s: i32) -> u8 {
        let left = (1.0 - (dx * dx + dy * dy).sqrt() / self.corner(focused, s) as f32).max(0.0);
        (self.style(focused).shadow.peak as f32 * left * left + 0.5) as u8
    }

    /// The shadow's alpha at the pixel `(x, y)` around `frame`.
    pub fn shadow_at(&self, frame: Rect, focused: bool, s: i32, x: i32, y: i32) -> u8 {
        let a = self.style(focused).shadow.area(frame, s);
        if x < a[0] || x >= a[2] || y < a[1] || y >= a[3] { return 0; }
        let t = self.corner(focused, s);
        self.shade(focused, beyond(x, a[0], a[2], t), beyond(y, a[1], a[3], t), s)
    }

    /// The bounds of a frame and the widest shadow either style gives it.
    pub fn reach(&self, frame: Rect, s: i32) -> Rect {
        if !self.rounded(frame, s) { return frame; }
        let (a, b) = (self.focused.shadow.area(frame, s), self.unfocused.shadow.area(frame, s));
        [a[0].min(b[0]), a[1].min(b[1]).min(frame[1]), a[2].max(b[2]), a[3].max(b[3]).max(frame[3])]
    }

    // ─── The atlas ──────────────────────────────────────────────────────────
    // One premultiplied texture holds each style's shadow, its edges `REPEAT` long, and below
    // them the ring its border draws through four corner squares.

    /// The side of the square that holds either style's shadow.
    fn cell(&self, s: i32) -> i32 {
        2 * self.corner(true, s).max(self.corner(false, s)) + REPEAT
    }

    /// The atlas's size in pixels.
    pub fn atlas_size(&self, s: i32) -> [i32; 2] {
        [2 * self.cell(s), self.cell(s) + 2 * self.radius * s]
    }

    /// The atlas as solid rectangles by colour word, for the GPU to fill.
    pub fn atlas(&self, s: i32) -> BTreeMap<u32, Vec<Rect>> {
        let cell = self.cell(s);
        let mut fills: BTreeMap<u32, Vec<Rect>> = BTreeMap::new();
        for focused in [false, true] {
            let left = if focused { cell } else { 0 };
            let t = self.corner(focused, s);
            let side = 2 * t + REPEAT;
            // The rows, or columns, of the repeating middle are alike.
            let steps: Vec<(i32, i32)> = (0..t).map(|i| (i, i + 1)).chain([(t, t + REPEAT)])
                .chain((t + REPEAT..side).map(|i| (i, i + 1))).collect();
            for &(y0, y1) in &steps {
                let dy = beyond(y0, 0, side, t);
                let mut run: Option<(u8, Rect)> = None;
                for &(x0, x1) in &steps {
                    let alpha = self.shade(focused, beyond(x0, 0, side, t), dy, s);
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
            let r = self.radius * s;
            for y in 0..2 * r {
                for x in 0..2 * r {
                    let coverage = self.ring(x.min(2 * r - 1 - x), y.min(2 * r - 1 - y), s);
                    let [red, green, blue] = premultiplied(self.style(focused).border, coverage).map(u32::from);
                    let colour = (coverage as u32) << 24 | red << 16 | green << 8 | blue;
                    fills.entry(colour).or_default().push([left + x, cell + y, left + x + 1, cell + y + 1]);
                }
            }
        }
        // A new target is already transparent.
        fills.remove(&0);
        fills
    }

    /// The shadow of `frame` within `clip`, outside its outline: groups of disjoint pieces, each
    /// group narrow enough to blend in one draw.
    pub fn shadow_pieces(&self, frame: Rect, focused: bool, s: i32, clip: Rect) -> Vec<Vec<Piece>> {
        if !self.rounded(frame, s) { return Vec::new(); }
        let (a, r, t) = (self.style(focused).shadow.area(frame, s), self.radius * s, self.corner(focused, s));
        let left = if focused { self.cell(s) } else { 0 };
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
    pub fn ring_pieces(&self, frame: Rect, focused: bool, s: i32, clip: Rect) -> Vec<Vec<Piece>> {
        if !self.rounded(frame, s) { return Vec::new(); }
        let (r, cell) = (self.radius * s, self.cell(s));
        let left = if focused { cell } else { 0 };
        [(frame[1], 0), (frame[3] - r, r)].into_iter().filter_map(|(y, sy)| {
            let pieces: Vec<Piece> = [(frame[0], 0), (frame[2] - r, r)].into_iter().filter_map(|(x, sx)| {
                let rect = [x.max(clip[0]), y.max(clip[1]), (x + r).min(clip[2]), (y + r).min(clip[3])];
                (rect[0] < rect[2] && rect[1] < rect[3]).then_some(Piece {
                    rect, source: [left + sx + rect[0] - x, cell + sy + rect[1] - y],
                })
            }).collect();
            (!pieces.is_empty()).then_some(pieces)
        }).collect()
    }
}

impl Shadow {
    /// The pixels the shadow may darken.
    pub fn area(&self, frame: Rect, s: i32) -> Rect {
        let (e, d) = (self.extent * s, self.drop * s);
        [frame[0] - e, frame[1] + d - e, frame[2] + e, frame[3] + d + e]
    }
}

/// How far position `p` of `lo..hi` lies beyond a shadow's flat middle, which starts `t` in.
fn beyond(p: i32, lo: i32, hi: i32, t: i32) -> f32 {
    ((lo + t - p).max(p + 1 - (hi - t)) as f32 - 0.5).max(0.0)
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
