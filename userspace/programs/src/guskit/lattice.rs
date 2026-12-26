//! How a piece of slime or lava gives way and springs back: masses at the corners of a grid over the
//! piece, each held by springs to those beside it and by a weaker one to its own place.
//!
//! Time goes in steps of one length, so a frame that comes late changes nothing but how many it
//! takes. A step is short beside the fastest swing that the springs allow, whatever the piece's
//! size, and every speed and distance has a limit, so no pull makes the lattice fly apart. The
//! springs home are never let go: without a hand on it, a piece comes to rest where it was drawn.
use super::{canvas::materials, piece::Piece, union, Clip};

type V = [f32; 2];
/// The length of a way. Every step takes thousands of them, and this is one instruction, where
/// `hypot` is a call.
pub fn long(v: V) -> f32 { (v[0] * v[0] + v[1] * v[1]).sqrt() }
/// One step of time, in seconds.
pub const STEP: f32 = 1.0 / 240.0;
/// How many springs lie between a pulled place and one that is hardly drawn along, unless they were
/// shorter than so many pixels.
const SPRINGS: f32 = 8.0;
const SHORT: f32 = 6.0;
/// How much of a spring evens out offsets; the rest of it is a band.
const EVEN: f32 = 0.4;
/// Two masses closer than this part of their distance at rest, along the way that it goes there, push
/// each other apart: a piece is squeezed, and does not pass through itself.
const CLOSE: f32 = 0.6;
/// The most that a mass moves in a second, and that it goes from its place, in image pixels.
const FASTEST: f32 = 6000.0;
const FARTHEST: f32 = 4000.0;
/// A piece whose masses are all this near their places, and this slow, is at rest: it looks as drawn.
const NEAR: f32 = 0.5;
const SLOW: f32 = 6.0;

/// How a material behaves.
struct Stuff {
    /// How fast it swings, in radians a second.
    swing: f32,
    /// How much of its speed it loses in a second, slowly and at 1000 pixels a second.
    loss: f32,
    drag: f32,
    /// How much the masses beside each other share their speed in a second.
    thick: f32,
    /// How far a pull reaches, as a part of the piece's size, and at least and at most in pixels.
    reach: f32,
    most: f32,
    /// How long it takes to follow the hand, in seconds.
    follow: f32,
}
/// Slime is soft and wobbles long. Lava is heavy and settles sooner.
const SLIME: Stuff = Stuff { swing: 13.0, loss: 2.2, drag: 4.0, thick: 3.0, reach: 0.42, most: 120.0, follow: 0.012 };
const LAVA: Stuff = Stuff { swing: 7.5, loss: 5.0, drag: 4.0, thick: 14.0, reach: 0.34, most: 90.0, follow: 0.09 };

/// A hand on the piece.
pub struct Hand {
    /// The one it belongs to.
    pub owner: u8,
    /// The place of the piece it holds, where that was drawn.
    pub holds: V,
    /// How far from there it is, how far it has got the piece, and how fast.
    pub to: V,
    at: V,
    speed: V,
    /// The masses in it, and how firmly it holds each.
    grip: Vec<(usize, f32)>,
}

/// A spring between two masses: the way from one to the other at rest, how long that is, and how
/// strongly it pulls.
struct Spring { a: usize, b: usize, rest: V, was: f32, pull: f32 }

