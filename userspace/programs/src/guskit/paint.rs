//! Retained picker and canvas painting for Gus Kit.
//!
//! The chrome's colours, radii, hairlines, and type sizes are read from the look: bwm's `Look`
//! (`super::chrome`) for the chrome's tones, accent, border line, and type, and the toolkit's
//! `Theme` for its tab strip's tones, radii, and label size. The toolkit draws the tool and size
//! buttons, the popovers' panels, and the tooltip (`super::panel`); the wells, the hue and
//! saturation picker, and the swatches are Gus Kit's own, from the same values.
//!
//! What moves on the image (`super::living`) is drawn into the retained image once for each of its
//! moments, so a frame shows the image as it does any other.
use super::{
    canvas::{materials, shape::Style, textures::{Paint, TEXTURES}}, chrome, cursors::{color_of, overlap, LABEL_SIZE}, draw_label, libgfx, living::{self, stacked, Fills, Kind},
    jiggle::OWN, layout::{LINES, SIZES}, node, panel::{Chosen, Well}, scene::Thing, select, shapes, stroke::Stroke, union, App, CachedFont, Canvas, Clip, Color, MenuBar, Point, Rect, Surface, Text, Theme,
    text::Face, ttf_font::{draw_text, text_width},
};

use libcollab::wire::{Area, DrawOp};

