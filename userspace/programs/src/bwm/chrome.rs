use super::*;

#[path = "chrome/validation.rs"]
mod validation;
pub(super) use validation::ValidationQueue;
#[path = "chrome/frame_text.rs"]
mod frame_text;
#[path = "chrome/prompt_watch.rs"]
pub(super) mod prompt_watch;

pub(super) struct PresentedScene {
    pub layers: Vec<Layer>,
    pub pointer: Pointer,
}

impl Clone for PresentedScene {
    fn clone(&self) -> Self {
        Self { layers: self.layers.clone(), pointer: self.pointer }
    }
    fn clone_from(&mut self, source: &Self) {
        self.layers.clone_from(&source.layers);
        self.pointer = source.pointer;
    }
}

pub(super) fn measure_check<T>(check: impl FnOnce() -> T) -> T {
    let begin = std::time::Instant::now();
    let result = check();
    let record = format!("VALUE bwm-check-us {}\n", begin.elapsed().as_micros());
    print!("{record}");
    // Suite desktops redirect stdout into their private readiness pipe. The
    // shared root-only evidence device retains measurements on either arch.
    // The device admits records only after the suite latch is set; outside
    // that state it refuses writes and stdout remains the sink.
    if let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") {
        use std::io::Write;
        let _ = evidence.write_all(record.as_bytes());
    }
    result
}

fn validation_idle(poll_fds: &mut [io::PollFd]) -> bool {
    for fd in poll_fds.iter_mut() {
        fd.revents = 0;
    }
    // A descriptor can be empty between animation commits. Give that next
    // frame (or input) an interruptible quiet interval before a long readback.
    matches!(io::poll(poll_fds, 0), Ok(0)) && poll_fds.iter().all(|fd| fd.revents == 0)
        && matches!(io::poll(poll_fds, 20), Ok(0)) && poll_fds.iter().all(|fd| fd.revents == 0)
}

/// Wait for an idle opportunity that fits the observed cost, rather than repeatedly
/// beginning a long comparison between the events of an ongoing interaction.
pub(super) fn defer_checks_after_activity(windows: &mut [Window], now_ms: u64, cost_ms: u64, active: bool) {
    if active {
        let until = now_ms.saturating_add(cost_ms);
        for win in windows.iter_mut().filter(|win| !win.frame_checked) {
            win.check_after_ms = win.check_after_ms.max(until);
        }
    }
}

#[path = "chrome/deferred_checks.rs"]
mod deferred_checks;
pub(super) use deferred_checks::{expire_prompt_checks, request_first_terminal, run_deferred_check};

// ─── Drawing Helpers ─────────────────────────────────────────────────────────

pub(super) fn fill_rect(fb: &mut Surface, x: i32, y: i32, w: usize, h: usize, color: Color) {
    libgfx::shapes::fill_rect(fb, x, y, w as i32, h as i32, color);
}

