//! The Pull tool at work: the pieces of slime and lava that somebody pulls or that still wobble, and
//! how the window shows them. It is play: the drawing, its digest, its undo, and what is saved stay
//! as they are, and each side of a session works out the wobble itself from where the hands are.
//!
//! A piece is found when a hand takes hold of it (`piece`), its lattice gives way (`lattice`), and
//! each frame copies the piece's pixels, with the slime's or the lava's own movement in them, to where
//! the lattice has them (`bend`), all on the GPU. A piece at rest is forgotten, and while there is
//! none, nothing here has a time at which it is due.
//!
//! All of it happens on a part of the drawing round the view (`Scope`), by the texels that the view shows it by.
use super::{bend::Bend, canvas::{materials::{self, Bubble, LAVA}, Canvas}, cursors::overlap, lattice::{Field, Grid, Lattice, Stir, STEP}, libgfx, living::{Fills, Kind, Living}, piece::Piece, relief::Relief, screen::moving_parts, shapes, union, view::View, Clip, Color, Drawing, Point, Surface};
use libcollab::wire::Area;
use std::time::{Duration, Instant};

/// The time from one frame to the next, and the most that one frame makes up for, in seconds.
const FRAME: Duration = Duration::from_millis(16);
const LATE: f32 = 0.05;
/// The pieces that wobble at once. The first that nobody holds makes room for one more.
const MOST: usize = 8;
/// A press beside every piece gives a few drops that fly apart: for how long, how many, and how far
/// and how large they are in logical units.
const POP: Duration = Duration::from_millis(420);
const DROPS: i32 = 7;
const POP_REACH: f32 = 26.0;
const DROP: f32 = 8.0;

/// Where somebody holds the Pull tool down: who, the press, and where the pointer is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pull { pub owner: u8, pub press: Point, pub at: Point }
/// The user's own number: the others' are the session's.
pub const OWN: u8 = u8::MAX;

/// A piece that somebody holds or that flows, as it is heard: which one it is, who holds it, where it is, how far what
/// moves in it has come so far, its size across, how much it is pushed together, and how hard it ran up against its sides
/// since the last look.
pub struct Sway { pub id: u32, pub lava: bool, pub held: Option<u8>, pub at: [f32; 2], pub way: f32, pub size: f32, pub wet: f32, pub slaps: Vec<f32> }

struct Body {
    id: u32,
    stir: Stir,
    canvas: Canvas,
    piece: Piece,
    lattice: Lattice,
    /// The piece as it moves, not bent, once a frame needs it.
    sprite: Option<Surface>,
}
impl Body {
    fn new(canvas: &Canvas, at: Point, id: u32) -> Option<Self> {
        let piece = Piece::at(canvas, at)?;
        let (area, size) = (piece.area, piece.size() as f32);
        let mut lattice = Lattice::new(piece.material == LAVA, Grid::over(area, size), size, false, |r| piece.count(r) as f32);
        // Where the scope ends the piece goes on.
        let ((w, h), near) = (canvas.dimensions(), lattice.step);
        let cut = [area.x == 0, area.y == 0, area.x + area.w == w as i32, area.y + area.h == h as i32];
        if cut.contains(&true) { lattice.fix(|[x, y]| cut[0] && x < near || cut[1] && y < near || cut[2] && x > w as f32 - near || cut[3] && y > h as f32 - near); }
        Some(Self { id, stir: Stir::default(), canvas: canvas.clone(), piece, lattice, sprite: None })
    }
    /// Whether the piece, as it is now, shows at a point of the image.
    fn shows(&self, (x, y): Point) -> bool {
        let [x, y] = self.lattice.from([x as f32, y as f32]);
        self.piece.count(Clip::new(x as i32 - 1, y as i32 - 1, 3, 3)) > 0
    }
    /// Go on after the drawing changed: with the piece as it is there now, or not at all.
    fn follow(&mut self, canvas: &Canvas) -> bool {
        if self.canvas.is(canvas) { return true; }
        // Finding it takes long where it is large, and somebody may be drawing beside it.
        if self.piece.same_on(&self.canvas, canvas) { self.canvas = canvas.clone(); return true; }
        let Some(mut new) = self.piece.left_on(canvas).and_then(|at| Self::new(canvas, at, self.id)) else { return false };
        if new.piece == self.piece { self.canvas = canvas.clone(); return true; }
        new.lattice.take_over(&mut self.lattice);
        new.stir = std::mem::take(&mut self.stir);
        *self = new;
        true
    }
}

