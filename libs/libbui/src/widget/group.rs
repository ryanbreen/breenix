//! Settings-style building blocks on the look (ruling DEV-628): inset groups of rows separated
//! by hairlines, coloured icon tiles, avatar circles with initials, badge pills, and a focus
//! ring. Geometry is in logical units, which `crate::drawing` scales to the surface, except
//! `draw_focus_ring`'s, which rings a control its caller placed in device pixels.

use alloc::{string::String, vec::Vec};

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing;
use crate::rect::Rect;
use crate::theme::{Hue, Theme};

/// The rectangle of row `index` in a group at `card` whose rows have the given heights.
pub fn row_rect(card: &Rect, rows: &[i32], index: usize) -> Rect {
    let top: i32 = rows.iter().take(index).sum();
    Rect { x: card.x, y: card.y + top, w: card.w, h: rows.get(index).copied().unwrap_or(0) }
}

/// Draw an inset group: the look's group fill inside a hairline edge, with its corners.
pub fn draw_group(fb: &mut FrameBuf, card: &Rect, theme: &Theme) {
    let g = theme.group;
    let line = theme.border_width;
    drawing::rounded_rect(fb, card.x, card.y, card.w, card.h, g.radius, g.edge);
    drawing::rounded_rect(fb, card.x + line, card.y + line, card.w - 2 * line, card.h - 2 * line, (g.radius - line).max(0), g.back);
}

/// How far a floating panel's shadow reaches past its sides (`draw_floating`).
pub fn floating_rim(theme: &Theme) -> i32 {
    theme.space.s
}

/// What a floating panel at `panel` covers, its shadow included, which sits a hairline lower
/// than the panel's sides (`draw_floating`).
pub fn floating_reach(panel: &Rect, theme: &Theme) -> Rect {
    let (line, rim) = (theme.border_width, floating_rim(theme));
    let (x, y) = (panel.x - rim, panel.y.min(panel.y - rim + line));
    let (right, bottom) = (panel.right() + rim, panel.bottom().max(panel.bottom() + rim + line));
    Rect::new(x, y, right - x, bottom - y)
}

/// Draw a panel that floats over a window's content, such as a sheet or a menu: the group's
/// fill and corners inside a hairline in the look's border colour, standing off what is behind
/// it on a soft shadow a hairline lower than its sides. A look with square controls draws the
/// panel square, on a solid rim of its shadow colour.
pub fn draw_floating(fb: &mut FrameBuf, panel: &Rect, theme: &Theme) {
    draw_floating_with(fb, panel, theme.group.radius, theme);
}

/// `draw_floating` with corners of `radius`, as a tooltip has.
pub fn draw_floating_with(fb: &mut FrameBuf, panel: &Rect, radius: i32, theme: &Theme) {
    let (line, rim) = (theme.border_width, floating_rim(theme));
    if theme.radius > 0 {
        draw_shadow(fb, panel, radius, theme);
        drawing::rounded_rect(fb, panel.x, panel.y, panel.w, panel.h, radius, theme.border);
        drawing::rounded_rect(fb, panel.x + line, panel.y + line, panel.w - 2 * line, panel.h - 2 * line, (radius - line).max(0), theme.group.back);
        return;
    }
    drawing::fill_rect(fb, panel.x - rim, panel.y - rim + line, panel.w + 2 * rim, panel.h + 2 * rim, theme.group.shadow);
    drawing::fill_rect(fb, panel.x, panel.y, panel.w, panel.h, theme.border);
    drawing::fill_rect(fb, panel.x + line, panel.y + line, panel.w - 2 * line, panel.h - 2 * line, theme.group.back);
}

/// The soft shadow of a rounded panel at `panel`, inside `floating_reach`: as dark at the
/// panel's edge as the dialog's (`theme.dialog.shadow`), fading out to nothing over the rim in
/// layers a device pixel apart. The caller draws the panel over its middle.
fn draw_shadow(fb: &mut FrameBuf, panel: &Rect, radius: i32, theme: &Theme) {
    let s = fb.ui_scale().max(1) as i32;
    let (line, steps) = (theme.border_width * s, floating_rim(theme) * s);
    let shade = (8 * i32::from(theme.dialog.shadow) / steps.max(1)).clamp(1, 255) as u8;
    let (x, y, w, h, r) = (panel.x * s, panel.y * s, panel.w * s, panel.h * s, radius * s);
    let hole = [x + r, y + r, w - 2 * r, h - 2 * r];
    for spread in (1..=steps).rev() {
        let drop = (spread * line + steps - 1) / steps;
        libgfx::shapes::shade_rounded(fb, x - spread, y - spread + drop, w + 2 * spread, h + 2 * spread, r + spread, hole, Color::rgb(0, 0, 0), shade);
    }
}

/// The hairlines between a group's rows, inset by the group's padding on the left.
pub fn draw_rules(fb: &mut FrameBuf, card: &Rect, rows: &[i32], theme: &Theme) {
    let g = theme.group;
    let mut y = card.y;
    for h in rows.iter().take(rows.len().saturating_sub(1)) {
        y += h;
        drawing::fill_rect(fb, card.x + g.pad, y, card.w - g.pad, theme.border_width, g.rule);
    }
}