fn draw_runs(fb: &mut Surface, font: &mut CachedFont, runs: &[ttf_font::TextRun<'_>]) {
    if look::lcd_text(pxi(1)) { ttf_font::draw_runs_subpixel(fb, font, runs) } else { ttf_font::draw_runs(fb, font, runs) }
}

pub(super) fn draw_text_at(fb: &mut Surface, text: &[u8], x: i32, y: i32, color: Color,
                ttf: Option<(&mut CachedFont, f32)>) {
    if y < 0 || y >= fb.height() as i32 { return; }
    if let Some((font, size)) = ttf {
        let clip = fb.clip();
        draw_runs(fb, font, &[ttf_font::TextRun { bytes: text, x, y, size, fg: color, clip }]);
    } else {
        // Only the characters whose whole cell lies across the surface's width are drawn.
        let cell_w = ui().cell_w as i32;
        let shown = |i: usize| {
            let cx = x + i as i32 * cell_w;
            cx >= 0 && cx + cell_w <= fb.width() as i32
        };
        let Some(first) = (0..text.len()).find(|&i| shown(i)) else { return };
        let last = (first..text.len()).take_while(|&i| shown(i)).last().unwrap_or(first);
        let cx = x + first as i32 * cell_w;
        bitmap_font::draw_text_at(fb, &text[first..=last], cx as usize, y as usize, color, ui().font);
    }
}

/// Rasterize the bars' `labels` and the windows' `titles` at their sizes before they are drawn.
pub(super) fn prepare_text(font: &mut CachedFont, labels: &[&[u8]], titles: &[&[u8]]) -> Result<(), ttf_font::Error> {
    let lcd = look::lcd_text(pxi(1));
    font.prepare(labels, text_size(look().label_size), lcd)?;
    if titles.is_empty() { return Ok(()); }
    font.prepare(titles, text_size(look().title_size), lcd)
}

pub(super) fn rgb(c: look::Rgb) -> Color {
    Color::rgb(c[0], c[1], c[2])
}

/// The columns `text`'s ink covers from its pen's start, at `size`. Labels are placed by their
/// ink, so the space either side of one is even to the eye, whatever its letters' bearings.
fn ink(text: &[u8], size: f32, ttf: &mut Option<CachedFont>) -> (i32, i32) {
    match ttf.as_mut() {
        Some(font) => ttf_font::ink_bytes(font, text, size),
        None => (0, (text.len() * ui().cell_w) as i32),
    }
}

/// Where text of `size` starts so that its capitals are centred in rows `y0..y1`.
fn text_top((y0, y1): (i32, i32), size: f32, ttf: &Option<CachedFont>) -> i32 {
    match ttf {
        Some(font) => {
            let baseline = ((y0 + y1) as f32 + look::CAPITALS * size) / 2.0;
            (baseline - font.metrics(size).ascender + 0.5) as i32
        }
        None => y0 + (y1 - y0 - ui().cell_h as i32) / 2,
    }
}

/// `text`, or as much of it as fits `room` pixels with an ellipsis after it. Where not even one
/// character fits beside the ellipsis, the characters alone: they still name something.
fn fitted<'a>(text: &'a [u8], room: i32, size: f32, ttf: &mut Option<CachedFont>) -> std::borrow::Cow<'a, [u8]> {
    let width = |text: &[u8], ttf: &mut Option<CachedFont>| { let (x0, x1) = ink(text, size, ttf); x1 - x0 };
    if width(text, ttf) <= room { return text.into(); }
    let mark: &[u8] = if ttf.is_some() { "\u{2026}".as_bytes() } else { b"." };
    for mark in [mark, b""] {
        for end in (1..text.len()).rev() {
            // Cut between characters.
            if text[end] & 0xC0 == 0x80 { continue; }
            let cut = [text[..end].trim_ascii_end(), mark].concat();
            if width(&cut, ttf) <= room { return cut.into(); }
        }
    }
    Vec::new().into()
}

/// The columns `room` gives to `text` when it is centred on the column `middle`, or as near to
/// it as it fits.
fn centred(text: &[u8], middle: i32, room: [i32; 2], size: f32, ttf: &mut Option<CachedFont>) -> [i32; 2] {
    let (x0, x1) = ink(text, size, ttf);
    // A second strike may follow the text.
    let wide = x1 - x0 + 1;
    if wide >= room[1] - room[0] { return room; }
    let left = (middle - wide / 2).clamp(room[0], room[1] - wide);
    [left, left + wide]
}

/// Draw `text` centred in `area`, shortened when it is wider. `medium` weights it with a
/// second strike, a device pixel along, where pixels are fine enough for that to thicken a
/// stem and not blur it.
fn draw_label(fb: &mut Surface, text: &[u8], area: look::Rect, size: f32, color: Color, medium: bool,
              ttf: &mut Option<CachedFont>) {
    let medium = (medium && ui().scale == 2) as i32;
    let text = fitted(text, area[2] - area[0] - medium, size, ttf);
    if text.is_empty() { return; }
    let (x0, x1) = ink(&text, size, ttf);
    let x = area[0] + (area[2] - area[0] - (x1 - x0) - medium) / 2 - x0;
    let y = text_top((area[1], area[3]), size, ttf);
    for strike in 0..=medium {
        draw_text_at(fb, &text, x + strike, y, color, ttf.as_mut().map(|font| (font, size)));
    }
}

/// A square's outline `weight` pixels wide, on whole pixels: maximize, and with a second square
/// behind it, restore.
fn draw_squares(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, two: bool, color: Color) {
    // The front square moves down and left by twice the stroke, so a stroke's width parts them.
    let step = if two { 2 * weight } else { 0 };
    let (front, top, small) = (side - step, y + step, side - 2 * weight - step);
    fb.batch(|fb| {
        let mut bar = |x: i32, y: i32, w: i32, h: i32| fill_rect(fb, x, y, w.max(0) as usize, h.max(0) as usize, color);
        bar(x, top, front, weight);
        bar(x, top + front - weight, front, weight);
        bar(x, top + weight, weight, small);
        bar(x + front - weight, top + weight, weight, small);
        if two {
            bar(x + step, y, front, weight);
            bar(x + side - weight, y + weight, weight, front - weight);
        }
    });
}

