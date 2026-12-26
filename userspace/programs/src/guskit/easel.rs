//! What a template is drawn with (`super::templates`): the shapes, the lines, and the letters of Gus Kit, at places
//! that go with the size of the view.
//!
//! A recipe draws on a stage of 1000 by 600. The stage stretches over the part of the drawing that the view shows at true
//! size, whatever that measures. A thing with a form of its own, as a rocket, stands at a place of the stage (`at`) and
//! grows evenly with that, by as much as its narrower side does, so that a wheel stays round and nothing is cut off.
//!
//! All that a recipe draws becomes the operations that a hand with the tools would send, so each of its shapes, lines,
//! and words can be taken with Select. A session sends these as it does any others, and one Undo takes all of them back.
//! The ground alone is the paper's own color, everywhere, for it lies under every place where somebody means the paper, and
//! all of a background is pressed onto the paper, and goes as one picture (`press`).
use super::{canvas::{shape::{self, CIRCLE, POLYGON}, textures::Paint, Point}, collab, letters::{self, Glyphs, Setting}, scene::Drawing, text::Faces};
use libcollab::wire::{self, Area, DrawOp, Look};

/// The stage's width and height.
pub const STAGE: (f32, f32) = (1000.0, 600.0);
/// A place on the stage, or from the middle of a thing that stands on it.
pub type Spot = (i32, i32);

/// Where what is drawn next goes: its middle on the drawing, how much larger it is there each way, and its turn in
/// degrees.
#[derive(Clone, Copy)]
struct Place { at: (f32, f32), by: (f32, f32), turn: i32 }

pub struct Easel<'a> {
    area: Area,
    /// How much larger a thing is on the drawing than on the stage.
    even: f32,
    place: Place,
    /// The line round every area, while there is one: how wide it is, and its color.
    pen: Option<(i32, Paint)>,
    faces: &'a Faces,
    ops: Vec<DrawOp>,
}
impl<'a> Easel<'a> {
    pub fn new(area: Area, faces: &'a Faces) -> Self {
        let by = (area.w as f32 / STAGE.0, area.h as f32 / STAGE.1);
        Self { area, even: by.0.min(by.1), place: Place { at: (area.x as f32, area.y as f32), by, turn: 0 }, pen: None, faces, ops: Vec::new() }
    }
    pub fn into_ops(self) -> Vec<DrawOp> { self.ops }

    // ---- Where ----

    /// What comes next is placed on the stage itself.
    pub fn stage(&mut self) -> &mut Self {
        let area = self.area;
        self.place = Place { at: (area.x as f32, area.y as f32), by: (area.w as f32 / STAGE.0, area.h as f32 / STAGE.1), turn: 0 };
        self
    }
    /// What comes next is a part of a thing whose middle stands there on the stage, `percent` of its size.
    pub fn at(&mut self, x: i32, y: i32, percent: i32) -> &mut Self {
        let at = self.stage().exact((x as f32, y as f32));
        let size = self.even * percent as f32 / 100.0;
        self.place = Place { at, by: (size, size), turn: 0 };
        self
    }
    /// The thing is turned, clockwise.
    pub fn turn(&mut self, degrees: i32) -> &mut Self { self.place.turn = degrees; self }
    /// The thing looks the other way.
    pub fn flip(&mut self) -> &mut Self { self.place.by.0 = -self.place.by.0; self }

    /// A part of the thing, drawn from a place on it and turned there.
    pub fn on(&mut self, (x, y): Spot, degrees: i32, part: impl FnOnce(&mut Self)) -> &mut Self {
        let whole = self.place;
        let turn = whole.turn + if whole.by.0 < 0.0 { -degrees } else { degrees };
        self.place = Place { at: self.exact((x as f32, y as f32)), turn, ..whole };
        part(self);
        self.place = whole;
        self
    }

    fn exact(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let Place { at, by, turn } = self.place;
        let (sin, cos) = (turn as f32).to_radians().sin_cos();
        let (x, y) = (x * by.0, y * by.1);
        (at.0 + x * cos - y * sin, at.1 + x * sin + y * cos)
    }
    fn spot(&self, at: (f32, f32)) -> Point { let (x, y) = self.exact(at); (x.round() as i32, y.round() as i32) }
    fn spots(&self, points: &[Spot]) -> Vec<Point> { points.iter().map(|&(x, y)| self.spot((x as f32, y as f32))).collect() }
    /// A length on the canvas, of at least one pixel.
    fn long(&self, length: i32) -> i32 { ((length as f32 * self.place.by.0.abs().min(self.place.by.1)).round() as i32).max(1) }

    // ---- What ----

    /// Every area from now on has a line round it, until `no_pen`.
    pub fn pen(&mut self, width: i32, color: u32) -> &mut Self { self.pen = Some((width, plain(color))); self }
    pub fn no_pen(&mut self) -> &mut Self { self.pen = None; self }

