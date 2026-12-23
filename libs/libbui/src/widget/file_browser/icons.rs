//! The browser's icons: our own drawings on a 16-unit grid, filled as anti-aliased outlines
//! at the surface's pixel size, so they stay sharp at scale 1 and 2. Each icon is one to three
//! flat-coloured parts; colours come from the look (`Palette::of`).

use alloc::vec;
use alloc::vec::Vec;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::model::Kind;
use crate::theme::Theme;

/// What an icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Folder,
    FolderOpen,
    Image,
    Text,
    Program,
    Other,
    Home,
    Shared,
    Computer,
    /// A disclosure triangle, pointing right.
    Closed,
    /// A disclosure triangle, pointing down.
    Opened,
    /// The path bar's separator.
    Chevron,
    /// The sort column's mark, pointing up.
    SortUp,
    /// The sort column's mark, pointing down.
    SortDown,
    /// A folder that could not be read.
    Error,
    /// The Trash place, and the Move to Trash button.
    Trash,
    /// The toolbar's Back and Forward buttons.
    Back,
    Forward,
    /// The toolbar's New Folder button: a folder outline with a plus.
    NewFolder,
    /// The toolbar's Get Info button: an i in a ring.
    Info,
    /// The file manager's own icon, for the launcher: a folder on an accent tile.
    Files,
}

impl Icon {
    pub fn of(kind: Kind, open: bool) -> Self {
        match kind {
            Kind::Folder if open => Icon::FolderOpen,
            Kind::Folder => Icon::Folder,
            Kind::Image => Icon::Image,
            Kind::Text => Icon::Text,
            Kind::Program => Icon::Program,
            Kind::Other => Icon::Other,
        }
    }
}

/// The icons' colours in a look.
#[derive(Clone, Copy)]
pub struct Palette {
    pub folder_back: Color,
    pub folder_front: Color,
    pub page: Color,
    pub page_fold: Color,
    pub ink: Color,
    pub sky: Color,
    pub hill: Color,
    pub sun: Color,
    pub screen: Color,
    pub prompt: Color,
    pub place: Color,
    pub mark: Color,
    pub error: Color,
    /// The look's accent, for the app icon's tile.
    pub accent: Color,
}

/// `a` moved toward `b` by `t` of 255.
pub fn mix(a: Color, b: Color, t: u8) -> Color {
    let f = |x: u8, y: u8| ((x as u32 * (255 - t as u32) + y as u32 * t as u32 + 127) / 255) as u8;
    Color::rgb(f(a.r, b.r), f(a.g, b.g), f(a.b, b.b))
}

impl Palette {
    pub fn of(theme: &Theme) -> Self {
        let white = Color::rgb(255, 255, 255);
        let accent = theme.accent;
        let back = theme.panel_bg;
        // Paper is light on either kind of look; on a light one its fold and lines darken.
        let light = back.r as u32 + back.g as u32 + back.b as u32 > 384;
        let (page, page_fold, ink) = if light {
            (white, mix(back, theme.text_secondary, 120), theme.text_secondary)
        } else {
            (mix(theme.text_primary, white, 90), mix(theme.text_primary, back, 90), mix(theme.text_secondary, back, 30))
        };
        Self {
            folder_back: mix(accent, white, 40),
            folder_front: mix(accent, white, 110),
            page,
            page_fold,
            ink,
            sky: Color::rgb(92, 160, 232),
            hill: Color::rgb(52, 150, 96),
            sun: Color::rgb(244, 196, 64),
            screen: mix(theme.panel_bg, Color::rgb(0, 0, 0), 60),
            prompt: Color::rgb(110, 214, 130),
            place: mix(accent, white, 90),
            mark: theme.text_secondary,
            error: Color::rgb(226, 88, 80),
            accent,
        }
    }

    /// The colours moved `t` of 255 toward `back`: a dimmed row's icon.
    pub fn faded(self, back: Color, t: u8) -> Self {
        let m = |c: Color| mix(c, back, t);
        Self {
            folder_back: m(self.folder_back),
            folder_front: m(self.folder_front),
            page: m(self.page),
            page_fold: m(self.page_fold),
            ink: m(self.ink),
            sky: m(self.sky),
            hill: m(self.hill),
            sun: m(self.sun),
            screen: m(self.screen),
            prompt: m(self.prompt),
            place: m(self.place),
            mark: m(self.mark),
            error: m(self.error),
            accent: m(self.accent),
        }
    }
}

type Contour = Vec<[f32; 2]>;

