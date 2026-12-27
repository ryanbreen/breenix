//! The slime and the lava in a thing that somebody moves or resizes: while its outline goes exactly with the hand, what is
//! inside behaves as a thick liquid in a bag. It streams after an edge that is pulled, bunches up before one that is
//! pushed, stays behind and runs up against the far side when the thing is moved, and sloshes on once the hand lets go,
//! until it lies as it is drawn.
//!
//! It is only for the eye: the drawing has the thing as the hand made it, from the first moment, and so what is saved,
//! undone, and sent knows nothing of this. Each side of a session finds the flow by itself, from the things that
//! somebody has in hand (`Slosh::feel`), and so everybody sees it, whoever drags.
//!
//! A thing in which something flows is shown with patterns that have a name of its own (`Thing::named`). So the window has
//! the exact parts in which it shows, whatever lies over it, and fills those with what is here (`Slosh::draw`): the skin,
//! moved by a lattice with walls (`lattice`), and on it the bubbles, each as round as ever.
use super::{bend::{Bend, Copy, BLOCK}, canvas::materials::LAVA, cursors::overlap, jiggle::{Sway, OWN}, lattice::{Field, Grid, Lattice, Stir, STEP, V}, libgfx, relief::Relief, living::{unnamed, Kind, Living, NAMED}, scene::{Drawing, Thing}, screen::Screen, union, view::View, Clip, Point, Surface};
use libcollab::wire::{Area, Id};
use std::{collections::BTreeSet, time::{Duration, Instant}};

/// The time from one frame to the next where no pattern moves, and the most that one frame makes up for, in seconds.
const FRAME: Duration = Duration::from_millis(16);
const LATE: f32 = 0.05;
/// The most things that flow at once.
const MOST: usize = 8;
/// A thing is looked at from as far off as makes it no larger than this, to find where its slime and its lava lie.
const LOOK: i32 = 192;
/// How long the hand's speed takes to come through to what is inside, in seconds.
const SOFT: f32 = 0.045;
/// How fast what is inside is thrown at most, in squares of its grid in a second.
const THROW: f32 = 70.0;
/// The skin is made ready in squares of this size, in texels.
const SKIN: i32 = 64;
/// How far a wall takes what lies at it along at most, of the size of the thing.
const ALONG: f32 = 0.45;

/// Where a material lies in a thing, as somebody sees it who is some way off.
struct Lies { area: Area, far: u8, counts: Vec<u32> }
impl Lies {
    fn new(thing: &Thing, material: u8) -> Option<Self> {
        let all = thing.bounds();
        let far = (0..16).find(|far| all.w.max(all.h) >> far <= LOOK)?;
        let last = |at: i32, size: i32| (at + size - 1 >> far) + 1;
        let (x, y) = (all.x >> far, all.y >> far);
        let area = Area::new(x, y, last(all.x, all.w) - x, last(all.y, all.h) - y);
        let canvas = thing.alone(area, far);
        let (w, h) = (area.w as usize, area.h as usize);
        let is = canvas.materials()?;
        let mut counts = vec![0; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0;
            for x in 0..w {
                row += u32::from(is[y * w + x] == material);
                counts[(y + 1) * (w + 1) + x + 1] = counts[y * (w + 1) + x + 1] + row;
            }
        }
        (counts[counts.len() - 1] > 0).then_some(Self { area, far, counts })
    }
    /// How much of a part of the drawing is of the material, from 0 to 1.
    fn part(&self, r: Clip) -> f32 {
        let (w, h) = (self.area.w, self.area.h);
        let at = |v: i32, first: i32, size: i32| ((v >> self.far) - first).clamp(0, size);
        let (x0, y0) = (at(r.x, self.area.x, w), at(r.y, self.area.y, h));
        let (x1, y1) = (at(r.x + r.w - 1, self.area.x - 1, w), at(r.y + r.h - 1, self.area.y - 1, h));
        let at = |x: i32, y: i32| self.counts[(y * (w + 1) + x) as usize];
        let all = ((r.w >> self.far).max(1) * (r.h >> self.far).max(1)) as f32;
        ((at(x1, y1) + at(x0, y0) - at(x1, y0) - at(x0, y1)) as f32 / all).min(1.0)
    }
    fn pixels(&self) -> f32 { self.counts[self.counts.len() - 1] as f32 * (1u64 << (2 * self.far)) as f32 }
}

