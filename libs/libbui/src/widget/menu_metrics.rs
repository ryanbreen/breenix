//! The menu bar's geometry, from the look and the line height of its text (ruling DEV-645).
//! It depends on the theme alone, so an app lays out its content under the bar from the
//! height the widget will take. Host harnesses that cannot link libbui load this file by path
//! beside the theme (`tests/libbui_source.py`).

use super::super::super::theme::Theme;

/// DejaVu Sans's hhea ascender and descender, in units of its 2048-unit em. The pinned font is
/// immutable input data; `libs/libbui/tests/menu.rs` checks these against the parsed font.
const SANS_ASCENDER: f32 = 1901.0 / 2048.0;
const SANS_DESCENDER: f32 = 483.0 / 2048.0;

/// The bitmap font's line at its logical raster: the 16-unit cell and the eighth of it that
/// `bitmap_font` adds between lines. `libs/libbui/tests/menu.rs` checks it against `ScaledText`.
const BITMAP_LINE: i32 = 16 + 16 / 8;

/// The logical height a line of body text takes, as `text::ScaledText` counts a line: the
/// pinned font's ascender and descender each rounded up, or the bitmap font's line.
pub fn line_height(theme: &Theme) -> i32 {
    if theme.use_bitmap_font { return BITMAP_LINE; }
    let up = |v: f32| { let whole = v as i32; if (whole as f32) < v { whole + 1 } else { whole } };
    up(theme.text.body * SANS_ASCENDER) + up(theme.text.body * SANS_DESCENDER)
}

/// The height of the menu bar strip under `theme`.
pub fn bar_height(theme: &Theme) -> i32 { Metrics::of(theme).bar }

/// The menu bar's sizes in logical units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// A line of the menu's text.
    pub line: i32,
    /// The bar strip.
    pub bar: i32,
    /// Each side of a heading's label, and of an item's label and shortcut inside the panel,
    /// so the items' labels line up under their heading's.
    pub pad_x: i32,
    /// An item row.
    pub row: i32,
    /// A separator row.
    pub separator: i32,
    /// Above the first row and below the last.
    pub pad_y: i32,
    /// The room a panel's shadow rim (`group::floating_rim`) takes: between the bar and the
    /// panel, and between the window's sides and the first heading or any panel.
    pub margin: i32,
    /// The highlight's inset from the panel's and the heading's sides, and the heading
    /// highlight's from the bar's top and bottom.
    pub inset: i32,
    pub inset_y: i32,
    /// The check-mark column, kept only in a menu with checkable items.
    pub check: i32,
    /// The least space between an item's label and its shortcut.
    pub shortcut_gap: i32,
    /// The narrowest panel.
    pub min_width: i32,
}

impl Metrics {
    pub fn of(theme: &Theme) -> Self {
        let line = line_height(theme);
        let sp = theme.space;
        // Rows about 1.9 lines tall; the bar is as tall as a row.
        let row = (line * 19 + 5) / 10;
        Self {
            line,
            bar: row,
            pad_x: sp.l + sp.xs,
            row,
            separator: 2 * sp.s + theme.border_width,
            pad_y: sp.s + sp.xs,
            margin: sp.s,
            inset: sp.s,
            inset_y: sp.xs,
            check: theme.check_size + sp.s,
            shortcut_gap: sp.xxl,
            min_width: 10 * line,
        }
    }
}
