//! Retained picker and canvas painting for Gus Kit.
//!
//! The chrome's colours, radii, hairlines, and type sizes are read from the look: bwm's `Look`
//! (`super::chrome`) for the chrome's tones, accent, border line, and type, and the toolkit's
//! `Theme` for its tab strip's tones, radii, and label size. libbui has no icon, swatch, or
//! popover widget yet, so Gus Kit draws those itself from the same values.
use super::{
    chrome, draw_label, layout, libgfx, node, session_dialog, shapes, App, CachedFont, Canvas, Clip,
    Color, MenuBar, Point, Radius, Rect, Surface, Theme, LABELS,
};

impl App {
    pub(super) fn color(&self) -> [u8; 3] { self.selected_color.unwrap_or_else(|| node::hsv_to_rgb(self.hue, self.sat, self.val)) }
    pub(super) fn stroke_bounds(&self) -> Option<Clip> {
        let points = self.stroke.as_ref()?;
        let &(x, y) = points.first()?;
        // Fill can reach the whole connected component. Circle is centred on
        // the press; the L1 radius conservatively bounds its Euclidean radius.
        if self.tool == 5 { return Some(Clip::new(0, 0, self.width as i32, self.height as i32)); }
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
        for &(x, y) in points { x0=x0.min(x); y0=y0.min(y); x1=x1.max(x); y1=y1.max(y); }
        if self.tool == 4 {
            let &(last_x, last_y) = points.last()?;
            let radius = (last_x-x).abs() + (last_y-y).abs();
            (x0,y0,x1,y1)=(x-radius,y-radius,x+radius,y+radius);
        }
        let radius = if matches!(self.tool, 1 | 6) { layout::BRUSH_RADII[self.size] } else { 0 };
        x0=(x0-radius).max(0); y0=(y0-radius).max(0);
        x1=(x1+radius+1).min(self.width as i32); y1=(y1+radius+1).min(self.height as i32);
        (x1>x0 && y1>y0).then_some(Clip::new(x0,y0,x1-x0,y1-y0))
    }
    pub(super) fn draw_stroke(&self, image: &mut Canvas, points: &[Point]) {
        let Some(&last) = points.last() else { return };
        let color = self.color();
        let radius = match self.size { 0 => Radius::Small, 1 => Radius::Medium, _ => Radius::Large };
        match self.tool {
            0 => image.pencil(points, color), 1 => image.brush(points, radius, color),
            2 => image.line(points[0], last, color), 3 => image.rectangle(points[0], last, color),
            4 => image.circle(points[0], last, color), 5 => image.fill(points[0], color),
            _ => image.erase(points, radius),
        }
    }
}

fn rgb(c: [u8; 3]) -> Color { Color::rgb(c[0], c[1], c[2]) }
fn clip(r: Rect) -> Clip { Clip::new(r.x, r.y, r.w, r.h) }

/// A rounded box `line` pixels inside a hairline of `edge`.
fn framed(fb: &mut Surface, r: Rect, radius: i32, line: i32, fill: Color, edge: Color) {
    libgfx::smooth::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, edge);
    libgfx::smooth::rounded_rect(fb, r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line, (radius - line).max(0), fill);
}

/// A stroke `w` pixels wide from one point to another, as square stamps along its line.
fn stroke(fb: &mut Surface, (x0, y0): (i32, i32), (x1, y1): (i32, i32), w: i32, c: Color) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let (x, y) = (x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps);
        shapes::fill_rect(fb, x - w / 2, y - w / 2, w, w, c);
    }
}