struct Pop { at: Point, owner: u8, since: Instant, heard: bool }

/// The most texels of a scope.
const SCOPE: i32 = 4 << 20;
/// The part of the drawing round the view on which the hands pull, and its picture. A place on it is a texel, counted from
/// `corner`.
struct Scope {
    canvas: Canvas,
    corner: Point,
    level: u8,
    state: [u8; 32],
    /// What moves on it, and the moment that the picture shows.
    parts: Vec<(Kind, Vec<Clip>)>,
    picture: Option<Surface>,
    frame: Option<(u32, Clip)>,
}
impl Scope {
    fn new(drawing: &Drawing, view: &View) -> Self {
        let shows = view.texels(view.window);
        // As much on each side, up to half as much again as shows.
        let beside = |by: i32| (by.min(shows.w / 2), by.min(shows.h / 2));
        let fits = |by: i32| { let (x, y) = beside(by); i64::from(shows.w + 2 * x) * i64::from(shows.h + 2 * y) <= i64::from(SCOPE) };
        let (across, down) = beside((0..=shows.w.max(shows.h) / 2 / 16).rev().map(|n| n * 16).find(|by| fits(*by)).unwrap_or(0));
        let area = Area::new(shows.x - across, shows.y - down, shows.w + 2 * across, shows.h + 2 * down);
        let canvas = drawing.part_from(area, view.level());
        Self { parts: moving_parts(&canvas), canvas, corner: (area.x, area.y), level: view.level(), state: drawing.state(), picture: None, frame: None }
    }
    fn area(&self) -> Area { let (w, h) = self.canvas.dimensions(); Area::new(self.corner.0, self.corner.1, w as i32, h as i32) }
    /// The drawing is another one there.
    fn follow(&mut self, drawing: &Drawing) {
        if self.state == drawing.state() { return; }
        self.state = drawing.state();
        let next = drawing.part_from(self.area(), self.level);
        let (w, h) = next.dimensions();
        if next.same_within(&self.canvas, 0..w, 0..h) { return; }
        self.parts = moving_parts(&next);
        if let Some(picture) = &mut self.picture { still(picture, &next, Some(&self.canvas)); }
        (self.canvas, self.frame) = (next, None);
    }
    /// Where a place of the drawing lies on it.
    fn on(&self, (x, y): Point) -> Point { ((x >> self.level) - self.corner.0, (y >> self.level) - self.corner.1) }
    /// The place of the drawing that lies there.
    fn place(&self, [x, y]: [f32; 2]) -> [f32; 2] { let by = (1 << self.level) as f32; [(x + self.corner.0 as f32) * by, (y + self.corner.1 as f32) * by] }
    /// Have its picture show the moment that `living` is at, in a part of it.
    fn show(&mut self, living: &mut Living, part: Clip) -> Result<(), String> {
        if self.picture.is_none() {
            let (w, h) = self.canvas.dimensions();
            let mut picture = Surface::new(w, h, libgfx::surface::Format::BGRX).map_err(|e| format!("pulled surface: {e}"))?;
            still(&mut picture, &self.canvas, None);
            self.picture = Some(picture);
        }
        if self.frame.is_some_and(|(frame, had)| frame == living.frame() && union(had, part) == had) { return Ok(()); }
        self.frame = Some((living.frame(), part));
        for (kind, parts) in self.within(part) {
            living.prepare_texels(kind, &parts)?;
            if let Some(picture) = &mut self.picture { picture.batch(|fb| living.draw_texels(fb, kind, &parts, (0, 0))); }
        }
        Ok(())
    }
    /// What moves in a part of it.
    fn within(&self, part: Clip) -> Vec<(Kind, Vec<Clip>)> {
        let near = |parts: &[Clip]| parts.iter().map(|r| overlap(*r, part)).filter(|r| !r.is_empty()).collect::<Vec<_>>();
        self.parts.iter().map(|(kind, parts)| (*kind, near(parts))).filter(|(_, parts)| !parts.is_empty()).collect()
    }
}
/// Draw the pixels of a canvas that another one does not have.
fn still(picture: &mut Surface, canvas: &Canvas, before: Option<&Canvas>) {
    picture.batch(|fb| {
        let mut fills = Fills::default();
        canvas.each_run(before, |run| fills.add(fb, Clip::new(run.x as i32, run.y as i32, run.width as i32, 1), run.color));
        fills.draw(fb);
    });
}

