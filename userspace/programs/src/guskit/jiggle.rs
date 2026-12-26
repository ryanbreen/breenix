//! The Pull tool at work: the pieces of slime and lava that somebody pulls or that still wobble, and
//! how the window shows them. It is play: the drawing, its digest, its undo, and what is saved stay
//! as they are, and each side of a session works out the wobble itself from where the hands are.
//!
//! A piece is found when a hand takes hold of it (`piece`), its lattice gives way (`lattice`), and
//! each frame copies the piece's pixels, with the slime's or the lava's own movement in them, to where
//! the lattice has them (`bend`), all on the GPU. A piece at rest is forgotten, and while there is
//! none, nothing here has a time at which it is due.
use super::{bend::Bend, canvas::Canvas, lattice::{Lattice, STEP}, libgfx, living::{Fills, Living}, piece::Piece, shapes, union, Clip, Color, Point, Surface};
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

/// A piece that somebody holds or that wobbles, as it is heard: which one it is, who holds it, where it is, how far
/// what moves in it has come so far, and its size across.
pub struct Sway { pub id: u32, pub lava: bool, pub held: Option<u8>, pub at: [f32; 2], pub way: f32, pub size: f32 }

struct Body {
    id: u32,
    way: f32,
    canvas: Canvas,
    piece: Piece,
    lattice: Lattice,
    /// The piece as it moves, not bent, once a frame needs it.
    sprite: Option<Surface>,
}
impl Body {
    fn new(canvas: &Canvas, at: Point, id: u32) -> Option<Self> {
        let piece = Piece::at(canvas, at)?;
        let lattice = Lattice::new(&piece);
        Some(Self { id, way: 0.0, canvas: canvas.clone(), piece, lattice, sprite: None })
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
        new.way = self.way;
        *self = new;
        true
    }
}

struct Pop { at: Point, owner: u8, since: Instant, heard: bool }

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
    /// The time, in seconds, that has passed and that no step has taken yet.
    left: f32,
    /// The part of the image that does not show as it was drawn.
    region: Option<Clip>,
    bend: Bend,
    /// A bent piece alone, and the image with all of them, both as large as the image.
    bent: Option<Surface>,
    stage: Option<Surface>,
}
impl Jiggle {
    /// Take in where the hands are now, the user's own and the others'.
    pub fn follow(&mut self, now: Instant, canvas: &Canvas, others: impl Iterator<Item = Pull>) {
        let own = self.held.map(|(press, at)| Pull { owner: OWN, press, at });
        let pulls: Vec<Pull> = own.into_iter().chain(others).collect();
        if pulls.is_empty() && self.bodies.is_empty() { self.known.clear(); return; }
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
        self.busy().then(|| self.stepped.map_or(Duration::ZERO, |last| (last + FRAME).saturating_duration_since(now)))
    }
    /// Go on to `now`, and return the part of the image to draw again.
    pub fn advance(&mut self, now: Instant, size: (usize, usize)) -> Option<Clip> {
        let last = self.stepped.replace(now).unwrap_or(now);
        self.left += now.duration_since(last).as_secs_f32().min(LATE);
        let mut time = 0.0;
        while self.left >= STEP {
            self.left -= STEP;
            time += STEP;
            for body in &mut self.bodies { body.lattice.advance(); }
        }
        for body in &mut self.bodies { body.way += body.lattice.stir().0 * time; }
        self.bodies.retain(|body| !body.lattice.at_rest());
        self.pops.retain(|pop| now.duration_since(pop.since) < POP);
        let reach = (POP_REACH + DROP) as i32;
        let pops = self.pops.iter().map(|pop| Clip::new(pop.at.0 - reach, pop.at.1 - reach, 2 * reach + 1, 2 * reach + 1));
        let region = self.bodies.iter().filter_map(|body| body.lattice.moved()).chain(pops).reduce(union).map(|r| within(r, size)).filter(|r| !r.is_empty());
        let before = std::mem::replace(&mut self.region, region);
        if !self.busy() { (self.stepped, self.left, self.bent, self.stage, self.bend) = Default::default(); }
        before.into_iter().chain(region).reduce(union)
    }