impl App {
    pub(super) fn color(&self) -> [u8; 3] { self.selected_color.unwrap_or_else(|| node::hsv_to_rgb(self.hue, self.sat, self.val)) }
    /// What the tools paint with now.
    pub(super) fn paint(&self) -> Paint { Paint { texture: self.texture, color: self.color() } }
    /// The tool in use, how wide its line is, and the style of its shapes. A texture shows on a line of
    /// some width alone, so a thinner one is as wide as the smallest size, and until somebody chooses a
    /// style, a shape is an outline in a plain color and filled with a texture.
    pub(super) fn chosen(&self) -> Chosen {
        // While something is selected, the palette shows its size and its style.
        if let Some(thing) = self.selected().and_then(|id| self.shown(id)) {
            return Chosen { tool: self.tool, of: thing.tool(), width: thing.look().width.into(), style: select::style(thing) };
        }
        let (tool, width, plain) = (self.tool, self.widths[self.tool], self.texture == 0);
        let style = self.styles[tool].unwrap_or(if plain { Style::Outline } else { Style::Filled });
        let chosen = Chosen { tool, of: tool, width, style };
        if !plain && tool != 6 && chosen.has_width() { Chosen { width: width.max(LINES[0]), ..chosen } } else { chosen }
    }
    /// The user's own stroke through `points`, with the tool, width, style, and color chosen now.
    pub(super) fn stroke_of<'a>(&self, points: &'a [Point]) -> Stroke<'a> {
        let Chosen { tool, width, style, .. } = self.chosen();
        Stroke { tool, width, style, paint: self.paint(), points }
    }
    /// The points of what the user draws now: a stroke, a shape, or a polygon.
    pub(super) fn drawing(&self) -> Option<&[Point]> { self.stroke.as_deref().or_else(|| self.polygon.as_ref().map(|p| p.points())) }
    /// The part of the image that the user's own stroke, polygon, or text in progress takes.
    pub(super) fn stroke_bounds(&self) -> Option<Clip> {
        let size = (self.width, self.height);
        let stroke = self.drawing().and_then(|points| self.stroke_of(points).bounds(size));
        // A polygon's corners have marks round them.
        let marks = self.polygon.iter().flat_map(|p| p.points()).map(|&(x, y)| Clip::new(x - MARK, y - MARK, 2 * MARK + 1, 2 * MARK + 1));
        stroke.into_iter().chain(marks).chain(self.text.as_ref().map(Text::bounds)).reduce(union)
    }
    pub(super) fn stroke_points(&self) -> usize { self.stroke.as_ref().map_or(0, Vec::len) }
    /// What a stroke that had `from` points and only went on since then changed of the image: `None` for
    /// a shape, which changes as a whole.
    pub(super) fn grown(&self, from: usize) -> Option<Clip> {
        let points = self.stroke.as_ref().filter(|points| (1..=points.len()).contains(&from))?;
        let stroke = self.stroke_of(&points[from - 1..]);
        if stroke.freehand() { stroke.bounds((self.width, self.height)) } else { None }
    }
    /// Draw the strokes in progress over the image, which has its first pixel at `(x, y)`, as far as the
    /// frame's damage reaches. A shape can stay open for long, so the pens and the erasers show over all
    /// shapes, whoever holds them. Of each the others' come first, and then the user's own.
    fn draw_strokes(&self, fb: &mut Surface, (x, y): (i32, i32)) {
        let (image, s) = (self.picture(), self.layout.scale);
        let size = image.dimensions();
        let damaged = self.damage.map_or(Clip::new(0, 0, size.0 as i32, size.1 as i32), |d| {
            let (x0, y0) = ((d.x - x).div_euclid(s), (d.y - y).div_euclid(s));
            Clip::new(x0, y0, (d.x + d.w - x).div_euclid(s) + 1 - x0, (d.y + d.h - y).div_euclid(s) + 1 - y0)
        });
        // What a fill reaches can depend on any pixel of the image.
        for (at, paint) in self.strokes().filter(|stroke| stroke.tool == 5 && self.select.lift.is_none()).filter_map(|stroke| Some((*stroke.points.first()?, stroke.paint))) {
            let mut filled = self.canvas().clone();
            filled.act_alone(&DrawOp::Fill { gesture: 0, at, paint: paint.into() });
            let (mut fills, mut moving) = (Fills::default(), Vec::new());
            filled.each_run(Some(image), |run| {
                fills.add(fb, Clip::new(x + run.x as i32 * s, y + run.y as i32 * s, run.width as i32 * s, s), run.color);
                if run.material != 0 { moving.push(run); }
            });
            fills.draw(fb);
            for (kind, parts) in living::parts(moving) { self.living.draw(fb, kind, &parts, (x, y), s); }
        }
        // All others are drawn from their rows.
        let mut sketches = self.living.sketches();
        for (paint, parts) in &self.living.shapes {
            if !paint.is_plain() && kind(*paint).is_none() {
                if let Some(sketch) = sketches.next() { sketch.draw(fb, parts, (x, y), s); }
            } else { self.draw_parts(fb, *paint, parts, (x, y)); }
        }
        let within = (damaged.x.max(0)..(damaged.x + damaged.w).min(size.0 as i32), damaged.y.max(0)..(damaged.y + damaged.h).min(size.1 as i32));
        for (paint, rows) in self.strokes().filter(Stroke::freehand).flat_map(|stroke| stroke.layers(&within)) { self.draw_parts(fb, paint, &stacked(rows), (x, y)); }
    }
    /// Fill parts of the image, which has its first pixel at `(x, y)`, as an area of `paint` is filled.
    fn draw_parts(&self, fb: &mut Surface, paint: Paint, parts: &[Clip], (x, y): (i32, i32)) {
        let s = self.layout.scale;
        if let Some(kind) = kind(paint) { return self.living.draw(fb, kind, parts, (x, y), s); }
        if paint.is_plain() {
            let parts: Vec<Clip> = parts.iter().map(|p| Clip::new(x + p.x * s, y + p.y * s, p.w * s, p.h * s)).collect();
            return shapes::fill_rects(fb, &parts, rgb(paint.color));
        }
        let mut fills = Fills::default();
        for part in parts { living::pattern(fb, &mut fills, paint, *part, (x, y), s); }
        fills.draw(fb);
    }
    /// The part of the image that the window shows.
    fn visible(&self) -> Clip {
        let (l, s, (w, h)) = (&self.layout, self.layout.scale, self.window);
        let (view, image) = (l.view(w as i32, h as i32), l.canvas(self.width, self.height));
        overlap(Clip::new((view.x - image.x).div_euclid(s), (view.y - image.y).div_euclid(s), view.w / s + 2, view.h / s + 2), Clip::new(0, 0, image.w / s, image.h / s))
    }
    /// Mark the corners of the user's polygon, over the image that has its first pixel at `(x, y)`: the
    /// first one lights up when a click would close it.
    fn draw_corners(&self, fb: &mut Surface, (x, y): (i32, i32), accent: Color) {
        let Some(polygon) = &self.polygon else { return };
        let s = self.layout.scale;
        for (i, &(cx, cy)) in polygon.corners().iter().enumerate().rev() {
            let (mut disc, white) = (|r: i32, color| {
                let d = (2 * r + 1) * s;
                libgfx::smooth::disc(fb, x + (cx - r) * s, y + (cy - r) * s, d, color);
            }, Color::rgb(255, 255, 255));
            match i {
                0 if polygon.closes() => { disc(MARK, white); disc(MARK - 1, accent); disc(3, white); }
                0 => { disc(5, white); disc(4, accent); disc(2, white); }
                _ => { disc(3, white); disc(2, accent); }
            }
        }
    }
    /// The part of the image that the selected thing's box, its handles, and the marks on its points take.
    pub(super) fn marks_bounds(&self) -> Option<Clip> {
        let (thing, frame) = self.in_frame()?;
        let r = select::HANDLE + 2;
        let points = thing.points().unwrap_or_default().into_iter().map(|(x, y)| Clip::new(x - r, y - r, 2 * r + 1, 2 * r + 1));
        let corner = self.canvas().picture();
        let all = points.fold(Clip::new(frame.x - r, frame.y - r, frame.w + 2 * r, frame.h + 2 * r), union);
        Some(Clip::new(all.x - corner.x, all.y - corner.y, all.w, all.h))
    }
    /// The selected thing as the window shows it, and its box.
    pub(super) fn in_frame(&self) -> Option<(&Thing, Area)> {
        let thing = self.shown(self.selected()?)?;
        Some((thing, select::frame(thing, self.canvas().picture())))
    }
    /// Draw the box round the selected thing, its handles, and the marks on its points, over the image that has its
    /// first pixel at `(x, y)`. Each lies between a dark and a white edge, to show on any color.
    fn draw_selection(&self, fb: &mut Surface, (x, y): (i32, i32), accent: Color) {
        let Some((thing, f)) = self.in_frame() else { return };
        let (s, corner) = (self.layout.scale, self.canvas().picture());
        let (x, y) = (x - corner.x * s, y - corner.y * s);
        let (dark, white) = (Color::rgb(40, 40, 40), Color::rgb(255, 255, 255));
        for (by, wide, color) in [(1, 3, white), (0, 1, accent)] {
            let (left, top, w, h) = (f.x - by, f.y - by, f.w + 2 * by, f.h + 2 * by);
            for r in [Clip::new(left, top, w, wide), Clip::new(left, top + h - wide, w, wide), Clip::new(left, top + wide, wide, h - 2 * wide), Clip::new(left + w - wide, top + wide, wide, h - 2 * wide)] {
                shapes::fill_rect(fb, x + r.x * s, y + r.y * s, r.w * s, r.h * s, color);
            }
        }
        let grip = self.select.grip();
        let mut mark = |(cx, cy): Point, reach: i32, round: bool, held: bool| {
            for (by, color) in [(0, dark), (1, white), (if held { 5 } else { 3 }, accent)] {
                let (r, side) = (reach - by, (2 * (reach - by) + 1) * s);
                let (left, top) = (x + (cx - r) * s, y + (cy - r) * s);
                if round { libgfx::smooth::disc(fb, left, top, side, color); } else { libgfx::smooth::rounded_rect(fb, left, top, side, side, (4 - by / 2).max(1) * s, color); }
            }
        };
        for (at, of) in select::handles(thing, f) { mark(at, select::HANDLE, false, grip == Some(of)); }
        for (i, at) in thing.points().unwrap_or_default().into_iter().enumerate() { mark(at, select::POINT, true, grip == Some(select::Grip::Point(i))); }
    }
    /// Draw what shows that a text is being written: the frame round it, what is selected, and the
    /// caret, over the image that has its first pixel at `(x, y)`.
    fn draw_text_marks(&self, fb: &mut Surface, (x, y): (i32, i32), accent: Color) {
        let Some(text) = &self.text else { return };
        let s = self.layout.scale;
        let place = |r: Clip| Clip::new(x + r.x * s, y + r.y * s, r.w * s, r.h * s);
        for r in text.selected() { let r = place(r); shapes::shade(fb, r.x, r.y, r.w, r.h, accent, 96); }
        // Each line lies between two white ones, to show on any color.
        let f = text.frame();
        let white = Color::rgb(255, 255, 255);
        for (r, color) in [(Clip::new(f.x - 1, f.y - 1, f.w + 2, f.h + 2), white), (Clip::new(f.x + 1, f.y + 1, f.w - 2, f.h - 2), white), (f, accent)] {
            let r = place(r);
            for r in [Clip::new(r.x, r.y, r.w, s), Clip::new(r.x, r.y + r.h - s, r.w, s), Clip::new(r.x, r.y, s, r.h), Clip::new(r.x + r.w - s, r.y, s, r.h)] {
                shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color);
            }
        }
        if let Some(c) = text.caret() {
            let r = place(c);
            shapes::fill_rect(fb, r.x - s, r.y, r.w + 2 * s, r.h, white);
            shapes::fill_rect(fb, r.x, r.y, r.w, r.h, Color::rgb(0, 0, 0));
        }
    }
    /// The strokes in progress: the others', and then the user's own.
    fn strokes(&self) -> impl Iterator<Item = Stroke<'_>> { self.cursors.strokes().chain(self.drawing().map(|points| self.stroke_of(points))) }
    /// The parts of the window that change by themselves: what moves on the image, in the strokes in
    /// progress, and among the open textures.
    pub(super) fn moving(&self) -> Vec<Clip> {
        let (w, h) = self.window;
        let (l, size) = (&self.layout, self.picture().dimensions());
        let view = clip(l.view(w as i32, h as i32));
        let strokes = self.strokes().filter(|s| s.tool != 6 && kind(s.paint).is_some()).filter_map(|s| s.bounds(size));
        let image = self.living.areas().iter().copied().chain(strokes).map(|r| overlap(clip(l.canvas_part(r.x, r.y, r.w, r.h)), view));
        let swatches = self.panel.shows(Well::Texture).then(|| (0..TEXTURES.len()).filter(|&i| kind(self.swatch(i)).is_some()).map(|i| clip(l.textures[i])));
        image.chain(swatches.into_iter().flatten()).filter(|r| !r.is_empty()).collect()
    }
    /// A texture's swatch: the texture in the color chosen.
    fn swatch(&self, i: usize) -> Paint { Paint { texture: i as u8, color: self.color() } }
    /// Have the pictures ready that this frame copies: what moves in the image, and what the
    /// strokes in progress and the open textures paint with; and the shapes in progress themselves.
    fn prepare_living(&mut self, changed: bool) -> Result<(), String> {
        let canvas = self.picture().clone();
        let moves = self.living.follow(&canvas);
        let size = canvas.dimensions();
        let mut kinds = Vec::new();
        // A swatch shows a material as it is round the canvas's first pixel, and the well is as large.
        let (well, swatch, s) = (self.layout.texture_well, self.layout.textures[0], self.layout.scale);
        let swatch = Clip::new(0, 0, well.w.max(swatch.w) / s + 1, well.h.max(swatch.h) / s + 1);
        for stroke in self.strokes().filter(|s| s.tool != 6) {
            if let Some(kind) = kind(stroke.paint) { kinds.extend(stroke.bounds(size).map(|part| (kind, part))); }
        }
        if self.panel.shows(Well::Texture) { kinds.extend((0..TEXTURES.len()).filter_map(|i| Some((kind(self.swatch(i))?, swatch)))); }
        // The well shows the texture chosen, still.
        kinds.extend(kind(self.paint()).map(|kind| (kind, swatch)));
        self.living.keep(&kinds.iter().map(|(kind, _)| *kind).collect::<Vec<_>>());
        let mut living = std::mem::take(&mut self.living);
        let ready = living.prepare_shapes(self.strokes().filter(Stroke::is_shape), self.visible(), size, s);
        self.living = living;
        ready?;
        if moves && (changed || self.shown != self.living.frame()) {
            if let Some((_, picture)) = &mut self.canvas_surface { self.living.draw_canvas(picture)?; }
            self.shown = self.living.frame();
        }
        for (kind, part) in kinds { self.living.prepare(kind, &[part], s, false)?; }
        if let Some((_, picture)) = &self.canvas_surface { self.jiggle.prepare(picture, &mut self.living)?; }
        Ok(())
    }
}
/// How far a mark on a polygon's corner reaches, in the image's pixels.
const MARK: i32 = 7;
/// The kind of a paint that moves.
fn kind(paint: Paint) -> Option<Kind> {
    let material = paint.material();
    (material != 0).then(|| (material, materials::base(material, paint.color), (0, 0)))
}
/// The color that a texture's swatch lies on, which its smooth corners show.
fn ground(paint: Paint) -> [u8; 3] { kind(paint).map_or(paint.color, |(_, base, _)| base) }
/// A rectangle with round corners that shows a texture, pixel for pixel as the image would.
fn textured(fb: &mut Surface, app: &App, r: Rect, radius: i32, paint: Paint, s: i32) {
    if paint.texture == 0 { return; }
    let parts = living::rounded(r.w / s, r.h / s, radius / s);
    match kind(paint) {
        Some(kind) => app.living.draw(fb, kind, &parts, (r.x, r.y), s),
        None => {
            let mut fills = Fills::default();
            for part in parts { living::pattern(fb, &mut fills, paint, part, (r.x, r.y), s); }
            fills.draw(fb);
        }
    }
}

