//! The toolkit's and the apps' style values: the colours, and the sizes a look may change.
//! Four looks exist, as bwm's do (`bwm/look.rs`): the product's, the same for a light desktop, a fixture that tests of
//! drawing primitives render with, and an alternate unlike the product's. The
//! desktop's `look=` setting chooses one (ruling DEV-543); breengel applies it when an app
//! opens its window. Sizes are logical units.

use core::sync::atomic::{AtomicUsize, Ordering};
use libgfx::color::Color;

/// How another look derives an app's colours from the product's. Distinct colours stay
/// distinct, and each differs from its original.
#[derive(Clone, Copy)]
enum Tint {
    /// Channels exchanged and flipped: saturated, and unlike the product.
    Vivid,
    /// A light look with the product's contrasts.
    Negative,
    /// The product's hues, light where they were dark.
    Light,
}

impl Tint {
    const fn of(self, c: Color) -> Color {
        match self {
            Tint::Vivid => Color::rgb(c.b ^ 0xF0, c.r ^ 0x08, c.g ^ 0x80),
            Tint::Negative => Color::rgb(255 - c.r, 255 - c.g, 255 - c.b),
            Tint::Light => {
                let most = if c.r > c.g { c.r } else { c.g };
                let most = if most > c.b { most } else { c.b };
                let least = if c.r < c.g { c.r } else { c.g };
                let least = if least < c.b { least } else { c.b };
                // Dark becomes light by as much, and the hue stays.
                let up = 255 - most;
                Color::rgb(up + (c.r - least), up + (c.g - least), up + (c.b - least))
            }
        }
    }
}