/// The straight parts of a frame's border line.
fn draw_border([x0, y0, x1, y1]: look::Rect, color: look::Rgb, fb: &mut Surface) {
    let curve = if look().rounded([x0, y0, x1, y1], pxi(1)) { pxi(look().radius) } else { 0 };
    let (long, tall) = ((x1 - x0 - 2 * curve).max(0) as usize, (y1 - y0 - 2 * curve).max(0) as usize);
    let line = pxi(look().border_line);
    for (x, y, w, h) in [(x0 + curve, y0, long, line as usize), (x0 + curve, y1 - line, long, line as usize),
        (x0, y0 + curve, line as usize, tall), (x1 - line, y0 + curve, line as usize, tall)] {
        fill_rect(fb, x, y, w, h, rgb(color));
    }
}

/// A frame of one colour with no title bar: a chromeless window's, and the menu's.
fn draw_panel(fb: &mut Surface, frame: look::Rect, fill: look::Rgb, border: look::Rgb) {
    fb.batch(|fb| {
        for [x0, y0, x1, y1] in look().outline(frame, pxi(1)) {
            fill_rect(fb, x0, y0, (x1 - x0) as usize, (y1 - y0) as usize, rgb(fill));
        }
        draw_border(frame, border, fb);
    });
}

/// Draw a window's frame: its rounded outline, title bar and controls. The border's curves and
/// the shadow blend over the windows beneath, so the compositor draws those. A chromeless
/// window has the outline alone, and one that covers the screen has no frame.
pub(super) fn draw_window_frame(fb: &mut Surface, win: &Window, focused: bool,
                     ui_font: &mut Option<CachedFont>) {
    if win.chromeless {
        if let Some(frame) = win.outline() {
            draw_panel(fb, frame, look().empty_content, look().style(focused).border);
        }
        return;
    }
    let s = pxi(1);
    let style = look().style(focused);
    let [x0, y0, x1, _] = win.frame();
    let title_rows = win.content_y() - y0;
    let curve = if look().rounded(win.frame(), s) { look().radius * s } else { 0 };
    fb.batch(|fb| {
        for [left, top, right, bottom] in look().outline(win.frame(), s) {
            // The title bar's rows of one colour, then the body.
            let mut y = top;
            while y < bottom {
                let colour = style.title_row(y - y0, title_rows);
                let mut end = y + 1;
                while end < bottom && (y >= y0 + title_rows || style.title_row(end - y0, title_rows) == colour) { end += 1; }
                fill_rect(fb, left, y, (right - left) as usize, (end - y) as usize, rgb(colour));
                y = end;
            }
        }
        // Until the client's first frame, its area is dark.
        fill_rect(fb, win.content_x(), win.content_y(), win.content_width(), win.content_height(), rgb(look().empty_content));
        draw_border(win.frame(), style.border, fb);
    });

    // The title is centred on the window. A long one moves away from the controls, and is
    // shortened only when it fills the bar up to them.
    let title = &win.title[..win.title_len];
    let clear = pxi(look().title_clear);
    let leftmost = win.controls().iter().map(|control| win.control_rect(*control).0).min().unwrap_or(x1);
    let [left, right] = centred(title, (x0 + x1) / 2, [x0 + curve.max(clear), leftmost - clear],
                                text_size(look().title_size), ui_font);
    draw_label(fb, title, [left, y0, right, y0 + title_rows],
               text_size(look().title_size), rgb(style.title_text), look().title_medium, ui_font);

    for &control in win.controls() {
        let (bx, by, size, _) = win.control_rect(control);
        let (fill, glyph) = match (control, win.hovered == Some(control)) {
            (Control::Close, true) => (look().close_hover, look().hover_glyph),
            (_, true) => (look().control_hover, look().hover_glyph),
            (_, false) => (style.control, style.glyph),
        };
        let fill = if win.held && win.hovered == Some(control) { look::pressed(fill) } else { fill };
        // The controls share one disc, inside the larger square that takes the click, and one
        // square of it for their glyphs.
        let disc = pxi(look().control_disc);
        let (dx, dy) = (bx + (size as i32 - disc) / 2, by + (size as i32 - disc) / 2);
        libgfx::smooth::disc(fb, dx, dy, disc, rgb(fill));
        let (side, weight) = (pxi(look().control_glyph) / 2 * 2, (pxi(look().control_stroke) + 1) / 2);
        let (gx, gy) = (dx + (disc - side) / 2, dy + (disc - side) / 2);
        match control {
            Control::Close => libgfx::smooth::cross(fb, gx, gy, side, weight, rgb(glyph)),
            Control::Minimize => libgfx::smooth::dash(fb, gx, gy, side, weight, rgb(glyph)),
            // An outline looks as heavy as the other glyphs in a thinner stroke.
            Control::Maximize => draw_squares(fb, gx, gy, side, (weight * 2 / 3).max(1), win.back.is_some(), rgb(glyph)),
        }
    }
}

