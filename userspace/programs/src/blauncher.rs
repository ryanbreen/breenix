//! blauncher -- Standalone Breenix Quick Launcher
//!
//! A Spotlight/Quicksilver-style application launcher. Creates a fullscreen
//! chromeless window with a dark overlay, centered search panel with animated
//! SDF border, and a filterable app list with mouse hover/click support.
//!
//! Controls:
//!   Type          Filter the app list (case-insensitive substring)
//!   Up/Down       Navigate selection
//!   Enter         Launch selected app
//!   Escape        Dismiss
//!   Click         Select row (double-click launches)
//!   Click outside Dismiss

use std::process;
#[path = "blauncher/layout.rs"] mod layout;
use layout::Layout;
use libbui::Theme;

use breengel::{CachedFont, Window, Event, Handled};

#[path = "blauncher/catalog.rs"]
mod catalog;
#[path = "blauncher/node.rs"]
mod node;
#[path = "blauncher/dismiss.rs"]
mod dismiss;
#[path = "blauncher/launch.rs"]
mod launch;
#[path = "blauncher/query.rs"]
mod query;
use libbreenix::{errno::Errno, error::Error};
use libbreenix::time;

use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const PANEL_W: i32 = 500;
const ITEM_H: i32 = 36;
const SEARCH_H: i32 = 44;
const PADDING: i32 = 16;
const MAX_VISIBLE: usize = 12;

// Keycodes (USB HID)
const KEY_UP: u32 = breengel::keys::UP;
const KEY_DOWN: u32 = breengel::keys::DOWN;
const KEY_ENTER: u32 = breengel::keys::ENTER;
const KEY_ESCAPE: u32 = breengel::keys::ESC;

// ---------------------------------------------------------------------------
// App catalog
// ---------------------------------------------------------------------------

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
// Monotonic clock
// ---------------------------------------------------------------------------