/// A rounded rectangle on the grid, clockwise on screen.
fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Contour {
    let r = r.min(w / 2.0).min(h / 2.0);
    let mut out = Vec::with_capacity(40);
    let corners = [(x + w - r, y + r, -90.0f32), (x + w - r, y + h - r, 0.0), (x + r, y + h - r, 90.0), (x + r, y + r, 180.0)];
    for (cx, cy, start) in corners {
        for k in 0..=8 {
            let a = (start + k as f32 * 11.25).to_radians();
            out.push([cx + r * libm_cos(a), cy + r * libm_sin(a)]);
        }
    }
    out
}

fn circle(cx: f32, cy: f32, r: f32) -> Contour {
    (0..32).map(|k| {
        let a = (k as f32 * 11.25).to_radians();
        [cx + r * libm_cos(a), cy + r * libm_sin(a)]
    }).collect()
}

fn reversed(mut c: Contour) -> Contour {
    c.reverse();
    c
}

// core has no trigonometry; a short series is exact to the pixel at these radii.
fn libm_sin(x: f32) -> f32 {
    let pi = core::f32::consts::PI;
    let mut x = x % (2.0 * pi);
    if x > pi { x -= 2.0 * pi; }
    if x < -pi { x += 2.0 * pi; }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}
fn libm_cos(x: f32) -> f32 {
    libm_sin(x + core::f32::consts::FRAC_PI_2)
}

/// One part: its contours on the grid and its colour.
struct Part {
    contours: Vec<Contour>,
    color: Color,
}

