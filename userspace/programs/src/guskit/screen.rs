//! The drawing on the screen, at any zoom, on the GPU.
//!
//! A `Sheet` keeps the pieces of the drawing that the view shows, and one more on each side of them, in one surface with a
//! pixel for each texel. The view moves over it, and a piece that leaves on one side makes room for the one that comes in on
//! the other. So a frame that only moves the view paints nothing, however much was drawn.
//!
//! Where slime or lava moves, the sheet has a hole. A frame draws what moves on the `front`, the sheet over that, and what is
//! being drawn over both, all by texels, and then shows the front in the window at the zoom that there is.
//!
//! What somebody moves with the Select tool keeps its pixels: a second sheet has these alone, painted once, and the pieces
//! that it comes to take them from there with a copy on the graphics card (`scene::tiles::Step`).
//!
//! The pieces are made a few in each frame (`scene::tiles`), those in the middle of the view first. Until one is made, it
//! shows as it was at the last zoom, larger or smaller than that, or as bare paper.
use super::{canvas::{textures::Paint, Canvas, Run}, libgfx, living::{self, stacked, Fills, Kind, Living, Stack}, paint::kind, scene::{tiles::{self, Patch, Step, Tiles, PIECES, SIDE}, Drawing, Thing}, shapes, view::{Look, View, BLOCK}, Clip, Color, Point, Surface};
use super::cursors::overlap;
use libcollab::wire::{Area, Id};
use std::time::{Duration, Instant};

/// The zooms for which the sheet gets a size: as many of the window's pixels for each `BLOCK` texels.
const STEPS: [i32; 3] = [BLOCK, 45, 32];
/// How long a frame makes pieces: while the view moves, where the next frame must not be late, and otherwise.
const MOVING: Duration = Duration::from_millis(5);
const STILL: Duration = Duration::from_millis(12);
/// The same while something is in hand, for what is drawn over it changes in every frame too.
const HANDS: Duration = Duration::from_millis(9);
/// So many patches go to the graphics card at once. That takes time as well.
const LOT: usize = 16;
/// What a frame has at least for the pieces, once the picture of the thing in hand is there.
const LEAST: Duration = Duration::from_millis(4);
/// How long a thing in hand has not moved when it shows exactly where it is, also from far off.
const REST: Duration = Duration::from_millis(80);
/// The most pixels of the front. A frame with more texels goes on it a band at a time.
const FRONT: i32 = 2 << 20;