#[derive(Default)]
pub struct Jiggle {
    /// The user's own hand: its press, and where it is now.
    pub held: Option<(Point, Point)>,
    /// The hands that were there last.
    known: Vec<Pull>,
    bodies: Vec<Body>,
    /// How many there have been.
    count: u32,
    pops: Vec<Pop>,
    stepped: Option<Instant>,
    /// How long until the patterns have their next moment (`Living::wake`), and when to go on with that, so that one frame
    /// shows both.
    pub beat: Duration,
    next: Option<Instant>,
    /// The time, in seconds, that has passed and that no step has taken yet.
    left: f32,
    /// The part of the image that does not show as it was drawn, and the part that the view shows.
    region: Option<Clip>,
    seen: Option<Clip>,
    relief: Relief,
    bend: Bend,
    field: Field,
    scope: Option<Scope>,
    /// A piece in its light, a bent one alone, and the image with all of them, each as large as the image.
    lit: Option<Surface>,
    bent: Option<Surface>,
    stage: Option<Surface>,
}
impl Jiggle {
    /// Take in where the hands are now, the user's own and the others', on the drawing.
    pub fn feel(&mut self, now: Instant, drawing: &Drawing, view: &View, others: impl Iterator<Item = Pull>) {
        let own = self.held.map(|(press, at)| Pull { owner: OWN, press, at });
        let pulls: Vec<Pull> = own.into_iter().chain(others).collect();
        // Another zoom has other texels: what wobbles there is at rest at once.
        if self.scope.as_ref().is_some_and(|scope| scope.level != view.level()) { *self = Self { held: self.held, count: self.count, ..Self::default() }; }
        if pulls.is_empty() && self.bodies.is_empty() {
            self.known.clear();
            if !self.busy() { self.scope = None; }
            return;
        }
        let covers = |scope: &Scope| { let shows = view.texels(view.window); scope.area().shared(shows) == shows };
        if self.scope.as_ref().is_none_or(|scope| self.bodies.is_empty() && self.pops.is_empty() && !covers(scope)) { self.scope = Some(Scope::new(drawing, view)); }
        let Some(mut scope) = self.scope.take() else { return };
        scope.follow(drawing);
        let shows = view.texels(view.window);
        self.seen = Some(Clip::new(shows.x - scope.corner.0, shows.y - scope.corner.1, shows.w, shows.h));
        let (w, h) = scope.canvas.dimensions();
        let pulls: Vec<Pull> = pulls.into_iter().map(|pull| Pull { press: scope.on(pull.press), at: scope.on(pull.at), ..pull })
            .filter(|Pull { press: (x, y), .. }| *x >= 0 && *y >= 0 && (*x as usize) < w && (*y as usize) < h).collect();
        self.follow(now, &scope.canvas, pulls.into_iter());
        self.scope = Some(scope);
    }
    /// The same on a canvas.
    fn follow(&mut self, now: Instant, canvas: &Canvas, pulls: impl Iterator<Item = Pull>) {
        let pulls: Vec<Pull> = pulls.collect();
        self.bodies.retain_mut(|body| body.follow(canvas));
        let known = std::mem::take(&mut self.known);
        let same = |a: &Pull, b: &Pull| (a.owner, a.press) == (b.owner, b.press);
        for body in &mut self.bodies {
            // A hand that opened, or that has taken hold of something else, has let go.
            body.lattice.hands.retain(|hand| known.iter().any(|k| k.owner == hand.owner && pulls.iter().any(|p| same(k, p))));
        }
        for pull in &pulls {
            if !known.iter().any(|k| same(k, pull)) { self.press(now, canvas, *pull); }
            for hand in self.bodies.iter_mut().flat_map(|body| &mut body.lattice.hands).filter(|hand| hand.owner == pull.owner) {
                hand.to = [pull.at.0 as f32 - hand.holds[0], pull.at.1 as f32 - hand.holds[1]];
            }
        }
        self.known = pulls;
    }
    fn press(&mut self, now: Instant, canvas: &Canvas, pull: Pull) {
        let at = self.bodies.iter().position(|body| body.shows(pull.press)).or_else(|| {
            let new = Body::new(canvas, pull.press, self.count)?;
            self.count = self.count.wrapping_add(1);
            // The piece may be one that is pulled away from there.
            if let Some(i) = self.bodies.iter().position(|body| body.piece == new.piece) { return Some(i); }
            if self.bodies.len() >= MOST {
                let free = self.bodies.iter().position(|body| body.lattice.hands.is_empty())?;
                self.bodies.remove(free);
            }
            self.bodies.push(new);
            Some(self.bodies.len() - 1)
        });
        match at {
            Some(i) => self.bodies[i].lattice.grab(pull.owner, [pull.press.0 as f32, pull.press.1 as f32]),
            None => self.pops.push(Pop { at: pull.press, owner: pull.owner, since: now, heard: false }),
        }
        // What starts now has no time to make up for.
        if self.stepped.is_none() { self.stepped = Some(now); }
    }
    /// Whether anything is pulled, wobbles, or flies, or was the last time the window was drawn.
    pub fn busy(&self) -> bool { !self.bodies.is_empty() || !self.pops.is_empty() || self.region.is_some() }
    /// How long until the next frame, while there is one to come.
    pub fn wake(&self, now: Instant) -> Option<Duration> {
        self.busy().then(|| self.next.or(self.stepped.map(|last| last + FRAME)).map_or(Duration::ZERO, |next| next.saturating_duration_since(now)))
    }
    /// Go on to `now`, and return the part of the window to draw again.
    pub fn go_on(&mut self, now: Instant, view: &View) -> Option<Clip> {
        let (size, corner) = self.scope.as_ref().map(|scope| (scope.canvas.dimensions(), scope.corner))?;
        let drops = |jiggle: &Self| jiggle.pops.iter().filter_map(|pop| jiggle.spot(view, pop.at)).map(|(x, y)| {
            let reach = (POP_REACH + DROP) as i32 * view.scale;
            Clip::new(x - reach, y - reach, 2 * reach + 1, 2 * reach + 1)
        }).reduce(union);
        let before = drops(self);
        let part = self.advance(now, size).map(|r| view.of_texels(Area::new(r.x + corner.0, r.y + corner.1, r.w, r.h)));
        let all = before.into_iter().chain(drops(self)).chain(part).reduce(union).map(|r| super::cursors::overlap(r, view.window));
        all.filter(|r| !r.is_empty())
    }
    /// The place of the window at which a place of the scope shows.
    fn spot(&self, view: &View, (x, y): Point) -> Option<(i32, i32)> {
        let [x, y] = self.scope.as_ref()?.place([x as f32 + 0.5, y as f32 + 0.5]);
        let (x, y) = view.exact_spot((x, y));
        Some((x as i32, y as i32))
    }
    /// The same, and return the part of the scope to draw again.
    fn advance(&mut self, now: Instant, size: (usize, usize)) -> Option<Clip> {
        let last = self.stepped.replace(now).unwrap_or(now);
        self.next = Some(now + if self.beat.is_zero() { FRAME } else { self.beat });
        self.left += now.duration_since(last).as_secs_f32().min(LATE);
        let mut time = 0.0;
        while self.left >= STEP {
            self.left -= STEP;
            time += STEP;
            for body in &mut self.bodies { body.lattice.advance(); }
        }
        for body in &mut self.bodies { body.stir.go_on(&body.lattice, time, (body.piece.size() as f32).sqrt()); }
        self.bodies.retain(|body| !body.lattice.at_rest());
        self.pops.retain(|pop| now.duration_since(pop.since) < POP);
        let reach = (POP_REACH + DROP) as i32;
        let pops = self.pops.iter().map(|pop| Clip::new(pop.at.0 - reach, pop.at.1 - reach, 2 * reach + 1, 2 * reach + 1));
        let region = self.bodies.iter().filter_map(|body| body.lattice.moved()).chain(pops).reduce(union).map(|r| within(r, size)).filter(|r| !r.is_empty());
        let before = std::mem::replace(&mut self.region, region);
        if !self.busy() { (self.stepped, self.next, self.left, self.lit, self.bent, self.stage, self.bend) = Default::default(); }
        before.into_iter().chain(region).reduce(union)
    }

