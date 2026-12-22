//! Settings-style building blocks on the look (ruling DEV-628): inset groups of rows separated
//! by hairlines, coloured icon tiles, avatar circles with initials, and badge pills. Geometry is
//! in logical units; `crate::drawing` scales it to the surface.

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
/// letter of `login` when the full name has no letters. Upper case.
pub fn initials(full_name: &str, login: &str) -> String {
    let mut out = String::new();
    for word in full_name.split_whitespace() {
        if let Some(c) = word.chars().find(|c| c.is_alphanumeric()) {
            out.extend(c.to_uppercase());
        }
        if out.chars().count() == 2 { break; }
    }
    if out.is_empty() {
        if let Some(c) = login.chars().find(|c| c.is_alphanumeric()) {
            out.extend(c.to_uppercase());
        }
    }
    out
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
