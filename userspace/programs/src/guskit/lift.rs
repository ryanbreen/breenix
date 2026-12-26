//! The picture while somebody has things of a drawing in hand: each as it would be if it was let go now, in its place
//! in the order.
//!
//! A drawing of thousands of things is not painted again for each move of a hand. The canvas without the things in
//! hand is made once, and so is, piece by piece where they come, what lies over each of them (`Piece`). A move then
//! copies the bare canvas back where a thing was, and paints the thing where it is now.
use super::{within, Area, Canvas, Drawing, Id, Layer, Point, Row, Scene, Thing, TILE};
use std::collections::BTreeMap;
use std::sync::Arc;

/// One piece of the drawing round the things in hand.
enum Piece {
    /// For each thing in hand the pixels that others take over it, if there are any.
    Covered(Vec<Option<Vec<bool>>>),
    /// Letters lie over one of them, which let a part of what is below them through. So all of it is painted in its
    /// order: what lies under the lowest thing in hand, and after each of them what lies between it and the next one.
    Between(Canvas, Vec<Vec<Arc<Thing>>>),
}
struct Held { id: Id, thing: Thing }

pub struct Lift {
    /// What it was made from, and the canvas of that without the things in hand.
    scene: Scene,
    canvas: Canvas,
    bare: Canvas,
    /// In their order on the drawing.
    held: Vec<Held>,
    pieces: BTreeMap<Point, Piece>,
    picture: Canvas,
}
impl Lift {
    pub fn picture(&self) -> &Canvas { &self.picture }
    /// A thing in hand as it is now.
    pub fn thing(&self, id: Id) -> Option<&Thing> { self.held.iter().find(|h| h.id == id).map(|h| &h.thing) }
    fn ids(&self) -> Vec<Id> { self.held.iter().map(|h| h.id).collect() }
    /// Find what lies round the things in hand on a piece.
    fn find(&self, tile: Point) -> Piece {
        let part = Area::new(tile.0 * TILE, tile.1 * TILE, TILE, TILE);
        let window = within(part);
        let spots: Vec<_> = self.held.iter().filter_map(|h| self.scene.find(h.id)).collect();
        // The things over the lowest one, by the thing in hand that each comes next after.
        let mut after: Vec<Vec<(Arc<Thing>, Vec<Layer>)>> = vec![Vec::new(); spots.len()];
        for (spot, (.., thing)) in self.scene.each(part) {
            let below = spots.partition_point(|held| *held <= spot);
            if below == 0 || spots[below - 1] == spot { continue; }
            let layers = thing.layers(&window);
            if !layers.is_empty() { after[below - 1].push((thing.clone(), layers)); }
        }
        if after.iter().flatten().flat_map(|(_, layers)| layers).any(|layer| matches!(layer, Layer::Levels { .. })) {
            let mut under = Canvas::new(TILE as usize, TILE as usize);
            self.scene.paint(&mut under, (part.x, part.y), part, |spot, _| spot < spots[0]);
            return Piece::Between(under, after.into_iter().map(|things| things.into_iter().map(|(thing, _)| thing).collect()).collect());
        }
        let mut taken: Option<Vec<bool>> = None;
        let mut covered: Vec<_> = after.iter().rev().map(|things| {
            for layer in things.iter().flat_map(|(_, layers)| layers) {
                if let Layer::Rows { rows, .. } = layer { super::each_part(part, rows, |cells| taken.get_or_insert_with(|| vec![false; (TILE * TILE) as usize])[cells].fill(true)); }
            }
            taken.clone()
        }).collect();
        covered.reverse();
        Piece::Covered(covered)
    }
    /// Those of some rows of a thing in hand that show, without what lies on the pieces that are painted in their order.
    fn free(&self, held: usize, rows: &[Row]) -> Vec<Row> {
        let mut free: Vec<Row> = Vec::with_capacity(rows.len());
        for (y, x) in rows {
            let (j, mut from) = (y.div_euclid(TILE), x.start);
            while from < x.end {
                let i = from.div_euclid(TILE);
                let to = x.end.min((i + 1) * TILE);
                let mut add = |part: std::ops::Range<i32>| match free.last_mut() {
                    Some((row, last)) if row == y && last.end == part.start => last.end = part.end,
                    _ => free.push((*y, part)),
                };
                match self.pieces.get(&(i, j)) {
                    Some(Piece::Between(..)) => {}
                    Some(Piece::Covered(covered)) if covered[held].is_some() => {
                        let taken = covered[held].as_deref().unwrap_or_default();
                        let is = |x: i32| taken[((y - j * TILE) * TILE + x - i * TILE) as usize];
                        let mut x = from;
                        while x < to {
                            let (start, over) = (x, is(x));
                            while x < to && is(x) == over { x += 1; }
                            if !over { add(start..x); }
                        }
                    }
                    _ => add(from..to),
                }
                from = to;
            }
        }
        free
    }
    /// Paint an area of the picture: `corner` is the picture's own.
    fn paint(&mut self, corner: Point, area: Area) {
        each_tile(area, |tile| if !self.pieces.contains_key(&tile) { let piece = self.find(tile); self.pieces.insert(tile, piece); });
        let mut picture = std::mem::replace(&mut self.picture, Canvas::new(0, 0));
        picture.copy(&self.bare, (0, 0), &within(area.moved((-corner.0, -corner.1))));
        for (i, held) in self.held.iter().enumerate() {
            for mut layer in held.thing.layers(&within(area)) {
                match &mut layer {
                    Layer::Rows { rows, .. } => *rows = self.free(i, rows),
                    Layer::Levels { area, levels, .. } => {
                        // The rows that show, as levels again.
                        let all: Vec<Row> = (area.y..area.y + area.h).map(|y| (y, area.x..area.x + area.w)).collect();
                        let mut shown = vec![0; levels.len()];
                        super::each_part(*area, &self.free(i, &all), |cells| shown[cells.clone()].copy_from_slice(&levels[cells]));
                        *levels = shown;
                    }
                }
                layer.paint(&mut picture, corner);
            }
        }
        each_tile(area, |tile| if let Some(Piece::Between(under, after)) = self.pieces.get(&tile) {
            let part = area.shared(Area::new(tile.0 * TILE, tile.1 * TILE, TILE, TILE));
            picture.copy(under, (tile.0 * TILE - corner.0, tile.1 * TILE - corner.1), &within(part.moved((-corner.0, -corner.1))));
            for (held, after) in self.held.iter().zip(after) {
                for layer in std::iter::once(&held.thing).chain(after.iter().map(|thing| &**thing)).flat_map(|thing| thing.layers(&within(part))) { layer.paint(&mut picture, corner); }
            }
        });
        self.picture = picture;
    }
}
/// The pieces that an area reaches into.
fn each_tile(area: Area, mut to: impl FnMut(Point)) {
    if area.is_empty() { return; }
    for j in area.y.div_euclid(TILE)..=(area.y + area.h - 1).div_euclid(TILE) {
        for i in area.x.div_euclid(TILE)..=(area.x + area.w - 1).div_euclid(TILE) { to((i, j)); }
    }
}

