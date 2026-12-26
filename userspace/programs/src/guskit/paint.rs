//! Retained picker and canvas painting for Gus Kit.
//!
//! The chrome's colours, radii, hairlines, and type sizes are read from the look: bwm's `Look`
//! (`super::chrome`) for the chrome's tones, accent, border line, and type, and the toolkit's
//! `Theme` for its tab strip's tones, radii, and label size. The toolkit draws the tool and size
//! buttons, the popover's panel, and the tooltip (`super::panel`); the colour well, the hue and
//! saturation picker, and the swatches are Gus Kit's own, from the same values.
use super::{
    chrome, cursors::{overlap, LABEL_SIZE}, draw_label, libgfx, node, shapes, stroke::Stroke, union, App, CachedFont,
    Canvas, Clip, Color, MenuBar, Point, Rect, Surface, Theme,
};

impl App {
    pub(super) fn color(&self) -> [u8; 3] { self.selected_color.unwrap_or_else(|| node::hsv_to_rgb(self.hue, self.sat, self.val)) }
    /// The user's own stroke through `points`, with the tool, size, and color chosen now.
    pub(super) fn stroke_of<'a>(&self, points: &'a [Point]) -> Stroke<'a> { Stroke { tool: self.tool, size: self.size, color: self.color(), points } }
    pub(super) fn stroke_bounds(&self) -> Option<Clip> { self.stroke_of(self.stroke.as_ref()?).bounds((self.width, self.height)) }
    pub(super) fn draw_stroke(&self, image: &mut Canvas, points: &[Point]) { self.stroke_of(points).draw(image); }
    /// Draw the strokes in progress over the image, which has its first pixel at `(x, y)`: the
    /// others' and then the user's own, as far as the frame's damage reaches.
    fn draw_strokes(&self, fb: &mut Surface, (x, y): (i32, i32)) {
        let (image, s) = (self.canvas(), self.layout.scale);
        let size = image.dimensions();
        let damaged = self.damage.map_or(Clip::new(0, 0, size.0 as i32, size.1 as i32), |d| {
            let (x0, y0) = ((d.x - x).div_euclid(s), (d.y - y).div_euclid(s));
            Clip::new(x0, y0, (d.x + d.w - x).div_euclid(s) + 1 - x0, (d.y + d.h - y).div_euclid(s) + 1 - y0)
        });
        let strokes: Vec<Stroke> = self.cursors.strokes().chain(self.stroke.as_deref().map(|points| self.stroke_of(points))).collect();
        let area = strokes.iter().filter_map(|stroke| {
            let bounds = stroke.bounds(size)?;
            // What a fill reaches can depend on any pixel of the image.
            let part = if stroke.tool == 5 { bounds } else { overlap(bounds, damaged) };
            (!part.is_empty()).then_some(part)
        }).reduce(union);
        let Some(area) = area else { return };
        let before = image.region(area.x as usize, area.y as usize, area.w as usize, area.h as usize);
        let mut patch = before.clone();
        for stroke in &strokes { stroke.draw_on(&mut patch, area); }
        patch.render_changes(&before, |px, py, width, c| shapes::fill_rect(fb,
            x + (area.x + px as i32) * s, y + (area.y + py as i32) * s, width as i32 * s, s, rgb(c)));
    }
}

fn rgb(c: [u8; 3]) -> Color { Color::rgb(c[0], c[1], c[2]) }
fn clip(r: Rect) -> Clip { Clip::new(r.x, r.y, r.w, r.h) }

/// A rounded box `line` pixels inside a hairline of `edge`.
fn framed(fb: &mut Surface, r: Rect, radius: i32, line: i32, fill: Color, edge: Color) {
    libgfx::smooth::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, edge);
    libgfx::smooth::rounded_rect(fb, r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line, (radius - line).max(0), fill);
}

/// A round knob in `color` that fills the square `r`: a white ring, dark outside, that shows on
/// any colour.
fn knob(fb: &mut Surface, r: Rect, unit: i32, color: [u8; 3]) {
    for (inset, c) in [(0, [40, 40, 40]), (unit, [255; 3]), (3 * unit, color)] {
        libgfx::smooth::disc(fb, r.x + inset, r.y + inset, r.w - 2 * inset, rgb(c));
    }
}