/// What moves in a piece: each kind, and its parts of the drawing in texels.
type Parts = Vec<(Kind, Vec<Clip>)>;
struct Slot {
    at: Point,
    /// Whether the sheet has the piece itself, and not what stands in for it.
    real: bool,
    parts: Parts,
}
impl Slot {
    /// Whether all of it moves, so that the sheet shows nothing there.
    fn is_hole(&self) -> bool { self.parts.iter().flat_map(|(_, parts)| parts).map(|r| r.w * r.h).sum::<i32>() >= SIDE * SIDE }
}
struct Sheet { surface: Surface, across: i32, down: i32, level: u8, slots: Vec<Option<Slot>> }
impl Sheet {
    fn new((across, down): Point, level: u8) -> Result<Self, String> {
        let surface = Surface::new((across * SIDE) as usize, (down * SIDE) as usize, libgfx::surface::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("drawing surface: {e}"))?;
        Ok(Self { surface, across, down, level, slots: (0..across * down).map(|_| None).collect() })
    }
    fn index(&self, (i, j): Point) -> usize { (j.rem_euclid(self.down) * self.across + i.rem_euclid(self.across)) as usize }
    fn slot(&self, at: Point) -> Option<&Slot> { self.slots[self.index(at)].as_ref().filter(|slot| slot.at == at) }
    /// How far a texel of a piece lies on the surface from where it lies on the drawing.
    fn off(&self, (i, j): Point) -> Point { ((i.rem_euclid(self.across) - i) * SIDE, (j.rem_euclid(self.down) - j) * SIDE) }
    /// Take over what another sheet has of the pieces that this one has room for, as large as they are here.
    fn carry(&mut self, old: &Sheet) {
        let by = i32::from(self.level) - i32::from(old.level);
        if by.abs() > 3 { return; }
        let mut copies: Vec<(Clip, Clip)> = Vec::new();
        for i in 0..self.slots.len() {
            let Some(at) = self.slots[i].as_ref().map(|slot| slot.at) else { continue };
            // The pieces of the old sheet that lie there, and what each of them has of it.
            let (many, size) = if by > 0 { (1 << by, SIDE >> by) } else { (1, SIDE) };
            let first = if by >= 0 { (at.0 << by, at.1 << by) } else { (at.0 >> -by, at.1 >> -by) };
            let mut parts = Parts::new();
            let mut real = by == 0;
            let mut whole = true;
            for (n, m) in (0..many).flat_map(|n| (0..many).map(move |m| (n, m))) {
                let from = (first.0 + n, first.1 + m);
                let Some(slot) = old.slot(from) else { whole = false; continue };
                let (there, here) = (old.off(from), self.off(at));
                let place = Clip::new(at.0 * SIDE + n * size, at.1 * SIDE + m * size, size, size);
                let of = |r: Clip| if by >= 0 { Clip::new(r.x << by, r.y << by, r.w << by, r.h << by) } else { Clip::new(r.x >> -by, r.y >> -by, r.w >> -by, r.h >> -by) };
                let source = of(place);
                copies.push((moved(place, here), moved(source, there)));
                real &= slot.real;
                for (kind, more) in &slot.parts {
                    let to = |v: i32| if by >= 0 { v >> by } else { v << -by };
                    let kind = (kind.0, kind.1, (to(kind.2.0), to(kind.2.1)));
                    let more = more.iter().map(|r| overlap(*r, source)).map(|r| { let (x, y) = (to(r.x), to(r.y)); Clip::new(x, y, to(r.x + r.w) - x, to(r.y + r.h) - y) }).filter(|r| !r.is_empty());
                    add(&mut parts, kind, more);
                }
            }
            if !whole && copies.is_empty() { continue; }
            if whole { self.slots[i] = Some(Slot { at, real, parts }); }
            else if let Some(slot) = &mut self.slots[i] { for (kind, more) in parts { add(&mut slot.parts, kind, more.into_iter()); } }
        }
        // A copy that is smaller is opaque, also where something moves.
        let holes: Vec<Clip> = self.slots.iter().flatten().filter(|slot| by > 0 && !slot.real).flat_map(|slot| slot.parts.iter().flat_map(|(_, parts)| parts).map(|r| moved(*r, self.off(slot.at)))).collect();
        self.surface.batch(|fb| {
            for (to, from) in copies { libgfx::blit::blit_stretched(fb, &old.surface, to, from); }
            shapes::clear_rects(fb, &holes);
        });
    }
}
fn piece_of(area: Area) -> Point { (area.x.div_euclid(SIDE), area.y.div_euclid(SIDE)) }
fn moved(r: Clip, by: Point) -> Clip { Clip::new(r.x + by.0, r.y + by.1, r.w, r.h) }
fn add(all: &mut Parts, kind: Kind, more: impl Iterator<Item = Clip>) {
    match all.iter_mut().find(|(of, _)| *of == kind) { Some((_, parts)) => parts.extend(more), None => { let parts: Vec<Clip> = more.collect(); if !parts.is_empty() { all.push((kind, parts)); } } }
}
/// What is left of a rectangle without another.
fn without(r: Clip, hole: Clip) -> impl Iterator<Item = Clip> {
    let o = overlap(r, hole);
    let all = if o.is_empty() { [r, o, o, o] } else {
        [Clip::new(r.x, r.y, r.w, o.y - r.y), Clip::new(r.x, o.y + o.h, r.w, r.y + r.h - o.y - o.h), Clip::new(r.x, o.y, o.x - r.x, o.h), Clip::new(o.x + o.w, o.y, r.x + r.w - o.x - o.w, o.h)]
    };
    all.into_iter().filter(|r| !r.is_empty())
}
fn clip(a: Area) -> Clip { Clip::new(a.x, a.y, a.w, a.h) }
fn rgb([r, g, b]: [u8; 3]) -> Color { Color::rgb(r, g, b) }