impl Scene {
    /// Whether the other has the very same things, by where they are kept.
    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.paper, &other.paper) && self.chunks.len() == other.chunks.len() && self.chunks.iter().zip(&other.chunks).all(|(a, b)| Arc::ptr_eq(a, b))
    }
}
impl Drawing {
    /// The picture with those things as they are in hand, `None` when none of them is on the drawing. `old` is the one
    /// from before. Returns with it the parts of the canvas that may differ from the one before, or from the drawing.
    pub fn lift(&self, old: Option<Lift>, held: Vec<(Id, Thing)>) -> (Option<Lift>, Vec<Area>) {
        let all = self.picture();
        let mut held: Vec<_> = held.into_iter().filter_map(|(id, thing)| Some((self.scene.find(id)?, id, thing))).collect();
        held.sort_by_key(|h| h.0);
        held.dedup_by_key(|h| h.0);
        let ids: Vec<Id> = held.iter().map(|h| h.1).collect();
        let on = |thing: &Thing| thing.bounds().shared(all);
        let mut areas: Vec<Area> = Vec::new();
        if let Some(old) = &old {
            areas.extend(old.held.iter().map(|h| on(&h.thing)));
            // One that was let go is where the drawing has it.
            areas.extend(old.held.iter().filter(|h| !ids.contains(&h.id)).filter_map(|h| self.scene.thing(h.id)).map(|thing| on(thing)));
        }
        if held.is_empty() { return (None, disjoint(areas)); }
        let kept = old.filter(|old| old.ids() == ids && old.canvas.is(&self.canvas) && old.scene.is(&self.scene));
        let fresh = kept.is_none();
        let mut lift = kept.unwrap_or_else(|| {
            let bare = self.lifted(&ids);
            areas.extend(ids.iter().filter_map(|id| self.scene.thing(*id)).map(|thing| on(thing)));
            Lift { scene: self.scene.clone(), canvas: self.canvas.clone(), picture: bare.clone(), bare, held: Vec::new(), pieces: BTreeMap::new() }
        });
        let mut changed = Vec::new();
        for (i, (_, id, thing)) in held.into_iter().enumerate() {
            if fresh {
                changed.push(on(&thing));
                lift.held.push(Held { id, thing });
            } else if !lift.held[i].thing.same(&thing) {
                changed.extend([on(&lift.held[i].thing), on(&thing)]);
                lift.held[i].thing = thing;
            }
        }
        let paint = disjoint(changed);
        areas.retain(|area| !area.is_empty());
        for area in &paint { lift.paint(self.corner, *area); }
        let dirty = if fresh { disjoint(areas.into_iter().chain(paint).collect()) } else { paint };
        (Some(lift), dirty)
    }
}
/// Areas that cover the same and more, none of which touches another.
fn disjoint(areas: Vec<Area>) -> Vec<Area> {
    let mut all: Vec<Area> = Vec::new();
    for mut area in areas.into_iter().filter(|a| !a.is_empty()) {
        while let Some(i) = all.iter().position(|a| a.touches(area)) { area = area.with(all.swap_remove(i)); }
        all.push(area);
    }
    all
}