/// Show the pointer's control as hovered, or as held down, and clear the last one. Returns the
/// pixels that changed, repainted in the desktop target.
pub(super) fn hover_control(gpu: &mut Compositor, windows: &mut [Window], stack: &Stack, clock: &[u8],
    over: Option<(u64, Control)>, held: bool, ui_font: &mut Option<CachedFont>,
) -> Option<[i32; 4]> {
    let mut changed: Option<[i32; 4]> = None;
    for win in windows.iter_mut() {
        let hovered = over.filter(|(id, _)| *id == win.window_id).map(|(_, control)| control);
        let held = held && hovered.is_some();
        if (win.hovered, win.held) == (hovered, held) { continue; }
        (win.hovered, win.held) = (hovered, held);
        if stack.minimized(win.window_id) { continue; }
        let ((x0, y0, _, _), (x1, _, w, h)) = (win.control_rect(Control::Minimize), win.control_rect(Control::Close));
        let r = [x0, y0, x1 + w as i32, y0 + h as i32];
        changed = Some(changed.map_or(r, |c| [c[0].min(r[0]), c[1].min(r[1]), c[2].max(r[2]), c[3].max(r[3])]));
    }
    let [x0, y0, x1, y1] = changed?.map(|v| v.max(0));
    compose_partial_redraw(gpu, windows, stack, clock, x0 as usize, y0 as usize, x1 as usize, y1 as usize, ui_font);
    Some([x0, y0, x1, y1])
}

/// The decorative desktop background at `(x, y)` of a `w` x `h` screen: a vertical gradient
/// whose colour steps with the row, with the look's grid over it.
pub(super) fn background_pixel(x: usize, y: usize, h: usize) -> Color {
    let wallpaper = &look().wallpaper;
    let (row, step) = (wallpaper.row(y, h), px(wallpaper.grid));
    rgb(if x % step == 0 || y % step == 0 { wallpaper.line(row) } else { row })
}

/// Paint the decorative desktop background — gradient with grid — into `fb`, the compositor's
/// background target, which each desktop repaint copies. Rows of one gradient colour form a
/// band: each band is one rectangle, its vertical grid lines another draw, and each grid row
/// a full-width line, so the GPU draws `background_pixel`'s colours exactly.
pub(super) fn paint_background(fb: &mut Surface) {
    let (w, h) = (fb.width(), fb.height());
    fb.batch(|fb| background_runs(w, h, |colour, rects| {
        let colour = Color::rgb((colour >> 16) as u8, (colour >> 8) as u8, colour as u8);
        for &[x0, y0, x1, y1] in rects {
            fill_rect(fb, x0, y0, (x1 - x0) as usize, (y1 - y0) as usize, colour);
        }
    }));
}

/// Gradient bands and grid overlays, shared by startup and ordinary repainting.
pub(super) fn background_runs(w: usize, h: usize, emit: impl FnMut(u32, &[[i32; 4]])) {
    background_rows(w, h, 0, h, emit);
}

/// The background's rows `y0..end` of a `w` x `h` screen.
fn background_rows(w: usize, h: usize, mut y0: usize, end: usize, mut emit: impl FnMut(u32, &[[i32; 4]])) {
    let wallpaper = &look().wallpaper;
    let step = px(wallpaper.grid);
    let word = |[r, g, b]: look::Rgb| 0xff000000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
    let mut grid = Vec::new();
    while y0 < end {
        let colour = wallpaper.row(y0, h);
        let mut y1 = y0 + 1;
        while y1 < end && wallpaper.row(y1, h) == colour {
            y1 += 1;
        }
        emit(word(colour), &[[0, y0 as i32, w as i32, y1 as i32]]);
        grid.clear();
        for x in (0..w).step_by(step) {
            grid.push([x as i32, y0 as i32, x as i32 + 1, y1 as i32]);
        }
        for y in (y0..y1).filter(|y| y % step == 0) {
            grid.push([0, y as i32, w as i32, y as i32 + 1]);
        }
        emit(word(wallpaper.line(colour)), &grid);
        y0 = y1;
    }
}

// ─── Taskbar & App Bar ──────────────────────────────────────────────────────

pub(super) fn format_clock(utc_secs: i64, text: &mut Vec<u8>) {
    text.clear();
    if settings().clock_visible { text.extend_from_slice(breengel::local_time::clock(utc_secs).as_bytes()); }
}

