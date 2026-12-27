//! The pixels of a drawing for whoever shows it: pieces of `SIDE` texels that are made where somebody looks, and made again
//! where the drawing changed.
//!
//! At level 0 a texel is a pixel of the drawing. At each level above that it is a square twice as wide, for a view from
//! far off. There what is drawn is painted at that size, no thinner than a texel, on a canvas twice as wide and high, and
//! each texel is the mean of four of its pixels. So thin lines stay, and nothing shimmers while the view moves, for a texel
//! has its place on the drawing.
//!
//! A piece has 16 cells, and only those are made again in which a thing that changed paints or painted. While somebody has
//! things in hand, each cell that they come to keeps what lies under the lowest of them and what lies between and over them
//! (`Lifted`), so that a move paints only the things in hand again.
//!
//! And what somebody only moves keeps its pixels. So it is painted once, alone on the paper, as far as it shows: that is its
//! picture (`Carried`). Where nothing else lies, a cell that it comes to takes its texels from there (`Step`), on the
//! graphics card, and nothing about them is made again. A text that somebody resizes, or another thing whose pixels take
//! long to find, gets such a picture in each size, and shows in that size once all that is seen of it is made.
use super::{differ, layers, near, Row, Area, Canvas, Cover, Drawing, Far, Id, Layer, Paint, Piece, Point, Scene, Spot, Thing, TRUE_SIZE};
use libcollab::wire;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SIDE: i32 = 128;
/// The highest level: a sixteenth of true size.
pub const LEVELS: u8 = 4;
/// The most pieces of the drawing on the graphics card at once. That is 56 MB: the program has 192, and QEMU's graphics card takes no surface of more than
/// 16,384 pages.
pub const PIECES: i32 = 900;
/// The side of a cell, and how many of them lie side by side in a piece.
const CELL: i32 = 32;
const CELLS: i32 = SIDE / CELL;
const ALL: u16 = u16::MAX;

/// Texels that are new: those of an area of the level, `None` for paper on which nothing lies. `before` are the ones that
/// were there, if they are known.
pub struct Patch { pub area: Area, pub now: Option<Canvas>, pub before: Option<Canvas> }
/// What whoever shows the pieces does next.
pub enum Step {
    /// Put new texels on the pieces.
    Paint(Patch),
    /// Put new texels on the picture of the thing in hand.
    Picture(Patch),
    /// Give an area of the pieces the texels that the picture has from a place on.
    Take(Area, Point),
}

struct Tile {
    /// Whether all of it was made once.
    made: bool,
    /// Which of its cells are not as the drawing is, a bit for each.
    stale: u16,
    lifted: BTreeMap<i32, Lifted>,
}
impl Tile {
    /// Forget the cells in which something paints some rows. `twice` as wide as the texels.
    fn mark(&mut self, at: Point, twice: bool, rows: impl Iterator<Item = Row>, also_lifted: bool) {
        let size = if twice { 2 * CELL } else { CELL };
        for (y, x) in rows {
            let j = y.div_euclid(size) - at.1 * CELLS;
            for i in x.start.div_euclid(size) - at.0 * CELLS..=(x.end - 1).div_euclid(size) - at.0 * CELLS { self.forget(i, j, also_lifted); }
        }
    }
    fn forget(&mut self, i: i32, j: i32, also_lifted: bool) {
        if !(0..CELLS).contains(&i) || !(0..CELLS).contains(&j) { return; }
        self.stale |= 1 << (j * CELLS + i);
        if also_lifted { self.lifted.remove(&(j * CELLS + i)); }
    }
}
struct Lifted { under: Canvas, after: Vec<Vec<Layer>>, now: Option<Canvas> }