pub struct Lattice {
    stuff: &'static Stuff,
    /// The place of the first mass, and the distance from one to the next.
    origin: V,
    pub step: f32,
    /// How far a pull reaches.
    reach: f32,
    pub across: usize,
    /// How far each mass is from its place, and how fast it moves.
    pub off: Vec<V>,
    speed: Vec<V>,
    /// The squares between masses that hold some of the piece, by their first corner, and whether
    /// each lies at the piece's edge.
    pub squares: Vec<(usize, bool)>,
    masses: Vec<usize>,
    springs: Vec<Spring>,
    force: Vec<V>,
    pub hands: Vec<Hand>,
}
impl Lattice {
    pub fn new(piece: &Piece) -> Self {
        let stuff = if piece.material == materials::LAVA { &LAVA } else { &SLIME };
        let reach = ((piece.size() as f32).sqrt() * stuff.reach).clamp(20.0, stuff.most);
        let step = (reach / SPRINGS).max(SHORT);
        let area = piece.area;
        let (cols, rows) = ((area.w as f32 / step).ceil() as usize, (area.h as f32 / step).ceil() as usize);
        let origin = [area.x as f32 - (cols as f32 * step - area.w as f32) / 2.0, area.y as f32 - (rows as f32 * step - area.h as f32) / 2.0];
        let across = cols + 1;
        let holds: Vec<bool> = (0..cols * rows).map(|i| {
            let (x, y) = (origin[0] + (i % cols) as f32 * step, origin[1] + (i / cols) as f32 * step);
            let (x0, y0) = (x.floor() as i32, y.floor() as i32);
            piece.count(Clip::new(x0, y0, (x + step).ceil() as i32 - x0, (y + step).ceil() as i32 - y0)) > 0
        }).collect();
        let square = |x: usize, y: usize| x < cols && y < rows && holds[y * cols + x];
        let mut used = vec![false; across * (rows + 1)];
        let (mut squares, mut springs) = (Vec::new(), Vec::new());
        let pull = (stuff.swing * reach / step).powi(2);
        let mut spring = |a: usize, b: usize, x: f32, y: f32| springs.push(Spring { a, b, rest: [x * step, y * step], was: long([x * step, y * step]), pull: if x * y == 0.0 { pull } else { pull / 2.0 } });
        for y in 0..=rows {
            for x in 0..across {
                let i = y * across + x;
                let (above, before) = (y > 0 && square(x, y - 1), x > 0 && square(x - 1, y));
                if square(x, y) {
                    let whole = above && before && square(x + 1, y) && square(x, y + 1) && square(x + 1, y + 1)
                        && square(x - 1, y - 1) && square(x + 1, y - 1) && square(x - 1, y + 1);
                    squares.push((i, !whole));
                    for i in [i, i + 1, i + across, i + across + 1] { used[i] = true; }
                    spring(i, i + across + 1, 1.0, 1.0);
                    spring(i + 1, i + across, -1.0, 1.0);
                }
                if square(x, y) || above { spring(i, i + 1, 1.0, 0.0); }
                if square(x, y) || before { spring(i, i + across, 0.0, 1.0); }
            }
        }
        let count = used.len();
        Self {
            stuff, origin, reach, step, across, off: vec![[0.0; 2]; count], speed: vec![[0.0; 2]; count], squares,
            masses: (0..count).filter(|&i| used[i]).collect(), springs, force: vec![[0.0; 2]; count], hands: Vec::new(),
        }
    }
    /// Where a mass was drawn.
    pub fn place(&self, i: usize) -> V {
        [self.origin[0] + (i % self.across) as f32 * self.step, self.origin[1] + (i / self.across) as f32 * self.step]
    }
    /// How far the piece is from its place at `p`, and how fast there.
    fn sample(&self, p: V) -> (V, V) {
        let (cols, rows) = (self.across - 1, self.off.len() / self.across - 1);
        let (x, y) = ((p[0] - self.origin[0]) / self.step, (p[1] - self.origin[1]) / self.step);
        let (cx, cy) = (x.clamp(0.0, cols as f32 - 0.001), y.clamp(0.0, rows as f32 - 0.001));
        let (i, fx, fy) = (cy as usize * self.across + cx as usize, cx.fract(), cy.fract());
        let of = |v: &[V]| core::array::from_fn(|k| {
            (v[i][k] * (1.0 - fx) + v[i + 1][k] * fx) * (1.0 - fy) + (v[i + self.across][k] * (1.0 - fx) + v[i + self.across + 1][k] * fx) * fy
        });
        (of(&self.off), of(&self.speed))
    }
    /// Go on from where another lattice is: the piece has changed under it.
    pub fn take_over(&mut self, old: &mut Self) {
        for &i in &self.masses { (self.off[i], self.speed[i]) = old.sample(self.place(i)); }
        for hand in std::mem::take(&mut old.hands) {
            self.hold(hand.owner, hand.holds);
            if let Some(new) = self.hands.last_mut() { (new.to, new.at, new.speed) = (hand.to, hand.at, hand.speed); }
        }
    }
    /// The place of the piece that is at `p` of the image now, found by going back a few times by how
    /// far it is off.
    pub fn from(&self, p: V) -> V {
        let mut from = p;
        for _ in 0..12 { let (off, _) = self.sample(from); from = core::array::from_fn(|k| (from[k] + p[k] - off[k]) / 2.0); }
        from
    }
    /// A hand takes hold of the piece at a place of the image, where the piece may have moved to.
    pub fn grab(&mut self, owner: u8, press: V) {
        let holds = self.from(press);
        self.hold(owner, holds);
        let (off, speed) = self.sample(holds);
        if let Some(hand) = self.hands.last_mut() { (hand.at, hand.speed) = (off, speed); }
    }
    fn hold(&mut self, owner: u8, holds: V) {
        // As much as a hand holds: firmly as far as a fingertip, and only a little round that.
        let (firm, wide) = (self.reach * 0.31, self.reach * 0.62);
        let grip = self.masses.iter().filter_map(|&i| {
            let p = self.place(i);
            let far = long([p[0] - holds[0], p[1] - holds[1]]);
            let part = ((wide - far) / (wide - firm)).clamp(0.0, 1.0);
            (part > 0.0).then_some((i, if part == 1.0 { 1.0 } else { part * part * 0.15 }))
        }).collect();
        self.hands.push(Hand { owner, holds, to: [0.0; 2], at: [0.0; 2], speed: [0.0; 2], grip });
    }