/// A tool's icon, drawn on a sixteen-unit grid in its square.
fn icon(fb: &mut Surface, tool: usize, r: Rect, ink: Color, back: Color) {
    let u = (r.w / 16).max(1);
    let p = |x: i32, y: i32| (r.x + x * u, r.y + y * u);
    match tool {
        // Pen: a slanted barrel and its point.
        0 => { stroke(fb, p(5, 11), p(12, 4), 3 * u, ink); stroke(fb, p(2, 14), p(4, 12), u, ink); }
        // Brush: a handle and a round head of bristles.
        1 => { stroke(fb, p(8, 8), p(14, 2), u, ink); let (x, y) = p(2, 7); libgfx::smooth::disc(fb, x, y, 7 * u, ink); }
        2 => stroke(fb, p(2, 14), p(14, 2), u, ink),
        3 => { let (x, y) = p(2, 4); framed(fb, Rect::new(x, y, 12 * u, 9 * u), 0, u, back, ink); }
        // Ellipse: a ring.
        4 => { let (x, y) = p(2, 2); libgfx::smooth::disc(fb, x, y, 12 * u, ink); libgfx::smooth::disc(fb, x + u, y + u, 10 * u, back); }
        // Fill: a full pail and the drop it pours.
        5 => {
            let (x, y) = p(2, 6); framed(fb, Rect::new(x, y, 9 * u, 8 * u), u, u, ink, ink);
            stroke(fb, p(3, 6), p(6, 2), u, ink); stroke(fb, p(6, 2), p(10, 6), u, ink);
            let (x, y) = p(12, 9); libgfx::smooth::disc(fb, x, y, 3 * u, ink);
        }
        // Eraser: a block with its rubber end.
        _ => {
            let (x, y) = p(1, 5); framed(fb, Rect::new(x, y, 14 * u, 7 * u), u, u, back, ink);
            let (x, y) = p(2, 6); shapes::fill_rect(fb, x, y, 5 * u, 5 * u, ink);
        }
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
    let raised = rgb(look.focused.title_top);
    let edge = rgb(look.focused.border);
    let accent = rgb(look.accent);
    let (on, on_fill, idle) = (rgb(look.button_focused.text), look.button_focused.fill.map_or(raised, rgb), rgb(look.button_idle.text));
    let (strong, quiet) = (rgb(look.focused.title_text), theme.strip.text);
    // Input acknowledgments wait for this frame. Retain the hue-dependent picker
    // on the GPU so unchanged input redraws only copy its pixels.
    if app.palette.as_ref().is_none_or(|(hue, surface)| *hue != app.hue || surface.width() != l.palette.w as usize || surface.height() != l.palette.h as usize) {
        let mut palette = Surface::new(l.palette.w as usize, l.palette.h as usize, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("picker surface: {e}"))?;
        palette.batch(|fb| {
            fb.clear(raised);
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
    // frame copies them once rather than drawing each icon, disc and swatch again.
    let c = l.controls();
    let key = (app.tool, app.size, color, app.selected_color, app.recent, app.color_open);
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
            for (i, text) in LABELS.iter().enumerate() {
                let (r, icon_at, chosen) = (at(l.tools[i]), at(l.tool_icons[i]), i == app.tool);
                let back = if chosen { on_fill } else { side };
                if chosen { libgfx::smooth::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, on_fill); }
                icon(fb, i, icon_at, if chosen { accent } else { idle }, back);
                let x = icon_at.x + icon_at.w + l.grid.step * s;
                draw_label(fb, font.as_mut(), body, core::str::from_utf8(text).unwrap(), x, clip(r), if chosen { on } else { idle });
            }
            // Each size shows the disc its brush and eraser paint, at the image's scale.
            for (i, &brush) in layout::BRUSH_RADII.iter().enumerate() {
                let (r, chosen) = (at(l.sizes[i]), i == app.size);
                if chosen { libgfx::smooth::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, on_fill); }
                let d = (2 * brush + 1) * s;
                libgfx::smooth::disc(fb, r.x + (r.w - d) / 2, r.y + (r.h - d) / 2, d, if chosen { accent } else { idle });
            }
            framed(fb, at(l.well), radius, line, rgb(color), if app.color_open { accent } else { edge });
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
    // An image larger than the window's view of it still keeps the content inset.
    let view = l.view(fb.width() as i32, fb.height() as i32);
    let r = l.canvas(app.width, app.height);
    // The frame follows the image drawn, which a join's provisional document can make differ
    // from the view's size until its sync completes.
    let (w, h) = (width as i32 * l.scale, height as i32 * l.scale);
    let shown = Rect::new(r.x, r.y, w.min(view.w), h.min(view.h));
    // The frame: four hairlines round the part of the image the view shows.
    if shown.w > 0 && shown.h > 0 {
        let (x, y, w, h) = (shown.x - line, shown.y - line, shown.w + 2 * line, shown.h + 2 * line);
        for (x, y, w, h) in [(x, y, w, line), (x, y + h - line, w, line), (x, y, line, h), (x + w - line, y, line, h)] { shapes::fill_rect(fb, x, y, w, h, edge); }
    }
    fb.push_clip(clip(view));
    libgfx::blit::blit_scaled(fb, &app.canvas_surface.as_ref().expect("canvas rendered above").1, r.x, r.y, l.scale);
    if let Some(bounds) = app.stroke_bounds() {
        let mut patch = app.canvas().region(bounds.x as usize, bounds.y as usize, bounds.w as usize, bounds.h as usize);
        let points: Vec<_> = app.stroke.as_ref().expect("preview bounds require a stroke").iter()
            .map(|&(x,y)| (x-bounds.x,y-bounds.y)).collect();
        app.draw_stroke(&mut patch, &points);
        patch.render_runs(|x,y,width,c| shapes::fill_rect(fb,
            r.x+(bounds.x+x as i32)*l.scale,r.y+(bounds.y+y as i32)*l.scale,width as i32*l.scale,l.scale,rgb(c)));
    }
    fb.pop_clip();
    // The status line names the image, then says what last happened to it.
    let r = l.status;
    let name = app.file.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled".into(), |n| n.to_string_lossy().into_owned());
    let x = draw_label(fb, font.as_mut(), body, &name, r.x, clip(r), strong);
    if !app.status().is_empty() { draw_label(fb, font.as_mut(), body, app.status(), r.x + x + 2 * l.grid.step * s, clip(r), quiet); }
    if app.color_open {
        framed(fb, l.popover, radius, line, raised, edge);
        libgfx::blit::blit(fb, &app.palette.as_ref().expect("picker rendered above").1, l.palette.x, l.palette.y);
        // A dot under the bar marks the chosen hue; the preview shows the colour chosen.
        let d = l.grid.gap * s;
        let x = l.hue.x + i32::from(app.hue) * l.hue.w / 360;
        libgfx::smooth::disc(fb, x - d / 2, l.hue.y + l.hue.h + line, d, strong);
        framed(fb, l.preview, small, line, rgb(color), edge);
        for (r, text) in [(l.presets_label, "Swatches"), (l.recent_label, "Recent")] {
            draw_label(fb, font.as_mut(), label, text, r.x, clip(r), quiet);
        }
        let swatches = l.presets.iter().enumerate().map(|(i, r)| (*r, node::preset(i))).chain(l.recent.iter().copied().zip(app.recent));
        for (r, swatch) in swatches {
            let chosen = app.selected_color == Some(swatch);
            framed(fb, r, small, line, rgb(swatch), if chosen { accent } else { edge });
        }
    }
    menu.draw(fb, theme);
    if let Some(picker) = &app.picker { picker.draw(fb, theme); }
    if let Some(dialog) = &app.session_dialog {
        framed(fb, l.session, radius, line, raised, edge);
        let title = if dialog.mode == session_dialog::Mode::Host { "Host Session" } else { "Join Session" };
        let r = l.session_title;
        draw_label(fb, font.as_mut(), body, title, r.x, clip(r), strong);
        if dialog.mode == session_dialog::Mode::Join {
            let r = l.address_label;
            draw_label(fb, font.as_mut(), label, "Address", r.x, clip(r), quiet);
            dialog.address.draw(fb, theme);
        }
        let r = l.name_label;
        draw_label(fb, font.as_mut(), label, "Name", r.x, clip(r), quiet);
        dialog.name.draw(fb, theme);
        let status = if dialog.model.status().is_empty() { app.message.as_str() } else { dialog.model.status() };
        let r = l.session_status;
        draw_label(fb, font.as_mut(), label, status, r.x, clip(r), quiet);
    }
    if app.confirm {
        framed(fb, l.confirm, radius, line, raised, edge);
        let r = l.confirm_label;
        draw_label(fb, font.as_mut(), body, "Discard changes? D: discard  Esc: cancel", r.x, clip(r), strong);
    }
    });
    if app.damage.is_some() { fb.pop_clip(); }
    Ok(())
}
