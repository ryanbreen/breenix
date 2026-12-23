//! What the launcher shows: its state, layout, and drawing, on libbui and libgfx alone, so the
//! host renderer (`tools/gfx-refgen/gallery`) draws the same panel. The programs are a
//! `libbui::widget::list::List`, whose rows' content is drawn here in the user's font.

use std::borrow::Cow;

use libbui::widget::file_browser::icons::{self, Icon, Palette};
use libbui::widget::group;
use libbui::tree::Node;
use libbui::widget::list::{List, ListItem};
use libbui::widget::Widget;
use libbui::{Rect, Theme};
use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font::{self, CachedFont};

use super::catalog;
use super::layout::Layout;

const PADDING: i32 = 16;

// ---------------------------------------------------------------------------
// no_std math helpers
// ---------------------------------------------------------------------------

fn abs_f32(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

fn floor_f32(x: f32) -> f32 {
    let i = x as i32;
    if (x < 0.0) && ((i as f32) != x) { (i - 1) as f32 } else { i as f32 }
}

fn fmod_pos(x: f32, m: f32) -> f32 {
    let r = x - floor_f32(x / m) * m;
    if r < 0.0 { r + m } else { r }
}

// ---------------------------------------------------------------------------
// Border gradient
// ---------------------------------------------------------------------------

fn lerp_color(a: u32, b: u32, t: u32) -> u32 {
    let t = if t > 256 { 256 } else { t };
    let inv = 256 - t;
    let rb = ((a & 0xFF) * inv + (b & 0xFF) * t) / 256;
    let rg = (((a >> 8) & 0xFF) * inv + ((b >> 8) & 0xFF) * t) / 256;
    let rr = (((a >> 16) & 0xFF) * inv + ((b >> 16) & 0xFF) * t) / 256;
    rb | (rg << 8) | (rr << 16) | 0xFF000000
}

/// Symmetric conic gradient: the theme's first border stop at position 0, its last at 0.5.
fn gradient_color(pos: f32) -> u32 {
    // u32 layout: 0xAARRGGBB (alpha high byte, blue low byte)
    let stops = Theme::active().launcher.border.map(|c| u32::from_be_bytes([0xFF, c.r, c.g, c.b]));
    // Mirror around 0.5 for symmetry
    let p = if pos > 0.5 { 1.0 - pos } else { pos };
    // p in 0..0.5 → scale to 0..4 (4 segments between 5 stops)
    let t = p * 8.0;
    let seg = (t as usize).min(3);
    let frac = t - seg as f32;
    let frac_int = ((frac * 256.0) as u32).min(256);
    lerp_color(stops[seg], stops[seg + 1], frac_int)
}

fn border_perimeter_pos(px: f32, py: f32, lx: i32, ly: i32, lw: i32, lh: i32) -> f32 {
    let left = lx as f32;
    let top = ly as f32;
    let right = (lx + lw - 1) as f32;
    let bottom = (ly + lh - 1) as f32;

    let dist_top = abs_f32(py - top);
    let dist_right = abs_f32(right - px);
    let dist_bottom = abs_f32(bottom - py);
    let dist_left = abs_f32(px - left);

    let perimeter = ((lw.max(1) + lh.max(1)) * 2) as f32;
    let distance = if dist_top <= dist_right && dist_top <= dist_bottom && dist_top <= dist_left {
        px - left
    } else if dist_right <= dist_bottom && dist_right <= dist_left {
        lw as f32 + (py - top)
    } else if dist_bottom <= dist_left {
        lw as f32 + lh as f32 + (right - px)
    } else {
        lw as f32 + lh as f32 + lw as f32 + (bottom - py)
    };

    fmod_pos(distance / perimeter, 1.0)
}

fn color_of(word: u32) -> Color {
    Color::rgb((word >> 16) as u8, (word >> 8) as u8, word as u8)
}

/// Length of one border segment along the window's edge, in pixels.
const BORDER_SEGMENT: i32 = 8;

/// Animated rounded-rectangle border with the theme's conic gradient, which
/// rotates clockwise like a progress spinner, one full revolution each 360 frames (~6
/// seconds at 60 fps). The ring between the window's edge and the panel body
/// inside it is drawn in segments of `BORDER_SEGMENT` pixels along the edge, each
/// in the gradient's colour at its centre: the window's rounded rectangle clipped to the
/// segment, which the panel body then covers on the inside.
fn draw_sinuous_border(fb: &mut Surface, lw: i32, lh: i32, frame: u32) {
    let rotation = frame as f32 / 360.0;
    let scale = fb.ui_scale() as i32;
    let depth = Theme::active().launcher.radius * scale;
    let seg = BORDER_SEGMENT * scale;
    // (x, y, w, h) of each segment, clockwise from the top left.
    let mut segments = Vec::new();
    for x in (0..lw).step_by(seg as usize) {
        segments.push((x, 0, seg.min(lw - x), depth));
    }
    for y in (depth..lh - depth).step_by(seg as usize) {
        segments.push((lw - depth, y, depth, seg.min(lh - depth - y)));
    }
    for x in (0..lw).step_by(seg as usize).rev() {
        segments.push((x, lh - depth, seg.min(lw - x), depth));
    }
    for y in (depth..lh - depth).step_by(seg as usize).rev() {
        segments.push((0, y, depth, seg.min(lh - depth - y)));
    }
    fb.batch(|fb| {
        for (x, y, w, h) in segments {
            let (cx, cy) = (x as f32 + w as f32 * 0.5, y as f32 + h as f32 * 0.5);
            let pos = border_perimeter_pos(cx, cy, 0, 0, lw, lh);
            let colour = color_of(gradient_color(fmod_pos(pos - rotation, 1.0)));
            fb.push_clip(Clip::new(x, y, w, h));
            shapes::rounded_rect(fb, 0, 0, lw, lh, depth, colour);
            fb.pop_clip();
        }
    });
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

pub struct State {
    pub error: Option<String>,
    pub query: [u8; 64],
    pub query_len: usize,
    /// The programs the query leaves, in catalog order.
    pub list: List,
    /// Device pixels to the logical unit, from the last `place`.
    scale: u32,
    pub frame_count: u32,
    pub cursor_blink: u32,
}

impl State {
    pub fn new(entries: &[catalog::Entry]) -> Self {
        let mut list = List::new(Rect::new(0, 0, 0, 0), 1, Vec::new()).bare(Theme::active().launcher.colors.back);
        // Typing goes to the search field; Up, Down, and Return act on the list the whole time.
        list.set_focused(true);
        let mut state = Self { error: None, query: [0; 64], query_len: 0, list, scale: 1, frame_count: 0, cursor_blink: 0 };
        state.search(entries);
        state
    }

    pub fn query(&self) -> &str {
        core::str::from_utf8(&self.query[..self.query_len]).unwrap_or("")
    }

    /// The programs listed for the query.
    pub fn found<'a>(&self, entries: &'a [catalog::Entry]) -> Vec<&'a catalog::Entry> {
        catalog::filter(entries, self.query())
    }

    /// List the programs for an edited query from the top, with the first one selected.
    pub fn search(&mut self, entries: &[catalog::Entry]) {
        let items = self.found(entries).iter().enumerate()
            .map(|(i, app)| ListItem::new(&i.to_string(), &app.name).detail(&app.description)).collect();
        self.list.set_items(items);
        self.list.set_offset(0);
        self.list.select(Some(0));
    }

    /// Put the list where `layout`, measured in the user's font, has it.
    pub fn place(&mut self, layout: &Layout) {
        self.scale = layout.text.scale;
        let logical = |v: i32| v / layout.text.scale as i32;
        let [x, y, w, h] = layout.list_rect().map(logical);
        self.list.set_row_height(logical(layout.item_h));
        self.list.set_rect(Rect::new(x, y, w, h));
    }

    /// The list and its rows in view for the UI tree, in the window's device pixels.
    pub fn nodes(&self, parent: &str) -> Vec<Node> {
        let scale = i64::from(self.scale);
        let mut nodes = self.list.tree_nodes("programs", Some(parent), self.list.rect(), Theme::active());
        for n in &mut nodes {
            n.bounds = n.bounds.map(|v| v * scale);
            n.clip = n.clip.map(|v| v * scale);
        }
        nodes
    }
}

