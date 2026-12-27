//! What a drawing remembers beside its pixels: the things on it, in the order in which they lie on each other, and the
//! paper under them.
//!
//! A thing is what somebody drew with a tool: a stroke, a shape, or a text. It is kept as what it was drawn with, its
//! points and its paint, and so it is painted again, pixel for pixel, wherever it goes and however large it gets. What
//! was poured into it and what was erased from it are marks on it (`Mark`), which go with it. All places are signed
//! numbers of pixels on a drawing that has no size and no edge, and nothing here is kept for paper on which nobody drew:
//! two dots far apart are two dots.
//!
//! Its pixels are what its things and the paper give, wherever somebody looks (`Drawing::part`, and `Drawing::paint` also
//! from far off). The boxes round 64 things each find those that touch a place (`Chunk`). So all sides of a shared
//! drawing, and somebody who opens a file or joins, have the same pixels.
//!
//! The paper has one paint without an end (`Scene::base`), which a fill on open paper changes. What lies on it and is no
//! thing is kept in pieces: what was poured between several things, a background (`Rest::Paper`), and the oldest things of
//! a drawing that has more of them than `MOST` or takes more memory for them than `ROOM`. These look as before, and can no
//! more be taken alone.
use super::canvas::{BARE, shape::{self, along, Path, Row, Within}, textures::Paint, Canvas, Color, Kept};
use libcollab::{coverage, wire::{self, Area, Change, DrawOp, Id, Look, Point, Rest, BEFORE}};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

#[path = "pour.rs"] mod pour;
#[path = "pack.rs"] pub mod pack;
#[path = "tiles.rs"] pub mod tiles;
#[path = "image.rs"] pub mod image;
use image::Image;
#[cfg(test)] #[allow(unused_imports)] pub use pour::LIMIT;

/// The most things of a drawing, and the most bytes that they take.
const MOST: usize = 20_000;
const ROOM: usize = 24 << 20;
/// The side of a piece of the paper.
const TILE: i32 = 64;
/// The things that share one box to find them by.
const CHUNK: usize = 64;
/// The most pixels of a thing with marks that is made whole, once, and of a region that is filled pixel by pixel. What is
/// larger is made as far as it is asked for.
const WHOLE: i64 = 1 << 21;
const EXACT: i64 = 1 << 23;
/// An area in parts of at most `WHOLE` pixels, row by row.
fn parts(a: Area) -> impl Iterator<Item = Area> {
    let wide = a.w.clamp(1, (WHOLE / 16) as i32);
    let high = (WHOLE / i64::from(wide)) as i32;
    (0..a.h).step_by(high as usize).flat_map(move |y| (0..a.w).step_by(wide as usize).map(move |x| Area::new(a.x + x, a.y + y, wide.min(a.w - x), high.min(a.h - y))))
}
fn pixels(a: Area) -> i64 { i64::from(a.w.max(0)) * i64::from(a.h.max(0)) }
fn all_rows(a: Area) -> Vec<Row> { (a.y..a.y + a.h).map(|y| (y, a.x..a.x + a.w)).collect() }

impl From<wire::Paint> for Paint { fn from(p: wire::Paint) -> Self { Self { texture: p.texture, color: p.color } } }
impl From<Paint> for wire::Paint { fn from(p: Paint) -> Self { Self { texture: p.texture, color: p.color } } }
/// The columns and the rows of an area.
pub fn within(a: Area) -> Within { (a.x..a.x + a.w, a.y..a.y + a.h) }
/// The smallest area with all of some rows.
pub fn extent(rows: &[Row]) -> Option<Area> {
    rows.iter().map(|(y, x)| Area::new(x.start, *y, x.end - x.start, 1)).reduce(Area::with)
}

/// A paint of a thing, and how far the thing had moved when it got it: the paint moves with it from then on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ink { paint: Paint, since: Point }

#[derive(Clone)]
enum Form {
    /// Where the pen went.
    Stroke(Arc<[Point]>),
    /// A line, a rectangle, a circle, or a polygon, by its tool.
    Shape(u8, Arc<[Point]>),
    /// Parts of the drawing, and how much of each of their pixels the letters cover.
    Letters(Arc<[(Area, Arc<[u8]>)]>),
    /// A picture from elsewhere.
    Picture(Arc<Image>),
}
/// What happened to a thing since it was drawn, when it lay in the box `base`.
#[derive(Clone)]
struct Mark { base: Area, what: What }
#[derive(Clone)]
enum What {
    Cut { points: Arc<[Point]>, width: u8 },
    /// Paint on those of the pixels that the line has, or under it.
    Pour { rows: Arc<[Row]>, ink: Ink, over: bool },
}

/// What a thing paints, one after another.
#[derive(Clone)]
pub enum Layer {
    Rows { paint: Paint, anchor: Point, rows: Vec<Row> },
    /// How much of each pixel of an area is painted, of 15.
    Levels { paint: Paint, anchor: Point, area: Area, levels: Vec<u8> },
    /// What some rows show of a picture that fills the box `to`.
    Colors { from: Arc<Image>, to: Area, rows: Vec<Row> },
}
/// The part of some rows, which are in order, in a window.
fn cut(rows: &[Row], window: &Within) -> Vec<Row> {
    let from = rows.partition_point(|row| row.0 < window.1.start);
    rows[from..].iter().take_while(|row| row.0 < window.1.end)
        .map(|(y, x)| (*y, x.start.max(window.0.start)..x.end.min(window.0.end))).filter(|(_, x)| x.start < x.end).collect()
}
impl Layer {
    fn moved(&self, (dx, dy): Point) -> Self {
        let to = |a: &Point| (a.0 + dx, a.1 + dy);
        let lines = |rows: &[Row]| rows.iter().map(|(y, x)| (y + dy, x.start + dx..x.end + dx)).collect();
        match self {
            Self::Rows { paint, anchor, rows } => Self::Rows { paint: *paint, anchor: to(anchor), rows: lines(rows) },
            Self::Colors { from, to, rows } => Self::Colors { from: from.clone(), to: to.moved((dx, dy)), rows: lines(rows) },
            Self::Levels { paint, anchor, area, levels } => Self::Levels { paint: *paint, anchor: to(anchor), area: area.moved((dx, dy)), levels: levels.clone() },
        }
    }
    /// The part of it in a window.
    fn cut(&self, window: &Within) -> Option<Self> {
        match self {
            Self::Rows { paint, anchor, rows } => Some(cut(rows, window)).filter(|rows| !rows.is_empty()).map(|rows| Self::Rows { paint: *paint, anchor: *anchor, rows }),
            Self::Colors { from, to, rows } => Some(cut(rows, window)).filter(|rows| !rows.is_empty()).map(|rows| Self::Colors { from: from.clone(), to: *to, rows }),
            Self::Levels { paint, anchor, area, levels } => {
                let part = area.shared(Area::new(window.0.start, window.1.start, window.0.end - window.0.start, window.1.end - window.1.start));
                if part.is_empty() { return None; }
                let levels: Vec<u8> = (part.y..part.y + part.h).flat_map(|y| {
                    let from = ((y - area.y) * area.w + part.x - area.x) as usize;
                    levels[from..from + part.w as usize].iter().copied()
                }).collect();
                levels.iter().any(|&l| l != 0).then_some(Self::Levels { paint: *paint, anchor: *anchor, area: part, levels })
            }
        }
    }
    fn paint(&self, canvas: &mut Canvas, corner: Point) {
        match self {
            Self::Rows { paint, anchor, rows } => canvas.paint_rows(corner, rows, *paint, *anchor),
            Self::Colors { from, to, rows } => for (y, x) in rows { canvas.color_row(corner, *y, x.start, &from.row(*to, *y, x.clone())); },
            Self::Levels { paint, anchor, area, levels } => {
                let runs = levels.chunk_by(|a, b| a == b).map(|run| (run[0], run.len()));
                canvas.letters_from((area.x - corner.0, area.y - corner.1), area.w as usize, runs, *paint, (anchor.0 - corner.0, anchor.1 - corner.1));
            }
        }
    }
    /// The rows of what it paints.
    fn painted(&self) -> Vec<Row> {
        match self {
            Self::Rows { rows, .. } | Self::Colors { rows, .. } => rows.clone(),
            Self::Levels { area, levels, .. } => rows_of(*area, |i| levels[i] > 0),
        }
    }
    /// Whether it paints any pixel of some rows.
    fn meets(&self, of: &[Row]) -> bool {
        match self {
            Self::Rows { rows, .. } | Self::Colors { rows, .. } => {
                let mut next = 0;
                rows.iter().any(|(y, x)| {
                    while of.get(next).is_some_and(|(row, taken)| (*row, taken.end) <= (*y, x.start)) { next += 1; }
                    of.get(next).is_some_and(|(row, taken)| row == y && taken.start < x.end)
                })
            }
            Self::Levels { area, levels, .. } => of.iter().any(|(y, x)| {
                let (from, to) = (x.start.max(area.x), x.end.min(area.x + area.w));
                *y >= area.y && *y < area.y + area.h && from < to && {
                    let at = |x: i32| ((y - area.y) * area.w + x - area.x) as usize;
                    levels[at(from)..at(to - 1) + 1].iter().any(|&l| l > 0)
                }
            }),
        }
    }
}

fn many(rows: &[Row]) -> i64 { rows.iter().map(|(_, x)| i64::from(x.end - x.start)).sum() }
/// Where the first row of `of` lies in some rows that are in order.
fn from_first(rows: &[Row], of: &[Row]) -> usize { of.first().map_or(rows.len(), |first| rows.partition_point(|row| row.0 < first.0)) }
/// The pixels that two lists of rows have in common. Here and below, rows are in order, and no two of a list touch.
fn both(a: &[Row], b: &[Row]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut next = from_first(b, a);
    for (y, x) in &a[from_first(a, b)..] {
        while b.get(next).is_some_and(|(row, taken)| (*row, taken.end) <= (*y, x.start)) { next += 1; }
        if next == b.len() { break; }
        rows.extend(b[next..].iter().take_while(|(row, taken)| row == y && taken.start < x.end).map(|(_, taken)| (*y, x.start.max(taken.start)..x.end.min(taken.end))));
    }
    rows
}
/// Those of the first that the second does not have.
fn without(a: &[Row], b: &[Row]) -> Vec<Row> {
    let mut rows = Vec::with_capacity(a.len());
    let mut next = from_first(b, a);
    for (y, x) in a {
        while b.get(next).is_some_and(|(row, taken)| (*row, taken.end) <= (*y, x.start)) { next += 1; }
        let mut from = x.start;
        for (_, taken) in b[next..].iter().take_while(|(row, taken)| row == y && taken.start < x.end) {
            if taken.start > from { rows.push((*y, from..taken.start)); }
            from = taken.end;
        }
        if from < x.end { rows.push((*y, from..x.end)); }
    }
    rows
}
fn all_of(a: Vec<Row>, b: Vec<Row>) -> Vec<Row> { shape::joined([a, b].concat()) }

