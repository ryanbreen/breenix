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
use super::{layers, near, Area, Canvas, Cover, Drawing, Far, Id, Layer, Paint, Piece, Point, Scene, Spot, Thing, TRUE_SIZE};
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

struct Tile {
    /// Whether all of it was made once.
    made: bool,
    /// Which of its cells are not as the drawing is, a bit for each.
    stale: u16,
    lifted: BTreeMap<i32, Lifted>,
}
impl Tile {
    /// Forget the cells that something paints whose layers are given. `twice` as wide as the texels.
    fn mark(&mut self, at: Point, twice: bool, layers: &[Layer], also_lifted: bool) {
        let size = if twice { 2 * CELL } else { CELL };
        for layer in layers { for (y, x) in layer.painted() {
            let j = y.div_euclid(size) - at.1 * CELLS;
            for i in x.start.div_euclid(size) - at.0 * CELLS..=(x.end - 1).div_euclid(size) - at.0 * CELLS { self.forget(i, j, also_lifted); }
        } }
    }
    fn forget(&mut self, i: i32, j: i32, also_lifted: bool) {
        if !(0..CELLS).contains(&i) || !(0..CELLS).contains(&j) { return; }
        self.stale |= 1 << (j * CELLS + i);
        if also_lifted { self.lifted.remove(&(j * CELLS + i)); }
    }
}
struct Lifted { under: Canvas, after: Vec<Vec<Layer>>, now: Option<Canvas> }

#[derive(Default)]
pub struct Tiles {
    drawing: Drawing,
    /// The things in hand, in their order on the drawing, as they are now.
    held: Vec<(Id, Arc<Thing>)>,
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
    pub fn show(&mut self, drawing: &Drawing, held: Vec<(Id, Thing)>, level: u8) {
        let mut held: Vec<(Id, Arc<Thing>)> = held.into_iter().filter(|(id, _)| drawing.scene.find(*id).is_some()).map(|(id, thing)| (id, Arc::new(thing))).collect();
        held.sort_by_key(|(id, _)| drawing.scene.find(*id));
        held.dedup_by_key(|(id, _)| *id);
        if level != self.level { self.tiles.clear(); self.level = level; }
        let (old, was) = (&self.drawing.scene, &self.held);
        let (mut things, mut areas) = (Vec::new(), Vec::new());
        if !old.changes(was, &drawing.scene, &held, &mut things, &mut areas) { self.tiles.clear(); }
        if !was.iter().map(|h| h.0).eq(held.iter().map(|h| h.0)) { for tile in self.tiles.values_mut() { tile.lifted.clear(); } }
        // The things in hand, now and before, as they show.
        let mut moved = Vec::new();
        for (id, _) in was.iter().chain(&held) {
            let (Some(a), Some(b)) = (old.thing(*id), drawing.scene.thing(*id)) else { continue };
            let (a, b) = (shown(was, *id, a), shown(&held, *id, b));
            if !Arc::ptr_eq(a, b) && !a.same(b) { moved.extend([a.clone(), b.clone()]); }
        }
        let (from, twice) = of_level(level);
        for (thing, also_lifted) in things.iter().map(|t| (t, true)).chain(moved.iter().map(|t| (t, false))) {
            let bounds = thing.bounds();
            for (at, tile) in &mut self.tiles {
                let of = wide(area_of(*at), twice);
                if near(of, from.far).touches(bounds) { tile.mark(*at, twice, &layers(thing, of, from), also_lifted); }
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
    }
    /// Whether a piece was made and is as the drawing is.
    pub fn is_ready(&self, at: Point) -> bool { self.tiles.get(&at).is_some_and(|tile| tile.stale == 0) }
    /// Forget the pieces that nobody keeps.
    pub fn retain(&mut self, keep: impl Fn(Point) -> bool) { self.tiles.retain(|at, _| keep(*at)); }
    /// Make some of what a piece lacks: `None` once that is nothing.
    pub fn make(&mut self, at: Point) -> Option<Patch> {
        let level = self.level;
        let (from, twice) = of_level(level);
        let scene = &self.drawing.scene;
        let whole = area_of(at);
        let tile = self.tiles.entry(at).or_insert_with(|| Tile { made: false, stale: ALL, lifted: BTreeMap::new() });
        if tile.stale == 0 { return None; }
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