macro_rules! palette {
    ($(#[$doc:meta])* $name:ident { $($(#[$field_doc:meta])* $field:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug)]
        pub struct $name { $($(#[$field_doc])* pub $field: Color),* }
        impl $name {
            const fn tinted(self, tint: Tint) -> Self {
                Self { $($field: tint.of(self.$field)),* }
            }
        }
    };
}

palette!(
    /// The log viewer.
    LogColors { back, text, line_number, matched }
);
palette!(
    /// The paint program's tools.
    PaintColors { back, tool, tool_active, text, confirm_back }
);
palette!(
    /// The icon library.
    IconsColors { back, text, selected }
);

/// The launcher: the edge around its panel, which is a dialog's in its other colours.
#[derive(Clone, Copy, Debug)]
pub struct Launcher {
    /// The edge's gradient, from the panel's top left corner to its bottom right one.
    pub border: [Color; 5],
    /// The panel's outer radius (the window manager's for a window, less its border line), the
    /// edge's width, and a small control's radius.
    pub radius: i32,
    pub border_width: i32,
    pub inner_radius: i32,
    /// A highlighted row's radius.
    pub row_radius: i32,
}

/// A strip of pill tabs (`widget::tab_bar`). Its tones continue the window manager's title
/// bar, which it lies below, with a lighter pill for the active tab.
#[derive(Clone, Copy, Debug)]
pub struct Strip {
    /// The strip's height.
    pub height: i32,
    /// The space above and below a pill, and half the space between two.
    pub rise: i32,
    pub side: i32,
    /// The widest tab, the narrowest before the strip scrolls, and the strip's margin beside
    /// the first one.
    pub width: i32,
    pub min_width: i32,
    pub margin: i32,
    /// The side of a tab's close button and of the add button.
    pub button: i32,
    /// The em of a tab's label.
    pub text_size: f32,
    pub back: Color,
    pub active: Color,
    pub hover: Color,
    /// The disc behind a close or add button under the pointer, and while it is pressed.
    pub button_hover: Color,
    pub button_active: Color,
    pub text_active: Color,
    pub text: Color,
}

/// The toolkit's type scale, in logical ems (ruling DEV-624): headings at the size of the
/// window chrome's title, body text a step below, and labels and secondary text a step below
/// that. A page's title and a hero's name stand above the heading, and captions (badges,
/// section captions) below secondary text (ruling DEV-628). The bitmap font has one size and
/// ignores it.
#[derive(Clone, Copy, Debug)]
pub struct TypeScale {
    pub display: f32,
    pub title: f32,
    pub heading: f32,
    pub body: f32,
    pub small: f32,
    pub caption: f32,
    /// Titles, headings, and a hero's name are struck twice a device pixel apart at scale 2,
    /// as bwm's window title is when its look's `title_medium` is set.
    pub medium: bool,
}

/// A settings-style pane list down a window's left side.
#[derive(Clone, Copy, Debug)]
pub struct Sidebar {
    pub width: i32,
    pub row_height: i32,
    /// The space between a row's side and its tile.
    pub pad: i32,
    pub back: Color,
}

/// An inset group: a rounded card of rows separated by hairlines, set on a pane's background.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    pub radius: i32,
    /// A row of text, and a row that also holds an avatar.
    pub row_height: i32,
    pub tall_row_height: i32,
    /// The space between the card's sides and its rows' content; a rule starts this far in.
    pub pad: i32,
    /// The space between two cards.
    pub gap: i32,
    pub back: Color,
    pub edge: Color,
    pub rule: Color,
    /// The rim a sheet or popover on the group stands off its background with.
    pub shadow: Color,
}

/// The colours of icon tiles and avatars, by name: an index into `Tiles::palette`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Blue,
    Indigo,
    Purple,
    Pink,
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Graphite,
}

impl Hue {
    pub const ALL: [Hue; 10] =
        [Hue::Blue, Hue::Indigo, Hue::Purple, Hue::Pink, Hue::Red, Hue::Orange, Hue::Yellow, Hue::Green, Hue::Teal, Hue::Graphite];
}

/// Rounded, coloured icon tiles (a pane list's, a page header's, a hero's) and round avatars.
#[derive(Clone, Copy, Debug)]
pub struct Tiles {
    pub small: i32,
    pub large: i32,
    pub hero: i32,
    pub radius: i32,
    pub large_radius: i32,
    pub hero_radius: i32,
    pub avatar: i32,
    pub avatar_large: i32,
    /// A tile's glyph and an avatar's initials.
    pub glyph: Color,
    pub palette: [Color; 10],
}

/// A pill that names a kind, such as an account's: an accented one and a plain one.
#[derive(Clone, Copy, Debug)]
pub struct Badge {
    pub height: i32,
    /// The space between the pill's ends and its label.
    pub pad: i32,
    pub accent_back: Color,
    pub accent_text: Color,
    pub plain_back: Color,
    pub plain_text: Color,
    /// A mark in text, such as the signed-in account's "You".
    pub mark: Color,
}

/// A dialog (`widget::dialog`, ruling DEV-650): a floating panel over its dimmed window.
#[derive(Clone, Copy, Debug)]
pub struct DialogLook {
    /// The widest panel, whose text wraps inside it, and the narrowest.
    pub width: i32,
    pub min_width: i32,
    /// The space between the panel's sides and its content.
    pub pad: i32,
    /// A button's height, its narrowest width, and the space beside its label.
    pub button_height: i32,
    pub button_min: i32,
    pub button_pad: i32,
    /// How much of `dim_color` covers the window behind, and how much black each of the eight
    /// layers of the panel's shadow casts, out of 255.
    pub dim: u8,
    pub dim_color: Color,
    pub shadow: u8,
    /// The default button: the accent, and its hover and pressed fills.
    pub default_hover: Color,
    pub default_active: Color,
    /// A destructive button: its fill, hover, pressed, and label.
    pub danger: Color,
    pub danger_hover: Color,
    pub danger_active: Color,
    pub danger_text: Color,
    /// The text that says why the last answer failed.
    pub error_text: Color,
    /// Text that says something is right.
    pub good_text: Color,
}

/// Text fields, check boxes, radio buttons, switches, and sliders. What is on is the accent, and
/// its hover and pressed fills are the default button's.
#[derive(Clone, Copy, Debug)]
pub struct Controls {
    pub switch_width: i32,
    pub switch_height: i32,
    /// A slider's thumb, across.
    pub thumb: i32,
    /// A text field, and the quiet text an empty one shows.
    pub field: Color,
    pub field_hint: Color,
    /// A plain button.
    pub button: Color,
    pub button_hover: Color,
    pub button_active: Color,
    /// The hairline round an empty check box or radio button.
    pub box_edge: Color,
    /// A switch that is off, and the empty part of a slider's rail.
    pub off: Color,
    pub off_hover: Color,
    pub off_active: Color,
    /// A switch's knob and a slider's thumb, and the hairline round the thumb.
    pub knob: Color,
    pub knob_hover: Color,
    pub knob_active: Color,
    pub knob_edge: Color,
    /// A disabled button, or an empty check box or radio button, and the hairline round it.
    pub button_disabled: Color,
    pub disabled_edge: Color,
    /// The other parts of a disabled control, whose marks are the knob's colour.
    pub disabled_on: Color,
    pub disabled_off: Color,
    pub disabled_knob: Color,
}

/// The one spacing scale that widgets and app layouts step by, smallest first.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub xs: i32,
    pub s: i32,
    pub m: i32,
    pub l: i32,
    pub xl: i32,
    pub xxl: i32,
}

/// Visual theme for widget rendering.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub widget_bg: Color,
    pub widget_bg_hover: Color,
    pub widget_bg_active: Color,
    pub accent: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    /// Text an animation draws over its own scene, such as bounce's rate and speed.
    pub overlay_text: Color,
    /// Text on `widget_bg_active`.
    pub text_active: Color,
    pub border: Color,
    pub focus_ring: Color,
    /// The focus ring's width, and the gap between it and the control it rings, in logical
    /// units. The gap shows what is behind the control, so the ring reads on any fill, the
    /// accent's included (widget::group::draw_focus_ring).
    pub focus_width: i32,
    pub focus_gap: i32,
    pub panel_bg: Color,
    /// The line between two tabs.
    pub separator: Color,
    pub scroll_track: Color,
    pub scroll_thumb: Color,
    /// The thumb while it is dragged.
    pub scroll_thumb_active: Color,
    pub padding: i32,
    pub spacing: i32,
    pub border_width: i32,
    /// The space an app keeps between its window's edges and its content
    /// (`layout::content_rect`, ruling DEV-545).
    pub content_inset: i32,
    /// If true, use the anti-aliased 16px console font.
    /// If false, use the 5x7 bitmap font at scale=1.
    pub use_bitmap_font: bool,
    pub text: TypeScale,
    pub space: Space,
    /// The corner radius of a control, a list, and a selected row; 0 draws square corners
    /// with the focus perimeter outside them.
    pub radius: i32,
    /// The height of a button or a text field, and of a list's row.
    pub control_height: i32,
    pub row_height: i32,
    /// The side of a check box.
    pub check_size: i32,
    /// The space between a list's side and the text of its rows.
    pub row_inset: i32,
    /// The width of a text field in a form, such as a dialog's.
    pub field_width: i32,
    /// A selected row's fill where the accent itself would be too loud: the accent softened
    /// into the background (a pane list's, a grouped list's).
    pub selected_soft: Color,
    /// The same row's fill while its list has the keyboard focus: deeper than the soft fill,
    /// so the focus shows without a box round the row.
    pub selected_focus: Color,
    pub sidebar: Sidebar,
    pub group: Group,
    pub tiles: Tiles,
    pub badge: Badge,
    pub strip: Strip,
    pub dialog: DialogLook,
    pub controls: Controls,
    pub log: LogColors,
    pub launcher: Launcher,
    pub paint: PaintColors,
    pub icons: IconsColors,
}