fn parts(icon: Icon, p: &Palette) -> Vec<Part> {
    let part = |contours: Vec<Contour>, color: Color| Part { contours, color };
    let page = || vec![vec![[3.0, 1.0], [10.0, 1.0], [13.5, 4.5], [13.5, 15.0], [3.0, 15.0]]];
    let fold = || vec![vec![[10.0, 1.0], [13.5, 4.5], [10.0, 4.5]]];
    match icon {
        Icon::Folder => vec![
            part(vec![rrect(1.0, 2.5, 6.0, 3.0, 1.0), rrect(1.0, 3.5, 14.0, 10.5, 1.5)], p.folder_back),
            part(vec![rrect(1.0, 5.5, 14.0, 8.5, 1.5)], p.folder_front),
        ],
        Icon::FolderOpen => vec![
            part(vec![rrect(1.0, 2.5, 6.0, 3.0, 1.0), rrect(1.0, 3.5, 13.0, 10.5, 1.5)], p.folder_back),
            part(vec![vec![[3.6, 6.5], [15.6, 6.5], [13.4, 14.0], [1.0, 14.0]]], p.folder_front),
        ],
        Icon::Other => vec![part(page(), p.page), part(fold(), p.page_fold)],
        Icon::Text => vec![
            part(page(), p.page),
            part(fold(), p.page_fold),
            part(
                vec![
                    rrect(5.0, 6.5, 6.5, 1.0, 0.5),
                    rrect(5.0, 8.75, 6.5, 1.0, 0.5),
                    rrect(5.0, 11.0, 4.5, 1.0, 0.5),
                ],
                p.ink,
            ),
        ],
        Icon::Image => vec![
            part(vec![rrect(1.0, 2.5, 14.0, 11.0, 1.8)], p.sky),
            part(vec![vec![[1.0, 11.0], [5.5, 6.8], [8.5, 9.6], [10.5, 8.0], [15.0, 12.0], [15.0, 12.0], [13.2, 13.5], [2.8, 13.5], [1.0, 12.2]]], p.hill),
            part(vec![circle(11.3, 5.6, 1.5)], p.sun),
        ],
        Icon::Program => vec![
            part(vec![rrect(1.0, 2.5, 14.0, 11.0, 2.0)], p.screen),
            part(
                vec![
                    vec![[3.8, 5.4], [7.6, 8.0], [3.8, 10.6], [3.8, 9.0], [5.6, 8.0], [3.8, 7.0]],
                    rrect(8.4, 9.6, 3.8, 1.1, 0.5),
                ],
                p.prompt,
            ),
        ],
        Icon::Home => vec![part(
            vec![
                vec![[8.0, 1.6], [15.2, 8.0], [13.2, 8.0], [13.2, 14.5], [2.8, 14.5], [2.8, 8.0], [0.8, 8.0]],
                reversed(rrect(6.6, 9.6, 2.8, 4.9, 0.6)),
            ],
            p.place,
        )],
        Icon::Shared => vec![part(
            vec![
                circle(6.0, 5.2, 2.5),
                rrect(1.5, 9.0, 9.0, 5.5, 2.75),
                circle(11.4, 4.8, 2.1),
                rrect(9.4, 8.4, 6.0, 5.0, 2.5),
            ],
            p.place,
        )],
        Icon::Computer => vec![part(
            vec![
                rrect(1.0, 2.0, 14.0, 9.5, 1.5),
                reversed(rrect(2.4, 3.4, 11.2, 6.7, 0.5)),
                vec![[6.6, 11.5], [9.4, 11.5], [9.9, 13.4], [6.1, 13.4]],
                rrect(4.5, 13.0, 7.0, 1.4, 0.7),
            ],
            p.place,
        )],
        Icon::Closed => vec![part(vec![vec![[6.0, 4.5], [11.0, 8.0], [6.0, 11.5]]], p.mark)],
        Icon::Opened => vec![part(vec![vec![[4.5, 6.0], [11.5, 6.0], [8.0, 11.0]]], p.mark)],
        Icon::Chevron => vec![part(vec![vec![[5.8, 3.5], [7.2, 3.5], [11.0, 8.0], [7.2, 12.5], [5.8, 12.5], [9.6, 8.0]]], p.mark)],
        Icon::SortUp => vec![part(vec![vec![[8.0, 5.0], [12.5, 9.8], [11.2, 11.0], [8.0, 7.6], [4.8, 11.0], [3.5, 9.8]]], p.mark)],
        Icon::SortDown => vec![part(vec![vec![[8.0, 11.0], [3.5, 6.2], [4.8, 5.0], [8.0, 8.4], [11.2, 5.0], [12.5, 6.2]]], p.mark)],
        Icon::Error => vec![part(
            vec![
                circle(8.0, 8.0, 6.5),
                reversed(rrect(7.1, 4.0, 1.8, 5.4, 0.9)),
                reversed(circle(8.0, 11.4, 1.1)),
            ],
            p.error,
        )],
        Icon::Trash => vec![part(
            vec![
                rrect(6.0, 1.2, 4.0, 2.6, 0.9),
                reversed(rrect(7.2, 2.2, 1.6, 1.0, 0.3)),
                rrect(2.2, 3.0, 11.6, 1.7, 0.85),
                vec![[3.4, 5.4], [12.6, 5.4], [11.8, 14.8], [4.2, 14.8]],
                reversed(rrect(5.7, 7.0, 1.1, 5.9, 0.55)),
                reversed(rrect(7.45, 7.0, 1.1, 5.9, 0.55)),
                reversed(rrect(9.2, 7.0, 1.1, 5.9, 0.55)),
            ],
            p.place,
        )],
        Icon::Back => vec![part(vec![vec![[10.6, 2.8], [8.6, 2.8], [3.9, 8.0], [8.6, 13.2], [10.6, 13.2], [5.9, 8.0]]], p.mark)],
        Icon::Forward => vec![part(vec![vec![[5.4, 2.8], [7.4, 2.8], [12.1, 8.0], [7.4, 13.2], [5.4, 13.2], [10.1, 8.0]]], p.mark)],
        Icon::NewFolder => vec![part(
            vec![
                rrect(1.0, 2.0, 6.0, 3.0, 1.0),
                rrect(1.0, 3.5, 14.0, 10.5, 1.8),
                reversed(rrect(2.4, 5.6, 11.2, 7.0, 0.8)),
                rrect(7.3, 6.8, 1.4, 4.6, 0.6),
                rrect(5.7, 8.4, 4.6, 1.4, 0.6),
            ],
            p.mark,
        )],
        Icon::Info => vec![part(
            vec![
                circle(8.0, 8.0, 6.8),
                reversed(circle(8.0, 8.0, 5.5)),
                circle(8.0, 5.1, 1.0),
                rrect(7.3, 7.0, 1.4, 4.9, 0.6),
            ],
            p.mark,
        )],
        Icon::Files => vec![
            part(vec![rrect(0.5, 0.5, 15.0, 15.0, 3.6)], p.accent),
            part(vec![rrect(3.0, 3.6, 4.6, 2.6, 0.8), rrect(3.0, 4.6, 10.0, 7.8, 1.3)], p.folder_front),
            part(vec![rrect(3.0, 6.4, 10.0, 6.0, 1.3)], p.page),
        ],
    }
}

/// Draw `icon` in the logical `size`-unit square at logical (`x`, `y`).
pub fn draw(fb: &mut FrameBuf, icon: Icon, x: i32, y: i32, size: i32, palette: &Palette) {
    let s = fb.ui_scale() as i32;
    let px = size * s;
    let k = px as f32 / 16.0;
    for (n, part) in parts(icon, palette).into_iter().enumerate() {
        // The outline at this pixel size is the same whatever the colour.
        let key = 0xB0F1_0000_0000_0000u64 | (icon as u64) << 24 | (n as u64) << 16 | px as u64;
        let contours = part.contours;
        libgfx::smooth::outline(fb, key, x * s, y * s, px, px, move || {
            contours.into_iter().map(|c| c.into_iter().map(|[a, b]| [a * k, b * k]).collect()).collect()
        }, part.color);
    }
}
