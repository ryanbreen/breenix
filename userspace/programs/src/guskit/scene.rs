//! What a drawing remembers beside its pixels: the things on it, in the order in which they lie on each other, and the
//! paper under them.
//!
//! A thing is what somebody drew with a tool: a stroke, a shape, or a text. It is kept as what it was drawn with, its
//! points and its paint, and so it is painted again, pixel for pixel, wherever it goes and however large it gets. What
//! was poured into it and what was erased from it are marks on it (`Mark`), which go with it. All places are signed
//! numbers of pixels on a drawing that has no size and no edge: the canvas, which a window shows and a file has, is the
//! part of it from `Drawing::corner` on.
//!
//! The canvas is always what its things and the paper give (`Drawing::render`). A stroke is only painted over it, and a
//! change of a thing paints again those that touch its old and its new place, which the boxes round 64 things each
//! find (`Chunk`). So all sides of a shared drawing, and somebody who opens a file or joins, have the same pixels.
//!
//! What lies on the paper itself is no thing: the picture that a drawing began with, what was poured on open paper, and
//! the oldest things of a drawing that has more of them than `MOST` or takes more memory for them than `ROOM`. These
//! look as before, and can no more be taken alone.
use super::canvas::{shape::{self, along, Path, Row, Within}, textures::Paint, Canvas, Kept};
use libcollab::{coverage, wire::{self, Area, Change, DrawOp, Id, Look, Point, Rest, BEFORE}};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

#[path = "pour.rs"] mod pour;
#[path = "pack.rs"] mod pack;
#[path = "lift.rs"] pub mod lift;