// The product's widgets continue bwm's chrome (`bwm/look.rs`): its blue-grey tones, its border
// colour for hairlines, and its one accent for selection and focus.
static CURRENT: Theme = Theme {
    widget_bg: Color::rgb(44, 48, 60),
    widget_bg_hover: Color::rgb(53, 57, 71),
    widget_bg_active: Color::rgb(62, 67, 83),
    accent: Color::rgb(70, 130, 220),
    text_primary: Color::rgb(226, 229, 237),
    text_secondary: Color::rgb(150, 155, 170),
    overlay_text: Color::rgb(200, 200, 200),
    text_active: Color::WHITE,
    border: Color::rgb(88, 94, 113),
    focus_ring: Color::rgb(70, 130, 220),
    focus_width: 2,
    focus_gap: 1,
    panel_bg: Color::rgb(36, 39, 49),
    separator: Color::rgb(56, 60, 74),
    scroll_track: Color::rgb(28, 30, 39),
    scroll_thumb: Color::rgb(92, 98, 116),
    scroll_thumb_active: Color::rgb(140, 150, 170),
    padding: 4,
    spacing: 4,
    border_width: 1,
    content_inset: 8,
    use_bitmap_font: false,
    // Window title 13 > body 12 > secondary 11 > caption 10 (ruling DEV-628(3)(f)).
    text: TypeScale { display: 22.0, title: 15.0, heading: 13.0, body: 12.0, small: 11.0, caption: 10.0, medium: true },
    space: Space { xs: 2, s: 4, m: 8, l: 12, xl: 16, xxl: 24 },
    radius: 4,
    control_height: 24,
    row_height: 24,
    check_size: 14,
    row_inset: 8,
    field_width: 200,
    // The accent at about 30% over the sidebar's background.
    selected_soft: Color::rgb(42, 62, 98),
    selected_focus: Color::rgb(48, 86, 156),
    sidebar: Sidebar { width: 196, row_height: 30, pad: 8, back: Color::rgb(29, 32, 41) },
    group: Group {
        radius: 8,
        row_height: 32,
        tall_row_height: 40,
        pad: 12,
        gap: 14,
        back: Color::rgb(43, 47, 59),
        edge: Color::rgb(54, 58, 71),
        rule: Color::rgb(56, 60, 74),
        shadow: Color::rgb(18, 20, 26),
    },
    tiles: Tiles {
        small: 20,
        large: 36,
        hero: 56,
        radius: 5,
        large_radius: 9,
        hero_radius: 14,
        avatar: 28,
        avatar_large: 40,
        glyph: Color::WHITE,
        palette: [
            Color::rgb(58, 123, 230),
            Color::rgb(94, 92, 222),
            Color::rgb(156, 90, 214),
            Color::rgb(222, 76, 138),
            Color::rgb(224, 78, 70),
            Color::rgb(236, 132, 44),
            Color::rgb(212, 166, 36),
            Color::rgb(52, 168, 88),
            Color::rgb(32, 156, 170),
            Color::rgb(108, 114, 130),
        ],
    },
    badge: Badge {
        height: 16,
        pad: 7,
        accent_back: Color::rgb(38, 60, 102),
        accent_text: Color::rgb(150, 190, 255),
        plain_back: Color::rgb(56, 60, 74),
        plain_text: Color::rgb(178, 183, 196),
        mark: Color::rgb(110, 170, 255),
    },
    strip: Strip {
        height: 28,
        rise: 3,
        side: 1,
        width: 180,
        min_width: 96,
        margin: 4,
        button: 16,
        text_size: 11.0,
        back: Color::rgb(36, 39, 49),
        active: Color::rgb(62, 67, 83),
        hover: Color::rgb(47, 51, 63),
        button_hover: Color::rgb(86, 92, 112),
        button_active: Color::rgb(108, 115, 138),
        text_active: Color::rgb(226, 229, 237),
        text: Color::rgb(150, 155, 170),
    },
    dialog: DialogLook {
        width: 420,
        min_width: 320,
        pad: 20,
        button_height: 28,
        button_min: 84,
        button_pad: 16,
        dim: 96,
        dim_color: Color::rgb(0, 0, 0),
        shadow: 12,
        default_hover: Color::rgb(86, 144, 232),
        default_active: Color::rgb(56, 110, 196),
        danger: Color::rgb(92, 44, 50),
        danger_hover: Color::rgb(112, 50, 56),
        danger_active: Color::rgb(132, 56, 62),
        danger_text: Color::rgb(255, 142, 134),
        error_text: Color::rgb(255, 128, 120),
        good_text: Color::rgb(80, 220, 100),
    },
    controls: Controls {
        switch_width: 34,
        switch_height: 20,
        thumb: 16,
        field: Color::rgb(29, 32, 41),
        field_hint: Color::rgb(118, 124, 142),
        button: Color::rgb(61, 66, 82),
        button_hover: Color::rgb(73, 79, 97),
        button_active: Color::rgb(88, 94, 115),
        box_edge: Color::rgb(108, 115, 137),
        off: Color::rgb(78, 83, 101),
        off_hover: Color::rgb(90, 96, 115),
        off_active: Color::rgb(103, 109, 131),
        knob: Color::rgb(236, 238, 243),
        knob_hover: Color::rgb(255, 255, 255),
        knob_active: Color::rgb(210, 214, 224),
        knob_edge: Color::rgb(28, 31, 40),
        button_disabled: Color::rgb(47, 51, 64),
        disabled_edge: Color::rgb(66, 71, 87),
        disabled_on: Color::rgb(50, 72, 110),
        disabled_off: Color::rgb(54, 58, 72),
        disabled_knob: Color::rgb(122, 128, 145),
    },
    log: LOG,
    launcher: Launcher {
        border: [
            Color::rgb(0xFF, 0xFF, 0xFF),
            Color::rgb(0xA0, 0xC8, 0xF0),
            Color::rgb(0x60, 0x90, 0xD8),
            Color::rgb(0x40, 0x70, 0xC0),
            Color::rgb(0x30, 0x60, 0xB0),
        ],
        radius: 9,
        border_width: 3,
        inner_radius: 4,
        row_radius: 6,
    },
    paint: PAINT,
    icons: ICONS,
};