/// What a frame draws of what moves in the view: each kind over whole pieces, and over those what they have of others.
#[derive(Default)]
struct Plan { mains: Parts, others: Parts }

#[derive(Default)]
pub struct Screen {
    tiles: Tiles,
    sheet: Option<Sheet>,
    /// The picture of the thing that is being moved.
    picture: Option<Sheet>,
    /// Whether the graphics card has no room for that, until the hands are empty.
    cramped: bool,
    /// Where the things in hand are, and since when.
    hands: Vec<(Id, Area)>,
    since: Option<Instant>,
    /// The things in hand as the pieces have them, or get them now.
    given: Vec<(Id, Thing)>,
    front: Option<Surface>,
    plan: Plan,
    /// The view that the last frame showed.
    look: Option<Look>,
    /// The parts of the window in which something moves.
    moving: Vec<Clip>,
    /// Whether some of what the view shows is not made yet, and whether something in hand has gone on since.
    behind: bool,
    waits: bool,
}
impl Screen {
    /// Another drawing comes: nothing of the one before it is left, but for the room that it had on the graphics card.
    pub fn turn(&mut self) {
        (self.tiles, self.picture, self.look, self.plan) = Default::default();
        (self.given, self.behind, self.waits) = Default::default();
        self.moving.clear();
        if let Some(sheet) = &mut self.sheet { for slot in &mut sheet.slots { *slot = None; } }
    }
    /// The same after the graphics card refused something, with all to be made again, and without the room that a picture of
    /// what is in hand takes.
    pub fn again(&self) -> Self { Self { cramped: self.cramped || self.picture.is_some(), ..Self::default() } }
    pub fn moving(&self) -> &[Clip] { &self.moving }
    /// Whether the view does not show all as it is by now.
    pub fn is_behind(&self) -> bool { self.behind || self.waits }
    /// The pieces that a view shows, from the first to the last.
    fn pieces(view: &View) -> (Point, Point) {
        let a = view.texels(view.window);
        ((a.x.div_euclid(SIDE), a.y.div_euclid(SIDE)), ((a.x + a.w - 1).div_euclid(SIDE), (a.y + a.h - 1).div_euclid(SIDE)))
    }
    /// Show a drawing, with those things as they are in hand, in a view: make some of what is not there yet. Returns the
    /// parts of the window that changed.
    pub fn follow(&mut self, drawing: &Drawing, held: Vec<(Id, Thing)>, view: &View) -> Result<Vec<Clip>, String> {
        let (start, level) = (Instant::now(), view.level());
        let (moves, mut changed) = (self.look != Some(view.look()), false);
        let held = self.on_texels(drawing, held, level, start);
        let held = self.finished(held, moves);
        let kept = self.tiles.show(drawing, held, level);
        let base: Paint = self.tiles.base().into();
        let mut damage = Vec::new();
        if view.window.is_empty() { (self.plan, self.moving, self.behind, self.waits) = Default::default(); return Ok(damage); }
        let (first, last) = Self::pieces(view);
        if moves {
            self.look = Some(view.look());
            damage.push(view.window);
            changed = true;
            self.room(view, (last.0 + 3 - first.0, last.1 + 3 - first.1), base)?;
        }
        self.check()?;
        self.room_for_picture(first, last, kept, moves);
        let Some(sheet) = &mut self.sheet else { return Ok(damage) };
        self.tiles.retain(|at| sheet.slot(at).is_some_and(|slot| slot.real));
        let is_seen = |(i, j): Point| i >= first.0 && i <= last.0 && j >= first.1 && j <= last.1;
        let mut due: Vec<Point> = sheet.slots.iter().flatten().map(|slot| slot.at).filter(|at| !self.tiles.is_ready(*at) && (moves || is_seen(*at))).collect();
        let far = |(i, j): Point| { let (x, y) = (2 * i - first.0 - last.0, 2 * j - first.1 - last.1); (!is_seen((i, j)), x * x + y * y) };
        due.sort_by_key(|at| far(*at));
        let budget = if moves { MOVING } else if self.given.is_empty() { STILL } else { HANDS };
        let (mut made, mut pictured, mut taken): (Vec<(Point, Patch)>, Vec<(Point, Patch)>, Vec<(Area, Point)>) = Default::default();
        // First all that is seen of the picture, however many frames that takes: until then the one before it stays.
        let mut whole = true;
        for at in due.iter().filter(|at| is_seen(**at)) {
            while whole {
                let Some(patch) = self.tiles.prepare(*at) else { break };
                pictured.push((piece_of(patch.area), patch));
                if let Some(picture) = self.picture.as_mut().filter(|_| pictured.len() == LOT) { picture.lay(std::mem::take(&mut pictured), base); }
                whole = start.elapsed() < budget;
            }
        }
        let budget = budget.max(start.elapsed() + LEAST);
        'all: for at in due.into_iter().filter(|_| whole || moves) {
            // Those beside the view come only with time to spare.
            let most = if is_seen(at) { budget } else { budget / 2 };
            while !changed && made.is_empty() && taken.is_empty() || start.elapsed() < most {
                if made.len() == LOT { sheet.lay(std::mem::take(&mut made), base); changed = true; }
                let area = match self.tiles.make(at) {
                    None => continue 'all,
                    Some(Step::Picture(patch)) => { pictured.push((piece_of(patch.area), patch)); continue; }
                    Some(Step::Paint(patch)) => { let area = patch.area; made.push((at, patch)); area }
                    Some(Step::Take(area, from)) => { taken.push((area, from)); area }
                };
                if is_seen(at) { damage.push(overlap(view.of_texels(area), view.window)); }
            }
            break;
        }
        changed |= !made.is_empty() || !taken.is_empty();
        if !made.is_empty() { sheet.lay(made, base); }
        if let Some(picture) = &mut self.picture {
            if !pictured.is_empty() { picture.lay(pictured, base); }
            sheet.take(picture, &taken);
        }
        self.behind = sheet.slots.iter().flatten().any(|slot| is_seen(slot.at) && !self.tiles.is_ready(slot.at));
        if changed { self.plan(view, first, last); }
        damage.retain(|r| !r.is_empty());
        Ok(if damage.len() > 8 { living::cover(damage, 4) } else { damage })
    }
    /// The things in hand for the pieces. If a frame has not enough time for all of them, the next goes on with them as they
    /// were then, and only after that comes where they are by now. So nothing shows half as it is and half as it was.
    fn finished(&mut self, held: Vec<(Id, Thing)>, moves: bool) -> Vec<(Id, Thing)> {
        let same = held.iter().map(|h| h.0).eq(self.given.iter().map(|h| h.0));
        if self.behind && !moves && same {
            self.waits = !held.iter().zip(&self.given).all(|(now, given)| now.1.same(&given.1));
            return self.given.clone();
        }
        (self.given, self.waits) = (held.clone(), false);
        held
    }
    /// The things in hand as they show. From far off a texel is several pixels of the drawing, and a thing that lies on
    /// them otherwise than before looks otherwise, by less than a texel. So while it moves it goes by whole texels, with
    /// the pixels that it has, and once it rests it shows where it is.
    fn on_texels(&mut self, drawing: &Drawing, held: Vec<(Id, Thing)>, level: u8, now: Instant) -> Vec<(Id, Thing)> {
        let hands: Vec<(Id, Area)> = held.iter().map(|(id, thing)| (*id, thing.place())).collect();
        if hands != self.hands { (self.hands, self.since) = (hands, Some(now)); }
        if level == 0 || self.since.is_none_or(|since| now.saturating_duration_since(since) >= REST) { return held; }
        held.into_iter().map(|(id, thing)| {
            let (to, Some(from)) = (thing.place(), drawing.thing(id).map(|thing| thing.place())) else { return (id, thing) };
            if (from.w, from.h) != (to.w, to.h) { return (id, thing); }
            let over = |by: i32| { let half = 1 << (level - 1); half - (by + half).rem_euclid(2 * half) };
            let by = (over(to.x - from.x), over(to.y - from.y));
            if by == (0, 0) { (id, thing) } else { (id, thing.moved(by)) }
        }).collect()
    }
    /// Have a sheet for the picture of the thing that is being moved, if there is one, with the pieces of it that the view
    /// needs, and those of its texels that the drawing's sheet has, if the view did not move. With no room for it, each move
    /// is painted.
    fn room_for_picture(&mut self, first: Point, last: Point, mut kept: Vec<Area>, moves: bool) {
        self.cramped &= !self.given.is_empty();
        if self.cramped { self.tiles.put_down(); }
        let (Some((all, by)), Some(sheet)) = (self.tiles.picture(), &self.sheet) else { self.picture = None; return };
        if moves && !kept.is_empty() { kept.clear(); self.tiles.retain_picture(|_| false); }
        let Some(by) = by else { return };
        let ends = |a: Area| (piece_of(a), piece_of(Area::new(a.x + a.w - 1, a.y + a.h - 1, 1, 1)));
        let (from, to) = ends(all);
        // As many as the sheet has and one more, for the thing can lie between them.
        let size = ((to.0 + 1 - from.0).min(sheet.across + 1), (to.1 + 1 - from.1).min(sheet.down + 1));
        if self.picture.as_ref().is_none_or(|p| (p.across, p.down, p.level) != (size.0, size.1, sheet.level)) {
            self.picture = Sheet::new(size, sheet.level).ok();
            // On a new one is nothing yet but what it takes from the drawing's sheet now.
            self.tiles.retain_picture(|_| !kept.is_empty());
        }
        let Some(picture) = &mut self.picture else { self.cramped = true; return self.tiles.put_down() };
        let seen = Area::new((first.0 - 1) * SIDE - by.0, (first.1 - 1) * SIDE - by.1, (last.0 + 3 - first.0) * SIDE, (last.1 + 3 - first.1) * SIDE).shared(all);
        if !seen.is_empty() {
            let (from, to) = ends(seen);
            for at in (from.1..=to.1).flat_map(|j| (from.0..=to.0).map(move |i| (i, j))) {
                let i = picture.index(at);
                if picture.slots[i].as_ref().is_none_or(|slot| slot.at != at) { picture.slots[i] = Some(Slot { at, real: true, parts: Parts::new() }); }
            }
        }
        self.tiles.retain_picture(|at| picture.slot(at).is_some());
        let kept: Vec<(Area, Point)> = kept.into_iter().filter(|area| picture.slot(piece_of(*area)).is_some()).map(|area| (area, (area.x, area.y))).collect();
        picture.take(sheet, &kept);
    }
    /// Whether the graphics card took all that was drawn so far. What it refused is not there, so the screen has to start over.
    fn check(&self) -> Result<(), String> {
        let refused = [&self.sheet, &self.picture].into_iter().flatten().map(|sheet| &sheet.surface).chain(&self.front).find_map(Surface::error);
        refused.map_or(Ok(()), |e| Err(format!("drawing: {e}")))
    }
    /// Have a sheet that is large enough, and on it each piece that the view shows or that lies beside it.
    fn room(&mut self, view: &View, need: Point, base: Paint) -> Result<(), String> {
        let level = view.level();
        // It gets larger in three steps on the way out to the next level, for a new one means a copy of what is there.
        let step = STEPS.into_iter().find(|step| *step <= view.n()).unwrap_or(1);
        let ahead = view.pieces(step);
        let size = if view.n() > BLOCK || ahead.0 * ahead.1 > PIECES { need } else { (ahead.0.max(need.0), ahead.1.max(need.1)) };
        let fits = self.sheet.as_ref().is_some_and(|s| s.level == level && s.across >= need.0 && s.down >= need.1 && s.across * s.down <= 2 * size.0 * size.1);
        let mut old = None;
        if !fits {
            old = self.sheet.take();
            let sizes = [size, need, (need.0 - 2, need.1 - 2)];
            let mut made = Err(String::new());
            for (i, size) in sizes.into_iter().enumerate() {
                made = Sheet::new(size, level);
                if made.is_ok() { break; }
                // Without the old one there is more room.
                if i == 0 { old = None; made = Sheet::new(size, level); if made.is_ok() { break; } }
            }
            self.sheet = Some(made?);
        }
        let Some(sheet) = &mut self.sheet else { return Ok(()) };
        let (first, last) = Self::pieces(view);
        let ring = i32::from(sheet.across >= need.0 && sheet.down >= need.1);
        let (mut bare, mut parts) = (Vec::new(), Vec::new());
        for at in (first.1 - ring..=last.1 + ring).flat_map(|j| (first.0 - ring..=last.0 + ring).map(move |i| (i, j))) {
            let i = sheet.index(at);
            if sheet.slots[i].as_ref().is_some_and(|slot| slot.at == at) { continue; }
            let whole = Clip::new(at.0 * SIDE, at.1 * SIDE, SIDE, SIDE);
            bare.push(moved(whole, sheet.off(at)));
            parts.extend(kind(base).map(|kind| (kind, vec![whole])));
            sheet.slots[i] = Some(Slot { at, real: false, parts: std::mem::take(&mut parts) });
        }
        if !bare.is_empty() {
            sheet.surface.batch(|fb| if kind(base).is_some() { shapes::clear_rects(fb, &bare); } else { shapes::fill_rects(fb, &bare, rgb(base.mean())); });
        }
        if let Some(old) = old { sheet.carry(&old); }
        Ok(())
    }
    fn plan(&mut self, view: &View, first: Point, last: Point) {
        let Some(sheet) = &self.sheet else { return };
        let (mut mains, mut others): (Vec<(Kind, Vec<Point>)>, Parts) = Default::default();
        let mut moving = Vec::new();
        let seen = clip(view.texels(view.window));
        for at in (first.1..=last.1).flat_map(|j| (first.0..=last.0).map(move |i| (i, j))) {
            let Some(slot) = sheet.slot(at).filter(|slot| !slot.parts.is_empty()) else { continue };
            // The one with the most parts goes under the whole piece, for the sheet to cut it out.
            let main = slot.parts.iter().enumerate().max_by_key(|(_, (_, parts))| parts.len()).map_or(0, |(i, _)| i);
            for (i, (kind, parts)) in slot.parts.iter().enumerate() {
                if i != main { add(&mut others, *kind, parts.iter().map(|r| overlap(*r, seen)).filter(|r| !r.is_empty())); continue; }
                match mains.iter_mut().find(|(of, _)| of == kind) { Some((_, all)) => all.push(at), None => mains.push((*kind, vec![at])) }
            }
            if let Some(all) = slot.parts.iter().flat_map(|(_, parts)| parts).copied().reduce(super::union) {
                moving.push(overlap(view.of_texels(Area::new(all.x, all.y, all.w, all.h)), view.window));
            }
        }
        let whole = |all: Vec<Point>| {
            let rows = all.chunk_by(|a, b| a.1 == b.1 && a.0 + 1 == b.0).map(|run| (run[0].1, run[0].0..run[0].0 + run.len() as i32)).collect();
            stacked(rows).into_iter().map(|r| overlap(Clip::new(r.x * SIDE, r.y * SIDE, r.w * SIDE, r.h * SIDE), seen)).collect()
        };
        self.plan = Plan { mains: mains.into_iter().map(|(kind, all)| (kind, whole(all))).collect(), others };
        self.moving = living::cover(moving, 4);
    }
    /// The kinds that move in the view.
    pub fn kinds(&self) -> impl Iterator<Item = Kind> + '_ { self.plan.mains.iter().chain(&self.plan.others).map(|(kind, _)| *kind) }
    /// Those kinds, and the parts of the drawing in texels that a frame draws of each.
    pub fn parts(&self) -> impl Iterator<Item = &(Kind, Vec<Clip>)> { self.plan.mains.iter().chain(&self.plan.others) }
    /// Have this moment of all that moves in the view ready, but for the kinds that flow by themselves.
    pub fn prepare(&mut self, living: &mut Living, view: &View, flows: impl Fn(Kind) -> bool) -> Result<(), String> {
        for (kind, parts) in self.parts().filter(|(kind, _)| !flows(*kind)) { living.prepare_texels(*kind, parts)?; }
        let (across, down) = view.blocks_in(view.window).1;
        let width = across * BLOCK;
        let height = (down * BLOCK).min((FRONT / width / BLOCK).max(1) * BLOCK);
        if self.front.as_ref().is_none_or(|f| (f.width() as i32) < width || (f.height() as i32) < height || (f.width() * f.height()) as i32 > 2 * width * height + FRONT / 4) {
            self.front = None;
            self.front = Some(Surface::new(width as usize, height as usize, libgfx::surface::Format::BGRX).map_err(|e| format!("view surface: {e}"))?);
        }
        self.check()
    }
    /// Draw a part of the window. `flows` draws parts of a kind if that flows by itself, and says so; it gets the parts in
    /// texels, and where on the surface the first texel of all lies. `over` draws what lies over the drawing: it gets the part of the drawing, in texels, and
    /// where on the surface the first texel of all lies.
    pub fn draw(&mut self, fb: &mut Surface, part: Clip, view: &View, living: &Living, flows: impl Fn(&mut Surface, Kind, &[Clip], Point) -> bool, mut over: impl FnMut(&mut Surface, Clip, Point)) {
        let part = overlap(part, view.window);
        let (Some(sheet), Some(front), false) = (&self.sheet, &mut self.front, part.is_empty()) else { return };
        let ((i, mut j), (across, down)) = view.blocks_in(part);
        fb.push_clip(part);
        let (end, most) = (j + down, (front.height() as i32 / BLOCK).max(1));
        while j < end {
            let high = most.min(end - j);
            let region = Clip::new(i * BLOCK, j * BLOCK, across * BLOCK, high * BLOCK);
            let origin = (-region.x, -region.y);
            front.batch(|fb| {
                fb.push_clip(Clip::new(0, 0, region.w, region.h));
                let near = |parts: &[Clip]| parts.iter().map(|r| overlap(*r, region)).filter(|r| !r.is_empty()).collect::<Vec<_>>();
                for (kind, parts) in self.plan.mains.iter().chain(&self.plan.others) {
                    let parts = near(parts);
                    if !parts.is_empty() && !flows(fb, *kind, &parts, origin) { living.draw_texels(fb, *kind, &parts, origin); }
                }
                let (mut solid, mut holes) = (Vec::new(), Vec::new());
                let last = |at: i32, size: i32| (at + size - 1).div_euclid(SIDE);
                for at in (region.y.div_euclid(SIDE)..=last(region.y, region.h)).flat_map(|j| (region.x.div_euclid(SIDE)..=last(region.x, region.w)).map(move |i| (i, j))) {
                    let Some(slot) = sheet.slot(at) else { continue };
                    let r = overlap(Clip::new(at.0 * SIDE, at.1 * SIDE, SIDE, SIDE), region);
                    if r.is_empty() || slot.is_hole() { continue; }
                    let on = moved(r, sheet.off(at));
                    (if slot.parts.is_empty() { &mut solid } else { &mut holes }).push((moved(r, origin), (on.x, on.y)));
                }
                libgfx::blit::blit_parts(fb, &sheet.surface, &solid, 1);
                libgfx::blit::blit_over_parts(fb, &sheet.surface, &holes);
                over(fb, region, origin);
                fb.pop_clip();
            });
            libgfx::blit::blit_stretched(fb, front, view.blocks((i, j), (across, high)), Clip::new(0, 0, region.w, region.h));
            j += high;
        }
        fb.pop_clip();
    }
}