    /// One step of time.
    pub fn advance(&mut self) {
        let stuff = self.stuff;
        for &i in &self.masses { self.force[i] = self.off[i].map(|v| -v * stuff.swing * stuff.swing); }
        for &Spring { a, b, rest, was, pull } in &self.springs {
            let (from, to) = (self.off[a], self.off[b]);
            let way: V = core::array::from_fn(|k| rest[k] + to[k] - from[k]);
            let long = long(way);
            // Partly the two masses' offsets even out. Partly it is a rubber band, which makes what is
            // pulled long thin, and does nothing while it is slack: one that pushed back could hold
            // the piece folded for good. What pushes masses apart that come too close goes along the
            // way between their places, so it too leaves the piece no other place to rest.
            let band = pull * (1.0 - EVEN) * if long > was { (long - was) / long } else { 0.0 };
            let close = (way[0] * rest[0] + way[1] * rest[1]) / (was * was) - CLOSE;
            let push = if close < 0.0 { pull * close } else { 0.0 };
            for k in 0..2 {
                let f = way[k] * band + rest[k] * push + (to[k] - from[k]) * pull * EVEN + (self.speed[b][k] - self.speed[a][k]) * stuff.thick;
                self.force[a][k] += f;
                self.force[b][k] -= f;
            }
        }
        for &i in &self.masses {
            let (v, off) = (&mut self.speed[i], &mut self.off[i]);
            for k in 0..2 { v[k] += self.force[i][k] * STEP; }
            let fast = long(*v);
            let keep = FASTEST / fast.max(FASTEST) / (1.0 + (stuff.loss + stuff.drag * fast / 1000.0) * STEP);
            for k in 0..2 { v[k] *= keep; off[k] = (off[k] + v[k] * STEP).clamp(-FARTHEST, FARTHEST); }
            if !(v[0] + v[1] + off[0] + off[1]).is_finite() { (*v, *off) = ([0.0; 2], [0.0; 2]); }
        }
        let part = 1.0 - (-STEP / stuff.follow).exp();
        for hand in &mut self.hands {
            for k in 0..2 {
                let by = (hand.to[k] - hand.at[k]) * part;
                hand.at[k] += by;
                hand.speed[k] += ((by / STEP).clamp(-FASTEST, FASTEST) - hand.speed[k]) * 0.12;
            }
        }
        // Two hands on one mass share it.
        for (n, hand) in self.hands.iter().enumerate() {
            for &(i, grip) in &hand.grip {
                let others: f32 = self.hands.iter().enumerate().filter(|(m, _)| *m != n)
                    .flat_map(|(_, h)| &h.grip).filter(|(j, _)| *j == i).map(|(_, g)| g).sum();
                let grip = grip / (1.0 + others);
                for k in 0..2 {
                    self.off[i][k] += (hand.at[k] - self.off[i][k]) * grip;
                    self.speed[i][k] += (hand.speed[k] - self.speed[i][k]) * grip;
                }
            }
        }
    }
    /// Whether nothing holds it and it is back in its place.
    pub fn at_rest(&self) -> bool {
        self.hands.is_empty() && self.masses.iter().all(|&i| {
            long(self.off[i]) < NEAR && long(self.speed[i]) < SLOW
        })
    }
    /// How fast the piece moves, by what moves in it and not by what lies still, and how far that is off.
    pub fn stir(&self) -> (f32, V) {
        let (mut all, mut fast, mut off) = (1e-9, 0.0, [0.0; 2]);
        for &i in &self.masses {
            let v = long(self.speed[i]);
            (all, fast) = (all + v * v, fast + v * v * v);
            for k in 0..2 { off[k] += self.off[i][k] * v * v; }
        }
        (fast / all, off.map(|o| o / all))
    }
    /// How far the mass that is farthest off is from its place.
    #[cfg(test)]
    pub fn farthest(&self) -> f32 { self.masses.iter().map(|&i| long(self.off[i])).fold(0.0, f32::max) }
    /// How far the place `p` of the piece is from where it was drawn.
    #[cfg(test)]
    pub fn offset(&self, p: V) -> V { self.sample(p).0 }
    /// The part of the image where the piece does not look as it was drawn: what it left, and where
    /// that is now.
    pub fn moved(&self) -> Option<Clip> {
        let around = |p: V| {
            let (x, y) = ((p[0] - self.step).floor() as i32 - 1, (p[1] - self.step).floor() as i32 - 1);
            Clip::new(x, y, (2.0 * self.step) as i32 + 3, (2.0 * self.step) as i32 + 3)
        };
        self.masses.iter().filter(|&&i| long(self.off[i]) >= NEAR).flat_map(|&i| {
            // The masses beside it move the piece near them too.
            let (p, off) = (self.place(i), self.off[i]);
            [around(p), around([p[0] + off[0], p[1] + off[1]])]
        }).reduce(union)
    }
}