/// A thing in hand that was moved or resized, and the picture of it alone on the paper: the texels of the level as they would be
/// with `thing` where it lay when this began, and nothing else.
struct Carried {
    id: Id,
    thing: Arc<Thing>,
    /// How many texels it has come since, unless its pixels fall differently on the texels there.
    by: Option<Point>,
    /// The pieces of the picture, and which of their cells are made, a bit for each.
    made: BTreeMap<Point, u16>,
}
impl Carried {
    /// Where it is now, if it is still the same but for its place.
    fn at(mut self, now: &Thing, level: u8) -> Option<Self> {
        let by = self.thing.way_to(now)?;
        self.by = (by.0 & ((1 << level) - 1) == 0 && by.1 & ((1 << level) - 1) == 0).then_some((by.0 >> level, by.1 >> level));
        Some(self)
    }
}
/// What lies in some area beside the paper: nothing, the carried thing alone, or something else.
#[derive(PartialEq)]
enum Lies { Nothing, Alone, Others }
/// The cells of an area, each with its piece and its number there.
fn cells(a: Area) -> impl Iterator<Item = (Point, i32, i32)> {
    let last = |at: i32, size: i32| (at + size - 1).div_euclid(CELL);
    (a.y.div_euclid(CELL)..=last(a.y, a.h)).flat_map(move |y| (a.x.div_euclid(CELL)..=last(a.x, a.w)).map(move |x| ((x.div_euclid(CELLS), y.div_euclid(CELLS)), x.rem_euclid(CELLS), y.rem_euclid(CELLS))))
}
fn cell_of(at: Point, i: i32, j: i32, many: i32) -> Area { Area::new(at.0 * SIDE + i * CELL, at.1 * SIDE + j * CELL, many * CELL, CELL) }
/// The cells of a row of a piece from the first one that is set in `of`, for as long as they are, as an area and as bits.
fn side_by_side(at: Point, of: u16, most: i32) -> (Area, u16) {
    let first = of.trailing_zeros() as i32;
    let many = (first..(first / CELLS + 1) * CELLS).take_while(|n| of >> n & 1 == 1).count().min(most as usize) as i32;
    (cell_of(at, first % CELLS, first / CELLS, many), ((1u32 << many) - 1 << first) as u16)
}

#[derive(Default)]
pub struct Tiles {
    drawing: Drawing,
    /// The things in hand, in their order on the drawing, as they are now.
    held: Vec<(Id, Arc<Thing>)>,
    carried: Option<Carried>,
    level: u8,
    tiles: BTreeMap<Point, Tile>,
}
fn area_of(at: Point) -> Area { Area::new(at.0 * SIDE, at.1 * SIDE, SIDE, SIDE) }
/// How things are painted for a level, and whether that is on twice as many pixels each way.
fn of_level(level: u8) -> (Far, bool) { if level == 0 { (TRUE_SIZE, false) } else { (Far { far: level - 1, least: 2 }, true) } }
fn wide(a: Area, twice: bool) -> Area { if twice { Area::new(a.x * 2, a.y * 2, a.w * 2, a.h * 2) } else { a } }
fn blank(area: Area, level: u8) -> Canvas { let (from, twice) = of_level(level); let a = wide(area, twice); Canvas::far_off(a.w as usize, a.h as usize, from.far) }
/// The texels of an area of a level where nothing lies on the paper.
pub fn paper(base: wire::Paint, area: Area, level: u8) -> Canvas {
    let mut canvas = blank(area, level);
    let base = Paint::from(base);
    let a = wide(area, level > 0);
    canvas.paint_rows((a.x, a.y), &super::all_rows(a), base, (0, 0));
    if level > 0 { canvas.halved(base.material()) } else { canvas }
}
/// Where a thing that one drawing has shows, if it is in hand there.
fn shown<'a>(held: &'a [(Id, Arc<Thing>)], id: Id, thing: &'a Arc<Thing>) -> &'a Arc<Thing> { held.iter().find(|h| h.0 == id).map_or(thing, |h| &h.1) }