/// The product's look on a light desktop: its sizes, and its colors with their lightness turned
/// around and the light ones lifted, apart from what white text lies on.
static LIGHT: Theme = Theme {
    widget_bg: Color::rgb(222, 224, 231),
    widget_bg_hover: Color::rgb(216, 218, 226),
    widget_bg_active: Color::rgb(84, 134, 212),
    accent: Color::rgb(70, 130, 220),
    text_primary: Color::rgb(18, 21, 29),
    text_secondary: Color::rgb(85, 90, 105),
    overlay_text: Color::rgb(200, 200, 200),
    text_active: Color::WHITE,
    border: Color::rgb(142, 148, 167),
    focus_ring: Color::rgb(70, 130, 220),
    focus_width: 2,
    focus_gap: 1,
    panel_bg: Color::rgb(228, 230, 235),
    separator: Color::rgb(214, 217, 224),
    scroll_track: Color::rgb(234, 235, 240),
    scroll_thumb: Color::rgb(139, 145, 163),
    scroll_thumb_active: Color::rgb(85, 95, 115),
    padding: 4,
    spacing: 4,
    border_width: 1,
    content_inset: 8,
    use_bitmap_font: false,
    text: TypeScale { display: 22.0, title: 15.0, heading: 13.0, body: 12.0, small: 11.0, caption: 10.0, medium: true },
    space: Space { xs: 2, s: 4, m: 8, l: 12, xl: 16, xxl: 24 },
    radius: 4,
    control_height: 24,
    row_height: 24,
    check_size: 14,
    row_inset: 8,
    field_width: 200,
    selected_soft: Color::rgb(201, 212, 232),
    selected_focus: Color::rgb(64, 118, 208),
    sidebar: Sidebar { width: 196, row_height: 30, pad: 8, back: Color::rgb(232, 234, 239) },
    group: Group {
        radius: 8,
        row_height: 32,
        tall_row_height: 40,
        pad: 12,
        gap: 14,
        back: Color::rgb(250, 250, 252),
        edge: Color::rgb(216, 218, 225),
        rule: Color::rgb(214, 217, 224),
        shadow: Color::rgb(232, 234, 237),
    },
    tiles: Tiles {
        small: 20,
        large: 36,
        hero: 56,
        radius: 5,
        large_radius: 9,
        hero_radius: 14,
        avatar: 28,
        avatar_large: 40,
        glyph: Color::WHITE,
        palette: [
            Color::rgb(58, 123, 230),
            Color::rgb(94, 92, 222),
            Color::rgb(156, 90, 214),
            Color::rgb(222, 76, 138),
            Color::rgb(224, 78, 70),
            Color::rgb(236, 132, 44),
            Color::rgb(212, 166, 36),
            Color::rgb(52, 168, 88),
            Color::rgb(32, 156, 170),
            Color::rgb(108, 114, 130),
        ],
    },
    badge: Badge {
        height: 16,
        pad: 7,
        accent_back: Color::rgb(199, 211, 234),
        accent_text: Color::rgb(0, 40, 105),
        plain_back: Color::rgb(214, 217, 224),
        plain_text: Color::rgb(59, 64, 77),
        mark: Color::rgb(0, 60, 145),
    },
    strip: Strip {
        height: 28,
        rise: 3,
        side: 1,
        width: 180,
        min_width: 96,
        margin: 4,
        button: 16,
        text_size: 11.0,
        back: Color::rgb(228, 230, 235),
        active: Color::rgb(252, 252, 254),
        hover: Color::rgb(220, 223, 229),
        button_hover: Color::rgb(143, 149, 169),
        button_active: Color::rgb(117, 124, 147),
        text_active: Color::rgb(18, 21, 29),
        text: Color::rgb(85, 90, 105),
    },
    dialog: DialogLook {
        width: 420,
        min_width: 320,
        pad: 20,
        button_height: 28,
        button_min: 84,
        button_pad: 16,
        dim: 96,
        dim_color: Color::rgb(0, 0, 0),
        shadow: 12,
        default_hover: Color::rgb(86, 144, 232),
        default_active: Color::rgb(56, 110, 196),
        danger: Color::rgb(231, 204, 208),
        danger_hover: Color::rgb(205, 143, 149),
        danger_active: Color::rgb(199, 123, 129),
        danger_text: Color::rgb(121, 8, 0),
        error_text: Color::rgb(135, 8, 0),
        good_text: Color::rgb(35, 175, 55),
    },
    controls: Controls {
        switch_width: 34,
        switch_height: 20,
        thumb: 16,
        field: Color::rgb(255, 255, 255),
        field_hint: Color::rgb(113, 119, 137),
        button: Color::rgb(210, 213, 221),
        button_hover: Color::rgb(202, 205, 215),
        button_active: Color::rgb(140, 146, 167),
        box_edge: Color::rgb(118, 125, 147),
        off: Color::rgb(199, 202, 212),
        off_hover: Color::rgb(140, 146, 165),
        off_active: Color::rgb(124, 130, 152),
        knob: Color::rgb(255, 255, 255),
        knob_hover: Color::rgb(255, 255, 255),
        knob_active: Color::rgb(245, 246, 248),
        knob_edge: Color::rgb(150, 154, 166),
        button_disabled: Color::rgb(220, 222, 229),
        disabled_edge: Color::rgb(207, 210, 219),
        disabled_on: Color::rgb(145, 167, 205),
        disabled_off: Color::rgb(215, 218, 225),
        disabled_knob: Color::rgb(110, 116, 133),
    },
    log: LOG.tinted(Tint::Light),
    launcher: Launcher {
        border: [
            Color::rgb(0, 0, 0),
            Color::rgb(15, 55, 95),
            Color::rgb(39, 87, 159),
            Color::rgb(63, 111, 191),
            Color::rgb(79, 127, 207),
        ],
        radius: 9,
        border_width: 3,
        inner_radius: 4,
        row_radius: 6,
    },
    paint: PAINT.tinted(Tint::Light),
    icons: ICONS.tinted(Tint::Light),
};

