//! Retained picker and canvas painting for Gus Kit.
use super::{
    draw_label, libgfx, node, session_dialog, shapes, App, CachedFont, Canvas, Clip, Color,
    MenuBar, Point, Radius, Surface, Theme, LABELS,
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
        let radius = if matches!(self.tool, 1 | 6) { [2,5,10][self.size] } else { 0 };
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

pub(super) fn render(fb: &mut Surface, app: &mut App, menu: &MenuBar, font: &mut Option<CachedFont>, font_size: f32) -> Result<(), String> {
    let l = app.layout;
    let theme = Theme::active();
    let colors = &theme.paint;
    // Input acknowledgments wait for this frame. Retain the hue-dependent picker
    // on the GPU so unchanged input redraws only copy its pixels.
    if app.palette.as_ref().is_none_or(|(hue, surface)| *hue != app.hue || surface.width() != l.palette.w as usize || surface.height() != l.palette.h as usize) {
        let mut palette = Surface::new(l.palette.w as usize, l.palette.h as usize, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("picker surface: {e}"))?;
        palette.batch(|fb| {
            fb.clear(colors.back);
            for x in 0..l.hue.w { let c = node::hsv_to_rgb(l.hue_at(l.hue.x + x), 255, 255); shapes::fill_rect(fb, x, l.hue.y - l.palette.y, 1, l.hue.h, Color::rgb(c[0], c[1], c[2])); }
            for y in 0..l.sv.h { for x in 0..l.sv.w { let (s,v) = l.sv_at(l.sv.x + x, l.sv.y + y); let c = node::hsv_to_rgb(app.hue,s,v); fb.put_pixel(x as usize, (y + l.sv.y - l.palette.y) as usize, Color::rgb(c[0],c[1],c[2])); } }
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
            shapes::fill_rect(fb, x as i32, y as i32, width as i32, 1, Color::rgb(c[0], c[1], c[2]))));
        if changed {
            surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
            previous.clone_from(canvas);
        }
    } else {
        let mut surface = Surface::new(width, height, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("canvas surface: {e}"))?;
        surface.batch(|fb| canvas.render_runs(|x, y, width, c|
            shapes::fill_rect(fb, x as i32, y as i32, width as i32, 1, Color::rgb(c[0], c[1], c[2]))));
        surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
        cached = Some((canvas.clone(), surface));
    }
    app.canvas_surface=cached;
    if let Some(damage) = app.damage { fb.push_clip(damage); }
    fb.batch(|fb| {
    fb.clear(colors.back);
    for (i, label) in LABELS.iter().enumerate() {
        let r = l.tools[i];
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, if i == app.tool { colors.tool_active } else { colors.tool });
        draw_label(fb, font.as_mut(), font_size, core::str::from_utf8(label).unwrap(), l.tool_text[i].0, l.tool_text[i].1, Clip::new(r.x,r.y,r.w,r.h));
    }
    for (i, label) in [b"S", b"M", b"L"].iter().enumerate() {
        let r = l.sizes[i];
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, if i == app.size { colors.tool_active } else { colors.tool });
        draw_label(fb, font.as_mut(), font_size, core::str::from_utf8(*label).unwrap(), l.size_text[i].0, l.size_text[i].1, Clip::new(r.x,r.y,r.w,r.h));
    }
    libgfx::blit::blit(fb, &app.palette.as_ref().expect("picker rendered above").1, l.palette.x, l.palette.y);
    let r = l.recent_label;
    draw_label(fb, font.as_mut(), font_size, "Recent:", l.recent_text.0, l.recent_text.1, Clip::new(r.x,r.y,r.w,r.h));
    for (r, c) in l.recent.iter().zip(&app.recent) { shapes::fill_rect(fb, r.x, r.y, r.w, r.h, Color::rgb(c[0], c[1], c[2])); }
    // An image larger than the window's view of it still keeps the content inset.
    let r = l.view(fb.width() as i32, fb.height() as i32);
    fb.push_clip(Clip::new(r.x, r.y, r.w, r.h));
    let r = l.canvas(app.width, app.height);
    libgfx::blit::blit_scaled(fb, &app.canvas_surface.as_ref().expect("canvas rendered above").1, r.x, r.y, l.scale);
    if let Some(bounds) = app.stroke_bounds() {
        let mut patch = app.canvas().region(bounds.x as usize, bounds.y as usize, bounds.w as usize, bounds.h as usize);
        let points: Vec<_> = app.stroke.as_ref().expect("preview bounds require a stroke").iter()
            .map(|&(x,y)| (x-bounds.x,y-bounds.y)).collect();
        app.draw_stroke(&mut patch, &points);
        patch.render_runs(|x,y,width,c| shapes::fill_rect(fb,
            r.x+(bounds.x+x as i32)*l.scale,r.y+(bounds.y+y as i32)*l.scale,width as i32*l.scale,l.scale,Color::rgb(c[0],c[1],c[2])));
    }
    fb.pop_clip();
    menu.draw(fb, theme);
    let r = l.status;
    if !app.status().is_empty() { draw_label(fb, font.as_mut(), font_size, app.status(), r.x, r.y, Clip::new(r.x,r.y,r.w,r.h)); }
    if let Some(picker) = &app.picker { picker.draw(fb, theme); }
    if let Some(dialog) = &app.session_dialog {
        let r = l.session;
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, theme.panel_bg);
        let title = if dialog.mode == session_dialog::Mode::Host { "Host Session" } else { "Join Session" };
        let r = l.session_title;
        draw_label(fb, font.as_mut(), font_size, title, r.x, r.y, Clip::new(r.x,r.y,r.w,r.h));
        if dialog.mode == session_dialog::Mode::Join {
            let r = l.address_label;
            draw_label(fb, font.as_mut(), font_size, "Address", r.x, r.y, Clip::new(r.x,r.y,r.w,r.h));
            dialog.address.draw(fb, theme);
        }
        let r = l.name_label;
        draw_label(fb, font.as_mut(), font_size, "Name", r.x, r.y, Clip::new(r.x,r.y,r.w,r.h));
        dialog.name.draw(fb, theme);
        let status = if dialog.model.status().is_empty() { app.message.as_str() } else { dialog.model.status() };
        let r = l.session_status;
        draw_label(fb, font.as_mut(), font_size, status, r.x, r.y, Clip::new(r.x,r.y,r.w,r.h));
    }
    if app.confirm {
        let r = l.confirm;
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, colors.confirm_back);
        let r = l.confirm_label;
        draw_label(fb, font.as_mut(), font_size, "Discard changes? D: discard  Esc: cancel", r.x, r.y, Clip::new(r.x,r.y,r.w,r.h));
    }
    });
    if app.damage.is_some() { fb.pop_clip(); }
    Ok(())
}