/// Cells of a rectangle of the drawing, a value for each pixel.
struct Grid<T> { area: Area, cells: Vec<T> }
impl<T: Copy> Grid<T> {
    fn new(area: Area, with: T) -> Self { Self { area, cells: vec![with; (area.w.max(0) * area.h.max(0)) as usize] } }
    fn at(&self, (x, y): Point) -> Option<usize> { self.area.has((x, y)).then(|| ((y - self.area.y) * self.area.w + x - self.area.x) as usize) }
    fn get(&self, at: Point) -> Option<T> { self.at(at).map(|i| self.cells[i]) }
    fn place(&self, i: usize) -> Point { (self.area.x + (i as i32 % self.area.w), self.area.y + i as i32 / self.area.w) }
    /// The cells of some rows, as far as they are of these.
    fn each(&self, rows: &[Row], to: impl FnMut(std::ops::Range<usize>)) { each_part(self.area, rows, to); }
    fn set(&mut self, rows: &[Row], value: T) {
        each_part(self.area, rows, |part| self.cells[part].fill(value));
    }
    /// The numbers of the cells beside one, to the left, to the right, above, and below.
    fn beside(&self, i: usize) -> impl Iterator<Item = usize> + use<T> {
        let (w, n) = (self.area.w as usize, self.cells.len());
        let x = i % w;
        [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), i.checked_sub(w), Some(i + w).filter(|&i| i < n)].into_iter().flatten()
    }
    /// The rows of the cells that are so.
    fn rows(&self, is: impl Fn(usize) -> bool) -> Vec<Row> { rows_of(self.area, is) }
}
/// The rows of those pixels of an area, by their numbers, that are so.
fn rows_of(area: Area, is: impl Fn(usize) -> bool) -> Vec<Row> {
    let mut rows = Vec::new();
    if area.is_empty() { return rows; }
    let wide = area.w as usize;
    for (j, y) in (area.y..area.y + area.h).enumerate() {
        let line: Vec<bool> = (j * wide..(j + 1) * wide).map(&is).collect();
        super::canvas::each_stretch(&line, |x| rows.push((y, area.x + x.start as i32..area.x + x.end as i32)));
    }
    rows
}

