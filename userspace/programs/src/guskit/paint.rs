//! Retained picker and canvas painting for Gus Kit.
//!
//! The chrome's colours, radii, hairlines, and type sizes are read from the look: bwm's `Look`
//! (`super::chrome`) for the chrome's tones, accent, border line, and type, and the toolkit's
//! `Theme` for its tab strip's tones, radii, and label size. The toolkit draws the tool and size
//! buttons, the popovers' panels, and the tooltip (`super::panel`); the wells, the hue and
//! saturation picker, and the swatches are Gus Kit's own, from the same values.
//!
//! The drawing itself is on the screen that `super::screen` keeps. What is being drawn goes over it there, and the marks,
//! the pointers, and the arrows over that, in the window's own pixels, as large at every zoom.
use super::{
    canvas::{materials, shape::Style, textures::{Paint, TEXTURES}}, chrome, cursors::{overlap, LABEL_SIZE}, draw_label, libgfx, living::{self, Fills, Kind},
    jiggle::OWN, layout::{LINES, SIZES}, node, panel::{Chosen, Well}, scene::Thing, select, shapes, stroke::Stroke, union, view::{View, BLOCK}, App, CachedFont, Clip, Color, MenuBar, Point, Rect, Surface, Theme,
    text::{Face, PAD}, ttf_font::{draw_text, text_width}, ERASER,
};