/// The most things of a drawing, and the most bytes that they take.
const MOST: usize = 20_000;
const ROOM: usize = 24 << 20;
/// The side of a piece of the paper.
const TILE: i32 = 64;
/// The things that share one box to find them by.
const CHUNK: usize = 64;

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
#[derive(Clone, Debug)]
pub enum Layer {
    Rows { paint: Paint, anchor: Point, rows: Vec<Row> },
    /// How much of each pixel of an area is painted, of 15.
    Levels { paint: Paint, anchor: Point, area: Area, levels: Vec<u8> },
}
impl Layer {
    fn moved(&self, (dx, dy): Point) -> Self {
        let to = |a: &Point| (a.0 + dx, a.1 + dy);
        match self {
            Self::Rows { paint, anchor, rows } => Self::Rows { paint: *paint, anchor: to(anchor), rows: rows.iter().map(|(y, x)| (y + dy, x.start + dx..x.end + dx)).collect() },
            Self::Levels { paint, anchor, area, levels } => Self::Levels { paint: *paint, anchor: to(anchor), area: area.moved((dx, dy)), levels: levels.clone() },
        }
    }
    /// The part of it in a window.
    fn cut(&self, window: &Within) -> Option<Self> {
        match self {
            Self::Rows { paint, anchor, rows } => {
                let from = rows.partition_point(|row| row.0 < window.1.start);
                let rows: Vec<Row> = rows[from..].iter().take_while(|row| row.0 < window.1.end)
                    .map(|(y, x)| (*y, x.start.max(window.0.start)..x.end.min(window.0.end))).filter(|(_, x)| x.start < x.end).collect();
                (!rows.is_empty()).then_some(Self::Rows { paint: *paint, anchor: *anchor, rows })
            }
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
            Self::Levels { paint, anchor, area, levels } => {
                let runs = levels.chunk_by(|a, b| a == b).map(|run| (run[0], run.len()));
                canvas.letters_from((area.x - corner.0, area.y - corner.1), area.w as usize, runs, *paint, (anchor.0 - corner.0, anchor.1 - corner.1));
            }
        }
    }
    /// Whether it paints any pixel of some rows.
    fn meets(&self, of: &[Row]) -> bool {
        match self {
            Self::Rows { rows, .. } => {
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
    fn rows(&self, is: impl Fn(usize) -> bool) -> Vec<Row> {
        let mut rows = Vec::new();
        if self.area.is_empty() { return rows; }
        for (j, start) in (0..self.cells.len()).step_by(self.area.w as usize).enumerate() {
            let line: Vec<bool> = (start..start + self.area.w as usize).map(&is).collect();
            super::canvas::each_stretch(&line, |x| rows.push((self.area.y + j as i32, self.area.x + x.start as i32..self.area.x + x.end as i32)));
        }
        rows
    }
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
    /// What a thing with marks paints, and where its box lay when that was found.
    made: OnceLock<(Point, Arc<Vec<Layer>>)>,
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
        };
        // A line has no inside.
        let inside = if matches!(form, Form::Shape(3 | 4 | 9, _)) { look.inside.map(ink) } else { None };
        if look.line.is_none() && inside.is_none() { return None; }
        Some(Self {
            form, width: look.width, line: look.line.map(ink), whole: false, inside, edge: look.edge.map(|(by, paint)| (by, ink(paint))),
            from, to: from, shift: (0, 0), marks: Vec::new(), made: OnceLock::new(),
        })
    }
    /// How it looks: the paint of its line and the one inside it.
    pub fn look(&self) -> Look {
        Look { width: self.width, line: self.line.map(|ink| ink.paint.into()), inside: self.inside.map(|ink| ink.paint.into()), edge: self.edge.map(|(by, ink)| (by, ink.paint.into())) }
    }
    /// The number of the tool that draws such a thing: 1 for every stroke.
    pub fn tool(&self) -> usize { match &self.form { Form::Stroke(_) => 1, Form::Shape(tool, _) => usize::from(*tool), Form::Letters(_) => 7 } }
    /// The box round its points, which a resize changes.
    pub fn place(&self) -> Area { self.to }
    pub fn shift(&self) -> Point { self.shift }
    fn is_dot(&self) -> bool { matches!(&self.form, Form::Stroke(points) if points.iter().all(|p| *p == points[0])) }
    /// Whether it can be made wider, and higher: a level line has no height to stretch.
    pub fn stretches(&self) -> (bool, bool) {
        let any = self.is_dot() || matches!(self.form, Form::Letters(_));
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
        self.layers(&within(spot)).iter().any(|layer| match layer { Layer::Rows { .. } => true, Layer::Levels { levels, .. } => levels.iter().any(|&l| l > 3) })
    }
    /// How far it goes at the least, instead of `by`, for some of it to show in an area. `None` if it shows nowhere.
    pub fn nearest(&self, by: Point, area: Area) -> Option<Point> {
        if self.covers(area.moved((-by.0, -by.1))) { return Some(by); }
        let shows = self.all().into_iter().flat_map(|layer| match layer {
            Layer::Rows { rows, .. } => rows,
            Layer::Levels { area, levels, .. } => { let of = Grid { area, cells: levels }; of.rows(|i| of.cells[i] > 3) }
        });
        // From the nearest pixel of each row to the area.
        let off = |from: i32, to: i32, low: i32, size: i32| (low - to).max(0) + (low + size - 1 - from).min(0);
        shows.map(|(y, x)| (by.0 + off(x.start + by.0, x.end - 1 + by.0, area.x, area.w), by.1 + off(y + by.1, y + by.1, area.y, area.h)))
            .min_by_key(|to| i64::from(to.0 - by.0).pow(2) + i64::from(to.1 - by.1).pow(2))
    }
    /// Whether the other is this very thing, in the same place with the same look.
    pub fn same(&self, other: &Self) -> bool {
        let form = match (&self.form, &other.form) {
            (Form::Stroke(a), Form::Stroke(b)) => Arc::ptr_eq(a, b) || a == b,
            (Form::Shape(of, a), Form::Shape(to, b)) => of == to && (Arc::ptr_eq(a, b) || a == b),
            (Form::Letters(a), Form::Letters(b)) => Arc::ptr_eq(a, b),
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
        match self.form { Form::Letters(_) => 0, _ if self.is_dot() && size(self.from) != size(self.to) => 0, _ => line(self.edge.map_or(0, |e| e.0)) }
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
            Form::Letters(_) => return None,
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
            let (at, layers) = self.made.get_or_init(|| ((self.to.x, self.to.y), Arc::new(self.marked())));
            let by = (self.to.x - at.0, self.to.y - at.1);
            let before = (window.0.start - by.0..window.0.end - by.0, window.1.start - by.1..window.1.end - by.1);
            return layers.iter().filter_map(|layer| layer.cut(&before)).map(|layer| if by == (0, 0) { layer } else { layer.moved(by) }).collect();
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
    /// All that it paints, wherever that is.
    pub fn all(&self) -> Vec<Layer> { self.layers(&within(self.bounds())) }
    /// What a thing with marks paints.
    fn marked(&self) -> Vec<Layer> {
        let cells = self.cells();
        let mut layers = Vec::new();
        for slots in [&cells.under, &cells.top.cells] {
            let mut rows: BTreeMap<Slot, Vec<Row>> = BTreeMap::new();
            let area = cells.top.area;
            for (j, line) in slots.chunks_exact(area.w.max(1) as usize).enumerate() {
                let mut x = area.x;
                for run in line.chunk_by(|a, b| a == b) {
                    let end = x + run.len() as i32;
                    if run[0] != 0 { rows.entry(run[0]).or_default().push((area.y + j as i32, x..end)); }
                    x = end;
                }
            }
            for (slot, rows) in rows {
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
    /// Every pixel of it, with its marks.
    fn cells(&self) -> Cells {
        let area = self.bounds();
        let window = within(area);
        let mut cells = Cells { top: Grid::new(area, 0), under: Vec::new(), solid: Vec::new(), levels: None };
        let mut under = Grid::new(area, 0);
        if let Some(ink) = self.inside { under.set(&self.rows(ink, INSIDE, &window), INSIDE); }
        let mut solid = Grid::new(area, false);
        if let Some(Grid { cells: levels, .. }) = self.letters(&window) {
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
                        if !same { settle(&mut poured, &solid); }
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
        let mut new = self.clone();
        match change {
            Change::Place { to, shift } => {
                let (wide, high) = self.stretches();
                new.to = Area { w: if wide { to.w } else { self.to.w }, h: if high { to.h } else { self.to.h }, ..*to };
                new.shift = *shift;
                let by = (new.to.x - self.to.x, new.to.y - self.to.y);
                if size(new.to) != size(self.to) || by != (shift.0 - self.shift.0, shift.1 - self.shift.1) { new.made = OnceLock::new(); }
            }
            Change::Points(points) => {
                let Form::Shape(tool @ (2 | 9), old) = &self.form else { return None };
                if *tool == 2 && points.len() != 2 || points.len() != old.len() { return None; }
                new.form = Form::Shape(*tool, points.clone());
                let to = Area::round(points.iter().copied())?;
                (new.from, new.to, new.made) = (to, to, OnceLock::new());
                new.keep_marks(self.to);
            }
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
                new.made = OnceLock::new();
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
        let mut new = Self { made: OnceLock::new(), ..self.clone() };
        new.marks.push(mark);
        new
    }
    /// Whether it paints anything.
    fn shows(&self) -> bool { !self.all().is_empty() }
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
                let mut grid = Grid::new(area, false);
                stretch(rows, from, to, &mut grid);
                Self::Pour { rows: grid.rows(|i| grid.cells[i]).into(), ink: *ink, over: *over }
            }
        }
    }
}
fn size(a: Area) -> Point { (a.w, a.h) }
fn pair(a: Area) -> shape::Box2 { ((a.x, a.y), size(a)) }
/// Where a point of something in one box lies once that fills another.
fn moved((x, y): Point, from: Area, to: Area) -> Point { (along(x, (from.x, from.w), (to.x, to.w)), along(y, (from.y, from.h), (to.y, to.h))) }
/// Set the cells whose places in the box `from` are among `rows`, once that fills the box `to`.
fn stretch(rows: &[Row], from: Area, to: Area, grid: &mut Grid<bool>) {
    let Some(area) = extent(rows) else { return };
    let mut old = Grid::new(area, false);
    old.set(rows, true);
    let part = grid.area;
    let columns: Vec<i32> = (part.x..part.x + part.w).map(|x| along(x, (to.x, to.w), (from.x, from.w))).collect();
    for (j, line) in grid.cells.chunks_exact_mut(part.w.max(1) as usize).enumerate() {
        let y = along(part.y + j as i32, (to.y, to.h), (from.y, from.h));
        for (cell, x) in line.iter_mut().zip(&columns) { *cell = old.get((*x, y)).unwrap_or(false); }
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
    /// The SHA-256 of what each thing is, once somebody asked for the drawing's.
    digests: OnceLock<Vec<[u8; 32]>>,
}
impl Chunk {
    /// After every change of its things.
    fn measure(&mut self) {
        self.area = self.things.iter().map(|t| t.1).reduce(Area::with).unwrap_or_default();
        self.digests.take();
    }
}
/// Where a thing is in the order.
type Spot = (usize, usize);

/// What a drawing has. A copy shares all of it, so that a history can keep many.
#[derive(Clone, Default)]
pub struct Scene {
    /// The pieces of the paper that are not white, by their places in `TILE`s.
    paper: Arc<BTreeMap<Point, Arc<Canvas>>>,
    chunks: Vec<Arc<Chunk>>,
    count: usize,
    weight: usize,
    /// The number of the last operation that this user did alone.
    last: u32,
    /// The things that somebody in the session removed: what comes of one of them after that is nothing any more.
    gone: Arc<BTreeSet<Id>>,
    /// The parts of a drawing that is put under this one, while not all of them are here: the thing that they would be,
    /// by the number of the first, and their bytes.
    coming: Option<(Id, Arc<Vec<Arc<[u8]>>>)>,
}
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
    fn push(&mut self, id: Id, thing: Thing) {
        if self.chunks.last().is_none_or(|chunk| chunk.things.len() >= CHUNK) { self.chunks.push(Arc::default()); }
        let chunk = Arc::make_mut(self.chunks.last_mut().expect("just made"));
        self.weight += thing.weight();
        self.count += 1;
        chunk.things.push((id, thing.bounds(), Arc::new(thing)));
        chunk.measure();
    }
    fn set(&mut self, (c, i): Spot, thing: Thing) {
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
    /// Change the paper in an area, piece by piece: each with its corner.
    fn paper(&mut self, area: Area, new: bool, mut to: impl FnMut(&mut Canvas, Point)) {
        let paper = Arc::make_mut(&mut self.paper);
        for j in area.y.div_euclid(TILE)..=(area.y + area.h - 1).div_euclid(TILE) {
            for i in area.x.div_euclid(TILE)..=(area.x + area.w - 1).div_euclid(TILE) {
                if new { paper.entry((i, j)).or_insert_with(|| Arc::new(Canvas::new(TILE as usize, TILE as usize))); }
                if let Some(tile) = paper.get_mut(&(i, j)) {
                    to(Arc::make_mut(tile), (i * TILE, j * TILE));
                    if tile.is_blank() { paper.remove(&(i, j)); }
                }
            }
        }
    }
    /// Paint the lowest things on the paper while there are too many. That changes no pixel.
    fn press(&mut self) {
        while self.count > MOST || self.weight > ROOM && self.count > 1 {
            let (_, thing) = self.remove((0, 0));
            self.paper(thing.bounds(), true, |tile, corner| {
                for layer in thing.layers(&within(Area::new(corner.0, corner.1, TILE, TILE))) { layer.paint(tile, corner); }
            });
        }
    }
    /// Paint all that lies in an area onto a canvas with its first pixel at `corner`: the paper, and `which` of the things.
    fn paint(&self, canvas: &mut Canvas, corner: Point, area: Area, which: impl Fn(Spot, Id) -> bool) {
        if area.is_empty() { return; }
        let window = within(area);
        for j in area.y.div_euclid(TILE)..=(area.y + area.h - 1).div_euclid(TILE) {
            for i in area.x.div_euclid(TILE)..=(area.x + area.w - 1).div_euclid(TILE) {
                let tile = Area::new(i * TILE, j * TILE, TILE, TILE);
                match self.paper.get(&(i, j)) {
                    Some(piece) => {
                        let on = within(area.moved((-corner.0, -corner.1)));
                        canvas.copy(piece, (tile.x - corner.0, tile.y - corner.1), &on);
                    }
                    None => {
                        let part = tile.shared(area);
                        let rows: Vec<Row> = (part.y..part.y + part.h).map(|y| (y, part.x..part.x + part.w)).collect();
                        canvas.paint_rows(corner, &rows, Paint::plain([255; 3]), (0, 0));
                    }
                }
            }
        }
        for (spot, (id, _, thing)) in self.each(area) {
            if !which(spot, *id) { continue; }
            for layer in thing.layers(&window) { layer.paint(canvas, corner); }
        }
    }
    /// The bytes of the paper that `before` does not share.
    fn paper_bytes(&self, before: Option<&Self>) -> usize {
        self.paper.iter().filter(|(at, tile)| before.and_then(|b| b.paper.get(at)).is_none_or(|old| !Arc::ptr_eq(old, tile))).map(|(_, tile)| Canvas::bytes(tile)).sum()
    }
}

/// A drawing: what a window shows of it, and what it has.
#[derive(Clone)]
pub struct Drawing {
    canvas: Canvas,
    scene: Scene,
    /// Where the canvas's first pixel lies on the drawing.
    corner: Point,
    /// `state`, once somebody asked for it.
    state: OnceLock<[u8; 32]>,
}
impl std::ops::Deref for Drawing {
    type Target = Canvas;
    fn deref(&self) -> &Canvas { &self.canvas }
}
impl Kept for Drawing {
    fn canvas(&self) -> &Canvas { &self.canvas }
    fn grow(&mut self, width: usize, height: usize) { self.grow(width, height); }
    fn bytes(&self, before: Option<&Self>) -> usize { Canvas::bytes(&self.canvas) + self.scene.paper_bytes(before.map(|b| &b.scene)) }
    fn state(&self) -> [u8; 32] { self.state() }
}
impl Drawing {
    pub fn new(width: usize, height: usize) -> Self { Self { canvas: Canvas::new(width, height), scene: Scene::default(), corner: (0, 0), state: OnceLock::new() } }
    pub fn canvas(&self) -> &Canvas { &self.canvas }
    /// Whether anything on it can be taken, or something on its paper moves from where it was drawn.
    pub fn has_things(&self) -> bool { self.scene.count > 0 || self.canvas.has_anchors() }
    /// Whether nothing is on it, also nothing that is as white as the paper.
    pub fn is_empty(&self) -> bool { self.scene.count == 0 && self.scene.paper.is_empty() }
    /// The part of the drawing that the canvas is.
    pub fn picture(&self) -> Area { let (w, h) = self.canvas.dimensions(); Area::new(self.corner.0, self.corner.1, w as i32, h as i32) }
    pub fn grow(&mut self, width: usize, height: usize) {
        let (w, h) = self.canvas.dimensions();
        self.canvas.grow(width, height);
        // Things can lie partly beyond the old edge.
        let all = self.picture();
        for new in [Area::new(all.x + w as i32, all.y, all.w - w as i32, all.h), Area::new(all.x, all.y + h as i32, all.w, all.h - h as i32)] { self.again(new); }
    }
    /// The canvas as all of its things and the paper give it.
    #[cfg(test)]
    #[allow(dead_code)] // Only the tests of the drawing itself compare with it.
    pub fn render(&self) -> Canvas {
        let mut canvas = Canvas::new(self.canvas.dimensions().0, self.canvas.dimensions().1);
        self.scene.paint(&mut canvas, self.corner, self.picture(), |_, _| true);
        canvas
    }
    /// Paint an area again.
    fn again(&mut self, area: Area) {
        let area = area.shared(self.picture());
        self.scene.paint(&mut self.canvas, self.corner, area, |_, _| true);
    }
    /// The canvas without some things.
    pub fn lifted(&self, but: &[Id]) -> Canvas {
        let mut canvas = self.canvas.clone();
        for area in but.iter().filter_map(|id| self.scene.thing(*id)).map(|thing| thing.bounds().shared(self.picture())) { self.scene.paint(&mut canvas, self.corner, area, |_, id| !but.contains(&id)); }
        canvas
    }

    /// Do an operation of this user's own, when there is no session. Returns whether it changed anything.
    pub fn act_alone(&mut self, op: &DrawOp) {
        self.scene.last += 1;
        self.act(Id { peer: BEFORE, local: self.scene.last }, op);
    }
    /// Do an operation: `id` is who did it, and its number among what they did.
    pub fn act(&mut self, id: Id, op: &DrawOp) {
        self.state.take();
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
                if *change == Change::Remove && thing.peer != BEFORE { Arc::make_mut(&mut self.scene.gone).insert(*thing); }
                let Some(spot) = self.scene.find(*thing) else { return };
                let old = self.scene.chunks[spot.0].things[spot.1].2.clone();
                let after = old.changed(change);
                let areas = [Some(old.bounds()), after.as_ref().map(Thing::bounds)];
                match (after, change) {
                    (Some(new), _) => self.scene.set(spot, new),
                    (None, Change::Remove) => { self.scene.remove(spot); }
                    _ => return,
                }
                match areas {
                    [Some(a), Some(b)] if a.wider(1).touches(b) => self.again(a.with(b)),
                    areas => for area in areas.into_iter().flatten() { self.again(area); },
                }
            }
            DrawOp::Clear => {
                self.scene = Scene { last: self.scene.last, ..Scene::default() };
                self.canvas.clear();
            }
            DrawOp::Put { part, rest, bytes, .. } => self.put(id, *part, *rest, bytes),
            DrawOp::Begin { .. } | DrawOp::Undo => {}
        }
        self.scene.press();
    }
    /// All things become paper. That changes no pixel.
    fn press(&mut self) {
        /// So many pieces of the paper, each way, are painted at once: a thing that lies on many is worked out once for them.
        const BLOCK: i32 = 16;
        let mut touched: BTreeMap<Point, BTreeSet<Point>> = BTreeMap::new();
        let places = |from: i32, size: i32| from.div_euclid(TILE)..=(from + size - 1).div_euclid(TILE);
        for (_, area, _) in self.scene.chunks.iter().flat_map(|chunk| &chunk.things) {
            for j in places(area.y, area.h) { for i in places(area.x, area.w) { touched.entry((i.div_euclid(BLOCK), j.div_euclid(BLOCK))).or_default().insert((i, j)); } }
        }
        let mut paper = (*self.scene.paper).clone();
        for ((x, y), tiles) in touched {
            let side = BLOCK * TILE;
            let area = Area::new(x * side, y * side, side, side);
            let mut block = Canvas::new(side as usize, side as usize);
            self.scene.paint(&mut block, (area.x, area.y), area, |_, _| true);
            for (i, j) in tiles {
                let mut tile = Canvas::new(TILE as usize, TILE as usize);
                tile.copy(&block, (area.x - i * TILE, area.y - j * TILE), &(0..TILE, 0..TILE));
                if tile.is_blank() { paper.remove(&(i, j)); } else { paper.insert((i, j), Arc::new(tile)); }
            }
        }
        self.scene = Scene { paper: Arc::new(paper), chunks: Vec::new(), count: 0, weight: 0, ..self.scene.clone() };
    }
    /// Take a part of the drawing `bytes` (`Self::to_bytes`), and with the last one put that under all that is here: the
    /// things, and what was poured on the paper. One that is none, or that lacks a part, puts nothing there.
    fn put(&mut self, id: Id, part: u32, rest: Rest, bytes: &Arc<[u8]>) {
        let Some(local) = id.local.checked_sub(part) else { return };
        let first = Id { local, ..id };
        let mut parts = match self.scene.coming.take() { Some((of, parts)) if of == first && parts.len() == part as usize => parts, _ if part == 0 => Arc::default(), _ => return };
        if parts.iter().map(|part| part.len()).sum::<usize>() + bytes.len() > wire::MAX_PUT { return; }
        Arc::make_mut(&mut parts).push(bytes.clone());
        if rest == Rest::More { self.scene.coming = Some((first, parts)); return; }
        let Some(mut put) = Self::from_bytes(1, 1, &parts.concat(), None) else { return };
        if rest == Rest::Paper { put.press(); }
        // The numbers of its things are the same on every side, and far from those of what is drawn with a tool.
        let mut next = local.wrapping_mul(MOST as u32 + 1);
        let mut chunks = put.scene.chunks;
        for chunk in &mut chunks { for thing in &mut Arc::make_mut(chunk).things { next = next.wrapping_add(1); thing.0 = Id { peer: id.peer, local: next | 1 << 31 }; } }
        chunks.append(&mut self.scene.chunks);
        self.scene.chunks = chunks;
        self.scene.count += put.scene.count;
        self.scene.weight += put.scene.weight;
        let paper = Arc::make_mut(&mut put.scene.paper);
        for (at, over) in self.scene.paper.iter() {
            let Some(tile) = paper.get_mut(at) else { paper.insert(*at, over.clone()); continue };
            let tile = Arc::make_mut(tile);
            over.each_run(None, |run| {
                let paint = if run.material != 0 { Paint::moving(run.material, run.color) } else { (run.color != [255; 3]).then_some(Paint::plain(run.color)) };
                let (x, y) = (run.x as i32, run.y as i32);
                if let Some(paint) = paint { tile.paint_rows((0, 0), &[(y, x..x + run.width as i32)], paint, run.anchor); }
            });
        }
        self.scene.paper = put.scene.paper;
        self.again(self.picture());
    }
    /// The thing that an operation begins or goes on with, and where that is: `None` once somebody has removed it. One
    /// that was erased meanwhile, or that has become paper, begins again under its number, for the rest to be one thing.
    fn begun(&self, id: Id, part: u32) -> Option<(Id, Option<Spot>)> {
        if part == 0 { return Some((id, None)); }
        let first = Id { local: id.local.checked_sub(part)?, ..id };
        (!self.scene.gone.contains(&first)).then(|| (first, self.scene.find(first)))
    }
    /// Put a new thing on top of all others.
    fn add(&mut self, id: Id, thing: Option<Thing>) {
        let Some(thing) = thing else { return };
        for layer in thing.layers(&within(self.picture())) { layer.paint(&mut self.canvas, self.corner); }
        self.scene.push(id, thing);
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
        let area = old.bounds().with(new.bounds());
        self.scene.set(spot, new);
        self.again(area);
    }
    fn write_on(&mut self, spot: Spot, area: Area, coverage: &Arc<[u8]>) {
        let old = &self.scene.chunks[spot.0].things[spot.1].2;
        let Form::Letters(parts) = &old.form else { return };
        let mut new = Thing { form: Form::Letters(parts.iter().cloned().chain([(area, coverage.clone())]).collect()), made: OnceLock::new(), ..(**old).clone() };
        new.from = old.from.with(area);
        // The new part is as much larger as the first ones are by now.
        let (first, last) = (moved((new.from.x, new.from.y), old.from, old.to), moved((new.from.x + new.from.w - 1, new.from.y + new.from.h - 1), old.from, old.to));
        new.to = Area::new(first.0, first.1, last.0 + 1 - first.0, last.1 + 1 - first.1);
        new.keep_marks(old.to);
        let area = old.bounds().with(new.bounds());
        self.scene.set(spot, new);
        self.again(area);
    }
    /// Bare the paper along a path, and take that from every thing there.
    fn erase(&mut self, points: &Arc<[Point]>, width: u8) {
        let Some(area) = Area::round(points.iter().copied()).map(|a| a.wider(i32::from(width) + 1)) else { return };
        let white = Paint::plain([255; 3]);
        let rows = shape::stroke(points, width.into(), white, &within(area));
        let met: Vec<(Spot, Thing)> = self.scene.each(area).filter(|(_, (_, _, thing))| thing.layers(&within(area)).iter().any(|layer| layer.meets(&rows)))
            .map(|(spot, (_, _, thing))| (spot, thing.with(Mark { base: thing.to, what: What::Cut { points: points.clone(), width } }))).collect();
        // From the last on, for the places of those before it to stay.
        for (spot, thing) in met.into_iter().rev() {
            if thing.shows() { self.scene.set(spot, thing); } else { self.scene.remove(spot); }
        }
        self.scene.paper(area, false, |tile, corner| tile.paint_rows(corner, &rows, white, (0, 0)));
        self.canvas.paint_rows(self.corner, &rows, white, (0, 0));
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
            Form::Letters(_) => true,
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
        self.scene.gone = Arc::default();
    }
}