    /// An area between corners.
    pub fn area(&mut self, corners: &[Spot], paint: Paint) -> &mut Self { let points = self.spots(corners); self.filled(POLYGON, &points, paint) }
    /// An area with a round outline that goes through the points.
    pub fn blob(&mut self, points: &[Spot], paint: Paint) -> &mut Self { let points = self.bent(points, true); self.filled(POLYGON, &points, paint) }
    pub fn rect(&mut self, (x0, y0): Spot, (x1, y1): Spot, paint: Paint) -> &mut Self { self.area(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], paint) }
    pub fn disc(&mut self, (x, y): Spot, r: i32, paint: Paint) -> &mut Self {
        let (x, y) = self.spot((x as f32, y as f32));
        let r = self.long(r);
        self.filled(CIRCLE, &[(x, y), (x + r, y)], paint)
    }
    pub fn oval(&mut self, (x, y): Spot, (across, down): Spot, paint: Paint) -> &mut Self { let points = self.arc((x, y), (across, down), (0, 360)); self.filled(POLYGON, &points, paint) }
    /// The land, or the water, below a line of hills from the left edge of the stage to the right one.
    pub fn land(&mut self, hills: &[Spot], paint: Paint) -> &mut Self {
        let mut points = self.bent(hills, false);
        points.extend(self.spots(&[(1010, 610), (-10, 610)]));
        self.filled(POLYGON, &points, paint)
    }
    /// All of the paper.
    pub fn ground(&mut self, paint: Paint) -> &mut Self {
        self.ops.push(DrawOp::Fill { gesture: 0, at: (self.area.x, self.area.y), paint: paint.into() });
        self
    }
    /// All that is drawn so far becomes a part of the paper, as a background that Select does not take. In a session it is
    /// there all at once: nobody can take a piece of it while the rest comes, and what others draw meanwhile lies on it.
    pub fn press(&mut self) -> &mut Self {
        let mut drawing = Drawing::default();
        for op in self.ops.drain(..) { drawing.act_alone(&op); }
        self.ops = collab::whole(&drawing, true);
        self
    }
    /// A line from corner to corner.
    pub fn line(&mut self, points: &[Spot], width: i32, paint: Paint) -> &mut Self { let points = self.spots(points); self.drawn(&points, width, paint) }
    /// A round line through the points.
    pub fn curve(&mut self, points: &[Spot], width: i32, paint: Paint) -> &mut Self { let points = self.bent(points, false); self.drawn(&points, width, paint) }
    /// A round line through the points and back to the first.
    pub fn closed(&mut self, points: &[Spot], width: i32, paint: Paint) -> &mut Self {
        let mut points = self.bent(points, true);
        points.extend(points.first().copied());
        self.drawn(&points, width, paint)
    }
    /// Dashes across such a line, `width` wide, as long as the gaps between them.
    pub fn dashes(&mut self, points: &[Spot], (long, width): (i32, i32), paint: Paint) -> &mut Self {
        let (path, half) = (self.bent(points, true), self.long(width) as f32 / 2.0);
        let next = |i: usize| path[(i + 1) % path.len()];
        let lengths: Vec<f32> = path.iter().enumerate().map(|(i, &p)| shape::distance(p, next(i)) as f32).collect();
        // A whole number of them goes round.
        let whole: f32 = lengths.iter().sum();
        let count = (whole / self.long(long) as f32 / 2.0).round().max(1.0) * 2.0;
        let at = |along: f32| {
            let (mut i, mut rest) = (0, along.rem_euclid(whole));
            while rest > lengths[i] && i + 1 < path.len() { rest -= lengths[i]; i += 1; }
            let (a, b, part) = (path[i], next(i), rest / lengths[i].max(1.0));
            (a.0 as f32 + (b.0 - a.0) as f32 * part, a.1 as f32 + (b.1 - a.1) as f32 * part)
        };
        // The points on both sides of the line, that far along it. Which way it goes there is measured over a stretch:
        // between two points a few whole pixels apart it would be far off at the ends of a wide dash.
        let sides = |along: f32| {
            let ((x, y), a, b) = (at(along), at(along - half / 3.0), at(along + half / 3.0));
            let length = (b.0 - a.0).hypot(b.1 - a.1).max(1.0);
            let (dx, dy) = ((b.0 - a.0) / length * half, (b.1 - a.1) / length * half);
            [((x - dy).round() as i32, (y + dx).round() as i32), ((x + dy).round() as i32, (y - dx).round() as i32)]
        };
        for i in 0..count as i32 / 2 {
            let [a, b, c, d] = [0, 1, 2, 3].map(|part| sides((i * 6 + part) as f32 * whole / count / 3.0));
            self.shape(POLYGON, &[a[0], b[0], c[0], d[0], d[1], c[1], b[1], a[1]], Look { width: 1, line: None, inside: Some(paint.into()), edge: None });
        }
        self
    }
    /// A part of an oval's outline, from one angle to another: 0 is right of its middle, and 90 below it.
    pub fn bow(&mut self, middle: Spot, radii: Spot, degrees: Spot, width: i32, paint: Paint) -> &mut Self { let points = self.arc(middle, radii, degrees); self.drawn(&points, width, paint) }
    /// An arm, a leg, or a stalk: a round line with the pen's line on both sides of it.
    pub fn limb(&mut self, points: &[Spot], width: i32, paint: Paint) -> &mut Self {
        let edge = self.pen.map(|(edge, ink)| (wide((self.long(width + 2 * edge) - self.long(width) + 1) / 2), ink.into()));
        let points = self.bent(points, false);
        self.lined(&points, width, paint, edge)
    }
    /// Words with their middle there, in a font by its place in the panel, `size` high.
    pub fn words(&mut self, words: &str, (x, y): Spot, font: usize, size: i32, paint: Paint) -> &mut Self {
        let fonts = self.faces.first(font);
        if fonts.is_empty() { return self; }
        let mut size = self.long(size).max(6);
        // The pixel font's em is eight pixels, and only a whole number of them is sharp.
        if font == PIXEL { size = (size / 8).max(1) * 8; }
        let chars: Vec<char> = words.chars().collect();
        let setting = Setting::new(&chars, &fonts, size, i32::MAX / 128);
        let (x, y) = self.spot((x as f32, y as f32));
        let at = (x - setting.width / 2, y - setting.height / 2);
        let drawn = setting.draw(&fonts, size, at, &mut Glyphs::new());
        if let Some((area, levels)) = drawn { self.ops.extend(letters::ops(area, &levels, paint)); }
        self
    }

    // ---- How ----

    /// The points of a round line through some, in the way of Catmull and Rom.
    fn bent(&self, points: &[Spot], closed: bool) -> Vec<Point> {
        const STEPS: usize = 10;
        let n = points.len();
        if n < 3 { return self.spots(points); }
        let at = |i: isize| {
            let i = if closed { i.rem_euclid(n as isize) } else { i.clamp(0, n as isize - 1) } as usize;
            (points[i].0 as f32, points[i].1 as f32)
        };
        let mut all = Vec::new();
        for i in 0..if closed { n } else { n - 1 } as isize {
            let (a, b, c, d) = (at(i - 1), at(i), at(i + 1), at(i + 2));
            for step in 0..STEPS {
                let t = step as f32 / STEPS as f32;
                let on = |a: f32, b: f32, c: f32, d: f32| 0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t + (3.0 * b - a - 3.0 * c + d) * t * t * t);
                all.push(self.spot((on(a.0, b.0, c.0, d.0), on(a.1, b.1, c.1, d.1))));
            }
        }
        if !closed { all.push(self.spot(at(n as isize - 1))); }
        all.dedup();
        all
    }
    fn arc(&self, (x, y): Spot, (across, down): Spot, (from, to): (i32, i32)) -> Vec<Point> {
        let steps = ((to - from).abs() / 6).max(2);
        (0..=steps).map(|i| {
            let (sin, cos) = (from as f32 + (to - from) as f32 * i as f32 / steps as f32).to_radians().sin_cos();
            self.spot((x as f32 + across as f32 * cos, y as f32 + down as f32 * sin))
        }).collect()
    }
    fn filled(&mut self, tool: usize, points: &[Point], paint: Paint) -> &mut Self {
        let (width, line) = self.pen.map_or((1, None), |(width, ink)| (wide(self.long(width)), Some(ink.into())));
        self.shape(tool, points, Look { width, line, inside: Some(paint.into()), edge: None });
        self
    }
    fn drawn(&mut self, points: &[Point], width: i32, paint: Paint) -> &mut Self { self.lined(points, width, paint, None) }
    fn lined(&mut self, points: &[Point], width: i32, paint: Paint, edge: Option<(u8, wire::Paint)>) -> &mut Self {
        // As with the tools: a thinner line shows nothing of a texture.
        let width = wide(self.long(width).max(if paint.is_plain() { 1 } else { 5 }));
        self.ops.push(DrawOp::Stroke { gesture: 0, part: 0, tool: BRUSH, look: Look { width, line: Some(paint.into()), inside: None, edge }, points: points.into() });
        self
    }
    fn shape(&mut self, tool: usize, points: &[Point], look: Look) { self.ops.push(DrawOp::Shape { gesture: 0, tool: tool as u8, look, points: points.into() }); }
}
const BRUSH: u8 = 1;
/// A width as an operation has it.
fn wide(width: i32) -> u8 { width.clamp(1, 255) as u8 }
/// The place of the pixel font in the panel.
pub const PIXEL: usize = 11;
/// A color as it is written, red first.
pub fn plain(color: u32) -> Paint { of(0, color) }
/// A texture by its number, in a color.
pub fn of(texture: u8, color: u32) -> Paint { let [_, r, g, b] = color.to_be_bytes(); Paint { texture, color: [r, g, b] } }