use libcollab::wire::Area;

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
            return Chosen { tool: self.tool, of: thing.tool().unwrap_or(super::SELECT), width: thing.look().width.into(), style: select::style(thing) };
        }
        let (tool, width, plain) = (self.tool, self.widths[self.tool], self.texture == 0);
        let style = self.styles[tool].unwrap_or(if plain { Style::Outline } else { Style::Filled });
        let chosen = Chosen { tool, of: tool, width, style };
        if !plain && tool != 6 && chosen.has_width() { Chosen { width: width.max(LINES[0]), ..chosen } } else { chosen }
    }
    /// The user's own stroke through `points`, with the tool, width, style, and color chosen now. The eraser bares the paper.
    pub(super) fn stroke_of<'a>(&self, points: &'a [Point]) -> Stroke<'a> {
        let Chosen { tool, width, style, .. } = self.chosen();
        Stroke { tool, width, style, paint: if tool == ERASER { self.canvas().base() } else { self.paint() }, points }
    }
    /// The points of what the user draws now: a stroke, a shape, or a polygon.
    pub(super) fn drawing(&self) -> Option<&[Point]> { self.stroke.as_deref().or_else(|| self.polygon.as_ref().map(|p| p.points())) }
    /// The part of the window that the user's own stroke, polygon, or text in progress takes.
    pub(super) fn stroke_bounds(&self) -> Option<Clip> {
        let (view, s) = (&self.view, self.view.scale);
        let stroke = self.drawing().and_then(|points| self.stroke_of(points).bounds()).map(|r| view.damage(r));
        // A polygon's corners have marks round them, and a text has a frame.
        let marks = self.polygon.iter().flat_map(|p| p.points()).map(|&p| { let ((x, y), r) = (view.spot(p), (MARK + 1) * s); Clip::new(x - r, y - r, 2 * r + 1, 2 * r + 1) });
        let text = self.text.as_ref().map(|text| view.damage(text.bounds(view.units(PAD + 2))));
        stroke.into_iter().chain(marks).chain(text).reduce(union).map(|r| overlap(r, view.window)).filter(|r| !r.is_empty())
    }
    pub(super) fn stroke_points(&self) -> usize { self.stroke.as_ref().map_or(0, Vec::len) }
    /// What a stroke that had `from` points and only went on since then changed in the window: `None` for
    /// a shape, which changes as a whole.
    pub(super) fn grown(&self, from: usize) -> Option<Clip> {
        let points = self.stroke.as_ref().filter(|points| (1..=points.len()).contains(&from))?;
        let stroke = self.stroke_of(&points[from - 1..]);
        if stroke.freehand() { stroke.bounds().map(|r| self.view.damage(r)) } else { None }
    }
    /// Mark the corners of the user's polygon: the first one lights up when a click would close it.
    fn draw_corners(&self, fb: &mut Surface, accent: Color) {
        let Some(polygon) = &self.polygon else { return };
        let s = self.view.scale;
        for (i, &corner) in polygon.corners().iter().enumerate().rev() {
            let (x, y) = self.view.spot(corner);
            let (mut disc, white) = (|r: i32, color| libgfx::smooth::disc(fb, x - r * s, y - r * s, (2 * r + 1) * s, color), Color::rgb(255, 255, 255));
            match i {
                0 if polygon.closes() => { disc(MARK, white); disc(MARK - 1, accent); disc(3, white); }
                0 => { disc(5, white); disc(4, accent); disc(2, white); }
                _ => { disc(3, white); disc(2, accent); }
            }
        }
    }
    /// The part of the window that the selected thing's box, its handles, and the marks on its points take.
    pub(super) fn marks_bounds(&self) -> Option<Clip> {
        let (thing, frame) = self.in_frame()?;
        let r = (select::HANDLE + 2) * self.view.scale;
        let points = thing.points().unwrap_or_default().into_iter().map(|p| self.view.spot(p)).map(|(x, y)| Clip::new(x - r, y - r, 2 * r + 1, 2 * r + 1));
        let all = points.fold(Clip::new(frame.x - r, frame.y - r, frame.w + 2 * r, frame.h + 2 * r), union);
        Some(overlap(all, self.view.window))
    }
    /// The selected thing as the window shows it, and its box in the window.
    pub(super) fn in_frame(&self) -> Option<(&Thing, Area)> {
        let thing = self.shown(self.selected()?)?;
        Some((thing, select::frame(thing, &self.view)))
    }
    /// Draw the box round the selected thing, its handles, and the marks on its points. Each lies between a dark and a
    /// white edge, to show on any color, and is as large at every zoom.
    fn draw_selection(&self, fb: &mut Surface, accent: Color) {
        let Some((thing, f)) = self.in_frame() else { return };
        let s = self.view.scale;
        let (dark, white) = (Color::rgb(40, 40, 40), Color::rgb(255, 255, 255));
        for (by, wide, color) in [(s, 3 * s, white), (0, s, accent)] {
            // As much of it as the window can show: the box of something large goes far beyond that.
            let (r, w) = (Clip::new(f.x - by, f.y - by, f.w + 2 * by, f.h + 2 * by), self.view.window);
            let sides = [Clip::new(r.x, r.y, r.w, wide), Clip::new(r.x, r.y + r.h - wide, r.w, wide), Clip::new(r.x, r.y + wide, wide, r.h - 2 * wide), Clip::new(r.x + r.w - wide, r.y + wide, wide, r.h - 2 * wide)];
            for r in sides.into_iter().map(|r| overlap(r, w)).filter(|r| !r.is_empty()) { shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color); }
        }
        let grip = self.select.grip();
        let mut mark = |(x, y): Point, reach: i32, round: bool, held: bool| {
            for (by, color) in [(0, dark), (1, white), (if held { 5 } else { 3 }, accent)] {
                let r = reach - by;
                let (left, top, side) = (x - r * s, y - r * s, (2 * r + 1) * s);
                if round { libgfx::smooth::disc(fb, left, top, side, color); } else { libgfx::smooth::rounded_rect(fb, left, top, side, side, (4 - by / 2).max(1) * s, color); }
            }
        };
        let near = |(x, y): Point| { let (w, r) = (self.view.window, 2 * select::HANDLE * s); x >= w.x - r && y >= w.y - r && x <= w.x + w.w + r && y <= w.y + w.h + r };
        for (at, of) in select::handles(thing, f, s).into_iter().filter(|(at, _)| near(*at)) { mark(at, select::HANDLE, false, grip == Some(of)); }
        for (i, at) in thing.points().unwrap_or_default().into_iter().map(|p| self.view.spot(p)).enumerate().filter(|(_, at)| near(*at)) { mark(at, select::POINT, true, grip == Some(select::Grip::Point(i))); }
    }
    /// Draw what shows that a text is being written: the frame round it, what is selected, and the caret.
    fn draw_text_marks(&self, fb: &mut Surface, accent: Color) {
        let Some(text) = &self.text else { return };
        let (view, s) = (&self.view, self.view.scale);
        for r in text.selected() { let r = overlap(view.part(r), view.window); if !r.is_empty() { shapes::shade(fb, r.x, r.y, r.w, r.h, accent, 96); } }
        // Each line lies between two white ones, to show on any color.
        let f = view.part(text.frame(view.units(PAD)));
        let white = Color::rgb(255, 255, 255);
        for (by, color) in [(s, white), (-s, white), (0, accent)] {
            let r = Clip::new(f.x - by, f.y - by, f.w + 2 * by, f.h + 2 * by);
            for r in [Clip::new(r.x, r.y, r.w, s), Clip::new(r.x, r.y + r.h - s, r.w, s), Clip::new(r.x, r.y, s, r.h), Clip::new(r.x + r.w - s, r.y, s, r.h)] {
                shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color);
            }
        }
        if let Some(c) = text.caret() {
            let r = view.part(c);
            shapes::fill_rect(fb, r.x - s, r.y, r.w + 2 * s, r.h, white);
            shapes::fill_rect(fb, r.x, r.y, r.w.max(s), r.h, Color::rgb(0, 0, 0));
        }
    }
    /// The strokes in progress: the others', and then the user's own.
    fn strokes(&self) -> impl Iterator<Item = Stroke<'_>> { self.cursors.strokes(self.canvas().base()).chain(self.drawing().map(|points| self.stroke_of(points))) }
    /// The parts of the window that change by themselves: what moves on the drawing, in the strokes in
    /// progress, and among the open textures.
    pub(super) fn moving(&self) -> Vec<Clip> {
        let strokes = self.strokes().filter(|s| kind(s.paint).is_some()).filter_map(|s| s.bounds()).map(|r| self.view.damage(r));
        let swatches = self.panel.shows(Well::Texture).then(|| (0..TEXTURES.len()).filter(|&i| kind(self.swatch(i)).is_some()).map(|i| clip(self.layout.textures[i])));
        self.screen.moving().iter().copied().chain(strokes).chain(swatches.into_iter().flatten()).filter(|r| !r.is_empty()).collect()
    }
    /// A texture's swatch: the texture in the color chosen.
    fn swatch(&self, i: usize) -> Paint { Paint { texture: i as u8, color: self.color() } }
    /// Have the pictures ready that this frame copies: of what moves on the drawing, and of what the strokes in progress
    /// and the open textures paint with; and the shapes in progress themselves.
    fn prepare(&mut self) -> Result<(), String> {
        let (level, s) = (self.view.level(), self.layout.scale);
        // What shows smaller than it is has more than one of its pixels in each of the window's.
        self.living.far = (self.view.n() < BLOCK || level > 0).then_some(level);
        let texels = |view: &View, r: Clip| { let a = view.texels(r); Clip::new(a.x, a.y, a.w, a.h) };
        let strokes: Vec<(Kind, Clip)> = self.strokes().filter_map(|stroke| Some((kind(stroke.paint)?, texels(&self.view, self.view.damage(stroke.bounds()?))))).collect();
        // A swatch shows a material as it is round the canvas's first pixel, and the well, which shows the texture chosen
        // and stands still, is as large.
        let (well, swatch) = (self.layout.texture_well, self.layout.textures[0]);
        let swatch = Clip::new(0, 0, well.w.max(swatch.w) / s + 1, well.h.max(swatch.h) / s + 1);
        let shown = if self.panel.shows(Well::Texture) { 0..TEXTURES.len() } else { 0..0 };
        let swatches: Vec<Kind> = shown.filter_map(|i| kind(self.swatch(i))).chain(kind(self.paint())).collect();
        let all: Vec<Kind> = self.screen.kinds().chain(self.jiggle.kinds()).chain(strokes.iter().map(|(kind, _)| *kind)).chain(swatches.iter().copied()).collect();
        self.living.keep(&all, self.view.moves());
        self.screen.prepare(&mut self.living, &self.view, |kind| self.slosh.flows(kind, level))?;
        self.slosh.prepare(&mut self.living, &self.screen, &self.view)?;
        for (kind, part) in strokes { self.living.prepare_texels(kind, &[part])?; }
        for kind in swatches { self.living.prepare(kind, &[swatch], s, false)?; }
        let mut progress = std::mem::take(&mut self.progress);
        let ready = progress.prepare(self.strokes(), texels(&self.view, self.view.window), level);
        self.progress = progress;
        ready?;
        self.jiggle.prepare(&mut self.living)
    }
}
/// How far a mark on a polygon's corner reaches, in logical units.
const MARK: i32 = 7;
/// The kind of a paint that moves.
pub(super) fn kind(paint: Paint) -> Option<Kind> {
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
            for part in parts { living::pattern(fb, &mut fills, (paint, 0), part, (r.x, r.y), s); }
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
    let label = theme.strip.text_size;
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
    app.prepare()?;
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
    let mut screen = std::mem::take(&mut app.screen);
    fb.batch(|fb| for damage in frames {
    if let Some(damage) = damage { fb.push_clip(damage); }
    let seen = |r: Rect| damage.is_none_or(|d| !overlap(clip(r), d).is_empty());
    // The image sits on the chrome's empty-content backdrop; the palette continues the title bar.
    fb.clear(rgb(look.empty_content));
    let r = l.sidebar;
    shapes::fill_rect(fb, r.x, r.y, r.w - line, fb.height() as i32 - r.y, side);
    libgfx::blit::blit(fb, &app.controls.as_ref().expect("palette rendered above").1, c.x, c.y);
    shapes::fill_rect(fb, r.x + r.w - line, r.y, line, fb.height() as i32 - r.y, edge);
    // The drawing goes on past the view, to whose edges it reaches without a border.
    screen.draw(fb, damage.unwrap_or(app.view.window), &app.view, &app.living, |fb, kind, parts, origin| app.slosh.draw(fb, kind, parts, origin), |fb, region, origin| {
        app.jiggle.draw(fb, region, origin);
        app.progress.draw(fb, &app.living, app.strokes(), region, origin, app.view.level());
    });
    fb.push_clip(app.view.window);
    app.jiggle.draw_drops(fb, &app.view, std::time::Instant::now(), |owner| if owner == OWN { accent } else { rgb(app.cursors.color(owner)) });
    app.draw_selection(fb, accent);
    app.draw_text_marks(fb, accent);
    app.draw_corners(fb, accent);
    app.draw_way_back(fb, accent);
    let under = |(x, y): Point| app.canvas().part_from(app.view.texels(Clip::new(app.view.spot((x, y)).0, app.view.spot((x, y)).1, 32 * s, 32 * s)), app.view.level());
    app.cursors.draw(fb, under, |fb, name, x, row, color| { draw_label(fb, font.as_mut(), LABEL_SIZE, name, x, row, color); });
    fb.pop_clip();
    let r = Rect::new(l.view.x, l.view.y - line, l.view.w, line);
    shapes::fill_rect(fb, r.x, r.y, r.w, r.h, edge);
    if seen(l.people) { app.draw_people(fb, theme); }
    // The tabs name the drawings, and the row below says what last happened to the one in front, with the zoom at its end.
    if seen(l.tabs) { app.draw_tabs(fb, theme); }
    shapes::fill_rect(fb, l.view.x, l.tabs.bottom(), l.view.w, r.y - l.tabs.bottom(), side);
    if seen(l.status) { app.draw_status(fb, theme); }
    if seen(l.zoom_control()) { app.draw_zoom(fb, font.as_mut(), theme, (strong, quiet)); }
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
    // The dot that the line leaves, as large as on the drawing at this zoom, on a card with the paper's color.
    if app.panel.sizing(chosen) && seen(l.size_card) {
        let (r, width, paint) = (l.size_card, chosen.width, app.paint());
        let paper = ground(app.canvas().base());
        framed(fb, r, radius, line, rgb(paper), edge);
        let (d, color) = (app.view.long(width).max(1), if app.tool == ERASER { paper } else { ground(paint) });
        let dot = |fb: &mut Surface, d: i32, color| libgfx::smooth::disc(fb, r.x + (r.w - d) / 2, r.y + (r.h - d) / 2, d, color);
        fb.push_clip(clip(r.inset(line)));
        // One that is nearly as the paper has a hairline round it.
        if color.iter().zip(paper).all(|(&a, b)| a.abs_diff(b) < 32) { dot(fb, d + 2 * line, edge); }
        dot(fb, d, rgb(color));
        fb.pop_clip();
    }
    app.draw_tooltip(fb, theme);
    menu.draw(fb, theme);
    if let Some(picker) = &app.picker { picker.draw(fb, theme); }
    app.draw_modal(fb, theme);
    if damage.is_some() { fb.pop_clip(); }
    });
    app.screen = screen;
    app.select.marked = app.marks_bounds();
    Ok(())
}