fn clock_ms() -> u64 {
    time::now_monotonic()
        .map(|ts| ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Filtering
// ---------------------------------------------------------------------------

fn get_filtered_apps<'a>(entries: &'a [catalog::Entry], query: &[u8], query_len: usize) -> Vec<&'a catalog::Entry> {
    catalog::filter(entries, core::str::from_utf8(&query[..query_len]).unwrap_or(""))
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

struct LauncherState {
    error: Option<String>,
    query: [u8; 64],
    query_len: usize,
    selected: usize,
    hovered: Option<usize>,
    frame_count: u32,
    cursor_blink: u32,
    last_click_ms: u64,
    last_click_idx: usize,
}

impl LauncherState {
    fn new() -> Self {
        Self {
            error: None,
            query: [0; 64],
            query_len: 0,
            selected: 0,
            hovered: None,
            frame_count: 0,
            cursor_blink: 0,
            last_click_ms: 0,
            last_click_idx: usize::MAX,
        }
    }
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

// Rendering: the shapes, then the text, which the shapes do not overlap.
// ---------------------------------------------------------------------------

/// The icon an app shows in the list, for the apps that have one.
fn app_icon(app: &catalog::Entry) -> Option<libbui::widget::file_browser::icons::Icon> {
    match app.argv.first().map(String::as_str) {
        Some("/usr/bin/bfiles") => Some(libbui::widget::file_browser::icons::Icon::Files),
        _ => None,
    }
}

fn render(
    fb: &mut Surface, w: usize, h: usize,
    state: &LauncherState,
    ttf: &mut Option<CachedFont>,
    font_size: f32,
    entries: &[catalog::Entry], errors: &[catalog::ParseError],
) {
    let filtered = get_filtered_apps(entries, &state.query, state.query_len);
    let layout = Layout::new(ttf.as_ref(), font_size, fb.ui_scale(), w as i32, h as i32).panel(filtered.len());
    let px = |n| layout.text.px(n);
    let font_size = layout.text.size;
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
    let query_str = core::str::from_utf8(&state.query[..state.query_len]).unwrap_or("");
    let query_w = measure_text_ttf(ttf.as_mut(), query_str, font_size, layout.text.raster);
    let text_y = layout.search_y + (layout.search_h - char_h) / 2;
    if (state.cursor_blink / 25) % 2 == 0 {
        let cursor_x = layout.search_x + px(12) + query_w;
        shapes::fill_rect(fb, cursor_x, text_y, px(2), char_h, colors.cursor);
    }

    // App list: row highlights and badge dots
    for idx in 0..layout.visible_count {
        let app = filtered[idx];
        let rect = layout.row_rect(idx);
        let row_y = rect[1];

        if idx == state.selected {
            shapes::rounded_rect(fb, rect[0], rect[1], rect[2], rect[3] - px(2), px(launcher.row_radius), colors.selected);
        } else if state.hovered == Some(idx) {
            shapes::rounded_rect(fb, rect[0], rect[1], rect[2], rect[3] - px(2), px(launcher.row_radius), colors.hover);
        }

        // The app's icon where it has one, otherwise its type's badge dot.
        if let Some(icon) = app_icon(app) {
            let s = fb.ui_scale().max(1) as i32;
            let size = 18;
            let (cx, cy) = ((layout.x + px(22)) / s, (row_y + layout.item_h / 2) / s);
            let palette = libbui::widget::file_browser::icons::Palette::of(Theme::active());
            libbui::widget::file_browser::icons::draw(fb, icon, cx - size / 2, cy - size / 2, size, &palette);
        } else {
            let badge = if app.mode == catalog::Mode::Gui { colors.gui_badge } else { colors.cli_badge };
            shapes::fill_circle(fb, layout.x + px(22), row_y + layout.item_h / 2, px(4), badge);
        }
    }

    let mut text = Text::default();

    // Search text or placeholder
    if state.query_len == 0 {
        text.push("Search applications...", layout.search_x + px(12), text_y, font_size, colors.placeholder);
    } else {
        text.push(query_str, layout.search_x + px(12), text_y, font_size, colors.text);
    }

    // Smaller size for description text
    let desc_size = (font_size * 0.85).max(px(10) as f32);

    // App list text
    for idx in 0..layout.visible_count {
        let app = filtered[idx];
        let rect = layout.row_rect(idx);
        let row_y = rect[1];
        text.push(&app.name, layout.x + px(36), row_y + px(2), font_size, colors.text);
        text.push(&app.description, layout.x + px(36), row_y + px(2) + layout.text.line_h, desc_size, colors.dim);
    }

    if filtered.is_empty() {
        text.push("No matches", layout.x + px(36), layout.list_y + px(4), font_size, colors.dim);
    }
    // Footer hint
    let footer_y = layout.list_y + layout.visible_count.max(1) as i32 * layout.item_h + px(4);
    text.push("Enter to launch | Esc to close", layout.x + px(PADDING), footer_y, desc_size, colors.hint);
    let error_lines: Vec<String> = errors.iter().map(|e| format!("Line {}: {}", e.line, e.reason)).collect();
    for (i, line) in error_lines.iter().enumerate() {
        text.push(line, layout.x + px(PADDING), footer_y + px(20) + i as i32 * layout.text.line_h, desc_size, colors.dim);
    }
    if let Some(error) = &state.error {
        text.push(error, layout.x + px(PADDING), footer_y + px(20) + error_lines.len() as i32 * layout.text.line_h, desc_size, colors.dim);
    }
    text.finish(fb, ttf.as_mut());
}

// ---------------------------------------------------------------------------
// TTF text helpers (bitmap fallback)
// ---------------------------------------------------------------------------

/// A frame's text: each string as `ttf_font::draw_text` draws it (or the bitmap font without
/// TrueType), with the strings' glyphs sharing draws.
#[derive(Default)]
struct Text<'a> {
    strings: Vec<(&'a str, i32, i32, f32, Color)>,
}

impl<'a> Text<'a> {
    fn push(&mut self, text: &'a str, x: i32, y: i32, size: f32, color: Color) {
        self.strings.push((text, x, y, size, color));
    }

    fn finish(self, fb: &mut Surface, ttf: Option<&mut CachedFont>) {
        if let Some(f) = ttf {
            let clip = Clip::new(0, 0, fb.width() as i32, fb.height() as i32);
            let runs: Vec<ttf_font::TextRun<'_>> = self.strings.iter().map(|(text, x, y, size, fg)| ttf_font::TextRun {
                bytes: text.as_bytes(), x: *x, y: *y, size: *size, fg: *fg, clip,
            }).collect();
            ttf_font::draw_runs(fb, f, &runs);
        } else {
            for (text, x, y, _, fg) in self.strings {
                let (_, raster) = libbui::text::scaled_font(16.0, fb.ui_scale());
                bitmap_font::draw_text_at(fb, text.as_bytes(), x as usize, y as usize, fg, raster);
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

// App launching
// ---------------------------------------------------------------------------

fn launch_app(app: &catalog::Entry) -> Result<(), String> {
    if app.mode == catalog::Mode::Terminal {
        use std::os::unix::fs::PermissionsExt;
        let path = &app.argv[0];
        let metadata = std::fs::metadata(path).map_err(|error|
            launch::error_text(path, error.kind() == std::io::ErrorKind::NotFound, &error.to_string()))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("Not executable: {path}"));
        }
        libbreenix::fs::access(path, libbreenix::fs::X_OK).map_err(|error|
            launch::error_text(path, matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))?;
    }
    let argv = if app.mode == catalog::Mode::Gui { launch::gui_argv(&app.argv) }
        else { launch::terminal_argv(&app.argv) };
    let strings: Vec<_> = argv.iter().map(|field| std::ffi::CString::new(field.as_bytes()))
        .collect::<Result<_, _>>().map_err(|error| error.to_string())?;
    let mut pointers: Vec<_> = strings.iter().map(|field| field.as_ptr().cast::<u8>()).collect();
    pointers.push(core::ptr::null());
    libbreenix::process::spawnv(strings[0].as_bytes_with_nul(), pointers.as_ptr())
        .map(|_| ())
        .map_err(|error| launch::error_text(&argv[0], matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))
}

fn try_launch(app: &catalog::Entry, state: &mut LauncherState) {
    match launch_app(app) {
        Ok(()) => process::exit(0),
        Err(error) => state.error = Some(error),
    }
}

// ---------------------------------------------------------------------------
// Hit testing
// ---------------------------------------------------------------------------

/// Returns the app list row index under the given screen coordinates,
/// or None if the point is outside the list area.
// Main
// ---------------------------------------------------------------------------

fn main() {
    println!("[blauncher] starting");

    let mut args = std::env::args().skip(1);
    let path = match args.next().as_deref() {
        None => "/usr/share/applications/catalog".to_owned(),
        Some("--catalog") => args.next().unwrap_or_else(|| { eprintln!("--catalog requires a file"); process::exit(1) }),
        Some(_) => { eprintln!("usage: blauncher [--catalog FILE]"); process::exit(1) }
    };
    let contents = std::fs::read_to_string(&path).unwrap_or_else(|e| { eprintln!("{path}: {e}"); process::exit(1) });
    let (entries, errors) = catalog::parse(&contents);

    // Panel-sized chromeless window (dimmer provides desktop darkening)
    let panel_w = PANEL_W as u32 + 2 * PADDING as u32;
    let panel_max_h = (PADDING + SEARCH_H + 8 + (MAX_VISIBLE as i32 * ITEM_H) + 24 + PADDING + errors.len() as i32 * 18 + 20) as u32;

    // Create chromeless window (title prefix \x01), BWM will center it
    let mut win = match Window::new(b"\x01Launcher", panel_w, panel_max_h) {
        Ok(w) => w,
        Err(e) => {
            println!("[blauncher] Window::new failed: {}", e);
            process::exit(1);
        }
    };

    // Load display font (TTF) with bitmap fallback
    let mut font_path = win.display_path().to_owned();
    let mut ttf_font: Option<CachedFont> = win.take_display_font();
    let mut font_size = if win.display_size() >= 6.0 { win.display_size() } else { 14.0 };
    if ttf_font.is_some() {
        println!("[blauncher] TTF display font loaded, size={}", font_size);
    } else {
        println!("[blauncher] TTF font not available, using bitmap fallback");
    }

    let ui_scale = win.surface().expect("launcher surface").ui_scale();
    let device_w = panel_w * ui_scale;
    let initial = Layout::new(ttf_font.as_ref(), font_size, ui_scale, device_w as i32, panel_max_h as i32).panel(MAX_VISIBLE);
    let device_h = initial.h + initial.text.px(20) + errors.len() as i32 * initial.text.line_h;
    if win.width() != device_w || win.height() != device_h as u32 {
        win.apply_resize(device_w, device_h as u32).expect("scaled launcher");
    }

    let mut state = LauncherState::new();
    let start_ms = clock_ms();
    let mut first_frame = true;
    let mut has_focus = false;

    loop {
        loop {
            let mut status = 0;
            match libbreenix::process::waitpid(-1, &mut status, libbreenix::process::WNOHANG) {
                Ok(pid) if pid.raw() != 0 => continue,
                Err(Error::Os(Errno::EINTR)) => continue,
                _ => break,
            }
        }
        let window_id = win.id();
        let (w,h) = (win.width() as usize, win.height() as usize);
        let mut reload_font = false;
        win.dispatch(|delivered| {
            match delivered.event.clone().shortcuts_as_close() {
                Event::KeyPress { ascii, keycode, .. } => {
                    if delivered.event.key_input().is_some_and(|input| libbui::shortcut::standard::PASTE.matches(&input)) {
                        if let Ok(bytes) = libclipboard::get(window_id) {
                            query::paste(&mut state.query, &mut state.query_len, &mut state.selected, &bytes);
                        }
                        return breengel::Handled::Redraw;
                    }
                    match keycode {
                        KEY_ESCAPE => {
                            process::exit(0);
                        }
                        KEY_UP => {
                            state.selected = state.selected.saturating_sub(1);
                        }
                        KEY_DOWN => {
                            let filtered_count = get_filtered_apps(&entries, &state.query, state.query_len).len();
                            let max_vis = filtered_count.min(MAX_VISIBLE);
                            if max_vis > 0 {
                                state.selected = (state.selected + 1).min(max_vis - 1);
                            }
                        }
                        KEY_ENTER => {
                            let filtered = get_filtered_apps(&entries, &state.query, state.query_len);
                            let filtered_count = filtered.len();
                            let max_vis = filtered_count.min(MAX_VISIBLE);
                            if max_vis > 0 && state.selected < max_vis {
                                try_launch(filtered[state.selected], &mut state);
                            }
                        }
                        _ => {
                            if ascii == b'\r' || ascii == b'\n' {
                                // Enter via ASCII
                                let filtered = get_filtered_apps(&entries, &state.query, state.query_len);
                                let filtered_count = filtered.len();
                                let max_vis = filtered_count.min(MAX_VISIBLE);
                                if max_vis > 0 && state.selected < max_vis {
                                    try_launch(filtered[state.selected], &mut state);
                                }
                            } else if ascii == 0x1b {
                                // Escape via ASCII
                                process::exit(0);
                            } else if ascii == 8 || ascii == 0x7f {
                                // Backspace
                                if state.query_len > 0 {
                                    state.query_len -= 1;
                                    while state.query_len > 0 && state.query[state.query_len] & 0xc0 == 0x80 { state.query_len -= 1; }
                                    state.selected = 0;
                                }
                            }
                        }
                    }
                }
                Event::Text { text } => {
                    query::append(&mut state.query, &mut state.query_len, &mut state.selected, &text);
                }
                Event::MouseMove { x, y } => {
                    let filtered_count = get_filtered_apps(&entries, &state.query, state.query_len).len();
                    let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale, w as i32, h as i32).panel(filtered_count);
                    state.hovered = layout.hit_row(x, y);
                }
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } => {
                    let filtered = get_filtered_apps(&entries, &state.query, state.query_len);
                    let filtered_count = filtered.len();
                    let max_vis = filtered_count.min(MAX_VISIBLE);
                    let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale, w as i32, h as i32).panel(max_vis);

                    if let Some(row) = layout.hit_row(x, y) {
                        let now_ms = clock_ms();

                        // Double-click detection
                        if row == state.last_click_idx
                            && now_ms.saturating_sub(state.last_click_ms) < 400
                        {
                            // Double-click -> launch
                            if row < max_vis {
                                try_launch(filtered[row], &mut state);
                            }
                        } else {
                            // Single click -> select
                            state.selected = row;
                            state.last_click_ms = now_ms;
                            state.last_click_idx = row;
                        }
                    } else if !layout.contains(x, y)
                        && dismiss::should_dismiss(has_focus)
                    {
                        // Click outside the panel after the window gained focus.
                        process::exit(0);
                    }
                }
                Event::FontChanged => reload_font = true,
                Event::FocusGained => {
                    has_focus = true;
                }
                Event::FocusLost => {
                    if dismiss::should_dismiss(has_focus) {
                        process::exit(0);
                    }
                }
                Event::CloseRequested => {
                    process::exit(0);
                }
                _ => {}
            }
            Handled::Redraw
        }).unwrap_or_else(|e| { eprintln!("[blauncher] dispatch: {e}"); process::exit(1) });

        if reload_font {
            win.put_display_font(ttf_font.take());
            ttf_font = win.take_display_font();
            font_size = win.display_size().max(6.0);
            font_path = win.display_path().to_owned();
        }
        let elapsed_ms = clock_ms().saturating_sub(start_ms);
        state.frame_count = (elapsed_ms.saturating_mul(60) / 1000) as u32;
        state.cursor_blink = (elapsed_ms / 16) as u32;

        // Draw the whole frame into the acquired buffer, then publish it.
        match win.surface() {
            Ok(fb) => render(fb, w, h, &state, &mut ttf_font, font_size, &entries, &errors),
            Err(e) => {
                println!("[blauncher] ERROR: no window surface: {}", e);
                process::exit(1);
            }
        }
        let bounds = [0, 0, i64::from(win.width()), i64::from(win.height())];
        let query = core::str::from_utf8(&state.query[..state.query_len]).unwrap_or("");
        let mut value = node::value(&entries, &errors, query, state.selected, MAX_VISIBLE, has_focus, &font_path, font_size);
        value["error"] = serde_json::json!(state.error);
        win.set_tree(breengel::tree::Tree { root: breengel::tree::Node {
            key: "apps".into(), parent: None, role: breengel::tree::Role::List,
            name: "Applications".into(), value,
            bounds, clip: bounds, flags: vec![breengel::tree::Flag::Enabled, breengel::tree::Flag::Visible],
        }, children: Vec::new() });
        let presented = win.present();
        if first_frame {
            first_frame = false;
            match presented {
                Ok(()) => println!("[blauncher] first frame presented: {}x{}", w, h),
                Err(e) => println!("[blauncher] first frame present failed: {}", e),
            }
        }

        // ~60 FPS
        let _ = time::sleep_ms(16);
    }
}