/// The numbers of an area's pixels, row by row, that some rows have.
fn each_part(area: Area, rows: &[Row], mut to: impl FnMut(std::ops::Range<usize>)) {
    for (y, x) in rows {
        let (from, end) = (x.start.max(area.x), x.end.min(area.x + area.w));
        if *y < area.y || *y >= area.y + area.h || from >= end { continue; }
        let i = ((y - area.y) * area.w + from - area.x) as usize;
        to(i..i + (end - from) as usize);
    }
}
/// What of a thing has which of its paints: 0 for none, or a number for `Thing::ink`.
type Slot = u16;
const INSIDE: Slot = 1;
const EDGE: Slot = 2;
const LINE: Slot = 3;
/// The first mark's.
const MARKS: Slot = 4;
/// A thing pixel by pixel.
struct Cells {
    top: Grid<Slot>,
    under: Vec<Slot>,
    /// Whether the line is there, also where it leaves a speck bare.
    solid: Vec<bool>,
    /// For letters, how much of a pixel they cover.
    levels: Option<Vec<u8>>,
}
impl Cells {
    /// The rows of each slot, under the line and on top.
    fn slots(&self) -> [BTreeMap<Slot, Vec<Row>>; 2] {
        let area = self.top.area;
        [&self.under, &self.top.cells].map(|slots| {
            let mut rows: BTreeMap<Slot, Vec<Row>> = BTreeMap::new();
            for (j, line) in slots.chunks_exact(area.w.max(1) as usize).enumerate() {
                let mut x = area.x;
                for run in line.chunk_by(|a, b| a == b) {
                    let end = x + run.len() as i32;
                    if run[0] != 0 { rows.entry(run[0]).or_default().push((area.y + j as i32, x..end)); }
                    x = end;
                }
            }
            rows
        })
    }
}
#[derive(Clone)]
pub struct Thing {
    form: Form,
    width: u8,
    line: Option<Ink>,
    /// Whether a fill went over the line, so that it leaves no specks of the paper bare.
    whole: bool,
    inside: Option<Ink>,
    edge: Option<(u8, Ink)>,
    /// The box round its points when it was drawn, and the one that they lie in now.
    from: Area,
    to: Area,
    /// How far it was moved in all.
    shift: Point,
    marks: Vec<Mark>,
    /// What a thing with marks paints, unless it is larger than `WHOLE`, and where its box lay when that was found.
    made: OnceLock<(Point, Arc<Vec<Layer>>)>,
    /// The smallest area with all that it paints, `None` for nothing, found likewise.
    extent: OnceLock<(Point, Option<Area>)>,
    /// How it is from far off, where it lies now, for the distance that was asked for first.
    small: OnceLock<(Far, Arc<Thing>)>,
    /// The SHA-256 of what it is, once somebody asked for the drawing's. A thing on a drawing never changes: another one
    /// takes its place (`Scene::set`).
    digest: OnceLock<[u8; 32]>,
}
impl Thing {
    fn new(form: Form, look: &Look) -> Option<Self> {
        let ink = |paint: wire::Paint| Ink { paint: paint.into(), since: (0, 0) };
        let from = match &form {
            Form::Stroke(points) => {
                let first = *points.first()?;
                let w = i32::from(look.width);
                // A dot is as large as the pen.
                if points.iter().all(|p| *p == first) { Area::new(first.0 - (w - 1) / 2, first.1 - (w - 1) / 2, w, w) } else { Area::round(points.iter().copied())? }
            }
            Form::Shape(4, points) => {
                let (&middle, &end) = (points.first()?, points.last()?);
                let r = shape::distance(middle, end) as i32;
                Area::new(middle.0 - r, middle.1 - r, 2 * r + 1, 2 * r + 1)
            }
            Form::Shape(_, points) => Area::round(points.iter().copied())?,
            Form::Letters(parts) => parts.iter().map(|part| part.0).reduce(Area::with)?,
            Form::Picture(image) => { let (w, h) = image.size(); Area::new(0, 0, w, h) }
        };
        // Its box is one that a message and a file can say.
        if !fits(from) { return None; }
        // A line has no inside.
        let inside = if matches!(form, Form::Shape(3 | 4 | 9, _)) { look.inside.map(ink) } else { None };
        if look.line.is_none() && inside.is_none() && !matches!(form, Form::Picture(_)) { return None; }
        Some(Self {
            form, width: look.width, line: look.line.map(ink), whole: false, inside, edge: look.edge.map(|(by, paint)| (by, ink(paint))),
            from, to: from, shift: (0, 0), marks: Vec::new(), made: OnceLock::new(), extent: OnceLock::new(), small: OnceLock::new(), digest: OnceLock::new(),
        })
    }
    /// A picture that lies in a box.
    fn picture(image: Image, to: Area) -> Option<Self> {
        let thing = Self::new(Form::Picture(image.into()), &Look { width: 1, line: None, inside: None, edge: None })?;
        Some(Self { to, ..thing })
    }
    /// After a change of its form, its size, its paint, or its marks.
    fn renewed(mut self) -> Self { (self.made, self.extent, self.small) = Default::default(); self }
    /// How it looks: the paint of its line and the one inside it.
    pub fn look(&self) -> Look {
        Look { width: self.width, line: self.line.map(|ink| ink.paint.into()), inside: self.inside.map(|ink| ink.paint.into()), edge: self.edge.map(|(by, ink)| (by, ink.paint.into())) }
    }
    /// The number of the tool that draws such a thing: 1 for every stroke, and none for a picture from elsewhere.
    pub fn tool(&self) -> Option<usize> { match &self.form { Form::Stroke(_) => Some(1), Form::Shape(tool, _) => Some(usize::from(*tool)), Form::Letters(_) => Some(7), Form::Picture(_) => None } }
    /// The box round its points, which a resize changes.
    pub fn place(&self) -> Area { self.to }
    pub fn shift(&self) -> Point { self.shift }
    fn is_dot(&self) -> bool { matches!(&self.form, Form::Stroke(points) if points.iter().all(|p| *p == points[0])) }
    /// Whether it can be made wider, and higher: a level line has no height to stretch.
    pub fn stretches(&self) -> (bool, bool) {
        let any = self.is_dot() || matches!(self.form, Form::Letters(_) | Form::Picture(_));
        (any || self.from.w > 1, any || self.from.h > 1)
    }
    /// The points of a line or a polygon, where they are now.
    pub fn points(&self) -> Option<Vec<Point>> {
        match &self.form { Form::Shape(2 | 9, points) => Some(points.iter().map(|p| self.now(*p)).collect()), _ => None }
    }
    /// What its color is to somebody who looks at it: that of what was poured into it last, of its inside, or of its line.
    pub fn paint(&self) -> Paint {
        let poured = self.marks.iter().rev().find_map(|mark| match mark.what { What::Pour { ink, over: false, .. } => Some(ink), _ => None });
        poured.or(self.inside).or(self.line).map_or(Paint::plain([0; 3]), |ink| ink.paint)
    }
    /// Every ink of it.
    fn inks(&self) -> impl Iterator<Item = &Ink> {
        let poured = self.marks.iter().filter_map(|mark| match &mark.what { What::Pour { ink, .. } => Some(ink), What::Cut { .. } => None });
        poured.chain(&self.line).chain(&self.inside).chain(self.edge.as_ref().map(|(_, ink)| ink))
    }
    /// The materials that move in it, each once.
    pub fn materials(&self) -> BTreeSet<u8> { self.inks().map(|ink| ink.paint.material()).filter(|&m| m != 0).collect() }
    /// The same with the pattern of each material starting so much farther on, for the window to know it by (`living::NAMED`).
    pub fn named(&self, by: impl Fn(u8) -> i32) -> Self {
        let mut new = self.clone().renewed();
        let poured = new.marks.iter_mut().filter_map(|mark| match &mut mark.what { What::Pour { ink, .. } => Some(ink), What::Cut { .. } => None });
        for ink in poured.chain(&mut new.line).chain(&mut new.inside).chain(new.edge.as_mut().map(|(_, ink)| ink)) {
            if ink.paint.material() != 0 { ink.since.0 -= by(ink.paint.material()); }
        }
        new
    }
    /// It alone on bare paper, in an area of a view from so far off.
    pub fn alone(&self, area: Area, far: u8) -> Canvas {
        let mut canvas = Canvas::far_off(area.w.max(0) as usize, area.h.max(0) as usize, far);
        for layer in layers(self, area, Far { far, least: 1 }) { layer.paint(&mut canvas, (area.x, area.y)); }
        canvas
    }
    /// Whether it has a color inside, painted or poured.
    pub fn is_full(&self) -> bool { self.inside.is_some() || self.marks.iter().any(|mark| matches!(mark.what, What::Pour { over: false, .. })) }
    /// Whether it goes round an area: its line is then an edge that can be pulled.
    pub fn is_closed(&self) -> bool { matches!(self.form, Form::Shape(3 | 4 | 9, _)) }
    /// Whether its outline comes within `near` pixels of a place.
    pub fn passes(&self, at: Point, near: i32) -> bool {
        self.path((0, 0)).is_some_and(|path| !path.rows(2 * near + 1, Paint::plain([0; 3]), &within(Area::new(at.0, at.1, 1, 1))).is_empty())
    }
    /// Whether the thing itself is in a small area, whatever lies over it there.
    pub fn covers(&self, spot: Area) -> bool {
        self.layers(&within(spot)).iter().any(|layer| match layer { Layer::Levels { levels, .. } => levels.iter().any(|&l| l > 3), _ => true })
    }
    /// Whether the other is this very thing, in the same place with the same look.
    pub fn same(&self, other: &Self) -> bool {
        let form = match (&self.form, &other.form) {
            (Form::Stroke(a), Form::Stroke(b)) => Arc::ptr_eq(a, b) || a == b,
            (Form::Shape(of, a), Form::Shape(to, b)) => of == to && (Arc::ptr_eq(a, b) || a == b),
            (Form::Letters(a), Form::Letters(b)) => Arc::ptr_eq(a, b) || a == b,
            (Form::Picture(a), Form::Picture(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let marks = self.marks.len() == other.marks.len() && self.marks.iter().zip(&other.marks).all(|(a, b)| a.base == b.base && match (&a.what, &b.what) {
            (What::Cut { points: a, .. }, What::Cut { points: b, .. }) => Arc::ptr_eq(a, b) || a == b,
            (What::Pour { rows: a, ink, .. }, What::Pour { rows: b, ink: other, .. }) => ink == other && (Arc::ptr_eq(a, b) || a == b),
            _ => false,
        });
        form && marks && (self.from, self.to, self.shift, self.width, self.whole) == (other.from, other.to, other.shift, other.width, other.whole)
            && (self.line, self.inside, self.edge) == (other.line, other.inside, other.edge)
    }
    fn now(&self, p: Point) -> Point { moved(p, self.from, self.to) }
    /// How far its line reaches beyond its box.
    pub fn reach(&self) -> i32 {
        let line = |by: u8| self.line.map_or(0, |ink| shape::reach(i32::from(self.width) + 2 * i32::from(by), ink.paint) + 1);
        match self.form { Form::Letters(_) | Form::Picture(_) => 0, _ if self.is_dot() && size(self.from) != size(self.to) => 0, _ => line(self.edge.map_or(0, |e| e.0)) }
    }
    /// An area with all that it paints.
    pub fn bounds(&self) -> Area { self.to.wider(self.reach()) }
    fn anchor(&self, ink: &Ink) -> Point { (self.shift.0 - ink.since.0, self.shift.1 - ink.since.1) }
    fn ink(&self, slot: Slot) -> Option<Ink> {
        match slot {
            0 => None,
            INSIDE => self.inside,
            EDGE => self.edge.map(|e| e.1),
            LINE => self.line,
            n => match &self.marks.get(usize::from(n - MARKS))?.what { What::Pour { ink, .. } => Some(*ink), What::Cut { .. } => None },
        }
    }
    fn weight(&self) -> usize {
        160 + match &self.form {
            Form::Stroke(points) | Form::Shape(_, points) => points.len() * 8,
            Form::Letters(parts) => parts.iter().map(|p| 40 + p.1.len()).sum(),
            // As large as a file may be, and none comes to it. A history counts it (`Scene::beside`).
            Form::Picture(_) => 0,
        } + self.marks.iter().map(|mark| 64 + match &mark.what { What::Cut { points, .. } => points.len() * 8, What::Pour { rows, .. } => rows.len() * 12 }).sum::<usize>()
    }

    /// Its outline as the paint that starts at `anchor` meets it.
    fn path(&self, anchor: Point) -> Option<Path> {
        let at = |p: &Point| { let p = self.now(*p); (p.0 - anchor.0, p.1 - anchor.1) };
        let corner = (self.to.x - anchor.0, self.to.y - anchor.1);
        Some(match &self.form {
            Form::Stroke(_) if self.is_dot() && size(self.from) != size(self.to) => Path::oval(corner, size(self.to)),
            Form::Stroke(points) => Path::Through(points.iter().map(at).collect()),
            Form::Shape(4, _) => Path::oval(corner, size(self.to)),
            Form::Shape(tool, points) => Path::of(usize::from(*tool), &points.iter().map(at).collect::<Vec<_>>()),
            Form::Letters(_) | Form::Picture(_) => return None,
        })
    }
    /// The rows that its line or its inside paints with an ink there.
    fn rows(&self, ink: Ink, slot: Slot, window: &Within) -> Vec<Row> {
        let (dx, dy) = self.anchor(&ink);
        let area = within(self.bounds());
        let span = |a: &std::ops::Range<i32>, b: &std::ops::Range<i32>, d: i32| a.start.max(b.start) - d..a.end.min(b.end) - d;
        let window = (span(&area.0, &window.0, dx), span(&area.1, &window.1, dy));
        let Some(path) = self.path((dx, dy)).filter(|_| window.0.start < window.0.end && window.1.start < window.1.end) else { return Vec::new() };
        // A line that was filled leaves nothing bare.
        let paint = if self.whole && slot == LINE { Paint::plain([0; 3]) } else { ink.paint };
        let mut rows = match slot {
            INSIDE => path.inside_of(if self.line.is_some() { self.width.into() } else { 1 }, &window),
            _ if self.is_dot() && size(self.from) != size(self.to) => path.inside(&window),
            EDGE => path.rows(i32::from(self.width) + 2 * i32::from(self.edge.map_or(0, |e| e.0)), paint, &window),
            _ => path.rows(self.width.into(), paint, &window),
        };
        for (y, x) in &mut rows { *y += dy; *x = x.start + dx..x.end + dx; }
        rows
    }
    /// How much its letters cover of each pixel of its box in a window. No more of the text than shows there is unpacked.
    fn letters(&self, window: &Within) -> Option<Grid<u8>> {
        let Form::Letters(parts) = &self.form else { return None };
        let unpacked = |area: Area| {
            let mut levels = Grid::new(area, 0u8);
            for (from, bytes) in parts.iter().filter(|part| part.0.touches(area)) {
                let (mut x, mut y) = (0, from.y);
                for (level, mut count) in coverage::runs(bytes) {
                    if y >= area.y + area.h { break; }
                    while count > 0 {
                        let part = count.min((from.w - x) as usize);
                        each_part(area, &[(y, from.x + x..from.x + x + part as i32)], |cells| levels.cells[cells].fill(level));
                        (x, count) = (x + part as i32, count - part);
                        if x == from.w { (x, y) = (0, y + 1); }
                    }
                }
            }
            levels
        };
        let part = self.to.shared(Area::new(window.0.start, window.1.start, window.0.end - window.0.start, window.1.end - window.1.start));
        if part.is_empty() { return Some(Grid::new(Area::default(), 0)); }
        let levels = if size(self.from) == size(self.to) { unpacked(part.moved((self.from.x - self.to.x, self.from.y - self.to.y))).cells } else { scaled(unpacked, self.from, self.to, part) };
        Some(Grid { area: part, cells: levels })
    }
    /// What it paints in a window, one layer over the other.
    pub fn layers(&self, window: &Within) -> Vec<Layer> {
        if !self.marks.is_empty() {
            if pixels(self.bounds()) > WHOLE { return self.marked(window); }
            let (at, layers) = self.made.get_or_init(|| ((self.to.x, self.to.y), Arc::new(self.marked(&within(self.bounds())))));
            let by = (self.to.x - at.0, self.to.y - at.1);
            let before = (window.0.start - by.0..window.0.end - by.0, window.1.start - by.1..window.1.end - by.1);
            return layers.iter().filter_map(|layer| layer.cut(&before)).map(|layer| if by == (0, 0) { layer } else { layer.moved(by) }).collect();
        }
        if let Form::Picture(image) = &self.form {
            let part = self.to.shared(Area::new(window.0.start, window.1.start, window.0.end - window.0.start, window.1.end - window.1.start));
            return if part.is_empty() { Vec::new() } else { vec![Layer::Colors { from: image.clone(), to: self.to, rows: all_rows(part) }] };
        }
        if let Some(Grid { area, cells: levels }) = self.letters(window) {
            let Some(ink) = self.line.filter(|_| levels.iter().any(|&l| l != 0)) else { return Vec::new() };
            return vec![Layer::Levels { paint: ink.paint, anchor: self.anchor(&ink), area, levels }];
        }
        [(INSIDE, self.inside), (EDGE, self.edge.map(|e| e.1)), (LINE, self.line)].into_iter().filter_map(|(slot, ink)| {
            let ink = ink?;
            let rows = self.rows(ink, slot, window);
            (!rows.is_empty()).then(|| Layer::Rows { paint: ink.paint, anchor: self.anchor(&ink), rows })
        }).collect()
    }
    /// Whether rows are all that it takes to say what it paints. Letters, a spray, and what has marks go by each pixel.
    fn is_light(&self) -> bool {
        self.marks.is_empty() && match self.form { Form::Picture(_) => true, Form::Letters(_) => false, _ => ![self.line, self.edge.map(|e| e.1)].into_iter().flatten().any(|ink| ink.paint.thins()) }
    }
    /// The part of an area that it can paint on, in parts that take little memory to make.
    fn parts(&self, area: Area) -> impl Iterator<Item = Area> + use<> {
        let area = area.shared(self.bounds());
        let light = self.is_light();
        Some(area).filter(|area| light && !area.is_empty()).into_iter().chain(Some(area).filter(|_| !light).into_iter().flat_map(parts))
    }
    /// The rows of all that it paints in an area.
    fn painted(&self, area: Area) -> Vec<Row> {
        shape::joined(self.parts(area).flat_map(|part| self.layers(&within(part))).flat_map(|layer| layer.painted()).collect())
    }
    /// Whether it paints any pixel of some rows, which are in order and lie in an area.
    fn meets(&self, area: Area, rows: &[Row]) -> bool {
        self.parts(area).any(|part| {
            let rows = cut(rows, &within(part));
            !rows.is_empty() && self.layers(&within(part)).iter().any(|layer| layer.meets(&rows))
        })
    }
    /// The rows of an area that have each of its paints: those under its line, and those of the line and over it.
    fn slots(&self, area: Area) -> [BTreeMap<Slot, Vec<Row>>; 2] {
        let area = area.shared(self.bounds());
        let window = within(area);
        let mut all = [BTreeMap::new(), BTreeMap::new()];
        if area.is_empty() { return all; }
        if self.is_light() {
            let rows = |slot, ink: Option<Ink>| ink.map_or_else(Vec::new, |ink| self.rows(ink, slot, &window));
            let line = if matches!(self.form, Form::Picture(_)) { all_rows(area.shared(self.to)) } else { rows(LINE, self.line) };
            all[0].insert(INSIDE, rows(INSIDE, self.inside));
            all[1].insert(EDGE, without(&rows(EDGE, self.edge.map(|e| e.1)), &line));
            all[1].insert(LINE, line);
        } else {
            // One that is made whole is as it was made, in whatever part of it somebody looks.
            let whole = pixels(self.bounds()) <= WHOLE;
            for part in parts(if whole { self.bounds() } else { area }) {
                for (all, new) in all.iter_mut().zip(self.cells(part).slots()) { for (slot, rows) in new { all.entry(slot).or_default().extend(rows); } }
            }
            for rows in all.iter_mut().flat_map(BTreeMap::values_mut) { *rows = cut(&shape::joined(std::mem::take(rows)), &window); }
        }
        for all in &mut all { all.retain(|_, rows| !rows.is_empty()); }
        all
    }
    /// The part of its bounds that its letters can reach in another size, for a text that has much bare room beside them;
    /// all of them for any other thing.
    fn reached(&self) -> Area {
        let (all, from, to) = (self.bounds(), self.from, self.to);
        let Form::Letters(parts) = &self.form else { return all };
        if !self.marks.is_empty() || size(from) == size(to) || pixels(all) <= WHOLE { return all; }
        let mut found: Option<Area> = None;
        for (part, bytes) in parts.iter().filter(|part| part.0.w > 0) {
            let mut at = 0;
            for (level, count) in coverage::runs(bytes) {
                let (first, last) = (at, at + count as i32 - 1);
                at = last + 1;
                if level == 0 || count == 0 { continue; }
                let rows = first / part.w..=last / part.w;
                let (x, w) = if rows.start() == rows.end() { (first % part.w, last - first + 1) } else { (0, part.w) };
                let run = Area::new(part.x + x, part.y + rows.start(), w, rows.end() - rows.start() + 1);
                found = Some(found.map_or(run, |all| all.with(run)));
            }
        }
        let Some(found) = found else { return Area::default() };
        // A pixel takes its level from the letters' pixels beside its place.
        let along = |at: i32, size: i32, from: (i32, i32), to: (i32, i32)| {
            let place = |n: i32| (i64::from(n) * i64::from(to.1) / i64::from(from.1)) as i32;
            let (start, end) = (place(at - from.0 - 2), place(at - from.0 + size + 2));
            (to.0 + start, end - start)
        };
        let ((x, w), (y, h)) = (along(found.x, found.w, (from.x, from.w), (to.x, to.w)), along(found.y, found.h, (from.y, from.h), (to.y, to.h)));
        Area::new(x, y, w, h).wider(1).shared(all)
    }
    /// What it can reach in strips along its height or its width, for whoever looks from a side for the first of it.
    fn strips(&self, across: bool) -> impl DoubleEndedIterator<Item = Area> {
        let all = self.reached();
        let (long, wide) = if across { (all.w, all.h) } else { (all.h, all.w) };
        let step = if pixels(all) <= WHOLE { long.max(1) } else { ((WHOLE / 2 / i64::from(wide.max(1))) as i32).max(16) };
        (0..(long + step - 1) / step).map(move |i| {
            let (at, size) = (i * step, step.min(long - i * step));
            if across { Area::new(all.x + at, all.y, size, all.h) } else { Area::new(all.x, all.y + at, all.w, size) }
        })
    }
    /// The smallest area with all that it paints.
    pub fn extent(&self) -> Option<Area> {
        let (at, area) = self.extent.get_or_init(|| {
            let part = |strip: Area| self.parts(strip).flat_map(|part| self.layers(&within(part))).filter_map(|layer| extent(&layer.painted())).reduce(Area::with);
            // From each side to the first of it.
            let (top, foot) = (self.strips(false).find_map(part), self.strips(false).rev().find_map(part));
            let area = top.zip(foot).map(|(top, foot)| {
                let sides = if self.strips(false).nth(1).is_none() { top } else { [self.strips(true).find_map(part), self.strips(true).rev().find_map(part)].into_iter().flatten().fold(top, Area::with) };
                let all = top.with(foot).with(sides);
                Area::new(sides.x, all.y, sides.w, all.h)
            });
            ((self.to.x, self.to.y), area)
        });
        area.map(|a| a.moved((self.to.x - at.0, self.to.y - at.1)))
    }
    /// What a thing with marks paints in a window.
    fn marked(&self, window: &Within) -> Vec<Layer> {
        let cells = self.cells(self.bounds().shared(Area::new(window.0.start, window.1.start, window.0.end - window.0.start, window.1.end - window.1.start)));
        if cells.top.area.is_empty() { return Vec::new(); }
        let mut layers = Vec::new();
        let area = cells.top.area;
        for (slots, rows) in [&cells.under, &cells.top.cells].into_iter().zip(cells.slots()) {
            for (slot, rows) in rows {
                if let (LINE, Form::Picture(image)) = (slot, &self.form) { layers.push(Layer::Colors { from: image.clone(), to: self.to, rows }); continue; }
                let Some(ink) = self.ink(slot) else { continue };
                let (paint, anchor) = (ink.paint, self.anchor(&ink));
                layers.push(match &cells.levels {
                    Some(levels) if std::ptr::eq(slots, &cells.top.cells) => Layer::Levels { paint, anchor, area, levels: levels.iter().zip(slots).map(|(&level, &of)| if of == slot { level } else { 0 }).collect() },
                    _ => Layer::Rows { paint, anchor, rows },
                });
            }
        }
        layers
    }
    /// Every pixel of it in an area, with its marks.
    fn cells(&self, area: Area) -> Cells {
        let whole = area == self.bounds() && pixels(area) <= WHOLE;
        let window = within(area);
        let mut cells = Cells { top: Grid::new(area, 0), under: Vec::new(), solid: Vec::new(), levels: None };
        let mut under = Grid::new(area, 0);
        if let Some(ink) = self.inside { under.set(&self.rows(ink, INSIDE, &window), INSIDE); }
        let mut solid = Grid::new(area, false);
        if matches!(self.form, Form::Picture(_)) {
            cells.top.cells.fill(LINE);
            solid.cells.fill(true);
        } else if let Some(Grid { cells: levels, .. }) = self.letters(&window) {
            for (top, level) in cells.top.cells.iter_mut().zip(&levels) { if *level > 0 { *top = LINE; } }
            solid.cells = levels.iter().map(|&level| level > 0).collect();
            cells.levels = Some(levels);
        } else {
            for (slot, ink) in [(EDGE, self.edge.map(|e| e.1)), (LINE, self.line)] {
                let Some(ink) = ink else { continue };
                let rows = self.rows(ink, slot, &window);
                cells.top.set(&rows, slot);
                solid.set(&rows, true);
                if ink.paint.leaves_specks() { solid.set(&self.rows(Ink { paint: Paint::plain([0; 3]), ..ink }, slot, &window), true); }
            }
        }
        for (i, mark) in self.marks.iter().enumerate() {
            let same = size(mark.base) == size(self.to);
            match &mark.what {
                What::Cut { points, width } => {
                    let cut = if same {
                        let points: Vec<Point> = points.iter().map(|p| moved(*p, mark.base, self.to)).collect();
                        shape::stroke(&points, i32::from(*width), Paint::plain([0; 3]), &window)
                    } else { shape::stretched(points, i32::from(*width), pair(mark.base), pair(self.to), &window) };
                    cells.top.set(&cut, 0);
                    under.set(&cut, 0);
                    solid.set(&cut, false);
                }
                What::Pour { rows, over, .. } => {
                    let slot = MARKS + i as Slot;
                    let mut poured = Grid::new(area, false);
                    if same {
                        let by = (self.to.x - mark.base.x, self.to.y - mark.base.y);
                        poured.set(&rows.iter().map(|(y, x)| (y + by.1, x.start + by.0..x.end + by.0)).collect::<Vec<_>>(), true);
                    } else { stretch(rows, mark.base, self.to, &mut poured); }
                    if *over {
                        for (n, _) in poured.cells.iter().enumerate().filter(|(_, p)| **p) { if same || solid.cells[n] { cells.top.cells[n] = slot; } }
                    } else {
                        if !same && whole { settle(&mut poured, &solid); }
                        for (n, _) in poured.cells.iter().enumerate().filter(|(_, p)| **p) { under.cells[n] = slot; }
                    }
                }
            }
        }
        cells.under = under.cells;
        cells.solid = solid.cells;
        cells
    }

    /// The same thing after a change, unless it is none that such a thing can have.
    pub fn changed(&self, change: &Change) -> Option<Self> {
        let new = self.made_so(change)?;
        // In another size it can lie wholly where something was erased from it. Nobody could take it again there, and what
        // was erased stays so: it keeps the size that it has.
        let hides = !matches!(change, Change::Look(_)) && size(new.to) != size(self.to) && new.marks.iter().any(|mark| matches!(mark.what, What::Cut { .. })) && !new.shows();
        (!hides || !self.shows()).then_some(new)
    }
    fn made_so(&self, change: &Change) -> Option<Self> {
        let mut new = self.clone();
        match change {
            Change::Place { to, shift } => {
                let (wide, high) = self.stretches();
                new.to = Area { w: if wide { to.w } else { self.to.w }, h: if high { to.h } else { self.to.h }, ..*to };
                new.shift = *shift;
                if !fits(new.to) { return None; }
                new.small.take();
                let by = (new.to.x - self.to.x, new.to.y - self.to.y);
                if size(new.to) != size(self.to) || by != (shift.0 - self.shift.0, shift.1 - self.shift.1) { new = new.renewed(); }
            }
            Change::Points(points) => {
                let Form::Shape(tool @ (2 | 9), old) = &self.form else { return None };
                if *tool == 2 && points.len() != 2 || points.len() != old.len() { return None; }
                new.form = Form::Shape(*tool, points.clone());
                let to = Area::round(points.iter().copied()).filter(|to| fits(*to))?;
                (new.from, new.to) = (to, to);
                new = new.renewed();
                new.keep_marks(self.to);
            }
            Change::Look(_) if matches!(self.form, Form::Picture(_)) => return None,
            Change::Look(look) => {
                let ink = |old: Option<Ink>, paint: Option<wire::Paint>| paint.map(|paint| old.filter(|ink| ink.paint == paint.into()).unwrap_or(Ink { paint: paint.into(), since: self.shift }));
                new.width = look.width;
                if self.is_dot() && look.width != self.width {
                    // It is as large as the pen, unless it was resized.
                    let half = |width: u8| (i32::from(width) - 1) / 2;
                    let (by, w) = (half(self.width) - half(look.width), i32::from(look.width));
                    new.from = Area::new(self.from.x + by, self.from.y + by, w, w);
                    if size(self.from) == size(self.to) {
                        new.to = Area::new(self.to.x + by, self.to.y + by, w, w);
                        new.keep_marks(self.to);
                    }
                }
                new.line = ink(self.line, look.line);
                new.inside = if matches!(self.form, Form::Shape(3 | 4 | 9, _)) { ink(self.inside, look.inside) } else { None };
                new.edge = look.edge.and_then(|(by, paint)| Some((by, ink(self.edge.map(|e| e.1), Some(paint))?)));
                if new.line.is_none() && new.inside.is_none() { return None; }
                // A new paint takes the place of what was poured.
                let (line, inside) = (new.line != self.line, new.inside != self.inside);
                if line { new.whole = false; }
                new.marks.retain(|mark| match mark.what { What::Pour { over, .. } => !(if over { line } else { inside }), What::Cut { .. } => true });
                new = new.renewed();
            }
            Change::Remove => return None,
        }
        Some(new)
    }
    /// Leave the marks where they are, once the box that was `was` is another one.
    fn keep_marks(&mut self, was: Area) {
        let to = self.to;
        for mark in &mut self.marks {
            if size(mark.base) != size(was) { mark.what = mark.what.stretched(mark.base, was); mark.base = was; }
            mark.base = Area { x: to.x + mark.base.x - was.x, y: to.y + mark.base.y - was.y, ..to };
        }
    }
    fn with(&self, mark: Mark) -> Self {
        let mut new = self.clone().renewed();
        new.marks.push(mark);
        new
    }
    /// Whether it paints anything.
    fn shows(&self) -> bool { self.strips(false).flat_map(|strip| self.parts(strip)).any(|part| !self.layers(&within(part)).is_empty()) }
    /// The same thing seen from far off, without the specks of a grain.
    fn far_off(&self, Far { far, least }: Far) -> Self {
        let less = |n: i32| n >> far;
        let small = |a: Area| { let (x, y) = (less(a.x), less(a.y)); Area::new(x, y, less(a.x + a.w - 1) + 1 - x, less(a.y + a.h - 1) + 1 - y) };
        let ink = |ink: Ink| { let (x, y) = self.anchor(&ink); Ink { since: (-less(x), -less(y)), ..ink } };
        let points = |points: &[Point]| {
            let mut points: Vec<Point> = points.iter().map(|p| { let (x, y) = self.now(*p); (less(x), less(y)) }).collect();
            points.dedup();
            points
        };
        let to = small(self.to);
        let (form, from) = match &self.form {
            Form::Stroke(path) if !self.is_dot() => { let path = points(path); let round = Area::round(path.iter().copied()).unwrap_or(to); (Form::Stroke(path.into()), round) }
            Form::Shape(tool @ (2 | 3 | 9), path) => { let path: Vec<Point> = path.iter().map(|p| { let (x, y) = self.now(*p); (less(x), less(y)) }).collect(); let round = Area::round(path.iter().copied()).unwrap_or(to); (Form::Shape(*tool, path.into()), round) }
            form => (form.clone(), self.from),
        };
        let to = if matches!(self.form, Form::Stroke(_) | Form::Shape(2 | 3 | 9, _)) && !self.is_dot() { from } else { to };
        let half = (1 << far) / 2;
        Self {
            form, from, to, shift: (0, 0), whole: true, line: self.line.map(ink), inside: self.inside.map(ink),
            width: less(i32::from(self.width) + half).max(least.into()) as u8,
            edge: self.edge.map(|(by, of)| (less(i32::from(by) + half) as u8, ink(of))).filter(|(by, _)| *by > 0),
            marks: self.marks.iter().map(|mark| Mark { base: mark.base, what: match &mark.what { What::Pour { rows, ink: of, over } => What::Pour { rows: rows.clone(), ink: ink(*of), over: *over }, cut => cut.clone() } }).collect(),
            made: OnceLock::new(), extent: OnceLock::new(), small: OnceLock::new(), digest: OnceLock::new(),
        }
    }
}
/// Whether a box is one that a message and a file can say, all of it.
fn fits(a: Area) -> bool {
    const FAR: std::ops::RangeInclusive<i32> = -wire::FAR..=wire::FAR;
    [a.x, a.y, a.x.saturating_add(a.w), a.y.saturating_add(a.h)].iter().all(|n| FAR.contains(n)) && a.w <= wire::FAR && a.h <= wire::FAR
}
impl What {
    /// The same in another box, for good.
    fn stretched(&self, from: Area, to: Area) -> Self {
        match self {
            Self::Cut { points, width } => {
                let wide = i64::from(*width) * (i64::from(to.w) + i64::from(to.h)) / (i64::from(from.w) + i64::from(from.h)).max(1);
                Self::Cut { points: points.iter().map(|p| moved(*p, from, to)).collect(), width: wide.clamp(1, 255) as u8 }
            }
            Self::Pour { rows, ink, over } => {
                let area = extent(rows).map_or(Area::default(), |a| {
                    let (first, last) = (moved((a.x, a.y), from, to), moved((a.x + a.w - 1, a.y + a.h - 1), from, to));
                    Area::new(first.0, first.1, last.0 + 1 - first.0, last.1 + 1 - first.1).wider(2)
                });
                // Some of its rows at a time, for it can be large.
                let new: Vec<Row> = (area.y..area.y + area.h).step_by(64).flat_map(|y| {
                    let mut grid = Grid::new(Area::new(area.x, y, area.w, 64.min(area.y + area.h - y)), false);
                    stretch(rows, from, to, &mut grid);
                    grid.rows(|i| grid.cells[i])
                }).collect();
                Self::Pour { rows: new.into(), ink: *ink, over: *over }
            }
        }
    }
}
fn size(a: Area) -> Point { (a.w, a.h) }
fn pair(a: Area) -> shape::Box2 { ((a.x, a.y), size(a)) }
/// Where a point of something in one box lies once that fills another.
fn moved((x, y): Point, from: Area, to: Area) -> Point { (along(x, (from.x, from.w), (to.x, to.w)), along(y, (from.y, from.h), (to.y, to.h))) }
/// Set the cells whose places in the box `from` are among `rows`, which are in order, once that fills the box `to`.
fn stretch(rows: &[Row], from: Area, to: Area, grid: &mut Grid<bool>) {
    let part = grid.area;
    let columns: Vec<i32> = (part.x..part.x + part.w).map(|x| along(x, (to.x, to.w), (from.x, from.w))).collect();
    for (j, line) in grid.cells.chunks_exact_mut(part.w.max(1) as usize).enumerate() {
        let y = along(part.y + j as i32, (to.y, to.h), (from.y, from.h));
        for (_, x) in rows[rows.partition_point(|row| row.0 < y)..].iter().take_while(|row| row.0 == y) {
            let (first, end) = (columns.partition_point(|at| *at < x.start), columns.partition_point(|at| *at < x.end));
            line[first..end].fill(true);
        }
    }
}
/// Make what was poured between lines meet them again after a resize, which leaves the lines as wide as they were: a
/// part that lines enclose and that nearly all has the paint gets it all, and one that has hardly any gets none.
fn settle(poured: &mut Grid<bool>, solid: &Grid<bool>) {
    let mut seen = solid.cells.clone();
    let mut part = Vec::new();
    for first in 0..seen.len() {
        if std::mem::replace(&mut seen[first], true) { continue; }
        part.clear();
        part.push(first);
        let (mut next, mut open) = (0, false);
        while let Some(&i) = part.get(next) {
            next += 1;
            let mut sides = 0;
            for n in solid.beside(i) { sides += 1; if !std::mem::replace(&mut seen[n], true) { part.push(n); } }
            open |= sides < 4;
        }
        let with = part.iter().filter(|&&i| poured.cells[i]).count();
        if with * 10 <= part.len() { for &i in &part { poured.cells[i] = false; } }
        else if !open && with * 10 >= part.len() * 8 { for &i in &part { poured.cells[i] = true; } }
    }
}
/// Levels of the box `from` in another size, for a part of the box `to`: between the pixels when it grows, with the edges
/// as sharp as they were, and the mean of all that a pixel stands for when it shrinks. `unpacked` gives those of an area.
fn scaled(unpacked: impl Fn(Area) -> Grid<u8>, from: Area, to: Area, part: Area) -> Vec<u8> {
    /// For some new pixels some places among the old ones, in 256ths, and the first and the last pixel that these need.
    fn places(from: i32, to: i32, part: std::ops::Range<i32>) -> (Vec<Vec<i64>>, i32, i32) {
        let (from, to) = (i64::from(from), i64::from(to));
        let many = ((from + to - 1) / to).clamp(1, 16);
        let places: Vec<Vec<i64>> = (i64::from(part.start)..i64::from(part.end)).map(|i| (0..many).map(|n| ((2 * (i * many + n) + 1) * from * 128 / (to * many) - 128).clamp(0, (from - 1) * 256)).collect()).collect();
        let (first, last) = (places[0][0] >> 8, places[places.len() - 1][many as usize - 1] >> 8);
        (places, first as i32, (last + 1).min(from - 1) as i32)
    }
    let ((w, h), (to_w, to_h)) = (size(from), size(to));
    let (columns, left, right) = places(w, to_w, part.x - to.x..part.x - to.x + part.w);
    let (rows, top, foot) = places(h, to_h, part.y - to.y..part.y - to.y + part.h);
    let old = unpacked(Area::new(from.x + left, from.y + top, right + 1 - left, foot + 1 - top));
    let grows = i64::from(to_w) * 256 / i64::from(w).max(1);
    let grows = grows.max(i64::from(to_h) * 256 / i64::from(h).max(1)).max(256);
    let at = |x: i64, y: i64| i64::from(old.cells[((y.min(foot.into()) - i64::from(top)) * i64::from(old.area.w) + x.min(right.into()) - i64::from(left)) as usize]);
    let mut new = Vec::with_capacity((part.w * part.h) as usize);
    for down in &rows {
        for across in &columns {
            let mut sum = 0;
            for &y in down { for &x in across {
                let (i, j, u, v) = (x >> 8, y >> 8, x & 255, y & 255);
                let line = |j: i64| at(i, j) * (256 - u) + at(i + 1, j) * u;
                sum += line(j) * (256 - v) + line(j + 1) * v;
            } }
            // Fifteenths of 65536, spread about the middle by as much as it grows.
            let mean = sum / (down.len() * across.len()) as i64;
            let half = 15 * 32768;
            new.push((((mean - half) * grows / 256 + half + 32768) >> 16).clamp(0, 15) as u8);
        }
    }
    new
}

/// Some things that were drawn one after another, each with its name and the area that it paints on, and one that has
/// all of these.
#[derive(Clone, Default)]
struct Chunk {
    area: Area,
    things: Vec<(Id, Area, Arc<Thing>)>,
}
impl Chunk {
    /// After every change of its things.
    fn measure(&mut self) {
        self.area = self.things.iter().map(|t| t.1).reduce(Area::with).unwrap_or_default();
    }
}
/// A piece of the paper, `TILE` pixels on a side: all of it one paint that starts at an anchor of the drawing, or a color
/// for each pixel. So an area takes memory for its edge, however large it is.
#[derive(Clone)]
enum Piece { One(Paint, Point), Each(Canvas) }
impl Piece {
    fn area((i, j): Point) -> Area { Area::new(i * TILE, j * TILE, TILE, TILE) }
    fn bare() -> Self { Self::Each(Canvas::bare(TILE as usize, TILE as usize)) }
    /// Its pixels, to change some of them.
    fn each(&mut self, at: Point) -> &mut Canvas {
        if let Self::One(paint, anchor) = *self {
            let mut canvas = Canvas::new(TILE as usize, TILE as usize);
            let area = Self::area(at);
            canvas.paint_rows((area.x, area.y), &all_rows(area), paint, anchor);
            *self = Self::Each(canvas);
        }
        match self { Self::Each(canvas) => canvas, Self::One(..) => unreachable!("just made") }
    }
    fn is_bare(&self) -> bool { matches!(self, Self::Each(canvas) if canvas.is_bare()) }
    /// Whether the pixel with that number is bare.
    fn is_bare_at(&self, i: usize) -> bool { matches!(self, Self::Each(canvas) if canvas.cell(i).0 == BARE) }
    /// The smallest part of it with all that is painted.
    fn painted(&self) -> Option<Within> { match self { Self::One(..) => Some((0..TILE, 0..TILE)), Self::Each(canvas) => canvas.painted() } }
    fn moves(&self) -> bool { match self { Self::One(paint, _) => paint.material() != 0, Self::Each(canvas) => canvas.materials().is_some_and(|cells| cells.iter().any(|&m| m != 0 && m != BARE)) } }
    fn digest(&self) -> [u8; 32] {
        match self {
            Self::One(paint, (x, y)) => libpixcheck::sha256(&[&[paint.texture][..], &paint.color, &x.to_le_bytes(), &y.to_le_bytes()].concat()),
            Self::Each(canvas) => canvas.digest(),
        }
    }
    /// Paint it on a canvas with its first pixel at `corner`, as from far off, as far as an area of that reaches.
    fn paint(&self, canvas: &mut Canvas, at: Point, corner: Point, area: Area, far: u8) {
        let first = (at.0 * TILE >> far, at.1 * TILE >> far);
        match self {
            // From farther than a whole piece is one pixel.
            Self::One(paint, anchor) => canvas.paint_rows(corner, &all_rows(Area::new(first.0, first.1, (TILE >> far).max(1), (TILE >> far).max(1)).shared(area)), *paint, (anchor.0 >> far, anchor.1 >> far)),
            Self::Each(piece) => {
                let (at, on) = ((first.0 - corner.0, first.1 - corner.1), within(area.moved((-corner.0, -corner.1))));
                if far == 0 { canvas.copy(piece, at, &on); } else { canvas.copy(&piece.smaller(far.min(TILE.ilog2() as u8)), at, &on); }
            }
        }
    }
}
/// The pieces of the paper on which something other than its paint is, by their places in `TILE`s.
#[derive(Clone, Default)]
struct Paper {
    pieces: BTreeMap<Point, Arc<Piece>>,
    /// The SHA-256 of all of them, once somebody asked for the drawing's.
    digest: OnceLock<[u8; 32]>,
}
impl std::ops::Deref for Paper { type Target = BTreeMap<Point, Arc<Piece>>; fn deref(&self) -> &Self::Target { &self.pieces } }
impl From<BTreeMap<Point, Arc<Piece>>> for Paper { fn from(pieces: BTreeMap<Point, Arc<Piece>>) -> Self { Self { pieces, digest: OnceLock::new() } } }
impl Paper {
    /// The pieces, to change some of them.
    fn change(paper: &mut Arc<Self>) -> &mut BTreeMap<Point, Arc<Piece>> {
        let paper = Arc::make_mut(paper);
        paper.digest.take();
        &mut paper.pieces
    }
}
/// Where a thing is in the order.
type Spot = (usize, usize);

/// What a drawing has. A copy shares all of it, so that a history can keep many.
#[derive(Clone)]
pub struct Scene {
    /// What the paper is painted with wherever nothing else is, without an end.
    base: Paint,
    /// What else was painted on the paper itself.
    paper: Arc<Paper>,
    chunks: Vec<Arc<Chunk>>,
    count: usize,
    weight: usize,
    /// The number of the last operation that this user did alone.
    last: u32,
    /// For each person the number of the last thing that they began, and whether somebody has removed it: what still
    /// comes of that one is nothing any more. Whoever begins another has finished the one before it.
    open: BTreeMap<u8, (u32, bool)>,
    /// The parts of a drawing that is put under this one, while not all of them are here: the thing that they would be,
    /// by the number of the first, and their bytes.
    coming: Option<(Id, Arc<Vec<Arc<[u8]>>>)>,
}
impl Default for Scene {
    fn default() -> Self { Self { base: WHITE, paper: Arc::default(), chunks: Vec::new(), count: 0, weight: 0, last: 0, open: BTreeMap::new(), coming: None } }
}
const WHITE: Paint = Paint { texture: 0, color: [255; 3] };
impl Scene {
    fn each(&self, area: Area) -> impl DoubleEndedIterator<Item = (Spot, &(Id, Area, Arc<Thing>))> {
        self.chunks.iter().enumerate().filter(move |(_, chunk)| chunk.area.touches(area))
            .flat_map(move |(c, chunk)| chunk.things.iter().enumerate().filter(move |(_, thing)| thing.1.touches(area)).map(move |(i, thing)| ((c, i), thing)))
    }
    fn find(&self, id: Id) -> Option<Spot> {
        // What somebody takes was most often drawn lately.
        self.chunks.iter().enumerate().rev().find_map(|(c, chunk)| Some((c, chunk.things.iter().rposition(|t| t.0 == id)?)))
    }
    pub fn thing(&self, id: Id) -> Option<&Arc<Thing>> { let (c, i) = self.find(id)?; Some(&self.chunks[c].things[i].2) }
    fn push(&mut self, id: Id, mut thing: Thing) {
        thing.digest.take();
        if self.chunks.last().is_none_or(|chunk| chunk.things.len() >= CHUNK) { self.chunks.push(Arc::default()); }
        let chunk = Arc::make_mut(self.chunks.last_mut().expect("just made"));
        self.weight += thing.weight();
        self.count += 1;
        chunk.things.push((id, thing.bounds(), Arc::new(thing)));
        chunk.measure();
    }
    fn set(&mut self, (c, i): Spot, mut thing: Thing) {
        thing.digest.take();
        let chunk = Arc::make_mut(&mut self.chunks[c]);
        self.weight = self.weight + thing.weight() - chunk.things[i].2.weight();
        chunk.things[i] = (chunk.things[i].0, thing.bounds(), Arc::new(thing));
        chunk.measure();
    }
    fn remove(&mut self, (c, i): Spot) -> (Id, Arc<Thing>) {
        let chunk = Arc::make_mut(&mut self.chunks[c]);
        let (id, _, thing) = chunk.things.remove(i);
        chunk.measure();
        if chunk.things.is_empty() { self.chunks.remove(c); }
        self.weight -= thing.weight();
        self.count -= 1;
        (id, thing)
    }
    /// Put a thing just below the one at `to`, which lies lower.
    fn lower(&mut self, from: Spot, to: Spot) {
        let (id, thing) = self.remove(from);
        let chunk = Arc::make_mut(&mut self.chunks[to.0]);
        chunk.things.insert(to.1, (id, thing.bounds(), thing.clone()));
        chunk.measure();
        self.weight += thing.weight();
        self.count += 1;
    }
    /// Paint some rows of the paper, which are in order.
    fn paper(&mut self, rows: &[Row], paint: Paint) {
        let all = Arc::new(Piece::One(paint, (0, 0)));
        // By the piece's row, each of its rows once for all that lie on it.
        for rows in rows.chunk_by(|a, b| a.0.div_euclid(TILE) == b.0.div_euclid(TILE)) {
            let Some(area) = extent(rows) else { continue };
            let j = area.y.div_euclid(TILE);
            let paper = Paper::change(&mut self.paper);
            for i in area.x.div_euclid(TILE)..=(area.x + area.w - 1).div_euclid(TILE) {
                let (from, to) = (i * TILE, (i + 1) * TILE);
                if !rows.iter().any(|(_, x)| x.start < to && x.end > from) { continue; }
                // No two of the rows have a pixel in common.
                if rows.iter().filter(|(_, x)| x.start <= from && x.end >= to).count() == TILE as usize { paper.insert((i, j), all.clone()); continue; }
                let piece = paper.entry((i, j)).or_insert_with(|| Arc::new(Piece::bare()));
                Arc::make_mut(piece).each((i, j)).paint_rows((from, j * TILE), rows, paint, (0, 0));
            }
        }
    }
    /// Bare some rows of the paper.
    fn wipe(&mut self, rows: &[Row]) {
        let Some(area) = extent(rows) else { return };
        let met: Vec<Point> = self.pieces(area).map(|(at, _)| at).collect();
        if met.is_empty() { return; }
        let paper = Paper::change(&mut self.paper);
        for at in met {
            let Some(piece) = paper.get_mut(&at) else { continue };
            let area = Piece::area(at);
            // The path went by it.
            if cut(rows, &within(area)).is_empty() { continue; }
            Arc::make_mut(piece).each(at).wipe((area.x, area.y), rows);
            if piece.is_bare() { paper.remove(&at); }
        }
    }
    /// The pieces of the paper that touch an area, without looking for each that could.
    fn pieces(&self, area: Area) -> impl Iterator<Item = (Point, &Arc<Piece>)> {
        let (left, right) = (area.x.div_euclid(TILE), (area.x + area.w - 1).div_euclid(TILE));
        let (top, foot) = (area.y.div_euclid(TILE), (area.y + area.h - 1).div_euclid(TILE));
        let few = !area.is_empty() && i64::from(right - left + 1) * i64::from(foot - top + 1) <= self.paper.len() as i64;
        let near = few.then(|| (top..=foot).flat_map(move |j| (left..=right).map(move |i| (i, j))).filter_map(|at| Some((at, self.paper.get(&at)?))));
        let all = (!few && !area.is_empty()).then(|| self.paper.iter().map(|(at, tile)| (*at, tile)).filter(move |((i, j), _)| (left..=right).contains(i) && (top..=foot).contains(j)));
        near.into_iter().flatten().chain(all.into_iter().flatten())
    }
    /// Paint the lowest things on the paper while there are more than `most`, or more than one that take more memory than
    /// `room`. That changes no pixel.
    fn press(&mut self, most: usize, room: usize) {
        while self.count > most || self.weight > room && self.count > 1 {
            let (_, thing) = self.remove((0, 0));
            let pieces = Paper::change(&mut self.paper);
            // A row of pieces at a time.
            let bounds = thing.bounds();
            for j in bounds.y.div_euclid(TILE)..=(bounds.y + bounds.h - 1).div_euclid(TILE) {
                let mut rows: BTreeMap<i32, Vec<Row>> = BTreeMap::new();
                for (y, x) in thing.painted(Area::new(bounds.x, j * TILE, bounds.w, TILE)) {
                    for i in x.start.div_euclid(TILE)..=(x.end - 1).div_euclid(TILE) { rows.entry(i).or_default().push((y, x.start.max(i * TILE)..x.end.min((i + 1) * TILE))); }
                }
                for (i, rows) in rows {
                    let at = (i, j);
                    let area = Piece::area(at);
                    let layers = thing.layers(&within(area));
                    if let Some(Layer::Rows { paint, anchor, rows }) = layers.last() {
                        if many(rows) == pixels(area) { pieces.insert(at, Arc::new(Piece::One(*paint, if paint.is_plain() { (0, 0) } else { *anchor }))); continue; }
                    }
                    let old = pieces.entry(at).or_insert_with(|| Arc::new(Piece::bare()));
                    // As it shows on the paper: the soft edge of a letter has some of that.
                    let mut shown = Canvas::new(TILE as usize, TILE as usize);
                    shown.paint_rows((area.x, area.y), &all_rows(area), self.base, (0, 0));
                    old.paint(&mut shown, at, (area.x, area.y), area, 0);
                    for layer in layers { layer.paint(&mut shown, (area.x, area.y)); }
                    let old = Arc::make_mut(old).each(at);
                    for (y, x) in rows { old.copy(&shown, (0, 0), &(x.start - area.x..x.end - area.x, y - area.y..y - area.y + 1)); }
                }
            }
        }
    }
    /// Paint all that lies in an area onto a canvas with its first pixel at `corner`. The places are those that `from` has.
    fn paint(&self, canvas: &mut Canvas, corner: Point, area: Area, from: Far) {
        self.paint_things(canvas, corner, area, from, Cover::new(area), self.each(near(area, from.far)).rev().map(|(_, (.., thing))| &**thing));
    }
    /// Paint the paper and some things, which come with the topmost first, but for what `cover` hides already.
    fn paint_things<'a>(&self, canvas: &mut Canvas, corner: Point, area: Area, from: Far, mut cover: Cover, things: impl Iterator<Item = &'a Thing>) {
        if area.is_empty() { return; }
        // Until nothing below shows: where much was drawn over much, that is soon.
        let mut shown = Vec::new();
        for thing in things {
            if cover.is_full() { break; }
            cover.keep(layers(thing, area, from), &mut shown);
        }
        if !cover.is_full() {
            canvas.paint_rows(corner, &all_rows(area), self.base, (0, 0));
            self.paint_pieces(canvas, corner, area, from.far);
        }
        for layer in shown.iter().rev() { layer.paint(canvas, corner); }
    }
    fn paint_pieces(&self, canvas: &mut Canvas, corner: Point, area: Area, far: u8) {
        for (at, piece) in self.pieces(near(area, far)) { piece.paint(canvas, at, corner, area, far); }
    }
    /// The bytes that it takes beside another one, which shares most of it: its paper, its things, and their pictures.
    fn beside(&self, other: &Self) -> usize {
        let paper = if Arc::ptr_eq(&other.paper, &self.paper) { 0 } else {
            // Its list of pieces is its own, too.
            self.paper.iter().map(|(at, piece)| 32 + match &**piece { Piece::Each(canvas) if other.paper.get(at).is_none_or(|old| !Arc::ptr_eq(old, piece)) => canvas.bytes(), _ => 0 }).sum()
        };
        let first = self.chunks.iter().zip(&other.chunks).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let last = self.chunks[first..].iter().rev().zip(other.chunks[first..].iter().rev()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let things = |scene: &Self| -> Vec<Arc<Thing>> { scene.chunks[first..scene.chunks.len() - last].iter().flat_map(|chunk| &chunk.things).map(|thing| thing.2.clone()).collect() };
        let picture = |thing: &Thing| if let Form::Picture(image) = &thing.form { Some(image.clone()) } else { None };
        let theirs = things(other);
        let (known, pictures): (BTreeSet<_>, BTreeSet<_>) = (theirs.iter().map(Arc::as_ptr).collect(), theirs.iter().filter_map(|thing| picture(thing)).map(|image| Arc::as_ptr(&image)).collect());
        paper + things(self).iter().filter(|thing| !known.contains(&Arc::as_ptr(thing)))
            .map(|thing| thing.weight() + picture(thing).filter(|image| !pictures.contains(&Arc::as_ptr(image))).map_or(0, |image| image.bytes())).sum::<usize>()
    }
}
/// How a drawing is looked at: a pixel stands for a square of 2 to the power of `far`, and no line is thinner than `least`
/// of them.
#[derive(Clone, Copy, PartialEq)]
struct Far { far: u8, least: u8 }
const TRUE_SIZE: Far = Far { far: 0, least: 1 };
/// Which pixels of an area something hides that is wholly opaque there.
struct Cover { area: Area, cells: Vec<bool>, left: usize }
impl Cover {
    fn new(area: Area) -> Self { let n = pixels(area) as usize; Self { area, cells: vec![false; n], left: n } }
    fn is_full(&self) -> bool { self.left == 0 }
    /// Add those of a thing's layers that show, the topmost first, and hide what is under them.
    fn keep(&mut self, layers: Vec<Layer>, to: &mut Vec<Layer>) {
        for layer in layers.into_iter().rev() {
            let (Layer::Rows { rows, .. } | Layer::Colors { rows, .. }) = &layer else { to.push(layer); continue };
            let before = self.left;
            each_part(self.area, rows, |part| for cell in &mut self.cells[part] { self.left -= usize::from(!std::mem::replace(cell, true)); });
            if self.left < before { to.push(layer); }
        }
    }
}
/// The part of the drawing that an area shows from far off, with what is no thinner than a pixel or two there.
fn near(a: Area, far: u8) -> Area { Area::new(a.x << far, a.y << far, a.w << far, a.h << far).wider(4 << far) }
/// What a thing paints in an area as from far off.
fn layers(thing: &Thing, area: Area, from: Far) -> Vec<Layer> {
    if from == TRUE_SIZE { return thing.layers(&within(area)); }
    // What was poured into a thing and erased from it takes long to find, and is the same for all areas.
    if thing.marks.is_empty() { return thing.far_off(from).layers(&within(area)); }
    let (of, small) = thing.small.get_or_init(|| (from, Arc::new(thing.far_off(from))));
    if *of == from { small.layers(&within(area)) } else { thing.far_off(from).layers(&within(area)) }
}

/// A drawing.
#[derive(Clone, Default)]
pub struct Drawing {
    scene: Scene,
    /// `state` and `used`, once somebody asked for them.
    state: OnceLock<[u8; 32]>,
    used: OnceLock<Option<Area>>,
}
impl Kept for Drawing {
    fn beside(&self, other: &Self) -> usize { self.scene.beside(&other.scene) }
}
impl Drawing {
    /// A picture from elsewhere on white paper, as a thing that can be moved.
    pub fn of_picture(image: Image) -> Option<Self> {
        let mut drawing = Self::default();
        let (w, h) = image.size();
        let thing = Thing::picture(image, Area::new(0, 0, w, h))?;
        drawing.scene.last = 1;
        drawing.scene.push(Id { peer: BEFORE, local: 1 }, thing);
        Some(drawing)
    }
    /// What the paper is painted with where nothing else is.
    pub fn base(&self) -> Paint { self.scene.base }
    /// Whether it is as a new one: white paper with nothing on it, not even what is as white as that.
    pub fn is_empty(&self) -> bool { self.scene.count == 0 && self.scene.paper.is_empty() && self.scene.base == WHITE }
    /// Whether there is nothing to see or to save: the paper is as in a new drawing, and all that was drawn is wiped out.
    pub fn is_bare(&self) -> bool {
        self.scene.base == WHITE && !self.scene.paper.values().any(|tile| tile.painted().is_some()) && !self.scene.chunks.iter().flat_map(|chunk| &chunk.things).any(|(_, _, thing)| thing.extent().is_some())
    }
    /// The smallest area with everything that is drawn, also what is as white as the paper; `None` while nothing is.
    pub fn used(&self) -> Option<Area> {
        *self.used.get_or_init(|| {
            let mut all: Option<Area> = None;
            for ((i, j), tile) in self.scene.paper.iter() {
                let area = Area::new(i * TILE, j * TILE, TILE, TILE);
                if all.is_some_and(|all| all.shared(area) == area) { continue; }
                let Some((x, y)) = tile.painted() else { continue };
                let part = Area::new(area.x + x.start, area.y + y.start, x.end - x.start, y.end - y.start);
                all = Some(all.map_or(part, |all| all.with(part)));
            }
            // The outermost ones first, for nearly all others to lie within these.
            let things: Vec<&(Id, Area, Arc<Thing>)> = self.scene.chunks.iter().flat_map(|chunk| &chunk.things).collect();
            let far = [things.iter().min_by_key(|t| t.1.x), things.iter().min_by_key(|t| t.1.y), things.iter().max_by_key(|t| t.1.x + t.1.w), things.iter().max_by_key(|t| t.1.y + t.1.h)];
            for (_, bounds, thing) in far.into_iter().flatten().chain(&things) {
                if all.is_some_and(|all| all.shared(*bounds) == *bounds) { continue; }
                if let Some(part) = thing.extent() { all = Some(all.map_or(part, |all| all.with(part))); }
            }
            all
        })
    }
    /// Whether any of it moves.
    pub fn moves(&self) -> bool {
        let kind = |paint: Paint| paint.material() != 0;
        kind(self.scene.base) || self.scene.chunks.iter().flat_map(|chunk| &chunk.things).any(|(_, _, thing)| thing.inks().any(|ink| kind(ink.paint)))
            || self.scene.paper.values().any(|piece| piece.moves())
    }
    /// The box of the thing, or the piece of the paper, that is nearest to a place.
    pub fn nearest(&self, at: Point) -> Option<Area> {
        let away = |a: &Area| {
            let of = |at: i32, from: i32, size: i32| i64::from((from - at).max(at - from - size + 1).max(0));
            let (x, y) = (of(at.0, a.x, a.w), of(at.1, a.y, a.h));
            x * x + y * y
        };
        let pieces = self.scene.paper.keys().map(|(i, j)| Area::new(i * TILE, j * TILE, TILE, TILE));
        self.scene.chunks.iter().flat_map(|chunk| &chunk.things).map(|thing| thing.1).chain(pieces).min_by_key(away)
    }
    /// Whether anything can show in an area, by the boxes of what is drawn.
    pub fn reaches(&self, area: Area) -> bool { self.scene.each(area).next().is_some() || self.scene.pieces(area).next().is_some() }
    /// The pixels of a part of it.
    pub fn part(&self, area: Area) -> Canvas { self.part_from(area, 0) }
    /// The same seen from so far off that a pixel stands for a square of 2 to the power of `far`, by its places there.
    pub fn part_from(&self, area: Area, far: u8) -> Canvas {
        let mut canvas = Canvas::far_off(area.w.max(0) as usize, area.h.max(0) as usize, far);
        self.scene.paint(&mut canvas, (area.x, area.y), area, Far { far, least: 1 });
        canvas
    }

    /// Do an operation of this user's own, when there is no session. Returns whether it changed anything.
    pub fn act_alone(&mut self, op: &DrawOp) {
        self.scene.last += 1;
        self.act(Id { peer: BEFORE, local: self.scene.last }, op);
    }
    /// Do an operation: `id` is who did it, and its number among what they did.
    pub fn act(&mut self, id: Id, op: &DrawOp) {
        self.changes();
        // The number of the operation that began what this one goes on with.
        let begins = id.local.wrapping_sub(match op { DrawOp::Stroke { part, .. } | DrawOp::Letters { part, .. } => *part, _ => 0 });
        if self.scene.open.get(&id.peer).is_none_or(|open| open.0 != begins) { self.scene.open.insert(id.peer, (begins, false)); }
        match op {
            DrawOp::Stroke { tool: 6, look, points, .. } => self.erase(points, look.width),
            DrawOp::Stroke { part, look, points, .. } => match self.begun(id, *part) {
                Some((_, Some(spot))) => self.go_on(spot, points),
                Some((id, None)) => self.add(id, Thing::new(Form::Stroke(points.clone()), look)),
                None => {}
            },
            DrawOp::Shape { tool, look, points, .. } => self.add(id, Thing::new(Form::Shape(*tool, points.clone()), look)),
            DrawOp::Letters { part, paint, area, coverage, .. } => match self.begun(id, *part) {
                Some((_, Some(spot))) => self.write_on(spot, *area, coverage),
                Some((id, None)) => self.add(id, Thing::new(Form::Letters([(*area, coverage.clone())].into()), &Look { width: 1, line: Some(*paint), inside: None, edge: None })),
                None => {}
            },
            DrawOp::Fill { at, paint, .. } => self.pour(*at, (*paint).into()),
            DrawOp::Change { thing, change } => {
                if *change == Change::Remove { if let Some(open) = self.scene.open.get_mut(&thing.peer).filter(|open| open.0 == thing.local) { open.1 = true; } }
                let Some(spot) = self.scene.find(*thing) else { return };
                match self.scene.chunks[spot.0].things[spot.1].2.changed(change) {
                    Some(new) => self.scene.set(spot, new),
                    None if *change == Change::Remove => { self.scene.remove(spot); }
                    None => {}
                }
            }
            DrawOp::Put { part, rest, bytes, .. } => self.put(id, *part, *rest, bytes),
            DrawOp::Begin { .. } | DrawOp::Undo => {}
        }
        self.scene.press(MOST, ROOM);
    }
    fn changes(&mut self) { (self.state, self.used) = Default::default(); }
    /// Take a part of the drawing `bytes` (`Self::to_bytes`), and with the last one put that under all that is here: the
    /// things, and what was poured on the paper. One that is none, or that lacks a part, puts nothing there.
    fn put(&mut self, id: Id, part: u32, rest: Rest, bytes: &Arc<[u8]>) {
        let Some(local) = id.local.checked_sub(part) else { return };
        let first = Id { local, ..id };
        let mut parts = match self.scene.coming.take() { Some((of, parts)) if of == first && parts.len() == part as usize => parts, _ if part == 0 => Arc::default(), _ => return };
        if parts.iter().map(|part| part.len()).sum::<usize>() + bytes.len() > wire::MAX_PUT { return; }
        Arc::make_mut(&mut parts).push(bytes.clone());
        if rest == Rest::More { self.scene.coming = Some((first, parts)); return; }
        let Some((Self { scene: mut put, .. }, _)) = Self::from_bytes(pack::LAYOUT, &parts.concat(), None) else { return };
        put.press(0, 0);
        // The numbers of its things are the same on every side, and far from those of what is drawn with a tool.
        let mut next = local.wrapping_mul(MOST as u32 + 1);
        for chunk in &mut put.chunks { for thing in &mut Arc::make_mut(chunk).things { next = next.wrapping_add(1); thing.0 = Id { peer: id.peer, local: next | 1 << 31 }; } }
        put.chunks.append(&mut self.scene.chunks);
        // Somebody has painted all of the paper meanwhile, or else some of it.
        if self.scene.base != WHITE { (put.base, put.paper) = (self.scene.base, Arc::default()); }
        let paper = Paper::change(&mut put.paper);
        for (at, piece) in self.scene.paper.iter() {
            let (Some(tile), Piece::Each(over)) = (paper.get_mut(at), &**piece) else { paper.insert(*at, piece.clone()); continue };
            let tile = Arc::make_mut(tile).each(*at);
            over.each_run(None, |run| if run.material != BARE {
                let (x, y) = (run.x as i32, run.y as i32);
                tile.copy(over, (0, 0), &(x..x + run.width as i32, y..y + 1));
            });
        }
        self.scene = Scene { chunks: put.chunks, base: put.base, paper: put.paper, count: self.scene.count + put.count, weight: self.scene.weight + put.weight, ..self.scene.clone() };
    }
    /// The thing that an operation begins or goes on with, and where that is: `None` once somebody has removed it. One
    /// that was erased meanwhile, or that has become paper, begins again under its number, for the rest to be one thing.
    fn begun(&self, id: Id, part: u32) -> Option<(Id, Option<Spot>)> {
        if part == 0 { return Some((id, None)); }
        let first = Id { local: id.local.checked_sub(part)?, ..id };
        (!self.scene.open.get(&id.peer).is_some_and(|open| *open == (first.local, true))).then(|| (first, self.scene.find(first)))
    }
    /// Put a new thing on top of all others.
    fn add(&mut self, id: Id, thing: Option<Thing>) {
        if let Some(thing) = thing { self.scene.push(id, thing); }
    }
    fn go_on(&mut self, spot: Spot, more: &[Point]) {
        let old = &self.scene.chunks[spot.0].things[spot.1].2;
        let Form::Stroke(points) = &old.form else { return };
        // Somebody can have taken it before its rest came: that goes where the thing went.
        let more = more.iter().map(|p| (p.0 + old.to.x - old.from.x, p.1 + old.to.y - old.from.y));
        let all: Arc<[Point]> = points.iter().map(|p| old.now(*p)).chain(more).collect();
        let Some(mut new) = Thing::new(Form::Stroke(all), &old.look()) else { return };
        new.marks = old.marks.clone();
        new.keep_marks(old.to);
        (new.line, new.edge, new.whole, new.shift) = (old.line, old.edge, old.whole, old.shift);
        self.scene.set(spot, new);
    }
    fn write_on(&mut self, spot: Spot, area: Area, coverage: &Arc<[u8]>) {
        let old = &self.scene.chunks[spot.0].things[spot.1].2;
        let Form::Letters(parts) = &old.form else { return };
        let mut new = Thing { form: Form::Letters(parts.iter().cloned().chain([(area, coverage.clone())]).collect()), ..(**old).clone() }.renewed();
        new.from = old.from.with(area);
        // The new part is as much larger as the first ones are by now.
        let (first, last) = (moved((new.from.x, new.from.y), old.from, old.to), moved((new.from.x + new.from.w - 1, new.from.y + new.from.h - 1), old.from, old.to));
        new.to = Area::new(first.0, first.1, last.0 + 1 - first.0, last.1 + 1 - first.1);
        new.keep_marks(old.to);
        if fits(new.to) { self.scene.set(spot, new); }
    }
    /// Bare the paper along a path, and take that from every thing there.
    fn erase(&mut self, points: &Arc<[Point]>, width: u8) {
        let Some(area) = Area::round(points.iter().copied()).map(|a| a.wider(i32::from(width) + 1)) else { return };
        let rows = shape::stroke(points, width.into(), WHITE, &within(area));
        let met: Vec<(Spot, Thing)> = self.scene.each(area).filter(|(_, (_, _, thing))| thing.meets(area, &rows))
            .map(|(spot, (_, _, thing))| (spot, thing.with(Mark { base: thing.to, what: What::Cut { points: points.clone(), width } }))).collect();
        // From the last on, for the places of those before it to stay.
        for (spot, thing) in met.into_iter().rev() {
            if thing.shows() { self.scene.set(spot, thing); } else { self.scene.remove(spot); }
        }
        self.scene.wipe(&rows);
    }

    /// The topmost thing that shows within `near` pixels of a place, the nearer the better.
    pub fn shows(&self, at: Point, near: i32) -> Option<Id> {
        let spot = |r: i32| Area::new(at.0, at.1, 1, 1).wider(r);
        for r in [0, near / 2, near] {
            if let Some((_, (id, ..))) = self.scene.each(spot(r)).rev().find(|(_, (_, _, thing))| thing.covers(spot(r))) { return Some(*id); }
        }
        None
    }
    /// The topmost shape or text round a place, which need not show there.
    pub fn around(&self, at: Point) -> Option<Id> {
        let spot = Area::new(at.0, at.1, 1, 1);
        self.scene.each(spot).rev().find(|(_, (_, _, thing))| match &thing.form {
            Form::Letters(_) | Form::Picture(_) => true,
            Form::Shape(3 | 4 | 9, _) => thing.path((0, 0)).is_some_and(|path| !path.inside(&within(spot)).is_empty()),
            _ => false,
        }).map(|(_, (id, ..))| *id)
    }
    pub fn thing(&self, id: Id) -> Option<&Arc<Thing>> { self.scene.thing(id) }
    /// The number that `settle` gives a thing.
    pub fn number(&self, id: Id) -> Option<u32> { self.scene.chunks.iter().flat_map(|chunk| &chunk.things).position(|thing| thing.0 == id).map(|at| at as u32 + 1) }
    /// Number the things from 1 in their order, as each side of a session does when it begins.
    pub fn settle(&mut self) {
        let mut next = 0;
        for chunk in &mut self.scene.chunks {
            for thing in &mut Arc::make_mut(chunk).things { next += 1; thing.0 = Id { peer: BEFORE, local: next }; }
        }
        self.scene.last = next;
        self.scene.open.clear();
    }
}