const LOG: LogColors = LogColors {
    back: Color::rgb(30, 30, 40),
    text: Color::rgb(204, 204, 204),
    line_number: Color::rgb(100, 100, 120),
    matched: Color::rgb(80, 70, 35),
};
const PAINT: PaintColors = PaintColors {
    back: Color::rgb(45, 45, 45),
    tool: Color::rgb(60, 60, 60),
    tool_active: Color::rgb(100, 140, 220),
    text: Color::WHITE,
    confirm_back: Color::rgb(30, 30, 30),
};
const ICONS: IconsColors = IconsColors {
    back: Color::rgb(30, 30, 40),
    text: Color::WHITE,
    selected: Color::rgb(80, 140, 220),
};

static FIXTURE: Theme = Theme {
    widget_bg: Color::rgb(0, 96, 32),
    widget_bg_hover: Color::rgb(0, 160, 255),
    widget_bg_active: Color::rgb(255, 0, 128),
    accent: Color::rgb(255, 128, 0),
    text_primary: Color::rgb(255, 255, 0),
    text_secondary: Color::rgb(0, 255, 160),
    overlay_text: Color::rgb(200, 200, 200),
    text_active: Color::rgb(0, 32, 64),
    border: Color::rgb(160, 0, 255),
    focus_ring: Color::rgb(0, 255, 255),
    focus_width: 2,
    focus_gap: 1,
    panel_bg: Color::rgb(0, 0, 96),
    separator: Color::rgb(255, 64, 64),
    scroll_track: Color::rgb(64, 0, 32),
    scroll_thumb: Color::rgb(128, 255, 0),
    scroll_thumb_active: Color::rgb(255, 160, 255),
    padding: 6,
    spacing: 3,
    border_width: 2,
    content_inset: 5,
    use_bitmap_font: false,
    // The type, the square corners, the check box, and a list row's inset keep what the
    // drawing tests were approved with.
    text: TypeScale { display: 16.0, title: 16.0, heading: 16.0, body: 16.0, small: 16.0, caption: 16.0, medium: false },
    space: Space { xs: 1, s: 3, m: 5, l: 9, xl: 14, xxl: 20 },
    radius: 0,
    control_height: 30,
    row_height: 26,
    check_size: 14,
    row_inset: 4,
    field_width: 220,
    selected_soft: Color::rgb(128, 64, 0),
    selected_focus: Color::rgb(192, 96, 0),
    sidebar: Sidebar { width: 170, row_height: 32, pad: 5, back: Color::rgb(0, 64, 64) },
    group: Group {
        radius: 3,
        row_height: 30,
        tall_row_height: 38,
        pad: 9,
        gap: 11,
        back: Color::rgb(64, 0, 96),
        edge: Color::rgb(255, 255, 0),
        rule: Color::rgb(0, 255, 0),
        shadow: Color::rgb(255, 0, 0),
    },
    tiles: Tiles {
        small: 18,
        large: 32,
        hero: 48,
        radius: 2,
        large_radius: 4,
        hero_radius: 6,
        avatar: 26,
        avatar_large: 36,
        glyph: Color::rgb(0, 0, 0),
        palette: [
            Color::rgb(0, 0, 255),
            Color::rgb(128, 0, 255),
            Color::rgb(255, 0, 255),
            Color::rgb(255, 0, 128),
            Color::rgb(255, 0, 0),
            Color::rgb(255, 128, 0),
            Color::rgb(255, 255, 0),
            Color::rgb(0, 255, 0),
            Color::rgb(0, 255, 255),
            Color::rgb(128, 128, 128),
        ],
    },
    badge: Badge {
        height: 18,
        pad: 5,
        accent_back: Color::rgb(255, 0, 64),
        accent_text: Color::rgb(255, 255, 255),
        plain_back: Color::rgb(0, 96, 0),
        plain_text: Color::rgb(255, 255, 160),
        mark: Color::rgb(0, 255, 128),
    },
    strip: Strip {
        height: 28,
        rise: 4,
        side: 2,
        width: 120,
        min_width: 60,
        margin: 6,
        button: 12,
        text_size: 12.0,
        back: Color::rgb(64, 32, 0),
        active: Color::rgb(0, 128, 128),
        hover: Color::rgb(128, 0, 0),
        button_hover: Color::rgb(0, 64, 192),
        button_active: Color::rgb(192, 0, 128),
        text_active: Color::rgb(255, 224, 0),
        text: Color::rgb(0, 224, 255),
    },
    dialog: DialogLook {
        width: 380,
        min_width: 260,
        pad: 14,
        button_height: 32,
        button_min: 70,
        button_pad: 10,
        dim: 144,
        dim_color: Color::rgb(64, 0, 0),
        shadow: 48,
        default_hover: Color::rgb(255, 180, 64),
        default_active: Color::rgb(192, 96, 0),
        danger: Color::rgb(255, 0, 0),
        danger_hover: Color::rgb(255, 96, 96),
        danger_active: Color::rgb(160, 0, 0),
        danger_text: Color::rgb(255, 255, 255),
        error_text: Color::rgb(255, 64, 255),
        good_text: Color::rgb(64, 255, 64),
    },
    controls: Controls {
        switch_width: 40,
        switch_height: 18,
        thumb: 12,
        field: Color::rgb(0, 32, 96),
        field_hint: Color::rgb(128, 160, 255),
        button: Color::rgb(0, 96, 32),
        button_hover: Color::rgb(0, 160, 255),
        button_active: Color::rgb(255, 0, 128),
        box_edge: Color::rgb(255, 0, 255),
        off: Color::rgb(128, 128, 0),
        off_hover: Color::rgb(160, 160, 0),
        off_active: Color::rgb(192, 192, 0),
        knob: Color::rgb(0, 255, 0),
        knob_hover: Color::rgb(128, 255, 128),
        knob_active: Color::rgb(0, 192, 0),
        knob_edge: Color::rgb(255, 0, 0),
        button_disabled: Color::rgb(0, 48, 16),
        disabled_edge: Color::rgb(80, 0, 128),
        disabled_on: Color::rgb(96, 48, 0),
        disabled_off: Color::rgb(64, 64, 0),
        disabled_knob: Color::rgb(0, 128, 128),
    },
    log: LOG.tinted(Tint::Vivid),
    launcher: Launcher {
        border: [
            Color::rgb(255, 255, 0),
            Color::rgb(255, 160, 0),
            Color::rgb(255, 80, 0),
            Color::rgb(255, 0, 0),
            Color::rgb(160, 0, 0),
        ],
        radius: 9,
        border_width: 5,
        inner_radius: 3,
        row_radius: 6,
    },
    paint: PAINT.tinted(Tint::Vivid),
    icons: ICONS.tinted(Tint::Vivid),
};