impl Tiles {
    pub fn base(&self) -> wire::Paint { self.drawing.scene.base.into() }
    /// Show a drawing with those things as they are in hand, at a level. What is made already and still true stays.
    /// Returns the areas of the pieces that have texels of a new picture (`picture`) already, for it to take them over
    /// before the next step.
    pub fn show(&mut self, drawing: &Drawing, held: Vec<(Id, Thing)>, level: u8) -> Vec<Area> {
        let mut held: Vec<(Id, Arc<Thing>)> = held.into_iter().filter(|(id, _)| drawing.scene.find(*id).is_some()).map(|(id, thing)| (id, Arc::new(thing))).collect();
        held.sort_by_key(|(id, _)| drawing.scene.find(*id));
        held.dedup_by_key(|(id, _)| *id);
        if level != self.level { self.tiles.clear(); self.carried = None; self.level = level; }
        let (old, was) = (&self.drawing.scene, &self.held);
        let (mut things, mut areas) = (Vec::new(), Vec::new());
        if !old.changes(was, &drawing.scene, &held, &mut things, &mut areas) { self.tiles.clear(); }
        if !was.iter().map(|h| h.0).eq(held.iter().map(|h| h.0)) { for tile in self.tiles.values_mut() { tile.lifted.clear(); } }
        // The things in hand, now and before, as they show.
        let mut moved = Vec::new();
        for (id, _) in was.iter().chain(&held) {
            let (Some(a), Some(b)) = (old.thing(*id), drawing.scene.thing(*id)) else { continue };
            let (a, b) = (shown(was, *id, a), shown(&held, *id, b));
            if !Arc::ptr_eq(a, b) && !a.same(b) { moved.push([a.clone(), b.clone()]); }
        }
        let kept = self.carry(&drawing.scene, &held);
        let (from, twice) = of_level(level);
        // Of a shape with another size most looks the same: only where it does not, a cell is made again.
        let (shapes, moved): (Vec<_>, Vec<_>) = moved.into_iter().partition(|both| both.iter().all(|thing| thing.is_light()));
        for [a, b] in &shapes {
            for (at, tile) in &mut self.tiles {
                let of = wide(area_of(*at), twice);
                let reach = near(of, from.far);
                if !reach.touches(a.bounds()) && !reach.touches(b.bounds()) { continue; }
                tile.mark(*at, twice, differ(&layers(a, of, from), &layers(b, of, from)).into_iter(), false);
            }
        }
        for (thing, also_lifted) in things.iter().map(|t| (t, true)).chain(moved.iter().flatten().map(|t| (t, false))) {
            let bounds = thing.bounds();
            // Letters say sooner where they are than what they paint there.
            let written = thing.is_written().then(|| if from == TRUE_SIZE { thing.clone() } else { Arc::new(thing.far_off(from)) });
            for (at, tile) in &mut self.tiles {
                let of = wide(area_of(*at), twice);
                if !near(of, from.far).touches(bounds) { continue; }
                let Some(written) = &written else { tile.mark(*at, twice, layers(thing, of, from).iter().flat_map(Layer::painted), also_lifted); continue };
                for (_, i, j) in cells(area_of(*at)) { if written.reaches(wide(cell_of(*at, i, j, 1), twice)) { tile.forget(i, j, also_lifted); } }
            }
        }
        for area in areas {
            let last = |at: i32, size: i32| (at + size - 1 >> level).div_euclid(CELL);
            let first = |at: i32| (at >> level).div_euclid(CELL);
            for ((x, y), tile) in &mut self.tiles {
                for j in first(area.y)..=last(area.y, area.h) { for i in first(area.x)..=last(area.x, area.w) { tile.forget(i - x * CELLS, j - y * CELLS, true); } }
            }
        }
        (self.drawing, self.held) = (drawing.clone(), held);
        kept
    }
    /// Go on with the picture of the thing in hand, or begin one of a thing that was moved or resized now. Returns what the
    /// pieces have of a new one.
    fn carry(&mut self, scene: &Scene, held: &[(Id, Arc<Thing>)]) -> Vec<Area> {
        let level = self.level;
        let old = self.carried.take().filter(|_| scene.base.is_plain() && scene.base == self.drawing.scene.base);
        self.carried = old.and_then(|old| { let now = &held.iter().find(|h| h.0 == old.id)?.1; old.at(now, level) });
        if self.carried.is_some() || !scene.base.is_plain() { return Vec::new(); }
        let (was, before) = (&self.held, &self.drawing.scene);
        let new = held.iter().find_map(|(id, now)| {
            let thing = shown(was, *id, before.thing(*id)?).clone();
            match thing.way_to(now) {
                Some((0, 0)) => None,
                Some(_) => Carried { id: *id, thing, by: None, made: BTreeMap::new() }.at(now, level),
                None if now.is_light() => None,
                None => Some(Carried { id: *id, thing: now.clone(), by: Some((0, 0)), made: BTreeMap::new() }),
            }
        });
        let Some(mut new) = new else { return Vec::new() };
        if shown(held, new.id, &new.thing).same(&new.thing) { self.carried = Some(new); return Vec::new(); }
        let mut kept = Vec::new();
        let bounds = new.thing.bounds();
        for (at, tile) in self.tiles.iter().filter(|(at, tile)| tile.made && self.seen_from(area_of(**at)).touches(bounds)) {
            let mut left = !tile.stale;
            let mut made = 0;
            while left != 0 {
                let (area, bits) = side_by_side(*at, left, 1);
                left &= !bits;
                if self.lies(before, was, new.id, area) == Lies::Alone { made |= bits; }
            }
            if made != 0 { new.made.insert(*at, made); }
            while made != 0 { let (area, bits) = side_by_side(*at, made, CELLS); made &= !bits; kept.push(area); }
        }
        self.carried = Some(new);
        kept
    }
    /// The part of the drawing that what shows in an area can lie on.
    fn seen_from(&self, area: Area) -> Area { let (from, twice) = of_level(self.level); near(wide(area, twice), from.far) }
    fn lies(&self, scene: &Scene, held: &[(Id, Arc<Thing>)], id: Id, area: Area) -> Lies {
        let reach = self.seen_from(area);
        let of_others = scene.each(reach).any(|(_, (other, ..))| !held.iter().any(|h| h.0 == *other) && *other != id) || scene.pieces(reach).next().is_some();
        let here = |thing: &Thing| thing.bounds().touches(reach);
        if of_others || held.iter().any(|h| h.0 != id && here(&h.1)) { return Lies::Others; }
        if held.iter().find(|h| h.0 == id).map_or_else(|| scene.thing(id).is_some_and(|thing| here(thing)), |h| here(&h.1)) { Lies::Alone } else { Lies::Nothing }
    }
    /// The area of the picture that has all of the thing in hand, and how far that has come, if there is a picture.
    pub fn picture(&self) -> Option<(Area, Option<Point>)> {
        let carried = self.carried.as_ref()?;
        let (b, level) = (carried.thing.bounds(), self.level);
        let (x, y) = (b.x >> level, b.y >> level);
        // With the paper round it that a cell has which it only touches.
        Some((Area::new(x, y, (b.x + b.w - 1 >> level) + 1 - x, (b.y + b.h - 1 >> level) + 1 - y).wider(CELL + 8), carried.by))
    }
    /// Forget the pieces of the picture that nobody keeps.
    pub fn retain_picture(&mut self, keep: impl Fn(Point) -> bool) { if let Some(carried) = &mut self.carried { carried.made.retain(|at, _| keep(*at)); } }
    /// Do without a picture: there is no room for it.
    pub fn put_down(&mut self) { self.carried = None; }
    /// Make some of the picture that an area takes, if that is not there yet. `from` is where it lies there.
    fn missing(&mut self, from: Area) -> Option<Patch> {
        let made = &self.carried.as_ref()?.made;
        let (piece, i, j) = cells(from).find(|(piece, i, j)| made.get(piece).is_none_or(|made| made >> (j * CELLS + i) & 1 == 0))?;
        // It and those beside it that are needed too, or the whole piece.
        let whole = cells(from).filter(|(of, ..)| *of == piece).count() as i32 == CELLS * CELLS;
        let needed = cells(from).filter(|(of, x, y)| *of == piece && (whole || *y == j && *x >= i)).fold(0u16, |all, (_, x, y)| all | 1 << (y * CELLS + x));
        let needed = needed & !made.get(&piece).copied().unwrap_or(0);
        let (area, bits) = if needed == ALL { (area_of(piece), ALL) } else { side_by_side(piece, needed, CELLS) };
        let patch = self.pictured(area)?;
        *self.carried.as_mut()?.made.entry(piece).or_default() |= bits;
        Some(patch)
    }
    /// Make some of the picture that a piece needs before it can show the thing in hand where and as it is now: `None` once
    /// that is nothing. With all of it there for each piece that is seen, one frame can show all of it.
    pub fn prepare(&mut self, at: Point) -> Option<Patch> {
        let (id, by) = self.carried.as_ref().and_then(|carried| Some((carried.id, carried.by?)))?;
        let mut left = self.tiles.get(&at).map_or(ALL, |tile| tile.stale);
        while left != 0 {
            let (area, bits, lies) = self.together(at, left, id);
            left &= !bits;
            if let Some(patch) = Some(area).filter(|_| lies == Lies::Alone).and_then(|area| self.missing(area.moved((-by.0, -by.1)))) { return Some(patch); }
        }
        None
    }
    /// The first cells of a piece that go at once, of those that are set: all of it, some side by side, or one.
    fn together(&self, at: Point, of: u16, id: Id) -> (Area, u16, Lies) {
        let lies = |(area, bits): (Area, u16)| (area, bits, self.lies(&self.drawing.scene, &self.held, id, area));
        let one = side_by_side(at, of, 1);
        // Some cells can have the thing in one of them and go beyond the picture with another, which only the paper has. One
        // that the thing touches never does.
        let has = |area: Area| self.picture().is_some_and(|(all, by)| by.is_some_and(|by| { let from = area.moved((-by.0, -by.1)); all.shared(from) == from }));
        [Some((area_of(at), ALL)).filter(|_| of == ALL), Some(side_by_side(at, of, CELLS)).filter(|row| row.1 != one.1)].into_iter().flatten()
            .map(lies).find(|(area, _, lies)| match lies { Lies::Nothing => true, Lies::Alone => has(*area), Lies::Others => false }).unwrap_or_else(|| lies(one))
    }
    /// The next step for a piece that needs no more than the picture and the paper, if there is one.
    fn step(&mut self, at: Point) -> Option<Step> {
        let (id, by) = self.carried.as_ref().and_then(|carried| Some((carried.id, carried.by?)))?;
        let stale = self.tiles.get(&at)?.stale;
        let (area, bits, lies) = self.together(at, stale, id);
        if lies == Lies::Others { return None; }
        let from = area.moved((-by.0, -by.1));
        if let Some(patch) = Some(from).filter(|_| lies == Lies::Alone).and_then(|from| self.missing(from)) { return Some(Step::Picture(patch)); }
        let tile = self.tiles.get_mut(&at)?;
        tile.stale &= !bits;
        tile.made = true;
        // What was painted there last is not what is there now.
        for (n, lifted) in &mut tile.lifted { if bits >> n & 1 == 1 { lifted.now = None; } }
        Some(if lies == Lies::Alone { Step::Take(area, (from.x, from.y)) } else { Step::Paint(Patch { area, now: None, before: None }) })
    }
    /// An area of the picture.
    fn pictured(&self, area: Area) -> Option<Patch> {
        let (from, twice) = of_level(self.level);
        let (of, base) = (wide(area, twice), self.drawing.scene.base);
        let thing = &self.carried.as_ref()?.thing;
        // Letters say sooner that they are not there.
        let layers = if twice || thing.reaches(of) { layers(thing, of, from) } else { Vec::new() };
        if layers.is_empty() { return Some(Patch { area, now: None, before: None }); }
        let mut canvas = blank(area, self.level);
        canvas.paint_rows((of.x, of.y), &super::all_rows(of), base, (0, 0));
        for layer in layers { layer.paint(&mut canvas, (of.x, of.y)); }
        Some(Patch { area, now: Some(if twice { canvas.halved(base.material()) } else { canvas }), before: None })
    }
    /// Whether a piece was made and is as the drawing is.
    pub fn is_ready(&self, at: Point) -> bool { self.tiles.get(&at).is_some_and(|tile| tile.stale == 0) }
    /// Forget the pieces that nobody keeps.
    pub fn retain(&mut self, keep: impl Fn(Point) -> bool) { self.tiles.retain(|at, _| keep(*at)); }
    /// Make some of what a piece lacks: `None` once that is nothing.
    pub fn make(&mut self, at: Point) -> Option<Step> {
        self.tiles.entry(at).or_insert_with(|| Tile { made: false, stale: ALL, lifted: BTreeMap::new() });
        if self.is_ready(at) { return None; }
        self.step(at).or_else(|| self.paint(at).map(Step::Paint))
    }
    /// Paint some of a piece from the things that show there.
    fn paint(&mut self, at: Point) -> Option<Patch> {
        let level = self.level;
        let (from, twice) = of_level(level);
        let scene = &self.drawing.scene;
        let whole = area_of(at);
        let tile = self.tiles.get_mut(&at)?;
        let finished = |canvas: Canvas| if twice { canvas.halved(scene.base.material()) } else { canvas };
        let held: Vec<(Spot, &Arc<Thing>)> = self.held.iter().filter_map(|(id, thing)| Some((scene.find(*id)?, thing))).collect();
        let is_held = |spot: Spot| held.iter().any(|h| h.0 == spot);
        // All of it, or as many cells side by side as there are, or one while something is in hand.
        let first = tile.stale.trailing_zeros() as i32;
        let once = !std::mem::replace(&mut tile.made, true) || held.is_empty();
        let area = if tile.stale == ALL && once { whole } else {
            let many = if held.is_empty() { (first..(first / CELLS + 1) * CELLS).take_while(|n| tile.stale >> n & 1 == 1).count() as i32 } else { 1 };
            Area::new(whole.x + first % CELLS * CELL, whole.y + first / CELLS * CELL, many * CELL, CELL)
        };
        let of = wide(area, twice);
        let reach = near(of, from.far);
        if once {
            for n in 0..area.w / CELL { for m in 0..area.h / CELL { tile.stale &= !(1 << (first + m * CELLS + n)); } }
            let mut things: Vec<(Spot, &Thing)> = scene.each(reach).filter(|(spot, _)| !is_held(*spot)).map(|(spot, (.., thing))| (spot, &**thing)).collect();
            things.extend(held.iter().filter(|(_, thing)| thing.bounds().touches(reach)).map(|(spot, thing)| (*spot, &***thing)));
            if things.is_empty() && scene.pieces(reach).next().is_none() { return Some(Patch { area, now: None, before: None }); }
            things.sort_by_key(|thing| thing.0);
            let mut canvas = blank(area, level);
            scene.paint_things(&mut canvas, (of.x, of.y), of, from, Cover::new(of), things.into_iter().rev().map(|thing| thing.1));
            return Some(Patch { area, now: Some(finished(canvas)), before: None });
        }
        tile.stale &= !(1 << first);
        let lifted = tile.lifted.entry(first).or_insert_with(|| {
            // The things over the lowest one, by the thing in hand that each comes next after.
            let mut after: Vec<Vec<Layer>> = vec![Vec::new(); held.len()];
            let mut cover = Cover::new(of);
            for (spot, (.., thing)) in scene.each(reach).rev() {
                let below = held.partition_point(|held| held.0 <= spot);
                if below == 0 || cover.is_full() { break; }
                if held[below - 1].0 != spot { cover.keep(layers(thing, of, from), &mut after[below - 1]); }
            }
            for layers in &mut after { layers.reverse(); }
            let mut under = blank(area, level);
            scene.paint_things(&mut under, (of.x, of.y), of, from, cover, scene.each(reach).rev().filter(|(spot, _)| *spot < held[0].0).map(|(_, (.., thing))| &**thing));
            Lifted { under, after, now: None }
        });
        let mut canvas = lifted.under.clone();
        for ((_, thing), after) in held.iter().zip(&lifted.after) {
            for layer in layers(thing, of, from).iter().chain(after) { layer.paint(&mut canvas, (of.x, of.y)); }
        }
        let canvas = finished(canvas);
        Some(Patch { area, before: lifted.now.replace(canvas.clone()), now: Some(canvas) })
    }
}
type Listed = (Id, Area, Arc<Thing>);
impl Scene {
    /// Add the things and the areas of the paper in which the other differs, each scene with its things as they are in
    /// hand. Returns whether that is all: not when the paper itself is another.
    fn changes(&self, held: &[(Id, Arc<Thing>)], other: &Self, held_there: &[(Id, Arc<Thing>)], changed: &mut Vec<Arc<Thing>>, areas: &mut Vec<Area>) -> bool {
        if self.base != other.base { return false; }
        if !Arc::ptr_eq(&self.paper, &other.paper) {
            let mut add = |a: &BTreeMap<Point, Arc<Piece>>, b: &BTreeMap<Point, Arc<Piece>>| for (at, piece) in a {
                if b.get(at).is_none_or(|old| !Arc::ptr_eq(old, piece) && old.digest() != piece.digest()) { areas.push(Area::new(at.0 * super::TILE, at.1 * super::TILE, super::TILE, super::TILE)); }
            };
            add(&self.paper, &other.paper);
            add(&other.paper, &self.paper);
        }
        let first = self.chunks.iter().zip(&other.chunks).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let last = self.chunks[first..].iter().rev().zip(other.chunks[first..].iter().rev()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let things = |scene: &Self, held: &[(Id, Arc<Thing>)]| -> Vec<Listed> {
            scene.chunks[first..scene.chunks.len() - last].iter().flat_map(|chunk| &chunk.things).map(|(id, area, thing)| (*id, *area, shown(held, *id, thing).clone())).collect()
        };
        let (a, b) = (things(self, held), things(other, held_there));
        // Not by its number: the same drawing has others in a new session.
        let is = |a: &Listed, b: &Listed| Arc::ptr_eq(&a.2, &b.2) || a.2.same(&b.2);
        let first = a.iter().zip(&b).take_while(|(a, b)| is(a, b)).count();
        let last = a[first..].iter().rev().zip(b[first..].iter().rev()).take_while(|(a, b)| is(a, b)).count();
        let (a, b) = (&a[first..a.len() - last], &b[first..b.len() - last]);
        let places: BTreeMap<Id, usize> = b.iter().enumerate().map(|(i, thing)| (thing.0, i)).collect();
        let mut kept = vec![false; b.len()];
        // Of those that are on both, one that comes after another that was before it lies over others than it did.
        let mut highest = 0;
        for thing in a {
            match places.get(&thing.0).filter(|&&i| is(thing, &b[i]) && i >= highest) {
                Some(&i) => { highest = i; kept[i] = true; }
                None => changed.push(thing.2.clone()),
            }
        }
        changed.extend(b.iter().zip(&kept).filter(|(_, kept)| !**kept).map(|(thing, _)| thing.2.clone()));
        true
    }
}
