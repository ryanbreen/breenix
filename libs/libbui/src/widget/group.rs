//! Settings-style building blocks on the look (ruling DEV-628): inset groups of rows separated
//! by hairlines, coloured icon tiles, avatar circles with initials, badge pills, and a focus
//! ring. Geometry is in logical units, which `crate::drawing` scales to the surface, except
//! `draw_focus_ring`'s, which rings a control its caller placed in device pixels.

use alloc::string::String;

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

/// How far a floating panel's shadow rim reaches past its sides (`draw_floating`).
pub fn floating_rim(theme: &Theme) -> i32 {
    theme.space.s
}

/// What a floating panel at `panel` covers, its shadow rim included, which sits a hairline lower
/// than the panel's sides (`draw_floating`).
pub fn floating_reach(panel: &Rect, theme: &Theme) -> Rect {
    let (line, rim) = (theme.border_width, floating_rim(theme));
    let (x, y) = (panel.x - rim, panel.y.min(panel.y - rim + line));
    let (right, bottom) = (panel.right() + rim, panel.bottom().max(panel.bottom() + rim + line));
    Rect::new(x, y, right - x, bottom - y)
}

/// Draw a panel that floats over a window's content, such as a sheet or a menu: the group's
/// fill and corners inside a hairline in the look's border colour, standing off what is behind
/// it on a rim of the look's shadow a hairline lower than its sides. A look with square
/// controls draws it square.
pub fn draw_floating(fb: &mut FrameBuf, panel: &Rect, theme: &Theme) {
    let (line, rim) = (theme.border_width, floating_rim(theme));
    let radius = if theme.radius > 0 { theme.group.radius } else { 0 };
    let shape = |fb: &mut FrameBuf, x: i32, y: i32, w: i32, h: i32, r: i32, c: Color| {
        if r > 0 { drawing::rounded_rect(fb, x, y, w, h, r, c) } else { drawing::fill_rect(fb, x, y, w, h, c) }
    };
    shape(fb, panel.x - rim, panel.y - rim + line, panel.w + 2 * rim, panel.h + 2 * rim, if radius > 0 { radius + rim } else { 0 }, theme.group.shadow);
    shape(fb, panel.x, panel.y, panel.w, panel.h, radius, theme.border);
    shape(fb, panel.x + line, panel.y + line, panel.w - 2 * line, panel.h - 2 * line, (radius - line).max(0), theme.group.back);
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
/// `radius`, `scale` device pixels to the logical unit, its gap in `backdrop`, the colour
/// behind the control. Draw the control over it afterwards.
pub fn draw_focus_ring(fb: &mut FrameBuf, rect: &Rect, radius: i32, scale: i32, backdrop: Color, theme: &Theme) {
    let ring = focus_ring(theme);
    let (gap, out) = (ring.gap * scale, (ring.gap + ring.width) * scale);
    libgfx::smooth::rounded_rect(fb, rect.x - out, rect.y - out, rect.w + 2 * out, rect.h + 2 * out, radius + out, ring.color);
    libgfx::smooth::rounded_rect(fb, rect.x - gap, rect.y - gap, rect.w + 2 * gap, rect.h + 2 * gap, radius + gap, backdrop);
}

/// Whether `ring` reads round a control filled with `fill` on `backdrop`: it differs from the
/// backdrop it is drawn on, and it either stands apart from the control or differs from its
/// fill.
pub fn focus_ring_reads(ring: FocusRing, fill: Color, backdrop: Color) -> bool {
    ring.width > 0 && ring.color != backdrop && (ring.gap > 0 || ring.color != fill)
}