/// A font's name, written in it, in the middle of `r`.
fn draw_name(fb: &mut Surface, face: &Face, r: Rect, color: Color) { draw_word(fb, face, face.name, r, r.h * 5 / 8, color); }
/// A word in the middle of `r`, in letters of `size` device pixels or as much smaller as fit.
fn draw_word(fb: &mut Surface, face: &Face, word: &str, r: Rect, size: i32, color: Color) {
    let (mut font, room) = (face.drawn.borrow_mut(), r.w * 9 / 10);
    let wide = text_width(&mut font, word, size as f32).max(1);
    let size = if wide > room { (size * room / wide).max(1) } else { size } as f32;
    let (wide, m) = (text_width(&mut font, word, size), font.metrics(size));
    // The capitals' middle, which is higher than that of the whole line.
    let baseline = r.y + r.h / 2 + (size * 0.35) as i32;
    fb.push_clip(clip(r));
    draw_text(fb, &mut font, word, r.x + (r.w - wide) / 2, baseline - m.ascender as i32, size, color);
    fb.pop_clip();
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
    let canvas = app.picture();
    // Join's provisional document can differ from the view until sync completes.
    // Cache exactly the document that content_damage tracks: a larger surface
    // would blit an untracked zero-filled tail into the window's buffer pool.
    let (width, height) = canvas.dimensions();
    if cached.as_ref().is_some_and(|(_,surface)|surface.width()!=width || surface.height()!=height) { cached=None; }
    let draw = |surface: &mut Surface, previous: Option<&Canvas>| surface.batch(|fb| {
        let mut fills = Fills::default();
        let changed = canvas.each_run(previous, |run| fills.add(fb, Clip::new(run.x as i32, run.y as i32, run.width as i32, 1), run.color));
        fills.draw(fb);
        changed
    });
    let mut changed = true;
    if let Some((previous, surface)) = &mut cached {
        changed = draw(surface, Some(previous));
        if changed {
            surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
            previous.clone_from(canvas);
        }
    } else {
        let mut surface = Surface::new(width, height, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("canvas surface: {e}"))?;
        draw(&mut surface, None);
        surface.wait().map_err(|e| format!("canvas rendering: {e}"))?;
        cached = Some((canvas.clone(), surface));
    }
    app.canvas_surface=cached;
    app.prepare_living(changed)?;
    let color = app.color();
    // The palette's controls change only with a choice: retain them, as the picker is, so a
    // frame copies them once rather than drawing each button again.
    let c = l.controls();
    let chosen = app.chosen();
    let key = app.panel.controls(chosen, app.paint());
    if app.controls.as_ref().is_none_or(|(k, surface)| *k != key || surface.width() != c.w as usize || surface.height() != c.h as usize) {
        let mut surface = Surface::new(c.w as usize, c.h as usize, libgfx::surface::Format::BGRX)
            .map_err(|e| format!("palette surface: {e}"))?;
        let at = |r: Rect| Rect::new(r.x - c.x, r.y - c.y, r.w, r.h);
        surface.batch(|fb| {
            fb.clear(side);
            let sizes = match key.letters {
                Some((_, size)) => format!("Letters, {}", SIZES[size]),
                None if chosen.has_width() => format!("Size {}", chosen.width),
                None => "Size".into(),
            };
            let styles = if chosen.has_styles() { "Shape" } else { "" };
            for (r, text) in [(l.tools_header, "Tools"), (l.sizes_header, &sizes), (l.colors_header, "Color"), (l.textures_header, "Texture"), (l.styles_header, styles)] {
                let r = at(r);
                draw_label(fb, font.as_mut(), label, text, r.x, clip(r), quiet);
            }
            app.draw_controls(fb, theme);
            let edge = |well| match key.well(well) { (true, _) => accent, (_, true) => strong, _ => edge };
            framed(fb, at(l.well), radius, line, rgb(color), edge(Well::Color));
            if let Some((face, _)) = key.letters {
                let r = at(l.letters_well);
                framed(fb, r, radius, line, theme.group.back, edge(Well::Letters));
                if let Some(face) = app.faces.list().get(face) { draw_name(fb, face, r, strong); }
            }
            let r = at(l.texture_well);
            framed(fb, r, radius, line, rgb(ground(app.paint())), edge(Well::Texture));
            textured(fb, app, r.inset(line), radius - line, app.paint(), s);
        });
        surface.wait().map_err(|e| format!("palette rendering: {e}"))?;
        app.controls = Some((key, surface));
    }
    // The frame's parts: the damage of what happened, or more than one when something moves.
    let mut frames: Vec<Option<Clip>> = std::mem::take(&mut app.living.frames).into_iter().map(Some).collect();
    if frames.is_empty() { frames.push(app.damage); }
    fb.batch(|fb| for damage in frames {
    app.damage = damage;
    if let Some(damage) = damage { fb.push_clip(damage); }
    let seen = |r: Rect| damage.is_none_or(|d| !overlap(clip(r), d).is_empty());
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
    app.jiggle.draw(fb, (r.x, r.y), s, std::time::Instant::now(), |owner| if owner == OWN { accent } else { rgb(color_of(owner)) });
    app.draw_strokes(fb, (r.x, r.y));
    app.draw_selection(fb, (r.x, r.y), accent);
    app.draw_text_marks(fb, (r.x, r.y), accent);
    app.draw_corners(fb, (r.x, r.y), accent);
    app.cursors.draw(fb, app.picture(), |fb, name, x, row, color| { draw_label(fb, font.as_mut(), LABEL_SIZE, name, x, row, color); });
    fb.pop_clip();
    app.draw_bars(fb, theme);
    // The status row names the image, then says what last happened to it.
    let r = l.status;
    if seen(r) {
    let name = app.file.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled".into(), |n| n.to_string_lossy().into_owned());
    let name = app.fit_name(font.as_mut(), body, &name, theme);
    let name_w = draw_label(fb, font.as_mut(), body, &name, r.x, clip(r), strong);
    app.draw_status(fb, name_w, theme);
    }
    if app.panel.is_open() { app.draw_popover(fb, theme); }
    // One of the swatches: a rounded box round what `fill` draws in it, and the chosen one inside a
    // ring, clear of it.
    let swatch = |fb: &mut Surface, r: Rect, c: [u8; 3], (chosen, over): (bool, bool), fill: &dyn Fn(&mut Surface, Rect)| {
        let edge = if over { strong } else { edge };
        let inner = if chosen {
            let by = (l.grid.gap * s / 2).max(line);
            framed(fb, Rect::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by), small + by, by, theme.group.back, accent);
            r.inset(line)
        } else { r };
        framed(fb, inner, small, line, rgb(c), edge);
        fill(fb, inner.inset(line));
    };
    if app.panel.shows(Well::Texture) {
        for (i, r) in l.textures.into_iter().enumerate().filter(|(_, r)| seen(*r)) {
            let paint = app.swatch(i);
            swatch(fb, r, ground(paint), (i == usize::from(app.texture), app.panel.over() == Some(i)), &|fb, r| textured(fb, app, r, small - line, paint, s));
        }
    }
    if app.panel.shows(Well::Letters) {
        let marks = |i: usize, chosen: usize, r: Rect| (i == chosen, r, app.panel.over());
        for (i, (face, r)) in app.faces.list().iter().zip(l.fonts).enumerate().filter(|(_, (_, r))| seen(*r)) {
            let (chosen, r, over) = marks(i, app.font, r);
            swatch(fb, r, [255; 3], (chosen, over == Some(i)), &|fb, r| draw_name(fb, face, r, Color::rgb(0, 0, 0)));
        }
        // Each size is a letter of the font chosen, the larger the larger, as far as the button is.
        for (i, r) in l.letters.into_iter().enumerate().filter(|(_, r)| seen(*r)) {
            let (chosen, r, over) = marks(i, app.letters, r);
            let size = (12 + 3 * i as i32) * s;
            swatch(fb, r, [255; 3], (chosen, over == Some(l.fonts.len() + i)), &|fb, r| if let Some(face) = app.faces.list().get(app.font) { draw_word(fb, face, "A", r, size, Color::rgb(0, 0, 0)); });
        }
    }
    if app.panel.shows(Well::Color) {
        libgfx::blit::blit(fb, &app.palette.as_ref().expect("picker rendered above").1, l.palette.x, l.palette.y);
        // A knob marks the hue on the bar, and one the shade in the square.
        knob(fb, l.hue_knob(app.hue), s, node::hsv_to_rgb(app.hue, 255, 255));
        knob(fb, l.shade_knob(app.sat, app.val), s, color);
        framed(fb, l.preview, small, line, rgb(color), edge);
        for (r, text) in [(l.presets_label, "Swatches"), (l.recent_label, "Recent")] {
            draw_label(fb, font.as_mut(), label, text, r.x, clip(r), quiet);
        }
        let swatches = l.presets.iter().enumerate().map(|(i, r)| (*r, node::preset(i))).chain(l.recent.iter().copied().zip(app.recent));
        for (i, (r, c)) in swatches.enumerate() { swatch(fb, r, c, (color == c, app.panel.over() == Some(i)), &|_, _| {}); }
    }
    // The dot that the line leaves, as large as on the image, on a card of the paper's white.
    if app.panel.sizing(chosen) && seen(l.size_card) {
        let (r, width, paint) = (l.size_card, chosen.width, app.paint());
        framed(fb, r, radius, line, Color::rgb(255, 255, 255), edge);
        let (d, color) = (width * s, if app.tool == 6 { [255; 3] } else { ground(paint) });
        let dot = |fb: &mut Surface, d: i32, color| libgfx::smooth::disc(fb, r.x + (r.w - d) / 2, r.y + (r.h - d) / 2, d, color);
        // White on white has a hairline round it.
        if color.iter().all(|&c| c > 224) { dot(fb, d + 2 * line, edge); }
        dot(fb, d, rgb(color));
    }
    app.draw_tooltip(fb, theme);
    menu.draw(fb, theme);
    if let Some(picker) = &app.picker { picker.draw(fb, theme); }
    app.draw_modal(fb, theme);
    if damage.is_some() { fb.pop_clip(); }
    });
    app.select.marked = app.marks_bounds();
    Ok(())
}