    /// The pieces that are held or wobble, by the pixels of the drawing.
    pub fn sways(&mut self) -> impl Iterator<Item = Sway> + '_ {
        let (scope, by) = (self.scope.as_ref(), self.scope.as_ref().map_or(1.0, |scope| (1 << scope.level) as f32));
        self.bodies.iter_mut().map(move |body| {
            let (area, off) = (body.piece.area, body.lattice.stir().1);
            let hands = || body.lattice.hands.iter().map(|hand| hand.owner);
            Sway {
                id: body.id, lava: body.piece.material == LAVA, held: hands().find(|o| *o == OWN).or_else(|| hands().next()),
                at: { let at = [area.x as f32 + area.w as f32 / 2.0 + off[0], area.y as f32 + area.h as f32 / 2.0 + off[1]]; scope.map_or(at, |scope| scope.place(at)) },
                way: body.stir.way * by, size: (body.piece.size() as f32).sqrt() * by, wet: body.stir.wet, slaps: std::mem::take(&mut body.stir.slaps),
            }
        })
    }
    /// The splashes since the last look, whose they are, and where on the drawing.
    pub fn splashes(&mut self) -> Vec<(u8, Point)> {
        let scope = self.scope.as_ref();
        let place = |(x, y): Point| scope.map_or((x, y), |scope| { let [x, y] = scope.place([x as f32, y as f32]); (x as i32, y as i32) });
        self.pops.iter_mut().filter(|pop| !pop.heard).map(|pop| { pop.heard = true; (pop.owner, place(pop.at)) }).collect()
    }
    /// The kinds that it needs beside those that the view shows.
    pub fn kinds(&self) -> impl Iterator<Item = Kind> + '_ { self.scope.iter().filter(|_| !self.bodies.is_empty()).flat_map(|scope| &scope.parts).map(|(kind, _)| *kind) }

    /// Draw the scope as it is pulled into its own picture, at the moment that `living` is at.
    pub fn prepare(&mut self, living: &mut Living) -> Result<(), String> {
        if self.bodies.is_empty() || self.region.is_none() { return Ok(()); }
        let Some(scope) = &mut self.scope else { return Ok(()) };
        let size = scope.canvas.dimensions();
        let Some(region) = self.region.map(|r| within(self.seen.map_or(r, |seen| overlap(r, seen)), size)).filter(|r| !r.is_empty()) else { return Ok(()) };
        scope.show(living, self.bodies.iter().map(|body| body.piece.area).fold(region, union))?;
        let Some(picture) = &scope.picture else { return Ok(()) };
        let surface = |(w, h): (usize, usize), format| Surface::new(w, h, format).map_err(|e| format!("pulled surface: {e}"));
        let fits = |s: &Option<Surface>| s.as_ref().is_some_and(|s| (s.width(), s.height()) == size);
        if !fits(&self.stage) { self.stage = Some(surface(size, libgfx::surface::Format::BGRX)?); }
        if !fits(&self.lit) { self.lit = Some(surface(size, libgfx::surface::Format::BGRX)?); }
        if !fits(&self.bent) { self.bent = Some(surface(size, libgfx::surface::Format::BGRA_PREMULTIPLIED)?); }
        let (Some(stage), Some(lit), Some(bent)) = (&mut self.stage, &mut self.lit, &mut self.bent) else { return Ok(()) };
        for (kind, parts) in self.bodies.iter().flat_map(|body| &body.piece.under).filter(|((material, ..), _)| *material != 0) { living.prepare_texels(*kind, parts)?; }
        // The image without the pieces, and what is round them in their places.
        stage.batch(|fb| {
            libgfx::blit::blit_parts(fb, picture, &[(region, (region.x, region.y))], 1);
            fb.push_clip(region);
            let mut fills = Fills::default();
            let under = || self.bodies.iter().flat_map(|body| &body.piece.under);
            for ((_, color, _), parts) in under() { for part in parts { fills.add(fb, *part, *color); } }
            fills.draw(fb);
            for (kind, parts) in under().filter(|((material, ..), _)| *material != 0) { living.draw_texels(fb, *kind, parts, (0, 0)); }
            fb.pop_clip();
        });
        for body in &mut self.bodies {
            let area = body.piece.area;
            if body.sprite.is_none() {
                let mut sprite = surface((area.w as usize, area.h as usize), libgfx::surface::Format::BGRA_PREMULTIPLIED)?;
                sprite.batch(|fb| shapes::clear_rects(fb, &[Clip::new(0, 0, area.w, area.h)]));
                body.sprite = Some(sprite);
            }
            let Some(sprite) = &mut body.sprite else { continue };
            self.field.take(&body.lattice, false);
            let (field, piece) = (&self.field, &body.piece);
            // The skin in its light, and on it those of its bubbles that its edge cuts, which bend with that. The others stay
            // round, each where its middle has come to.
            let skins: Vec<_> = scope.within(area).into_iter().filter(|(kind, _)| kind.0 == piece.material).collect();
            let near = Clip::new(area.x - materials::LARGEST, area.y - materials::LARGEST, area.w + 2 * materials::LARGEST, area.h + 2 * materials::LARGEST);
            let whole = |bubble: &Bubble| {
                let reach = materials::radius(bubble.shape);
                let r = Clip::new(bubble.x - reach, bubble.y - reach, 2 * reach + 1, 2 * reach + 1);
                piece.count(r) as i32 == r.w * r.h && piece.others.iter().all(|other| overlap(*other, r).is_empty())
            };
            let bubbles: Vec<(Kind, [(Vec<Bubble>, Vec<Bubble>); materials::LAYERS as usize])> = skins.iter().map(|(kind, _)| (*kind, living.bubbles(*kind, near).map(|layer| layer.into_iter().partition(&whole)))).collect();
            let relief = &mut self.relief;
            lit.batch(|fb| {
                fb.push_clip(area);
                for (kind, parts) in &skins { living.draw_skin(fb, *kind, parts.iter().map(|r| (*r, (r.x, r.y))), (0, 0)); }
                let light = relief.draw(fb, piece.material == LAVA, area, (0, 0), |p| field.swell(p));
                for (kind, layers) in &bubbles { for (_, cut) in layers { living.draw_bubbles(fb, *kind, cut.iter().map(|bubble| (bubble.shape, (bubble.x, bubble.y)))); } }
                libgfx::blit::blit_parts(fb, picture, &piece.others.iter().map(|r| (*r, (r.x, r.y))).collect::<Vec<_>>(), 1);
                fb.pop_clip();
                light
            })?;
            let parts: Vec<_> = piece.parts.iter().map(|r| (Clip::new(r.x - area.x, r.y - area.y, r.w, r.h), (r.x, r.y))).collect();
            sprite.batch(|fb| libgfx::blit::blit_parts(fb, lit, &parts, 1));
            let copies: Vec<_> = self.bend.copies(&body.piece, &self.field, region).into_iter()
                .map(|(r, (x, y))| (r, (x - area.x, y - area.y))).collect();
            bent.batch(|fb| {
                shapes::clear_rects(fb, &[region]);
                libgfx::blit::blit_parts(fb, sprite, &copies, 1);
            });
            stage.batch(|fb| {
                fb.push_clip(region);
                libgfx::blit::blit_over(fb, bent, 0, 0);
                for (kind, layers) in &bubbles { for (whole, _) in layers {
                    living.draw_bubbles(fb, *kind, whole.iter().map(|bubble| {
                        let off = field.at([bubble.x as f32, bubble.y as f32]);
                        (bubble.shape, (bubble.x + off[0].round() as i32, bubble.y + off[1].round() as i32))
                    }));
                } }
                fb.pop_clip();
            });
        }
        Ok(())
    }
    /// Draw the pulled pieces in a part of the drawing, in texels, on a surface that has the drawing's first one at `origin`.
    pub fn draw(&self, fb: &mut Surface, part: Clip, origin: Point) {
        let (Some(r), Some(stage), Some(scope), false) = (self.region, &self.stage, &self.scope, self.bodies.is_empty()) else { return };
        let (x, y) = scope.corner;
        // Only what lies on the surface: a copy that began beside it would show what lies farther to the right and down.
        let r = overlap(within(r, (stage.width(), stage.height())), Clip::new(part.x - x, part.y - y, part.w, part.h));
        if r.is_empty() { return; }
        libgfx::blit::blit_parts(fb, stage, &[(Clip::new(origin.0 + x + r.x, origin.1 + y + r.y, r.w, r.h), (r.x, r.y))], 1);
    }
    /// Draw the drops in the window. `color` gives a person's.
    pub fn draw_drops(&self, fb: &mut Surface, view: &View, now: Instant, color: impl Fn(u8) -> Color) {
        let scale = view.scale;
        for (pop, (x, y)) in self.pops.iter().filter_map(|pop| Some((pop, self.spot(view, pop.at)?))) {
            let part = (now.duration_since(pop.since).as_secs_f32() / POP.as_secs_f32()).min(1.0);
            // They start fast, slow down, and shrink away.
            let (far, wide) = (POP_REACH * (1.0 - (1.0 - part) * (1.0 - part)), DROP * (1.0 - part * part));
            let d = (wide * scale as f32).round() as i32;
            if d < 1 { continue; }
            for i in 0..DROPS {
                let (sin, cos) = ((i as f32 + 0.25) * core::f32::consts::TAU / DROPS as f32).sin_cos();
                let place = |at: i32, way: f32| at + (way * far * scale as f32) as i32 - d / 2;
                libgfx::smooth::disc(fb, place(x, cos), place(y, sin), d, color(pop.owner));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::canvas::textures::Paint;

    const SLIME: Paint = Paint { texture: 10, color: [60, 200, 70] };
    const LAVA: Paint = Paint { texture: 9, color: [230, 90, 30] };

    fn piece(paint: Paint, (w, h): (usize, usize), at: Point, r: i32) -> Canvas {
        let mut canvas = Canvas::new(w, h);
        canvas.shape(&super::super::canvas::shape::Shape::new(4, super::super::canvas::shape::Style::Filled, 1, &[at, (at.0 + r, at.1)]), paint);
        canvas
    }
    /// Let everything go on by `ms`, and return the time then.
    fn go(jiggle: &mut Jiggle, canvas: &Canvas, now: Instant, ms: u64, pulls: &[Pull]) -> Instant {
        let now = now + Duration::from_millis(ms);
        jiggle.follow(now, canvas, pulls.iter().copied());
        jiggle.advance(now, canvas.dimensions());
        now
    }

    #[test]
    fn the_wildest_pull_stays_bounded_and_comes_to_rest_and_then_nothing_is_due() {
        // A blot, a ball, and pieces that fill the whole image.
        for (paint, size, at, r) in [(SLIME, (300, 200), (150, 100), 9), (LAVA, (300, 200), (150, 100), 70), (SLIME, (960, 500), (480, 250), 600), (LAVA, (960, 500), (480, 250), 600)] {
            let what = format!("texture {} of radius {r}", paint.texture);
            let (canvas, mut jiggle, mut now) = (piece(paint, size, at, r), Jiggle::default(), Instant::now());
            assert_eq!(jiggle.wake(now), None);
            // Two hands jump from anywhere to anywhere, and the frames come early and late.
            let mut seed = 7u32;
            let mut any = |n: usize| { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345); (seed >> 16) as usize % n };
            for frame in 0..90 {
                let pulls = [1u8, 2].map(|owner| Pull { owner, press: (at.0 + 5 * i32::from(owner), at.1), at: if frame == 0 { at } else { (any(size.0) as i32, any(size.1) as i32) } });
                now = go(&mut jiggle, &canvas, now, [16, 1, 40, 300][any(4)], &pulls);
                let far = jiggle.bodies[0].lattice.farthest();
                assert!(far < 2.0 * size.0 as f32, "{what}, frame {frame}: {far} pixels off");
                assert_eq!((jiggle.bodies.len(), jiggle.bodies[0].lattice.hands.len()), (1, 2), "{what}");
                assert!(jiggle.wake(now).is_some());
            }
            let mut frames = 0;
            while jiggle.busy() {
                now = go(&mut jiggle, &canvas, now, 16, &[]);
                frames += 1;
                assert!(frames < 600, "{what} still moves after ten seconds, {} pixels off", jiggle.bodies.first().map_or(0.0, |b| b.lattice.farthest()));
            }
            assert!(frames > 20, "{what} wobbles, for {frames} frames");
            assert_eq!((jiggle.wake(now), jiggle.region, jiggle.stage.is_none()), (None, None, true), "{what}");
        }
    }

    #[test]
    fn two_people_stretch_a_piece_between_them_and_it_goes_back_in_a_soft_wave() {
        let (canvas, mut jiggle, mut now) = (piece(SLIME, (460, 480), (230, 220), 85), Jiggle::default(), Instant::now());
        let hands = |a: Point, b: Point| [Pull { owner: 1, press: (160, 220), at: a }, Pull { owner: 2, press: (300, 220), at: b }];
        for pulls in [hands((160, 220), (300, 220)), hands((45, 195), (420, 250))] {
            for _ in 0..60 { now = go(&mut jiggle, &canvas, now, 16, &pulls); }
        }
        // What each took hold of is in that hand, and the middle hardly moved.
        for (now, held) in [((45.0, 195.0), (160.0, 220.0)), ((420.0, 250.0), (300.0, 220.0)), ((232.0, 222.0), (230.0, 220.0))] {
            let from = jiggle.bodies[0].lattice.from([now.0, now.1]);
            assert!((from[0] - held.0).abs() < 4.0 && (from[1] - held.1).abs() < 4.0, "{now:?} shows {from:?}, not {held:?}");
        }
        // Let go: the left side goes back by itself, 115 pixels, and hardly past its place.
        let ways: Vec<f32> = (0..60).map(|_| {
            now = go(&mut jiggle, &canvas, now, 16, &[]);
            jiggle.bodies[0].lattice.offset([160.0, 220.0])[0]
        }).collect();
        assert!(ways[5] < -40.0 && ways[59].abs() < 12.0 && ways.iter().all(|x| *x < 30.0), "{ways:?}");
        // One that is painted over in the middle of it is forgotten.
        now = go(&mut jiggle, &Canvas::new(460, 480), now, 16, &[]);
        assert!(jiggle.bodies.is_empty());
        go(&mut jiggle, &Canvas::new(460, 480), now, 16, &[]);
        assert!(!jiggle.busy());
    }

    #[test]
    fn a_drawing_beside_a_pulled_piece_does_not_find_the_piece_again() {
        let (mut canvas, mut jiggle, mut now) = (piece(SLIME, (960, 500), (200, 250), 120), Jiggle::default(), Instant::now());
        let pulls = [Pull { owner: 1, press: (200, 250), at: (300, 250) }];
        now = go(&mut jiggle, &canvas, now, 16, &pulls);
        let found = super::super::piece::FOUND.get();
        for x in 500..560 {
            canvas.pencil(&[(x, 10), (x, 400)], [9, 9, 9]);
            now = go(&mut jiggle, &canvas, now, 16, &pulls);
        }
        assert_eq!(super::super::piece::FOUND.get(), found);
        // What is painted on it, or on the ground that shows in its place, does count.
        canvas.erase(&[(200, 200)], 21);
        go(&mut jiggle, &canvas, now, 16, &pulls);
        assert!(super::super::piece::FOUND.get() == found + 1 && jiggle.bodies.len() == 1);
    }

    #[test]
    fn a_piece_at_rest_looks_as_drawn_and_a_bent_one_draws_no_pixel_twice() {
        let (w, h) = (400, 300);
        let mut body = Body::new(&piece(SLIME, (w, h), (200, 150), 70), (200, 150), 0).unwrap();
        let region = Clip::new(0, 0, w as i32, h as i32);
        let drawn = |body: &Body| {
            let mut drawn: Vec<Option<Point>> = vec![None; w * h];
            let mut field = Field::default();
            field.take(&body.lattice, false);
            for (r, (x, y)) in Bend::default().copies(&body.piece, &field, region) {
                for dy in 0..r.h { for dx in 0..r.w {
                    let to = &mut drawn[(r.y + dy) as usize * w + (r.x + dx) as usize];
                    assert_eq!(*to, None, "{r:?} lies on another copy");
                    *to = Some((x + dx, y + dy));
                } }
            }
            drawn.into_iter().map(|from| from.filter(|&(x, y)| body.piece.count(Clip::new(x, y, 1, 1)) == 1)).collect::<Vec<_>>()
        };
        for (i, from) in drawn(&body).into_iter().enumerate() {
            let at = ((i % w) as i32, (i / w) as i32);
            assert_eq!(from, (body.piece.count(Clip::new(at.0, at.1, 1, 1)) == 1).then_some(at));
        }
        body.lattice.grab(1, [140.0, 150.0]);
        body.lattice.hands[0].to = [-120.0, 40.0];
        for _ in 0..240 { body.lattice.advance(); }
        let bent = drawn(&body);
        // The pulled tip is where the hand is, and it is whole from there to the middle.
        for step in 0..=20 {
            let (x, y) = (20 + step * 9, 190 - step * 2);
            assert!(bent[y * w + x].is_some(), "nothing at {x}, {y}");
        }
    }
}

/// A part of an image of that size, its corners on the corners of `Bend`'s blocks where the image goes on.
fn within(r: Clip, (w, h): (usize, usize)) -> Clip {
    let b = super::bend::BLOCK;
    let low = |v: i32| v.max(0) / b * b;
    let high = |v: i32, most: usize| ((v.max(0) + b - 1) / b * b).min((most as i32 + b - 1) / b * b);
    let (x, y) = (low(r.x), low(r.y));
    Clip::new(x, y, high(r.x + r.w, w) - x, high(r.y + r.h, h) - y)
}