/// The look's colour for `hue`.
pub fn hue(theme: &Theme, hue: Hue) -> Color {
    theme.tiles.palette[hue as usize]
}

/// A rounded square of `color` at `rect` with corner `radius`; the caller draws the glyph.
pub fn draw_tile(fb: &mut FrameBuf, rect: &Rect, radius: i32, color: Color) {
    drawing::rounded_rect(fb, rect.x, rect.y, rect.w, rect.h, radius, color);
}

/// The hue an account's avatar takes: a stable hash of its name over the palette's colours
/// (graphite, the last, is kept for things that are not people).
pub fn avatar_hue(name: &[u8]) -> Hue {
    let mut h: u32 = 0x811c_9dc5;
    for b in name {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    Hue::ALL[(h % (Hue::ALL.len() as u32 - 1)) as usize]
}

/// Up to two initials: the first letters of the first two words of `full_name`, or the first
/// letter of `login` when the full name has no letters. Upper case, and two characters at most
/// after a letter's upper case grows ("ß" is "SS").
pub fn initials(full_name: &str, login: &str) -> String {
    let mut out = String::new();
    for word in full_name.split_whitespace() {
        if let Some(c) = word.chars().find(|c| c.is_alphanumeric()) {
            out.extend(c.to_uppercase());
        }
        if out.chars().count() >= 2 { break; }
    }
    if out.is_empty() {
        if let Some(c) = login.chars().find(|c| c.is_alphanumeric()) {
            out.extend(c.to_uppercase());
        }
    }
    out.chars().take(2).collect()
}

/// What a badge says about its subject: the accent's kind, or a plain one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeKind {
    Accent,
    Plain,
}

/// A badge pill's width for a label `text_w` logical units wide.
pub fn badge_width(text_w: i32, theme: &Theme) -> i32 {
    text_w + 2 * theme.badge.pad
}

/// The pill's fill and text colours.
pub fn badge_colors(kind: BadgeKind, theme: &Theme) -> (Color, Color) {
    match kind {
        BadgeKind::Accent => (theme.badge.accent_back, theme.badge.accent_text),
        BadgeKind::Plain => (theme.badge.plain_back, theme.badge.plain_text),
    }
}

/// Draw a badge pill's fill at `rect` (`badge_width` wide, `theme.badge.height` tall).
pub fn draw_badge_back(fb: &mut FrameBuf, rect: &Rect, kind: BadgeKind, theme: &Theme) {
    let (back, _) = badge_colors(kind, theme);
    drawing::rounded_rect(fb, rect.x, rect.y, rect.w, rect.h, rect.h / 2, back);
}

/// The focus ring round a focused control: `width` logical units of `color`, standing `gap`
/// units outside the control's edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FocusRing {
    pub gap: i32,
    pub width: i32,
    pub color: Color,
}

/// The look's focus ring.
pub fn focus_ring(theme: &Theme) -> FocusRing {
    FocusRing { gap: theme.focus_gap, width: theme.focus_width, color: theme.focus_ring }
}

/// Draw the look's focus ring round a rounded control at `rect` in device pixels with corner
/// `radius`, `scale` device pixels to the logical unit. Only the ring is drawn, so its gap
/// shows whatever is behind the control.
pub fn draw_focus_ring(fb: &mut FrameBuf, rect: &Rect, radius: i32, scale: i32, theme: &Theme) {
    let ring = focus_ring(theme);
    let (width, out) = (ring.width * scale, (ring.gap + ring.width) * scale);
    let r = Rect::new(rect.x - out, rect.y - out, rect.w + 2 * out, rect.h + 2 * out);
    draw_ring(fb, &r, (radius + out).min(r.w / 2).min(r.h / 2), width, ring.color);
}

/// Draw a hairline with rounded corners over the edge of content that fills `rect` to its
/// corners (logical units), and `outside` over what the corners cut off.
pub fn draw_rounded_edge(fb: &mut FrameBuf, rect: &Rect, radius: i32, edge: Color, outside: Color, theme: &Theme) {
    let s = fb.ui_scale().max(1) as i32;
    let r = Rect::new(rect.x * s, rect.y * s, rect.w * s, rect.h * s);
    let corner = (radius * s).min(r.w / 2).min(r.h / 2);
    for (n, x, y) in [(0u64, r.x, r.y), (1, r.right() - corner, r.y), (2, r.x, r.bottom() - corner), (3, r.right() - corner, r.bottom() - corner)] {
        let key = 0xC02E_0000_0000_0000u64 | n << 40 | corner as u64 & 0xffff;
        libgfx::smooth::outline(fb, key, x, y, corner, corner, || {
            let c = corner as f32;
            // The quarter circle, closed at the square's own corner.
            let mut points = quarter_ring(c, 0.0, n);
            points.truncate(points.len() / 2);
            points.push([if n & 1 == 0 { 0.0 } else { c }, if n & 2 == 0 { 0.0 } else { c }]);
            alloc::vec![points]
        }, outside);
    }
    draw_ring(fb, &r, corner, theme.border_width * s, edge);
}