pub(super) fn render(fb: &mut Surface, app: &mut App, menu: &MenuBar, font: &mut Option<CachedFont>, _font_size: f32) -> Result<(), String> {
    let l = app.layout;
    let theme = Theme::active();
    let look = chrome();
    let s = l.scale;
    let line = l.line;
    let radius = theme.launcher.row_radius * s;
    let small = theme.launcher.inner_radius * s;
    let (body, label) = (look.label_size, theme.strip.text_size);
    let side = rgb(look.focused.title_bottom);
    let edge = rgb(look.focused.border);
    let accent = rgb(look.accent);
    let (strong, quiet) = (rgb(look.focused.title_text), theme.strip.text);
    // Input acknowledgments wait for this frame. Retain the hue-dependent picker
    // on the GPU so unchanged input redraws only copy its pixels.
    if app.palette.as_ref().is_none_or(|(hue, surface)| *hue != app.hue || surface.width() != l.palette.w as usize || surface.height() != l.palette.h as usize) {
        let mut palette = Surface::new(l.palette.w as usize, l.palette.h as usize, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("picker surface: {e}"))?;
        palette.batch(|fb| {
            fb.clear(theme.group.back);
            for x in 0..l.hue.w { let c = node::hsv_to_rgb(l.hue_at(l.hue.x + x), 255, 255); shapes::fill_rect(fb, x, l.hue.y - l.palette.y, 1, l.hue.h, rgb(c)); }
            for y in 0..l.sv.h { for x in 0..l.sv.w { let (s,v) = l.sv_at(l.sv.x + x, l.sv.y + y); let c = node::hsv_to_rgb(app.hue,s,v); fb.put_pixel((x + l.sv.x - l.palette.x) as usize, (y + l.sv.y - l.palette.y) as usize, rgb(c)); } }
        });
        palette.wait().map_err(|e| format!("picker rendering: {e}"))?;
        app.palette = Some((app.hue, palette));
    }
    let mut cached = app.canvas_surface.take();
    let canvas = app.canvas();
    // Join's provisional document can differ from the view until sync completes.
    // Cache exactly the document that content_damage tracks: a larger surface
    // would blit an untracked zero-filled tail into the window's buffer pool.
    let (width, height) = canvas.dimensions();
    if cached.as_ref().is_some_and(|(_,surface)|surface.width()!=width || surface.height()!=height) { cached=None; }
    if let Some((previous, surface)) = &mut cached {
        let changed = surface.batch(|fb| canvas.render_changes(previous, |x, y, width, c|
            shapes::fill_rect(fb, x as i32, y as i32, width as i32, 1, rgb(c))));
        if changed {
            surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
            previous.clone_from(canvas);
        }
    } else {
        let mut surface = Surface::new(width, height, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("canvas surface: {e}"))?;
        surface.batch(|fb| canvas.render_runs(|x, y, width, c|
            shapes::fill_rect(fb, x as i32, y as i32, width as i32, 1, rgb(c))));
        surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
        cached = Some((canvas.clone(), surface));
    }
    app.canvas_surface=cached;
    let color = app.color();
    // The palette's controls change only with a choice: retain them, as the picker is, so a
    // frame copies them once rather than drawing each button again.
    let c = l.controls();
    let key = app.panel.controls(app.tool, app.size, color);
    if app.controls.as_ref().is_none_or(|(k, surface)| *k != key || surface.width() != c.w as usize || surface.height() != c.h as usize) {
        let mut surface = Surface::new(c.w as usize, c.h as usize, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("palette surface: {e}"))?;
        let at = |r: Rect| Rect::new(r.x - c.x, r.y - c.y, r.w, r.h);
        surface.batch(|fb| {
            fb.clear(side);
            for (r, text) in [(l.tools_header, "Tools"), (l.sizes_header, "Size"), (l.colors_header, "Color")] {
                let r = at(r);
                draw_label(fb, font.as_mut(), label, text, r.x, clip(r), quiet);
            }
            app.draw_controls(fb, theme);
            let edge = match key.well() { (true, _) => accent, (_, true) => strong, _ => edge };
            framed(fb, at(l.well), radius, line, rgb(color), edge);
        });
        surface.wait().map_err(|e| format!("palette rendering: {e}"))?;
        app.controls = Some((key, surface));
    }
    if let Some(damage) = app.damage { fb.push_clip(damage); }
    fb.batch(|fb| {
    // The image sits on the chrome's empty-content backdrop; the palette continues the title bar.
    fb.clear(rgb(look.empty_content));
    let r = l.sidebar;
    shapes::fill_rect(fb, r.x, r.y, r.w - line, fb.height() as i32 - r.y, side);
    libgfx::blit::blit(fb, &app.controls.as_ref().expect("palette rendered above").1, c.x, c.y);
    shapes::fill_rect(fb, r.x + r.w - line, r.y, line, fb.height() as i32 - r.y, edge);
    // An image larger than the window's view of it scrolls, and still keeps the content inset.
    let view = l.view(fb.width() as i32, fb.height() as i32);
    let r = l.canvas(app.width, app.height);
    // The frame follows the image drawn, which a join's provisional document can make differ
    // from the view's size until its sync completes.
    let (w, h) = (width as i32 * l.scale, height as i32 * l.scale);
    let shown = Rect::new(r.x, r.y, w, h).intersection(view);
    // The frame: four hairlines round the part of the image the view shows.
    if shown.w > 0 && shown.h > 0 {
        let (x, y, w, h) = (shown.x - line, shown.y - line, shown.w + 2 * line, shown.h + 2 * line);
        for (x, y, w, h) in [(x, y, w, line), (x, y + h - line, w, line), (x, y, line, h), (x + w - line, y, line, h)] { shapes::fill_rect(fb, x, y, w, h, edge); }
    }
    fb.push_clip(clip(view));
    libgfx::blit::blit_scaled(fb, &app.canvas_surface.as_ref().expect("canvas rendered above").1, r.x, r.y, l.scale);
    app.draw_strokes(fb, (r.x, r.y));
    app.cursors.draw(fb, app.canvas(), |fb, name, x, row, color| { draw_label(fb, font.as_mut(), LABEL_SIZE, name, x, row, color); });
    fb.pop_clip();
    app.draw_bars(fb, theme);
    // The status row names the image, then says what last happened to it.
    let r = l.status;
    let name = app.file.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled".into(), |n| n.to_string_lossy().into_owned());
    let name = app.fit_name(font.as_mut(), body, &name, theme);
    let name_w = draw_label(fb, font.as_mut(), body, &name, r.x, clip(r), strong);
    app.draw_status(fb, name_w, theme);
    if app.panel.is_open() {
        app.draw_popover(fb, theme);
        libgfx::blit::blit(fb, &app.palette.as_ref().expect("picker rendered above").1, l.palette.x, l.palette.y);
        // A knob marks the hue on the bar, and one the shade in the square.
        knob(fb, l.hue_knob(app.hue), s, node::hsv_to_rgb(app.hue, 255, 255));
        knob(fb, l.shade_knob(app.sat, app.val), s, color);
        framed(fb, l.preview, small, line, rgb(color), edge);
        for (r, text) in [(l.presets_label, "Swatches"), (l.recent_label, "Recent")] {
            draw_label(fb, font.as_mut(), label, text, r.x, clip(r), quiet);
        }
        let swatches = l.presets.iter().enumerate().map(|(i, r)| (*r, node::preset(i))).chain(l.recent.iter().copied().zip(app.recent));
        for (i, (r, swatch)) in swatches.enumerate() {
            let edge = if app.panel.over() == Some(i) { strong } else { edge };
            if color == swatch {
                // The chosen one stands inside a ring, clear of it.
                let by = (l.grid.gap * s / 2).max(line);
                framed(fb, Rect::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by), small + by, by, theme.group.back, accent);
                framed(fb, Rect::new(r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line), small, line, rgb(swatch), edge);
            } else {
                framed(fb, r, small, line, rgb(swatch), edge);
            }
        }
    }
    app.draw_tooltip(fb, theme);
    menu.draw(fb, theme);
    if let Some(picker) = &app.picker { picker.draw(fb, theme); }
    app.draw_modal(fb, theme);
    });
    if app.damage.is_some() { fb.pop_clip(); }
    Ok(())
}