/// A bar over rows `y0..y1`: `tint` with the wallpaper showing through it. Windows do not:
/// without a blur, a window's text would show through a bar's own.
fn fill_bar(fb: &mut Surface, y0: usize, y1: usize, tint: look::Rgb) {
    let (w, h) = (fb.width(), fb.height());
    fb.batch(|fb| background_rows(w, h, y0, y1, |colour, rects| {
        let colour = rgb(look::over(tint, look().bar_alpha, look::rgb(colour)));
        for &[x0, y0, x1, y1] in rects {
            fill_rect(fb, x0, y0, (x1 - x0) as usize, (y1 - y0) as usize, colour);
        }
    }));
}

/// The colour `fill_bar` gives one pixel.
fn bar_pixel(x: usize, y: usize, h: usize, tint: look::Rgb) -> Color {
    let under = background_pixel(x, y, h);
    rgb(look::over(tint, look().bar_alpha, [under.r, under.g, under.b]))
}

/// The clock on a screen `w` pixels wide: its pieces with their pens, and the columns that are its
/// own. Every digit has a cell as wide as the widest one, and the text ends at the right, so nothing
/// moves when a digit changes or 9:59 becomes 10:00. The columns have room for two digits of the hour.
fn clock_layout<'a>(w: i32, text: &'a [u8], ui_font: &mut Option<CachedFont>) -> (Vec<(i32, &'a [u8])>, [i32; 2]) {
    let size = text_size(look().label_size);
    let mut advance = |text: &[u8]| match ui_font.as_mut() {
        Some(font) => ttf_font::text_width_bytes(font, text, size),
        None => (text.len() * ui().cell_w) as i32,
    };
    let cell = (b'0'..=b'9').map(|digit| advance(&[digit])).max().unwrap_or(0);
    let mut pieces: Vec<(i32, &[u8])> = Vec::new();
    // From the right: each digit alone, and what is between digits together.
    let mut pen = 0;
    for piece in text.chunk_by(|a, b| !a.is_ascii_digit() && !b.is_ascii_digit()).rev() {
        let (wide, inset) = if piece[0].is_ascii_digit() { (cell, (cell - advance(piece)) / 2) } else { (advance(piece), 0) };
        pen -= wide;
        pieces.push((pen + inset, piece));
    }
    let right = w - pxi(look().bar_inset);
    // The last piece's ink, not its advance, ends at the inset.
    let shift = match pieces.first() {
        Some(&(x, last)) if !last[0].is_ascii_digit() => right - x - ink(last, size, ui_font).1,
        _ => right,
    };
    for piece in &mut pieces { piece.0 += shift; }
    let short_hour = text.get(1) == Some(&b':');
    (pieces, [pen + shift - if short_hour { cell } else { 0 }, right])
}

pub(super) fn draw_taskbar(fb: &mut Surface, clock_text: &[u8], ui_font: &mut Option<CachedFont>) {
    // The login screen's look has no bar, and draws its own clock.
    if look().taskbar_height == 0 {
        return;
    }
    let w = fb.width();
    let text_color = rgb(look().taskbar_text);
    let edge = px(look().taskbar_height - look().bar_line);
    fb.batch(|fb| {
        fill_bar(fb, 0, edge, look().taskbar);
        fill_bar(fb, edge, px(look().taskbar_height), look().taskbar_edge);
    });
    let size = text_size(look().label_size);
    let label_y = text_top((0, edge as i32), size, ui_font);
    let name_x = pxi(look().bar_inset) - ink(look::NAME, size, ui_font).0;
    let (mut texts, _) = clock_layout(w as i32, clock_text, ui_font);
    texts.push((name_x, look::NAME));
    if let Some(font) = ui_font.as_mut() {
        let clip = fb.clip();
        let runs: Vec<_> = texts.into_iter()
            .map(|(x, bytes)| ttf_font::TextRun { bytes, x, y: label_y, size, fg: text_color, clip }).collect();
        draw_runs(fb, font, &runs);
    } else {
        for (x, text) in texts { draw_text_at(fb, text, x, label_y, text_color, None); }
    }
}

// ─── Session menu ───────────────────────────────────────────────────────────

/// The part of the taskbar that opens the session menu: from the screen's corner past the name.
pub(super) fn menu_name(ui_font: &mut Option<CachedFont>) -> look::Rect {
    let (x0, x1) = ink(look::NAME, text_size(look().label_size), ui_font);
    [0, 0, x1 - x0 + 2 * pxi(look().bar_inset), px(look().taskbar_height - look().bar_line) as i32]
}

/// The open session menu, over the windows' frames.
fn draw_menu(fb: &mut Surface, ui_font: &mut Option<CachedFont>) {
    let Some((panel, item, lit)) = menu::open() else { return };
    let (style, size) = (look().style(true), text_size(look().label_size));
    draw_panel(fb, panel, style.title_bottom, style.border);
    let [x0, y0, x1, y1] = item;
    if lit { libgfx::smooth::rounded_rect(fb, x0, y0, x1 - x0, y1 - y0, pxi(look().radius) / 2, rgb(look().accent)); }
    let ink = if lit { look().hover_glyph } else { style.title_text };
    let x = x0 + pxi(8) - self::ink(menu::LOG_OUT, size, ui_font).0;
    let y = text_top((y0, y1), size, ui_font);
    draw_text_at(fb, menu::LOG_OUT, x, y, rgb(ink), ui_font.as_mut().map(|font| (font, size)));
}

/// Light the menu's item while the pointer is over it. Returns the pixels that changed,
/// repainted in the desktop target.
pub(super) fn hover_menu(gpu: &mut Compositor, windows: &[Window], stack: &Stack, clock: &[u8],
    at: (i32, i32), ui_font: &mut Option<CachedFont>) -> Option<[i32; 4]> {
    let item = menu::hover(at)?;
    let [x0, y0, x1, y1] = item.map(|v| v.max(0) as usize);
    compose_partial_redraw(gpu, windows, stack, clock, x0, y0, x1, y1, ui_font);
    Some(item)
}

fn menu_bounds(ui_font: &mut Option<CachedFont>) -> Option<desktop_tree::Menu> {
    menu::enabled().then(|| desktop_tree::Menu {
        name: desktop_publish::bounds(menu_name(ui_font)),
        log_out: menu::open().map(|(_, item, _)| desktop_publish::bounds(item)),
    })
}

pub(super) fn redraw_clock(fb: &mut Surface, text: &[u8], font: &mut Option<CachedFont>) {
    let left = fb.width() / 2;
    fb.push_clip(libgfx::surface::Rect::new(left as i32, 0, (fb.width() - left) as i32, px(look().taskbar_height) as i32));
    draw_taskbar(fb, text, font);
    fb.pop_clip();
}

/// The app bar's buttons, each with its window's index, in the order the windows opened: what is
/// drawn and what takes clicks.
fn appbar_buttons(windows: &[Window], screen: [i32; 2], ui_font: &mut Option<CachedFont>) -> Vec<(usize, look::Rect)> {
    let mut shown: Vec<usize> = (0..windows.len()).filter(|&i| !windows[i].chromeless).collect();
    shown.sort_by_key(|&i| windows[i].creation_order);
    let labels: Vec<i32> = shown.iter().map(|&i| {
        let (x0, x1) = ink(&windows[i].title[..windows[i].title_len], text_size(look().label_size), ui_font);
        x1 - x0
    }).collect();
    shown.into_iter().zip(look().appbar_buttons(&labels, screen, pxi(1))).collect()
}

pub(super) fn draw_appbar(fb: &mut Surface, windows: &[Window], stack: &Stack,
               ui_font: &mut Option<CachedFont>) {
    let screen_h = fb.height();
    let top = screen_h - px(look().appbar_height);
    let face = top + px(look().bar_line);

    fb.batch(|fb| {
        fill_bar(fb, top, face, look().appbar_edge);
        fill_bar(fb, face, screen_h, look().appbar);
    });

    for (i, button) in appbar_buttons(windows, [fb.width() as i32, screen_h as i32], ui_font) {
        let win = &windows[i];
        let pill = look().pill(stack.focus() == Some(win.window_id), stack.minimized(win.window_id));
        let [x0, y0, x1, y1] = button;
        if let Some(fill) = pill.fill {
            libgfx::smooth::rounded_rect(fb, x0, y0, x1 - x0, y1 - y0, (y1 - y0) / 2, rgb(fill));
        }
        // A button narrower than its label asks for gives up half its padding first.
        let pad = pxi(look().button_pad) / 2;
        draw_label(fb, &win.title[..win.title_len], [x0 + pad, y0, x1 - pad, y1],
                   text_size(look().label_size), rgb(pill.text), false, ui_font);
        if pill.underline {
            let [wide, high] = look().underline.map(pxi);
            libgfx::smooth::rounded_rect(fb, (x0 + x1 - wide) / 2, y1 - pxi(look().underline_rise) - high, wide, high, high / 2, rgb(look().accent));
        }
    }
}

/// The index of the window whose app bar button is at `(mx, my)`.
pub(super) fn appbar_hit_test(windows: &[Window], screen_w: usize, screen_h: usize, mx: i32, my: i32,
                              ui_font: &mut Option<CachedFont>) -> Option<usize> {
    appbar_buttons(windows, [screen_w as i32, screen_h as i32], ui_font).into_iter()
        .find(|(_, [x0, y0, x1, y1])| mx >= *x0 && mx < *x1 && my >= *y0 && my < *y1)
        .map(|(i, _)| i)
}

/// The bars as they are drawn and as they take clicks, for the desktop tree.
pub(super) fn desktop_bars<'a>(windows: &[Window], clock_text: &'a [u8], ui_font: &mut Option<CachedFont>)
    -> desktop_tree::Bars<'a> {
    let ui = ui();
    let bar = |r: placement::Rect| [i64::from(r.x), i64::from(r.y), r.width as i64, r.height as i64];
    let clock = core::str::from_utf8(clock_text).unwrap_or("").trim();
    let [x0, x1] = if clock.is_empty() { [0, 0] } else { clock_layout(ui.mode.width as i32, clock_text, ui_font).1 };
    desktop_tree::Bars {
        taskbar: bar(ui.layout.taskbar),
        clock,
        clock_bounds: desktop_publish::bounds([x0, 0, x1, px(look().taskbar_height - look().bar_line) as i32]),
        appbar: bar(ui.layout.appbar),
        buttons: appbar_buttons(windows, [ui.mode.width as i32, ui.mode.height as i32], ui_font).into_iter()
            .map(|(i, button)| (windows[i].window_id, desktop_publish::bounds(button))).collect(),
        menu: menu_bounds(ui_font),
    }
}