    /// The pieces that are held or wobble.
    pub fn sways(&self) -> impl Iterator<Item = Sway> + '_ {
        self.bodies.iter().map(|body| {
            let (area, off) = (body.piece.area, body.lattice.stir().1);
            let hands = || body.lattice.hands.iter().map(|hand| hand.owner);
            Sway {
                id: body.id, lava: body.piece.material == super::canvas::materials::LAVA, held: hands().find(|o| *o == OWN).or_else(|| hands().next()),
                at: [area.x as f32 + area.w as f32 / 2.0 + off[0], area.y as f32 + area.h as f32 / 2.0 + off[1]], way: body.way, size: (body.piece.size() as f32).sqrt(),
            }
        })
    }
    /// The splashes since the last look, and whose they are.
    pub fn splashes(&mut self) -> Vec<(u8, Point)> {
        self.pops.iter_mut().filter(|pop| !pop.heard).map(|pop| { pop.heard = true; (pop.owner, pop.at) }).collect()
    }

    /// Draw the image as it is pulled into its own picture, from `picture`, which is the image as it
    /// was drawn, at the moment that `living` is at.
    pub fn prepare(&mut self, picture: &Surface, living: &mut Living) -> Result<(), String> {
        let size = (picture.width(), picture.height());
        let Some(region) = self.region.map(|r| within(r, size)).filter(|r| !r.is_empty() && !self.bodies.is_empty()) else { return Ok(()) };
        let surface = |(w, h): (usize, usize), format| Surface::new(w, h, format).map_err(|e| format!("pulled surface: {e}"));
        let fits = |s: &Option<Surface>| s.as_ref().is_some_and(|s| (s.width(), s.height()) == size);
        if !fits(&self.stage) { self.stage = Some(surface(size, libgfx::surface::Format::BGRX)?); }
        if !fits(&self.bent) { self.bent = Some(surface(size, libgfx::surface::Format::BGRA_PREMULTIPLIED)?); }
        let (Some(stage), Some(bent)) = (&mut self.stage, &mut self.bent) else { return Ok(()) };
        for (kind, parts) in self.bodies.iter().flat_map(|body| &body.piece.under).filter(|((material, ..), _)| *material != 0) { living.prepare(*kind, parts, 1, false)?; }
        // The image without the pieces, and what is round them in their places.
        stage.batch(|fb| {
            libgfx::blit::blit_parts(fb, picture, &[(region, (region.x, region.y))], 1);
            fb.push_clip(region);
            let mut fills = Fills::default();
            let under = || self.bodies.iter().flat_map(|body| &body.piece.under);
            for ((_, color, _), parts) in under() { for part in parts { fills.add(fb, *part, *color); } }
            fills.draw(fb);
            for (kind, parts) in under().filter(|((material, ..), _)| *material != 0) { living.draw(fb, *kind, parts, (0, 0), 1); }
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
            let parts: Vec<_> = body.piece.parts.iter().map(|r| (Clip::new(r.x - area.x, r.y - area.y, r.w, r.h), (r.x, r.y))).collect();
            sprite.batch(|fb| libgfx::blit::blit_parts(fb, picture, &parts, 1));
            let copies: Vec<_> = self.bend.copies(&body.piece, &body.lattice, region).into_iter()
                .map(|(r, (x, y))| (r, (x - area.x, y - area.y))).collect();
            bent.batch(|fb| {
                shapes::clear_rects(fb, &[region]);
                libgfx::blit::blit_parts(fb, sprite, &copies, 1);
            });
            stage.batch(|fb| {
                fb.push_clip(region);
                libgfx::blit::blit_over(fb, bent, 0, 0);
                fb.pop_clip();
            });
        }
        Ok(())
    }
    /// Draw the pulled pieces, and the drops, over the image, whose first pixel is at `origin`, `scale`
    /// pixels for each. `color` gives a person's.
    pub fn draw(&self, fb: &mut Surface, origin: (i32, i32), scale: i32, now: Instant, color: impl Fn(u8) -> Color) {
        if let (Some(r), Some(stage), false) = (self.region, &self.stage, self.bodies.is_empty()) {
            let at = Clip::new(origin.0 + r.x * scale, origin.1 + r.y * scale, r.w * scale, r.h * scale);
            libgfx::blit::blit_parts(fb, stage, &[(at, (r.x, r.y))], scale);
        }
        for pop in &self.pops {
            let part = (now.duration_since(pop.since).as_secs_f32() / POP.as_secs_f32()).min(1.0);
            // They start fast, slow down, and shrink away.
            let (far, wide) = (POP_REACH * (1.0 - (1.0 - part) * (1.0 - part)), DROP * (1.0 - part * part));
            let d = (wide * scale as f32).round() as i32;
            if d < 1 { continue; }
            for i in 0..DROPS {
                let (sin, cos) = ((i as f32 + 0.25) * core::f32::consts::TAU / DROPS as f32).sin_cos();
                let place = |origin: i32, at: i32, way: f32| origin + ((at as f32 + 0.5 + way * far) * scale as f32) as i32 - d / 2;
                libgfx::smooth::disc(fb, place(origin.0, pop.at.0, cos), place(origin.1, pop.at.1, sin), d, color(pop.owner));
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
    fn two_people_stretch_a_piece_between_them_and_it_springs_back_past_its_place() {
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
        // Let go: the left side swings past its place, to the right.
        let mut past = 0.0f32;
        for _ in 0..60 {
            now = go(&mut jiggle, &canvas, now, 16, &[]);
            past = past.max(jiggle.bodies[0].lattice.offset([160.0, 220.0])[0]);
        }
        assert!((10.0..80.0).contains(&past), "{past} pixels past its place");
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
            for (r, (x, y)) in Bend::default().copies(&body.piece, &body.lattice, region) {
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