/// A ring `width` wide inside `r`'s edge with corners of radius `corner`, in device pixels.
fn draw_ring(fb: &mut FrameBuf, r: &Rect, corner: i32, width: i32, color: Color) {
    if width <= 0 || corner < width { return; }
    let (right, bottom) = (r.right() - corner, r.bottom() - corner);
    for (x, y, w, h) in [
        (r.x + corner, r.y, r.w - 2 * corner, width),
        (r.x + corner, r.bottom() - width, r.w - 2 * corner, width),
        (r.x, r.y + corner, width, r.h - 2 * corner),
        (r.right() - width, r.y + corner, width, r.h - 2 * corner),
    ] {
        if w > 0 && h > 0 { libgfx::shapes::fill_rect(fb, x, y, w, h, color); }
    }
    for (n, x, y) in [(0u64, r.x, r.y), (1, right, r.y), (2, r.x, bottom), (3, right, bottom)] {
        let key = 0xF0C5_0000_0000_0000u64 | n << 40 | (corner as u64 & 0xffff) << 16 | (width as u64 & 0xffff);
        libgfx::smooth::outline(fb, key, x, y, corner, corner, || alloc::vec![quarter_ring(corner as f32, width as f32, n)], color);
    }
}

/// A quarter of a ring of outer radius `r` and `width` in an `r` square: the top left quarter
/// for `n` 0, then the top right, the bottom left, and the bottom right.
fn quarter_ring(r: f32, width: f32, n: u64) -> Vec<[f32; 2]> {
    // Sixteen chords to the quarter, as `libgfx::smooth`'s disc has.
    const STEPS: usize = 16;
    const COS: f32 = 0.995_184_7;
    const SIN: f32 = 0.098_017_14;
    let mut at = [1.0f32, 0.0f32];
    let mut points = Vec::with_capacity(2 * (STEPS + 1));
    for step in 0..=STEPS {
        points.push(if step == STEPS { [0.0, 1.0] } else { at });
        at = [at[0] * COS - at[1] * SIN, at[0] * SIN + at[1] * COS];
    }
    let place = |[a, b]: [f32; 2], radius: f32| {
        [if n & 1 == 0 { r - a * radius } else { a * radius }, if n & 2 == 0 { r - b * radius } else { b * radius }]
    };
    let inner: Vec<[f32; 2]> = points.iter().rev().map(|p| place(*p, r - width)).collect();
    points.iter().map(|p| place(*p, r)).chain(inner).collect()
}

/// A check mark filling a `side` device pixel square at device (`x`, `y`): two strokes with
/// round ends that meet in a round corner.
pub(crate) fn draw_check(fb: &mut FrameBuf, x: i32, y: i32, side: i32, color: Color) {
    let key = 0xC4EC_0000_0000_0000u64 | side as u64 & 0xffff;
    libgfx::smooth::outline(fb, key, x, y, side, side, || check_outline(side as f32), color);
}

/// The strokes as closed contours wound alike, in a `side` square.
fn check_outline(side: f32) -> Vec<Vec<[f32; 2]>> {
    const POINTS: [[f32; 2]; 3] = [[0.235, 0.525], [0.42, 0.71], [0.765, 0.305]];
    /// Half the strokes' width, and each stroke's direction as a unit vector.
    const HALF: f32 = 0.066;
    const ALONG: [[f32; 2]; 2] = [[0.7071, 0.7071], [0.6485, -0.7612]];
    // An eighth of a turn, for the sixteen-sided ends.
    const COS: f32 = 0.923_879_5;
    const SIN: f32 = 0.382_683_43;
    let scale = |p: [f32; 2]| [p[0] * side, p[1] * side];
    let mut out = Vec::new();
    for (n, [dx, dy]) in ALONG.into_iter().enumerate() {
        let ([ax, ay], [bx, by]) = (POINTS[n], POINTS[n + 1]);
        let (nx, ny) = (-dy * HALF, dx * HALF);
        out.push([[ax - nx, ay - ny], [bx - nx, by - ny], [bx + nx, by + ny], [ax + nx, ay + ny]].map(scale).to_vec());
    }
    for [cx, cy] in POINTS {
        let mut at = [HALF, 0.0];
        out.push((0..16).map(|_| {
            let point = scale([cx + at[0], cy + at[1]]);
            at = [at[0] * COS - at[1] * SIN, at[0] * SIN + at[1] * COS];
            point
        }).collect());
    }
    out
}

/// Whether `ring` reads round a control filled with `fill` on `backdrop`: it differs from the
/// backdrop it is drawn on, and it either stands apart from the control or differs from its
/// fill.
pub fn focus_ring_reads(ring: FocusRing, fill: Color, backdrop: Color) -> bool {
    ring.width > 0 && ring.color != backdrop && (ring.gap > 0 || ring.color != fill)
}