/// Redraw the windows in stack order, plus taskbar and app bar.
/// Window frames and decorations go into the desktop target; the compositor draws client
/// content above them from the windows' committed fronts.
pub(super) fn redraw_all_windows(fb: &mut Surface, windows: &[Window], stack: &Stack,
                      clock_text: &[u8], ui_font: &mut Option<CachedFont>) {
    draw_taskbar(fb, clock_text, ui_font);
    libuitest::startup::mark("chrome-taskbar-ready");
    draw_window_chrome(fb, windows, stack, ui_font);
}

fn draw_window_chrome(fb: &mut Surface, windows: &[Window], stack: &Stack,
    ui_font: &mut Option<CachedFont>) {
    fb.batch(|fb| {
        for win in ordered_windows(windows, stack) {
            if stack.minimized(win.window_id) { continue; }
            draw_window_frame(fb, win, stack.focus() == Some(win.window_id), ui_font);
        }
        draw_menu(fb, ui_font);
        draw_appbar(fb, windows, stack, ui_font);
    });
    libuitest::startup::mark("chrome-appbar-ready");
}

/// Repaint the whole desktop target: the background, then the chrome.
pub(super) fn compose_full_redraw(gpu: &mut Compositor, windows: &[Window], stack: &Stack, clock: &[u8],
                       ui_font: &mut Option<CachedFont>) {
    let Compositor { desktop, background, .. } = gpu;
    libgfx::blit::blit(desktop, background, 0, 0);
    libuitest::startup::mark("chrome-blit-ready");
    redraw_all_windows(desktop, windows, stack, clock, ui_font);
}