/// Where a thing lies when all that it was moved is taken back: there its patterns stay in their place while it moves.
fn at_home(thing: &Thing, a: Area) -> Clip { let (x, y) = thing.shift(); Clip::new(a.x - x, a.y - y, a.w, a.h) }
fn wide(r: Clip) -> [V; 2] { [[r.x as f32, r.y as f32], [(r.x + r.w) as f32, (r.y + r.h) as f32]] }

/// `due`: the field is not as the lattice is.
struct Body { material: u8, lattice: Lattice, field: Field, due: bool, rests: bool, stir: Stir, size: f32 }
impl Body {
    fn new(thing: &Thing, material: u8, old: Option<Grid>) -> Option<Self> {
        let lies = Lies::new(thing, material)?;
        let (area, pixels, (x, y)) = (at_home(thing, thing.bounds()), lies.pixels(), thing.shift());
        let grid = old.map_or_else(|| Grid::over(area, pixels), |old| old.moved(area, pixels));
        let lattice = Lattice::new(material == LAVA, grid, pixels, true, |r| lies.part(Clip::new(r.x + x, r.y + y, r.w, r.h)));
        Some(Self { material, lattice, field: Field::default(), due: true, rests: true, stir: Stir::default(), size: pixels.sqrt() })
    }
}
struct Flow {
    id: Id,
    /// By which the window knows its patterns, from 1.
    number: i32,
    /// The thing as it is, and with those patterns.
    thing: Thing,
    named: Thing,
    /// How far the hand moved it since the last step of time, and how fast it goes, as far as that has come through.
    came: V,
    going: V,
    changed: Instant,
    /// Which one it is of all that there were, whether somebody holds it, and whether that is, or was, the user.
    count: u32,
    held: bool,
    own: bool,
    bodies: Vec<Body>,
}
impl Flow {
    fn new(id: Id, number: i32, thing: &Thing, now: Instant) -> Option<Self> {
        let bodies: Vec<Body> = thing.materials().into_iter().filter_map(|material| Body::new(thing, material, None)).collect();
        if bodies.is_empty() { return None; }
        Some(Self { id, number, named: thing.named(|_| number * NAMED), thing: thing.clone(), came: [0.0; 2], going: [0.0; 2], changed: now, count: 0, held: true, own: false, bodies })
    }
    /// The thing is another now: `moves` when a hand made it so.
    fn follow(&mut self, now: Instant, thing: &Thing, moves: bool) {
        if self.thing.same(thing) { return; }
        let time = now.duration_since(self.changed).as_secs_f32().clamp(0.004, LATE);
        self.changed = now;
        let (old, new) = (at_home(&self.thing, self.thing.place()), at_home(thing, thing.place()));
        let points = |thing: &Thing| thing.points().map(|points| points.iter().map(|p| [(p.0 - thing.shift().0) as f32, (p.1 - thing.shift().1) as f32]).collect::<Vec<V>>());
        let ways: Option<Vec<(V, V)>> = points(&self.thing).zip(points(thing)).filter(|(a, b)| a.len() == b.len())
            .map(|(a, b)| a.iter().zip(&b).map(|(a, b)| (*b, [b[0] - a[0], b[1] - a[1]])).collect());
        let bent = ways.as_ref().is_some_and(|ways| ways.iter().any(|(_, by)| *by != [0.0; 2]));
        if moves { for k in 0..2 { self.came[k] += [thing.shift().0 - self.thing.shift().0, thing.shift().1 - self.thing.shift().1][k] as f32; } }
        let wider = self.thing.look().width != thing.look().width;
        self.thing = thing.clone();
        self.named = thing.named(|_| self.number * NAMED);
        let kinds = thing.materials();
        self.bodies.retain(|body| kinds.contains(&body.material));
        if old == new && !bent && !wider { return; }
        let ([a, b], [c, d]) = (wide(old), wide(new));
        let size = [new.w.max(24) as f32, new.h.max(24) as f32];
        // What lies near a side that went goes along with it, and near a corner that went with that.
        let by = |p: V| -> V {
            if let Some(ways) = ways.as_ref().filter(|_| bent) {
                let (mut sum, mut all) = ([0.0; 2], 0.0);
                for (at, by) in ways {
                    let far = ((p[0] - at[0]) * (p[0] - at[0]) + (p[1] - at[1]) * (p[1] - at[1])).max(1.0);
                    let share = 1.0 / (far * far);
                    all += share;
                    for k in 0..2 { sum[k] += by[k] * share; }
                }
                return sum.map(|v| v / all);
            }
            core::array::from_fn(|k| {
                let s = ((p[k] - c[k]) / size[k]).clamp(0.0, 1.0);
                (c[k] - a[k]) * (1.0 - s) * (1.0 - s).sqrt() + (d[k] - b[k]) * s * s.sqrt()
            })
        };
        self.bodies.retain_mut(|body| {
            let Some(mut new) = Body::new(thing, body.material, Some(body.lattice.grid())) else { return false };
            new.lattice.take_over(&mut body.lattice);
            if moves { new.lattice.drag(size.map(|v| v * ALONG), by, |p| by(p).map(|v| v / time)); }
            *body = Body { rests: false, stir: std::mem::take(&mut body.stir), field: std::mem::take(&mut body.field), ..new };
            true
        });
        // One that was too small to have any inside may have some now.
        for material in kinds {
            if self.bodies.iter().all(|body| body.material != material) { self.bodies.extend(Body::new(thing, material, None)); }
        }
    }
    /// Go on for some time, in steps.
    fn go_on(&mut self, time: f32, steps: usize) {
        let part = 1.0 - (-time / SOFT).exp();
        let mut by: V = core::array::from_fn(|k| (self.came[k] / time - self.going[k]) * part);
        self.came = [0.0; 2];
        for k in 0..2 { if (self.going[k] + by[k]).abs() < 1.0 { by[k] = -self.going[k]; } self.going[k] += by[k]; }
        for body in &mut self.bodies {
            let most = THROW * body.lattice.step;
            let fast = (by[0] * by[0] + by[1] * by[1]).sqrt();
            if fast > 0.0 { body.lattice.shove(by.map(|v| v * most / (most + fast))); body.rests = false; }
            if body.rests { continue; }
            for _ in 0..steps { body.lattice.advance(); }
            if self.going == [0.0; 2] && body.lattice.at_rest() { body.lattice.lie_still(); body.rests = true; }
            body.due = true;
            body.stir.go_on(&body.lattice, time, body.size);
        }
    }
    fn rests(&self) -> bool { self.came == [0.0; 2] && self.bodies.iter().all(|body| body.rests) }
}