static ALT: Theme = Theme {
    widget_bg: Color::rgb(222, 216, 204),
    widget_bg_hover: Color::rgb(206, 198, 182),
    widget_bg_active: Color::rgb(176, 84, 24),
    accent: Color::rgb(200, 90, 20),
    text_primary: Color::rgb(30, 24, 14),
    text_secondary: Color::rgb(104, 96, 80),
    overlay_text: Color::rgb(200, 200, 200),
    text_active: Color::rgb(255, 250, 240),
    border: Color::rgb(150, 138, 116),
    focus_ring: Color::rgb(20, 110, 150),
    focus_width: 2,
    focus_gap: 1,
    panel_bg: Color::rgb(240, 235, 225),
    separator: Color::rgb(176, 168, 150),
    scroll_track: Color::rgb(204, 196, 180),
    scroll_thumb: Color::rgb(170, 158, 134),
    scroll_thumb_active: Color::rgb(110, 98, 74),
    padding: 7,
    spacing: 6,
    border_width: 3,
    content_inset: 13,
    use_bitmap_font: true,
    text: TypeScale { display: 15.0, title: 15.0, heading: 15.0, body: 14.0, small: 13.0, caption: 12.0, medium: false },
    space: Space { xs: 3, s: 6, m: 10, l: 14, xl: 20, xxl: 28 },
    radius: 6,
    control_height: 28,
    row_height: 30,
    check_size: 16,
    row_inset: 10,
    field_width: 240,
    selected_soft: Color::rgb(240, 212, 190),
    selected_focus: Color::rgb(230, 184, 150),
    sidebar: Sidebar { width: 210, row_height: 34, pad: 10, back: Color::rgb(228, 222, 210) },
    group: Group {
        radius: 10,
        row_height: 32,
        tall_row_height: 44,
        pad: 14,
        gap: 16,
        back: Color::rgb(250, 247, 240),
        edge: Color::rgb(196, 186, 166),
        rule: Color::rgb(214, 206, 190),
        shadow: Color::rgb(196, 188, 172),
    },
    tiles: Tiles {
        small: 22,
        large: 40,
        hero: 60,
        radius: 6,
        large_radius: 10,
        hero_radius: 16,
        avatar: 30,
        avatar_large: 42,
        glyph: Color::rgb(255, 255, 255),
        palette: [
            Color::rgb(40, 100, 200),
            Color::rgb(80, 76, 190),
            Color::rgb(130, 70, 180),
            Color::rgb(196, 60, 120),
            Color::rgb(196, 60, 50),
            Color::rgb(210, 110, 30),
            Color::rgb(180, 140, 20),
            Color::rgb(40, 140, 70),
            Color::rgb(20, 130, 140),
            Color::rgb(110, 104, 92),
        ],
    },
    badge: Badge {
        height: 20,
        pad: 8,
        accent_back: Color::rgb(246, 214, 190),
        accent_text: Color::rgb(150, 64, 10),
        plain_back: Color::rgb(226, 220, 208),
        plain_text: Color::rgb(96, 88, 72),
        mark: Color::rgb(176, 84, 24),
    },
    strip: Strip {
        height: 32,
        rise: 5,
        side: 3,
        width: 200,
        min_width: 110,
        margin: 10,
        button: 18,
        text_size: 13.0,
        back: Color::rgb(232, 226, 214),
        active: Color::rgb(250, 246, 238),
        hover: Color::rgb(216, 208, 192),
        button_hover: Color::rgb(200, 190, 170),
        button_active: Color::rgb(180, 168, 144),
        text_active: Color::rgb(24, 20, 12),
        text: Color::rgb(96, 88, 72),
    },
    dialog: DialogLook {
        width: 460,
        min_width: 340,
        pad: 24,
        button_height: 32,
        button_min: 96,
        button_pad: 20,
        dim: 72,
        dim_color: Color::rgb(60, 40, 20),
        shadow: 48,
        default_hover: Color::rgb(220, 110, 40),
        default_active: Color::rgb(170, 70, 10),
        danger: Color::rgb(250, 214, 206),
        danger_hover: Color::rgb(244, 196, 186),
        danger_active: Color::rgb(232, 172, 160),
        danger_text: Color::rgb(170, 30, 20),
        error_text: Color::rgb(176, 30, 20),
        good_text: Color::rgb(20, 110, 40),
    },
    controls: Controls {
        switch_width: 40,
        switch_height: 22,
        thumb: 18,
        field: Color::rgb(255, 253, 248),
        field_hint: Color::rgb(140, 131, 113),
        button: Color::rgb(222, 216, 204),
        button_hover: Color::rgb(206, 198, 182),
        button_active: Color::rgb(188, 179, 160),
        box_edge: Color::rgb(140, 128, 106),
        off: Color::rgb(186, 176, 156),
        off_hover: Color::rgb(172, 161, 140),
        off_active: Color::rgb(156, 145, 123),
        knob: Color::rgb(255, 253, 248),
        knob_hover: Color::rgb(255, 255, 255),
        knob_active: Color::rgb(240, 234, 222),
        knob_edge: Color::rgb(132, 120, 98),
        button_disabled: Color::rgb(238, 233, 224),
        disabled_edge: Color::rgb(208, 200, 184),
        disabled_on: Color::rgb(226, 186, 156),
        disabled_off: Color::rgb(220, 213, 199),
        disabled_knob: Color::rgb(248, 244, 236),
    },
    log: LOG.tinted(Tint::Negative),
    launcher: Launcher {
        border: [
            Color::rgb(120, 40, 0),
            Color::rgb(160, 70, 20),
            Color::rgb(200, 110, 50),
            Color::rgb(230, 160, 100),
            Color::rgb(250, 210, 170),
        ],
        radius: 12,
        border_width: 10,
        inner_radius: 6,
        row_radius: 6,
    },
    paint: PAINT.tinted(Tint::Negative),
    icons: ICONS.tinted(Tint::Negative),
};