/// The first discovered windows add their chrome to the verified bare desktop.
/// The background and clock taskbar already have their initial pixels.
pub(super) fn compose_initial_windows(gpu: &mut Compositor, windows: &[Window], stack: &Stack,
    ui_font: &mut Option<CachedFont>) {
    draw_window_chrome(&mut gpu.desktop, windows, stack, ui_font);
}

/// Partial redraw: repaint only the dirty sub-region `(dx0, dy0)..(dx1, dy1)` of the desktop
/// target, under a clip, with the bars and the frames that meet it. A drag does this every
/// frame, so it is one batch: each submission is a round trip through the device. libgfx still
/// splits a batch at 1,024 draws, before some changes to the glyph atlas, and when the device
/// refuses it.
pub(super) fn compose_partial_redraw(
    gpu: &mut Compositor,
    windows: &[Window],
    stack: &Stack,
    clock: &[u8],
    dx0: usize, dy0: usize, dx1: usize, dy1: usize,
    ui_font: &mut Option<CachedFont>,
) {
    let Compositor { desktop: fb, background, .. } = gpu;
    let screen_w = fb.width();
    let screen_h = fb.height();
    let dx1 = dx1.min(screen_w);
    let dy1 = dy1.min(screen_h);
    if dx0 >= dx1 || dy0 >= dy1 { return; }
    fb.push_clip(Clip::new(dx0 as i32, dy0 as i32, (dx1 - dx0) as i32, (dy1 - dy0) as i32));
    fb.batch(|fb| {
        libgfx::blit::blit(fb, background, 0, 0);
        if dy0 < px(look().taskbar_height) {
            draw_taskbar(fb, clock, ui_font);
        }
        for win in ordered_windows(windows, stack) {
            if stack.minimized(win.window_id) { continue; }
            let (wx0, wy0, wx1, wy1) = win.bounds();
            // The shadow, and so the bounds, may start left of or above the screen.
            if wx1 > dx0 as i32 && wx0 < dx1 as i32 && wy1 > dy0 as i32 && wy0 < dy1 as i32
            {
                draw_window_frame(fb, win, stack.focus() == Some(win.window_id), ui_font);
            }
        }
        draw_menu(fb, ui_font);
        if dy1 > screen_h - px(look().appbar_height) {
            draw_appbar(fb, windows, stack, ui_font);
        }
    });
    fb.pop_clip();
}