/// A kind that flows, as a part of the drawing in texels shows it.
struct Shown { kind: Kind, area: Clip, surface: Surface, there: bool }

#[derive(Default)]
pub struct Slosh {
    flows: Vec<Flow>,
    count: u32,
    stepped: Option<Instant>,
    /// When to go on: with the next moment of the patterns (`Living::wake`), so that one frame shows both.
    next: Option<Instant>,
    /// The time, in seconds, that has passed and that no step has taken yet.
    left: f32,
    /// Whether it went on since the window was drawn.
    fresh: bool,
    bend: Bend,
    relief: Relief,
    shown: Vec<Shown>,
}
impl Slosh {
    /// Take in the things that somebody has in hand, of which `own` is the user's, and go on to `now`. The patterns have
    /// their next moment in `beat`.
    pub fn feel(&mut self, now: Instant, beat: Duration, drawing: &Drawing, held: &[(Id, Thing)], own: Option<Id>) {
        for (id, thing) in held {
            if let Some(flow) = self.flows.iter_mut().find(|flow| flow.id == *id) {
                (flow.held, flow.own) = (true, own == Some(*id));
                flow.follow(now, thing, true);
                continue;
            }
            let Some(was) = drawing.thing(*id).filter(|was| (was.place(), was.shift(), was.points()) != (thing.place(), thing.shift(), thing.points())) else { continue };
            let Some(number) = (1..=MOST as i32).find(|n| self.flows.iter().all(|flow| flow.number != *n)) else { continue };
            let Some(mut flow) = Flow::new(*id, number, was, now) else { continue };
            (flow.count, flow.own) = (self.count, own == Some(*id));
            self.count = self.count.wrapping_add(1);
            flow.follow(now, thing, true);
            self.flows.push(flow);
        }
        self.flows.retain_mut(|flow| {
            if held.iter().any(|(id, _)| *id == flow.id) { return true; }
            flow.held = false;
            let Some(thing) = drawing.thing(flow.id) else { return false };
            flow.follow(now, thing, false);
            !flow.rests() && !flow.bodies.is_empty()
        });
        self.go_on(now, beat);
        // A frame can come before the next step of time is due, and it shows what the hand did since.
        for body in self.flows.iter_mut().flat_map(|flow| &mut flow.bodies).filter(|body| body.due && !body.rests) { body.field.take(&body.lattice, true); body.due = false; }
    }
    /// The things that the window shows in another way than the drawing has them: those in hand, and those that still flow.
    pub fn shown(&self, mut held: Vec<(Id, Thing)>) -> Vec<(Id, Thing)> {
        for flow in &self.flows {
            match held.iter_mut().find(|(id, _)| *id == flow.id) {
                Some((_, thing)) => if thing.same(&flow.thing) { *thing = flow.named.clone(); },
                None => held.push((flow.id, flow.named.clone())),
            }
        }
        held
    }
    /// Whether what is inside a thing flows.
    pub fn has(&self, id: Id) -> bool { self.flows.iter().any(|flow| flow.id == id) }
    /// What there is to hear of all that flows.
    pub fn sways(&mut self) -> impl Iterator<Item = Sway> + '_ {
        self.flows.iter_mut().flat_map(|flow| {
            let (a, owner) = (flow.thing.place(), if flow.own { OWN } else { 0 });
            let (count, held) = (flow.count, flow.held.then_some(owner));
            flow.bodies.iter_mut().map(move |body| Sway {
                id: count, lava: body.material == LAVA, held, at: [a.x as f32 + a.w as f32 / 2.0, a.y as f32 + a.h as f32 / 2.0], way: body.stir.way, size: body.size,
                wet: body.stir.wet, slaps: std::mem::take(&mut body.stir.slaps),
            })
        })
    }
    /// Forget what the graphics card has of it.
    pub fn drop_pictures(&mut self) { (self.shown, self.relief) = Default::default(); }
    fn go_on(&mut self, now: Instant, beat: Duration) {
        if !self.busy() { (self.stepped, self.next, self.left) = (None, None, 0.0); if self.flows.is_empty() { self.shown.clear(); } return; }
        if self.next.is_some_and(|next| now < next) { return; }
        self.next = Some(now + if beat.is_zero() { FRAME } else { beat });
        let last = self.stepped.replace(now).unwrap_or(now - FRAME);
        let time = now.duration_since(last).as_secs_f32().min(LATE);
        self.left += time;
        let steps = (self.left / STEP) as usize;
        self.left -= steps as f32 * STEP;
        for flow in &mut self.flows { flow.go_on(time, steps); }
        self.fresh = true;
    }
    /// Whether anything flows.
    pub fn busy(&self) -> bool { self.flows.iter().any(|flow| !flow.rests()) }
    /// How long until the next frame, while there is one to come.
    pub fn wake(&self, now: Instant) -> Option<Duration> { self.busy().then(|| self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(now))) }
    /// The parts of the window that show what went on since the last look.
    pub fn damage(&mut self, view: &View) -> Vec<Clip> {
        if !std::mem::take(&mut self.fresh) { return Vec::new(); }
        self.flows.iter().map(|flow| overlap(view.part(clip(flow.thing.bounds())), view.window)).filter(|r| !r.is_empty()).collect()
    }
    /// Whether a kind flows, in a view from that level.
    pub fn flows(&self, kind: Kind, level: u8) -> bool { body(&self.flows, kind, level).is_some() }
    /// Draw what flows in the view, at the moment that `living` is at.
    pub fn prepare(&mut self, living: &mut Living, screen: &Screen, view: &View) -> Result<(), String> {
        for shown in &mut self.shown { shown.there = false; }
        if self.flows.is_empty() { return Ok(()); }
        let (level, seen) = (view.level(), clip(view.texels(view.window)));
        let kinds: BTreeSet<Kind> = screen.kinds().collect();
        for kind in &kinds {
            let Some((flow, body)) = body(&self.flows, *kind, level) else { continue };
            let Some(area) = screen.parts().filter(|(of, _)| of == kind).flat_map(|(_, parts)| parts).map(|r| overlap(*r, seen)).filter(|r| !r.is_empty()).reduce(union) else { continue };
            let down = |v: i32| v.div_euclid(BLOCK) * BLOCK;
            let (x, y) = (down(area.x), down(area.y));
            let area = Clip::new(x, y, down(area.x + area.w + BLOCK - 1) - x, down(area.y + area.h + BLOCK - 1) - y);
            let (field, home, by) = (&body.field, flow.thing.shift(), (1 << level) as f32);
            let at_home = |[x, y]: V| [x * by - home.0 as f32, y * by - home.1 as f32];
            let near = std::cell::Cell::new([0.0; 2]);
            let copies = self.bend.flows(area, |p| { near.set(field.came(at_home(p), near.get())); near.get().map(|v| v / by) });
            // The skin that shows can come from beside what the window has of it at rest.
            living.prepare_texels(*kind, &skin(&copies))?;
            let i = self.shown.iter().position(|shown| shown.kind == *kind).or_else(|| self.shown.iter().position(|shown| !shown.there && !kinds.contains(&shown.kind))).unwrap_or(self.shown.len());
            if self.shown.get(i).is_none_or(|shown| (shown.surface.width() as i32) < area.w || (shown.surface.height() as i32) < area.h) {
                let up = |v: i32| (v + 63) / 64 * 64;
                let surface = Surface::new(up(area.w) as usize, up(area.h) as usize, libgfx::surface::Format::BGRX).map_err(|e| format!("flow surface: {e}"))?;
                let shown = Shown { kind: *kind, area, surface, there: true };
                if i < self.shown.len() { self.shown[i] = shown; } else { self.shown.push(shown); }
            }
            let shown = &mut self.shown[i];
            (shown.kind, shown.area, shown.there) = (*kind, area, true);
            let origin = (-area.x, -area.y);
            // A bubble shows where its middle has come to, from as far off as any has come.
            let far = (field.farthest() / by) as i32 + 1;
            let bubbles = living.bubbles(*kind, Clip::new(area.x - far - 32, area.y - far - 32, area.w + 2 * far + 64, area.h + 2 * far + 64));
            let relief = &mut self.relief;
            shown.surface.batch(|fb| {
                living.draw_skin(fb, *kind, copies.into_iter(), origin);
                let near = std::cell::Cell::new([0.0; 2]);
                let lit = relief.draw(fb, body.material == LAVA, area, origin, |p| {
                    let p = at_home(p);
                    near.set(field.came(p, near.get()));
                    field.swell([p[0] - near.get()[0], p[1] - near.get()[1]])
                });
                for layer in bubbles {
                    living.draw_bubbles(fb, *kind, layer.into_iter().map(|bubble| {
                        let off = field.at(at_home([bubble.x as f32, bubble.y as f32]));
                        (bubble.shape, (bubble.x + (off[0] / by).round() as i32 + origin.0, bubble.y + (off[1] / by).round() as i32 + origin.1))
                    }));
                }
                lit
            })?;
        }
        self.shown.retain(|shown| shown.there);
        Ok(())
    }

    /// Draw a kind into parts of the drawing in texels, on a surface that has its first one at `origin`, if it flows.
    pub fn draw(&self, fb: &mut Surface, kind: Kind, parts: &[Clip], origin: Point) -> bool {
        let Some(shown) = self.shown.iter().find(|shown| shown.there && shown.kind == kind) else { return false };
        let copies: Vec<_> = parts.iter().map(|r| overlap(*r, shown.area)).filter(|r| !r.is_empty()).map(|r| (Clip::new(r.x + origin.0, r.y + origin.1, r.w, r.h), (r.x - shown.area.x, r.y - shown.area.y))).collect();
        libgfx::blit::blit_parts(fb, &shown.surface, &copies, 1);
        true
    }
}
/// The squares of the skin that copies take something from. One copy can go over many of them.
fn skin(copies: &[Copy]) -> Vec<Clip> {
    let last = |at: i32, size: i32| (at + size - 1).div_euclid(SKIN);
    let of = |(r, (x, y)): &Copy| { let (x, y, w, h) = (*x, *y, r.w, r.h); (y.div_euclid(SKIN)..=last(y, h)).flat_map(move |j| (x.div_euclid(SKIN)..=last(x, w)).map(move |i| (i, j))) };
    copies.iter().flat_map(of).collect::<BTreeSet<Point>>().into_iter().map(|(x, y)| Clip::new(x * SKIN, y * SKIN, SKIN, SKIN)).collect()
}
/// The one that flows in a kind, as a view from that level knows it.
fn body(flows: &[Flow], kind: Kind, level: u8) -> Option<(&Flow, &Body)> {
    let ((material, ..), number) = unnamed(kind, level);
    let flow = flows.iter().find(|flow| flow.number == number)?;
    Some((flow, flow.bodies.iter().find(|body| body.material == material && !body.rests)?))
}
fn clip(a: Area) -> Clip { Clip::new(a.x, a.y, a.w, a.h) }

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{canvas::{shape::Style, textures::Paint}, collab, living, screen::moving_parts};
    use libcollab::wire::{Change, DrawOp, BEFORE};

    const SLIME: Paint = Paint { texture: 10, color: [60, 200, 70] };
    const LAVA: Paint = Paint { texture: 9, color: [230, 90, 30] };
    const ID: Id = Id { peer: BEFORE, local: 1 };

    fn drawing(tool: usize, paint: Paint, width: i32, points: &[Point]) -> Drawing {
        let mut drawing = Drawing::default();
        for op in collab::stroke(tool, width, Style::Both, paint, points) { drawing.act_alone(&op); }
        drawing
    }
    #[test]
    fn the_wildest_hand_leaves_it_finite_and_it_comes_to_rest_as_it_is_drawn() {
        // A dot of a circle, a line, a polygon, and a box that is larger than any window.
        for (tool, paint, width, points) in [(4, SLIME, 1, vec![(50, 50), (54, 50)]), (2, LAVA, 9, vec![(10, 10), (300, 80)]), (9, SLIME, 5, vec![(0, 0), (300, 20), (150, 280)]), (3, LAVA, 20, vec![(-4000, -3000), (5000, 4000)])] {
            let (mut drawing, mut slosh, mut now) = (drawing(tool, paint, width, &points), Slosh::default(), Instant::now());
            let start = (**drawing.thing(ID).unwrap()).clone();
            let mut seed = 11u32;
            let mut any = |n: i32| { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345); (seed >> 16) as i32 % n };
            let mut last = None;
            for frame in 0..120 {
                let (x, y) = (any(3000) - 1500, any(3000) - 1500);
                let change = match (frame % 3, start.points()) {
                    (0, Some(mut points)) => { points[1] = (points[1].0 + x, points[1].1 + y); Change::Points(points.into()) }
                    (1, _) => Change::Place { to: start.place().moved((x, y)), shift: (x, y) },
                    _ => { let a = start.place(); Change::Place { to: Area::new(a.x, a.y, 1 + any(4000), 1 + any(3000)), shift: (0, 0) } }
                };
                let Some(thing) = start.changed(&change) else { continue };
                slosh.feel(now, Duration::ZERO, &drawing, &[(ID, thing)], Some(ID));
                now += Duration::from_millis([16, 1, 40, 300][any(4) as usize]);
                last = Some(change);
                // A frame can be drawn after each of these, also of one that has another grid now.
                assert!(slosh.flows.iter().flat_map(|flow| &flow.bodies).all(|body| body.rests || !body.due && body.field.off.len() == body.field.across * body.field.down && body.field.across > 1), "{tool}, frame {frame}");
                for body in slosh.flows.iter().flat_map(|flow| &flow.bodies) {
                    assert!(body.lattice.off.iter().flatten().all(|v| v.abs() < 5000.0), "{tool}, frame {frame}");
                }
            }
            assert!(slosh.busy() && slosh.wake(now).is_some() && slosh.shown(Vec::new()).len() == 1, "{tool}");
            drawing.act_alone(&DrawOp::Change { thing: ID, change: last.unwrap() });
            let mut frames = 0;
            while slosh.busy() {
                now += Duration::from_millis(16);
                slosh.feel(now, Duration::ZERO, &drawing, &[], None);
                frames += 1;
                assert!(frames < 420, "{tool} still flows after seven seconds");
            }
            // It is as the drawing has it, and nothing is due.
            slosh.feel(now, Duration::ZERO, &drawing, &[], None);
            assert!(slosh.shown(Vec::new()).is_empty() && slosh.wake(now).is_none());
        }
    }
    #[test]
    fn a_large_copy_has_all_of_its_skin_made() {
        let from = |copies: &[Copy]| skin(copies).iter().map(|r| (r.x / SKIN, r.y / SKIN)).collect::<Vec<_>>();
        assert_eq!(from(&[(Clip::new(500, 0, 200, 130), (10, -20)), (Clip::new(700, 0, 4, 4), (64, 0))]), (0..4).flat_map(|x| (-1..2).map(move |y| (x, y))).collect::<Vec<_>>());
        assert_eq!(from(&[(Clip::new(0, 0, 64, 64), (-64, 64))]), [(-1, 1)]);
    }
    #[test]
    fn it_shows_in_just_the_pixels_that_the_thing_has_of_it() {
        // What the window fills is where the thing has a kind of that name: just where it has the kind itself.
        let mut drawing = drawing(9, SLIME, 7, &[(-90, 12), (201, -40), (130, 190)]);
        drawing.act_alone(&DrawOp::Change { thing: ID, change: Change::Place { to: Area::new(-61, 3, 300, 210), shift: (29, -9) } });
        let thing = &**drawing.thing(ID).unwrap();
        for number in [1, MOST as i32] { for far in 0..4u8 {
            let named = thing.named(|_| number * NAMED);
            let bounds = thing.bounds();
            let area = Area::new(bounds.x >> far, bounds.y >> far, (bounds.w >> far) + 2, (bounds.h >> far) + 2);
            let (plain, named) = (moving_parts(&thing.alone(area, far)), moving_parts(&named.alone(area, far)));
            assert_eq!(plain, named.into_iter().map(|(kind, parts)| { let (kind, of) = living::unnamed(kind, far); assert_eq!(of, number); (kind, parts) }).collect::<Vec<_>>());
        } }
    }
}