const NAMES: [&str; 4] = ["current", "fixture", "alt", "light"];
static LOOKS: [&Theme; 4] = [&CURRENT, &FIXTURE, &ALT, &LIGHT];
static ACTIVE: AtomicUsize = AtomicUsize::new(built_look());

/// The look a build starts with: the one `BREENIX_LOOK` names while it compiles, as
/// `scripts/gui-style-guard.sh` sets it for host tests, or the product's. Image builds leave it
/// unset, and a Breenix program takes bwm.conf's `look=` when it opens its first window.
const fn built_look() -> usize {
    if let Some(name) = option_env!("BREENIX_LOOK") {
        let mut index = 0;
        while index < NAMES.len() {
            let (look, name) = (NAMES[index].as_bytes(), name.as_bytes());
            let mut same = look.len() == name.len();
            let mut at = 0;
            while same && at < look.len() {
                same = look[at] == name[at];
                at += 1;
            }
            if same { return index; }
            index += 1;
        }
    }
    0
}

impl Theme {
    /// The product's look.
    pub fn current() -> Self { CURRENT }

    /// What tests of drawing primitives render with, so that no change of the product's look
    /// reaches them.
    pub fn fixture() -> Self { FIXTURE }

    /// A light look with other colours and sizes than the product's. A behaviour test that
    /// fails only under this one has a style value written into it.
    pub fn alt() -> Self { ALT }

    /// The product's look on a light desktop.
    pub fn light() -> Self { LIGHT }

    /// The look this process draws with.
    pub fn active() -> &'static Theme { LOOKS[ACTIVE.load(Ordering::Relaxed)] }

    /// The name of the look this process draws with, as `look=` in bwm.conf gives it.
    pub fn active_name() -> &'static str { NAMES[ACTIVE.load(Ordering::Relaxed)] }

    /// Draw with the look called `name` from here on. Returns false, and keeps the
    /// look in use, for an unknown name.
    pub fn select(name: &str) -> bool {
        let found = NAMES.iter().position(|look| *look == name);
        if let Some(index) = found { ACTIVE.store(index, Ordering::Relaxed); }
        found.is_some()
    }
}