/// The visible client windows as the compositor stacks them, bottom to top: each one's
/// shadow and frame (as `draw_window_frame` paints it) beneath its content. The open session
/// menu is a frame with no client, over the windows.
pub(super) fn frame_layers(windows: &[Window], stack: &Stack, layers: &mut Vec<Layer>) {
    let frame = |rect, focused| compositor::Frame { rect, focused, shadow_top: pxi(look().taskbar_height as i32) };
    layers.clear();
    layers.extend(ordered_windows(windows, stack)
        .filter(|w| !stack.minimized(w.window_id))
        .map(|w| {
            Layer {
                window_id: w.window_id,
                frame: w.outline().map(|rect| frame(rect, stack.focus() == Some(w.window_id))),
                content: [w.content_x(), w.content_y(), w.content_width() as i32, w.content_height() as i32],
            }
        })
    );
    layers.extend(menu::open().map(|(panel, _, _)| Layer { window_id: 0, frame: Some(frame(panel, true)), content: [0; 4] }));
}

/// Show that the desktop covers the whole scanout at the chosen scale. bwm composes the
/// desktop alone (no windows yet, and no pointer over the sampled pixels), then reads the
/// scanout itself back where the scale puts the edges of the taskbar and the app bar: the
/// top-left and bottom-right pixels of each bar, and the background pixel just past each.
/// Each must be the colour the desktop's definition gives there (`bar_pixel`'s and
/// `background_pixel`'s formulas). The read-back's record must name a scanout of the composed
/// size, the one MODES reports bound, and the GPU core's current mode must have that size.
/// A bar that the look leaves out has no pixels to sample.
pub(super) fn check_desktop_fills(gpu: &mut Compositor, screen_w: usize, screen_h: usize, mode_index: u32) -> Result<Result<String, String>, FrameError> {
    measure_check(|| {
        // The whole frame, so no pointer the last frame drew remains in it.
        gpu.present_startup_desktop(None)?;
        Ok((|| {
        let (w, h) = (screen_w as u32, screen_h as u32);
        let (tb, ab) = (px(look().taskbar_height) as u32, px(look().appbar_height) as u32);
        let word = |c: Color| 0xFF00_0000 | (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32;
        let background = |x: u32, y: u32| word(background_pixel(x as usize, y as usize, screen_h));
        let bar = |x: u32, y: u32, tint| word(bar_pixel(x as usize, y as usize, screen_h, tint));
        // (x, y, the desktop's colour there)
        let mut samples = vec![(w - 1, tb, background(w - 1, tb)), (w - 1, h - ab - 1, background(w - 1, h - ab - 1))];
        if tb > 0 {
            samples.extend([(0, 0, bar(0, 0, look().taskbar)), (w - 1, tb - 1, bar(w - 1, tb - 1, look().taskbar_edge))]);
        }
        if ab > 0 {
            samples.extend([(0, h - ab, bar(0, h - ab, look().appbar_edge)), (w - 1, h - 1, bar(w - 1, h - 1, look().appbar))]);
        }
        let shown = gpu.check_fills(&samples)?;
        let bound = compositor::scanout_resource()?;
        if bound != shown.resource {
            return Err(format!("MODES reports resource {} bound, the read-back showed {}", bound, shown.resource));
        }
        let (_, mode) = compositor::display()?;
        if (mode.width, mode.height) != (shown.width, shown.height) {
            return Err(format!("the GPU core's mode is {}x{}, the scanout {}x{}", mode.width, mode.height, shown.width, shown.height));
        }
        Ok(format!(
            "resource {} {}x{} bound (GPU core mode {}, {}x{}), composed {}x{}, UI scale {}; taskbar rows 0..{} at (0,0) and ({},{}), background at ({},{}); app bar rows {}..{} at (0,{}) and ({},{}), background at ({},{}); {} pixels exact",
            shown.resource, shown.width, shown.height, mode_index, mode.width, mode.height, w, h, ui().scale,
            tb, w - 1, tb.saturating_sub(1), w - 1, tb, h - ab, h, h - ab, w - 1, h - 1, w - 1, h - ab - 1, samples.len()
        ))
        })())
    })
}