impl Sheet {
    /// Give areas, each in one piece, the texels that another sheet has from a place on, and what moves there.
    fn take(&mut self, other: &Sheet, areas: &[(Area, Point)]) {
        let mut copies: Vec<(Clip, Point)> = Vec::new();
        for (area, (x, y)) in areas {
            let (at, by) = (piece_of(*area), (area.x - x, area.y - y));
            let from = Clip::new(*x, *y, area.w, area.h);
            let (i, off) = (self.index(at), self.off(at));
            let Some(slot) = self.slots[i].as_mut().filter(|slot| slot.at == at) else { continue };
            let mut parts = Parts::new();
            for (kind, old) in slot.parts.drain(..) { add(&mut parts, kind, old.into_iter().flat_map(|r| without(r, clip(*area)))); }
            let last = piece_of(Area::new(x + area.w - 1, y + area.h - 1, 1, 1));
            for of in (y.div_euclid(SIDE)..=last.1).flat_map(|j| (x.div_euclid(SIDE)..=last.0).map(move |i| (i, j))) {
                let Some(piece) = other.slot(of) else { continue };
                let there = overlap(Clip::new(of.0 * SIDE, of.1 * SIDE, SIDE, SIDE), from);
                let on = moved(there, other.off(of));
                copies.push((moved(there, (by.0 + off.0, by.1 + off.1)), (on.x, on.y)));
                for (kind, more) in &piece.parts {
                    let kind = (kind.0, kind.1, (kind.2.0 + by.0, kind.2.1 + by.1));
                    add(&mut parts, kind, more.iter().map(|r| overlap(*r, there)).filter(|r| !r.is_empty()).map(|r| moved(r, by)));
                }
            }
            (slot.parts, slot.real) = (parts, true);
        }
        self.surface.batch(|fb| libgfx::blit::blit_parts(fb, &other.surface, &copies, 1));
    }
    /// Put new texels on the sheet.
    fn lay(&mut self, made: Vec<(Point, Patch)>, base: Paint) {
        let level = self.level;
        let paper = kind(base);
        // Paper with a pattern has texels of its own also where nothing lies on it.
        let made: Vec<(Point, Patch)> = made.into_iter().map(|(at, patch)| {
            let bare = patch.now.is_none() && paper.is_none() && !base.is_plain();
            (at, if bare { Patch { now: Some(tiles::paper(base.into(), patch.area, level)), before: None, ..patch } } else { patch })
        }).collect();
        let offs: Vec<Point> = made.iter().map(|(at, _)| self.off(*at)).collect();
        for (at, patch) in &made {
            let i = self.index(*at);
            let Some(slot) = self.slots[i].as_mut().filter(|slot| slot.at == *at) else { continue };
            let area = clip(patch.area);
            let mut parts = Parts::new();
            for (kind, old) in slot.parts.drain(..) { add(&mut parts, kind, old.into_iter().flat_map(|r| without(r, area))); }
            match &patch.now {
                Some(now) => for (kind, more) in moving_parts(now) {
                    add(&mut parts, (kind.0, kind.1, (kind.2.0 + area.x, kind.2.1 + area.y)), more.into_iter().map(|r| moved(r, (area.x, area.y))));
                },
                None => if let Some(kind) = paper { add(&mut parts, kind, [area].into_iter()); },
            }
            (slot.parts, slot.real) = (parts, true);
        }
        self.surface.batch(|fb| {
            let (mut fills, mut holes, mut stack) = (Fills::default(), Vec::new(), Stack::default());
            for ((_, patch), off) in made.iter().zip(offs) {
                let area = moved(clip(patch.area), off);
                match &patch.now {
                    Some(now) => { now.each_run(patch.before.as_ref(), |run: Run| {
                        let r = Clip::new(area.x + run.x as i32, area.y + run.y as i32, run.width as i32, 1);
                        if run.material == 0 { stack.add(r, run.color, |r, color| fills.add(fb, r, color)); } else { holes.push(r); }
                    }); stack.end(|r, color| fills.add(fb, r, color)); }
                    None if paper.is_some() => holes.push(area),
                    None => fills.add(fb, area, base.color),
                }
            }
            fills.draw(fb);
            shapes::clear_rects(fb, &holes);
        });
    }
}
/// What moves on a canvas.
pub fn moving_parts(canvas: &Canvas) -> Parts {
    let mut runs = Vec::new();
    canvas.living_runs(|run| runs.push(run));
    living::parts(runs)
}