// ---------------------------------------------------------------------------
// Rendering: the shapes, then the text, which the shapes do not overlap.
// ---------------------------------------------------------------------------

/// The side of a program's icon, and the space before and after it.
const ICON: i32 = 24;
const ICON_GAP: i32 = 10;

/// The icon a program shows in the list, for the programs that have one of their own.
fn app_icon(app: &catalog::Entry) -> Option<Icon> {
    match app.argv.first().map(String::as_str) {
        Some("/usr/bin/bfiles") => Some(Icon::Files),
        _ if app.mode == catalog::Mode::Terminal => Some(Icon::Program),
        _ => None,
    }
}

pub fn render(
    fb: &mut Surface, w: usize, h: usize,
    state: &State,
    ttf: &mut Option<CachedFont>,
    font_size: f32,
    entries: &[catalog::Entry], errors: &[catalog::ParseError],
) {
    let filtered = state.found(entries);
    let layout = Layout::new(ttf.as_ref(), font_size, fb.ui_scale(), w as i32, h as i32).panel(filtered.len());
    let px = |n| layout.text.px(n);
    let font_size = layout.text.size;
    let theme = Theme::active();
    let launcher = &Theme::active().launcher;
    let colors = &launcher.colors;

    // Panel background color everywhere, so the animated border ring pops as a bright
    // contrasting element at the window edge.
    fb.clear(colors.back);

    // Animated border at the window edge, then the panel body (inside the border, with
    // matching inner corner radius) over its inner side.
    draw_sinuous_border(fb, w as i32, h as i32, state.frame_count);
    let bw = px(launcher.border_width);
    // Only the border's edge strips need covering: clear() already painted the
    // interior. A whole scaled body exceeds one rounded-rectangle draw's work
    // budget. Keep the same body geometry and clip it to the border's footprint.
    let depth = px(launcher.radius);
    for clip in [
        Clip::new(0, 0, w as i32, depth),
        Clip::new(0, h as i32 - depth, w as i32, depth),
        Clip::new(0, depth, depth, h as i32 - 2 * depth),
        Clip::new(w as i32 - depth, depth, depth, h as i32 - 2 * depth),
    ] {
        fb.push_clip(clip);
        shapes::rounded_rect(fb, bw, bw, w as i32 - 2 * bw, h as i32 - 2 * bw, px(launcher.inner_radius), colors.back);
        fb.pop_clip();
    }

    // Search field border (1px) and background
    shapes::rounded_rect(fb, layout.search_x - px(1), layout.search_y - px(1),
        layout.search_w + px(2), layout.search_h + px(2), px(launcher.search_radius + 1), colors.search_border);
    shapes::rounded_rect(fb, layout.search_x, layout.search_y,
        layout.search_w, layout.search_h, px(launcher.search_radius), colors.search_back);

    // Blinking cursor in search field — compute text height and query width
    let char_h = layout.text.line_h;
    let query_str = state.query();
    let query_w = measure_text_ttf(ttf.as_mut(), query_str, font_size, layout.text.raster);
    let text_y = layout.search_y + (layout.search_h - char_h) / 2;
    if (state.cursor_blink / 25) % 2 == 0 {
        let cursor_x = layout.search_x + px(12) + query_w;
        shapes::fill_rect(fb, cursor_x, text_y, px(2), char_h, colors.cursor);
    }

    let whole = Clip::new(0, 0, w as i32, h as i32);
    let mut text = Text::default();

    // Search text or placeholder
    if state.query_len == 0 {
        // Clear of the cursor.
        text.push("Search applications...", layout.search_x + px(15), text_y, font_size, colors.placeholder, whole);
    } else {
        text.push(query_str, layout.search_x + px(12), text_y, font_size, colors.text, whole);
    }

    // Smaller size for description text
    let desc_size = (font_size * 0.85).max(px(10) as f32);
    let raster = layout.text.raster;

    // The programs in view: the list draws the highlights and the scroll bar, and each row's
    // icon goes down with its text to follow.
    let palette = Palette::of(theme);
    let [lx, ly, lw, lh] = layout.list_rect();
    let view = Clip::new(lx, ly, lw, lh);
    state.list.draw_with(fb, theme, |fb, row| {
        let Some(app) = filtered.get(row.index) else { return };
        let r = row.rect;
        let tile = Rect::new(r.x + ICON_GAP, r.y + (r.h - ICON) / 2, ICON, ICON);
        if let Some(icon) = app_icon(app) {
            icons::draw(fb, icon, tile.x, tile.y, ICON, &palette);
        } else {
            let hue = group::avatar_hue(app.name.as_bytes());
            group::draw_tile(fb, &tile, theme.tiles.radius, group::hue(theme, hue));
            let initial: String = app.name.chars().take(1).flat_map(char::to_uppercase).collect();
            let glyph_w = measure_text_ttf(ttf.as_mut(), &initial, font_size, raster);
            text.push(initial, px(tile.x) + (px(ICON) - glyph_w) / 2, px(tile.y) + (px(ICON) - char_h) / 2,
                font_size, theme.tiles.glyph, view);
        }
        let x = px(tile.right() + ICON_GAP);
        let width = px(r.right() - ICON_GAP) - x;
        let top = px(r.y) + (px(r.h) - char_h - (char_h as f32 * 0.85) as i32) / 2;
        let name = fit(ttf.as_mut(), &app.name, font_size, raster, width);
        text.push(name, x, top, font_size, row.ink, view);
        let description = fit(ttf.as_mut(), &app.description, desc_size, raster, width);
        text.push(description, x, top + char_h, desc_size, row.quiet, view);
    });

    // Footer hint, at the window's foot however few programs are listed.
    let footer_y = h as i32 - px(44) - errors.len() as i32 * layout.text.line_h;
    if filtered.is_empty() {
        let message_w = measure_text_ttf(ttf.as_mut(), "No matches", font_size, raster);
        text.push("No matches", lx + (lw - message_w) / 2, (ly + footer_y - char_h) / 2, font_size, colors.dim, whole);
    }
    text.push("Return to open, Esc to close", layout.x + px(PADDING), footer_y, desc_size, colors.dim, whole);
    let error_lines: Vec<String> = errors.iter().map(|e| format!("Line {}: {}", e.line, e.reason)).collect();
    let below = error_lines.len() as i32;
    for (i, line) in error_lines.into_iter().enumerate() {
        text.push(line, layout.x + px(PADDING), footer_y + px(20) + i as i32 * layout.text.line_h, desc_size, colors.dim, whole);
    }
    if let Some(error) = &state.error {
        text.push(error.as_str(), layout.x + px(PADDING), footer_y + px(20) + below * layout.text.line_h, desc_size, colors.dim, whole);
    }
    text.finish(fb, ttf.as_mut());
}

