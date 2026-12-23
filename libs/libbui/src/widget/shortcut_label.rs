//! A shortcut as a menu shows it at the right of an item, the way a Mac does: the modifier
//! symbols (Control, Option, Shift, Command, in that order) drawn as our own outlines, then
//! the key, which ends at the right edge the menu's shortcuts share.

use crate::drawing;
use crate::shortcut::{Glyph, Shortcut};
use crate::text;
use crate::Theme;
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;
use libgfx::symbols::Symbol;

/// A symbol's square and stroke, and the room each takes, as fractions of the body type.
const SIDE: f32 = 0.8;
/// The middle of the capitals, below the em's top.
const CAP_MIDDLE: f32 = 0.565;
const WEIGHT: f32 = 0.085;
const ADVANCE: f32 = 0.9;
/// Between the last symbol and the key.
const GAP: f32 = 0.12;

fn symbol(glyph: Glyph) -> Symbol {
    match glyph {
        Glyph::Control => Symbol::Control,
        Glyph::Option => Symbol::Option,
        Glyph::Shift => Symbol::Shift,
        Glyph::Command => Symbol::Command,
    }
}

fn units(size: f32) -> i32 {
    (size + 0.5) as i32
}

/// The room for the key: the widest letter's, so a menu's width does not depend on its keys.
pub fn key_column(theme: &Theme) -> i32 {
    text::text_width(b"W", theme)
}

/// The logical width to keep for a shortcut: its symbols and the key's room.
pub fn width(shortcut: &Shortcut, theme: &Theme) -> i32 {
    if !shortcut.is_some() {
        return 0;
    }
    let body = theme.text.body;
    let symbols = shortcut.glyphs().count() as f32;
    units(symbols * body * ADVANCE + body * GAP) + key_column(theme)
}

/// Draw `shortcut` ending at logical `right`, on the text line whose em starts at `y`.
pub fn draw(fb: &mut FrameBuf, shortcut: &Shortcut, right: i32, y: i32, color: Color, theme: &Theme) {
    if !shortcut.is_some() {
        return;
    }
    let body = theme.text.body;
    let key = [shortcut.key_label()];
    let key_x = right - text::text_width(&key, theme);
    text::draw_text(fb, &key, key_x, y, color, theme);
    // The symbols' squares are centred on the capitals: DejaVu Sans's capitals run from
    // 0.2 to 0.93 of the em below the em's top (its cap height 0.73, its ascender 0.93).
    let side = body * SIDE;
    let top = y + units(body * CAP_MIDDLE - side * 0.5);
    let count = shortcut.glyphs().count() as f32;
    let start = key_x as f32 - body * GAP - count * body * ADVANCE;
    for (i, glyph) in shortcut.glyphs().enumerate() {
        let x = start + i as f32 * body * ADVANCE + (body * ADVANCE - side) * 0.5;
        drawing::key_symbol(fb, units(x), top, side, body * WEIGHT, symbol(glyph), color);
    }
}