// ---------------------------------------------------------------------------
// TTF text helpers (bitmap fallback)
// ---------------------------------------------------------------------------

/// A frame's text: each string as `ttf_font::draw_text` draws it under its clip (or the bitmap
/// font without TrueType), with the strings' glyphs sharing draws.
#[derive(Default)]
struct Text<'a> {
    strings: Vec<(Cow<'a, str>, i32, i32, f32, Color, Clip)>,
}

impl<'a> Text<'a> {
    fn push(&mut self, text: impl Into<Cow<'a, str>>, x: i32, y: i32, size: f32, color: Color, clip: Clip) {
        self.strings.push((text.into(), x, y, size, color, clip));
    }

    fn finish(self, fb: &mut Surface, ttf: Option<&mut CachedFont>) {
        if let Some(f) = ttf {
            let runs: Vec<ttf_font::TextRun<'_>> = self.strings.iter().map(|(text, x, y, size, fg, clip)| ttf_font::TextRun {
                bytes: text.as_bytes(), x: *x, y: *y, size: *size, fg: *fg, clip: *clip,
            }).collect();
            ttf_font::draw_runs(fb, f, &runs);
        } else {
            for (text, x, y, _, fg, clip) in self.strings {
                let (_, raster) = libbui::text::scaled_font(16.0, fb.ui_scale());
                fb.push_clip(clip);
                bitmap_font::draw_text_at(fb, text.as_bytes(), x.max(0) as usize, y.max(0) as usize, fg, raster);
                fb.pop_clip();
            }
        }
    }
}

/// Measure text width using TTF font if available, falling back to bitmap.
fn measure_text_ttf(ttf: Option<&mut CachedFont>, text: &str, size: f32, raster: bitmap_font::RasterHeight) -> i32 {
    if let Some(f) = ttf {
        ttf_font::text_width(f, text, size)
    } else {
        let m = bitmap_font::metrics_at(raster);
        (text.len() * m.char_width) as i32
    }
}

/// `text` as it fits `width` device pixels, cut at a character and ending in an ellipsis (the
/// bitmap font's is three periods).
fn fit<'a>(mut ttf: Option<&mut CachedFont>, text: &'a str, size: f32, raster: bitmap_font::RasterHeight, width: i32) -> Cow<'a, str> {
    if measure_text_ttf(ttf.as_deref_mut(), text, size, raster) <= width {
        return text.into();
    }
    let dots = if ttf.is_some() { "\u{2026}" } else { "..." };
    for (end, _) in text.char_indices().rev() {
        let cut = format!("{}{dots}", text[..end].trim_end());
        if measure_text_ttf(ttf.as_deref_mut(), &cut, size, raster) <= width {
            return cut.into();
        }
    }
    "".into()
}
