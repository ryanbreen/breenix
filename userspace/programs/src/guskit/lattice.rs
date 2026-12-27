//! How slime and lava move: masses at the corners of a grid over a piece, as a thick liquid that is also a little elastic.
//!
//! What lies between four masses keeps its amount: pulled long, it gets thin and draws in from its sides, and pushed
//! together it makes way (`FIRM`). The masses beside each other pull at each other as bands do, but a band gives: what is
//! held stretched for a while is as long as that from then on (`gives`), as in Maxwell's model of a viscoelastic
//! liquid. So a slow pull flows, a fast one snaps back, and one that goes far gives sooner, which is where it necks in.
//! What swings slowly and loses its speed soon (`home`, `loss`) comes back in one or two soft waves.
//!
//! A piece that somebody pulls (`jiggle`) is free at its edge and has hands on it. The inside of a thing that is moved or
//! resized (`slosh`) has walls, along which it can slide and which it cannot leave, and which take it along where they go.
//!
//! All of it counts in steps of the grid, so a large piece moves as a small one does, and all of it answers. Time goes in
//! steps of one length, which is short beside the fastest swing that there can be, and every speed, distance, and pressure
//! has a limit, so nothing makes it fly apart. The masses are never let go of from their places: once nothing moves
//! it, a piece comes to rest just where it was drawn.
use super::{relief::Swell, union, Clip};

pub type V = [f32; 2];
/// The length of a way. Every step takes thousands of them, and this is one instruction, where
/// `hypot` is a call.
pub fn long(v: V) -> f32 { (v[0] * v[0] + v[1] * v[1]).sqrt() }
/// One step of time, in seconds.
pub const STEP: f32 = 1.0 / 240.0;
/// How many squares of the grid lie along a piece that is as wide as it is high, and at most along its longer side, and how
/// small they get, in pixels.
const ALONG: f32 = 42.0;
const MOST: f32 = 96.0;
const SHORT: f32 = 6.0;
/// How strongly a square keeps its area, and how far beside its own that counts as more and more: this is what a step of
/// time has to be short for.
const FIRM: f32 = 9000.0;
const SQUASHED: f32 = -1.4;
const PULLED: f32 = 0.9;
/// How strongly a bend straightens: an edge that is pulled or pushed stays round.
const ROUND: f32 = 500.0;

/// How much of its pull home a piece without walls is spared where all of it has gone the same way.
const LOOSE: f32 = 0.35;
/// How strongly a wall holds what lies at it, across the wall.
const WALL: f32 = 6000.0;
/// The most that a mass moves in a second, and that it goes from its place, in pixels.
const FASTEST: f32 = 6000.0;
const FARTHEST: f32 = 4000.0;
/// A piece whose masses are all this near their places, and this slow, is at rest: it looks as drawn.
const NEAR: f32 = 0.5;
const SLOW: f32 = 6.0;

/// How a material behaves.
struct Stuff {
    /// How fast it swings about its place, in radians a second.
    home: f32,
    /// How much of its speed it loses in a second, slowly and at 1000 pixels a second.
    loss: f32,
    drag: f32,
    /// How strongly masses beside each other pull, and how much of their speed they share in a second.
    band: f32,
    thick: f32,
    /// How long it takes until most of a pull has given, in seconds, and how much sooner one gives that is as long as a
    /// square.
    gives: f32,
    sooner: f32,
    /// How long it takes until a band is as it was, once nobody holds the piece.
    mends: f32,
    /// How long it takes to follow the hand, in seconds.
    follow: f32,
    /// How long a wall that went keeps what it took along, in seconds.
    keeps: f32,
}
/// Slime stretches, flows, and wobbles in soft waves. Lava is heavy: it creeps, hardly springs, and settles sooner.
const SLIME: Stuff = Stuff { home: 4.2, loss: 2.1, drag: 0.6, band: 800.0, thick: 9.0, gives: 0.5, sooner: 0.6, mends: 0.45, follow: 0.016, keeps: 0.5 };
const LAVA: Stuff = Stuff { home: 7.0, loss: 13.0, drag: 1.0, band: 300.0, thick: 22.0, gives: 0.15, sooner: 1.0, mends: 0.2, follow: 0.10, keeps: 0.22 };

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
/// A grid of squares: the place of its first corner, how wide they are, and how many there are across and down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid { pub origin: V, pub step: f32, pub cols: usize, pub rows: usize }
impl Grid {
    /// One for a piece with so many pixels in a box.
    pub fn over(area: Clip, pixels: f32) -> Self {
        let (w, h) = (area.w as f32, area.h as f32);
        let step = (pixels.sqrt() / ALONG).max(w.max(h) / MOST).max(SHORT);
        let many = |size: f32| ((size / step).ceil() as usize).max(1);
        let (cols, rows) = (many(w), many(h));
        Self { origin: [area.x as f32 - (cols as f32 * step - w) / 2.0, area.y as f32 - (rows as f32 * step - h) / 2.0], step, cols, rows }
    }
    /// One for the same piece in another box, with its corners where this one has them unless its squares are far too large or
    /// too small for that.
    pub fn moved(&self, area: Clip, pixels: f32) -> Self {
        let new = Self::over(area, pixels);
        if !(0.6..1.7).contains(&(new.step / self.step)) || area.w.max(area.h) as f32 > 1.5 * MOST * self.step { return new; }
        let first = |k: usize, at: i32| ((at as f32 - self.origin[k]) / self.step).floor();
        let (x, y) = (first(0, area.x), first(1, area.y));
        let many = |k: usize, at: i32, size: i32, first: f32| ((((at + size) as f32 - self.origin[k]) / self.step).ceil() - first).max(1.0) as usize;
        Self { origin: [self.origin[0] + x * self.step, self.origin[1] + y * self.step], step: self.step, cols: many(0, area.x, area.w, x), rows: many(1, area.y, area.h, y) }
    }
    /// The part of the image that a square takes.
    fn square(&self, i: usize) -> Clip {
        let (x, y) = (self.origin[0] + (i % self.cols) as f32 * self.step, self.origin[1] + (i / self.cols) as f32 * self.step);
        let (x0, y0) = (x.floor() as i32, y.floor() as i32);
        Clip::new(x0, y0, (x + self.step).ceil() as i32 - x0, (y + self.step).ceil() as i32 - y0)
    }
}

pub struct Lattice {
    stuff: &'static Stuff,
    /// The place of the first mass, and the distance from one to the next.
    pub origin: V,
    pub step: f32,
    pub across: usize,
    pub down: usize,
    /// How far each mass is from its place, and how fast it moves.
    pub off: Vec<V>,
    speed: Vec<V>,
    /// How far the band from each mass to the next one, to the right and below, has given.
    gave: [Vec<V>; 2],
    /// The squares between masses that hold some of the piece, by their first corner, and whether
    /// each lies at the piece's edge.
    pub squares: Vec<(usize, bool)>,
    masses: Vec<usize>,
    /// Those that stay where they are.
    fixed: Vec<usize>,
    bands: Vec<(usize, usize, usize)>,
    /// The masses at a wall, and which way that lies, as strongly as it holds.
    walls: Vec<(usize, V)>,
    /// How far the walls take what lies at them along.
    along: Vec<V>,
    force: Vec<V>,
    /// How far each mass is from the middle of those beside it, times as many as these are.
    bent: Vec<V>,
    /// How far a hand holds, in pixels.
    grip: f32,
    pub hands: Vec<Hand>,
}
impl Lattice {
    /// The masses of a piece, of which `holds` says how much of a part of the image is its own, from 0 to 1. With `walls` it
    /// cannot leave its edge.
    pub fn new(lava: bool, grid: Grid, pixels: f32, walls: bool, holds: impl Fn(Clip) -> f32) -> Self {
        let Grid { origin, step, cols, rows } = grid;
        let across = cols + 1;
        let holds: Vec<f32> = (0..cols * rows).map(|i| holds(grid.square(i))).collect();
        let square = |x: usize, y: usize| x < cols && y < rows && holds[y * cols + x] > 0.0;
        let mut used = vec![false; across * (rows + 1)];
        let (mut squares, mut bands) = (Vec::new(), Vec::new());
        for y in 0..=rows {
            for x in 0..across {
                let i = y * across + x;
                let (above, before) = (y > 0 && square(x, y - 1), x > 0 && square(x - 1, y));
                if square(x, y) {
                    let whole = above && before && square(x + 1, y) && square(x, y + 1) && square(x + 1, y + 1)
                        && square(x - 1, y - 1) && square(x + 1, y - 1) && square(x - 1, y + 1);
                    squares.push((i, !whole));
                    for i in [i, i + 1, i + across, i + across + 1] { used[i] = true; }
                }
                if square(x, y) || above { bands.push((i, i + 1, 0)); }
                if square(x, y) || before { bands.push((i, i + across, 1)); }
            }
        }
        let count = used.len();
        let masses: Vec<usize> = (0..count).filter(|&i| used[i]).collect();
        let part = |x: usize, y: usize| if x > 0 && y > 0 && x <= cols && y <= rows { holds[(y - 1) * cols + x - 1] } else { 0.0 };
        // More of the piece lies on the side away from a wall.
        let wall = |&i: &usize| {
            let (x, y) = (i % across, i / across);
            let [a, b, c, d] = [part(x, y), part(x + 1, y), part(x, y + 1), part(x + 1, y + 1)];
            let way = [(b + d - a - c) / 2.0, (c + d - a - b) / 2.0].map(|v| v * WALL.sqrt());
            (long(way) > 0.05 * WALL.sqrt()).then_some((i, way))
        };
        let walls = if walls { masses.iter().filter_map(wall).collect() } else { Vec::new() };
        Self {
            stuff: if lava { &LAVA } else { &SLIME }, origin, step, across, down: rows + 1, off: vec![[0.0; 2]; count], speed: vec![[0.0; 2]; count],
            gave: [vec![[0.0; 2]; count], vec![[0.0; 2]; count]], squares, masses, fixed: Vec::new(), bands, walls, along: vec![[0.0; 2]; count], force: vec![[0.0; 2]; count], bent: vec![[0.0; 2]; count], grip: (pixels.sqrt() * 0.12).clamp(12.0, 52.0), hands: Vec::new(),
        }
    }
    /// Hold the masses at some places where they are: there the piece goes on beyond what is known of it.
    pub fn fix(&mut self, is: impl Fn(V) -> bool) {
        let (fixed, masses) = std::mem::take(&mut self.masses).into_iter().partition(|&i| is(self.place(i)));
        (self.fixed, self.masses) = (fixed, masses);
    }
    /// Where a mass was drawn.
    pub fn place(&self, i: usize) -> V {
        [self.origin[0] + (i % self.across) as f32 * self.step, self.origin[1] + (i / self.across) as f32 * self.step]
    }
    /// What some masses have at `p`, between them.
    fn between(&self, p: V, of: &[V]) -> V {
        let (x, y) = ((p[0] - self.origin[0]) / self.step, (p[1] - self.origin[1]) / self.step);
        let (cx, cy) = (x.clamp(0.0, (self.across - 1) as f32 - 0.001), y.clamp(0.0, (self.down - 1) as f32 - 0.001));
        let (i, fx, fy) = (cy as usize * self.across + cx as usize, cx.fract(), cy.fract());
        core::array::from_fn(|k| (of[i][k] * (1.0 - fx) + of[i + 1][k] * fx) * (1.0 - fy) + (of[i + self.across][k] * (1.0 - fx) + of[i + self.across + 1][k] * fx) * fy)
    }
    /// How far the piece is from its place at `p`.
    pub fn offset(&self, p: V) -> V { self.between(p, &self.off) }
    /// What the masses have, and at each corner of the grid that has none what the nearest ones have.
    fn beside(&self, of: &[V]) -> Vec<V> {
        let (w, h) = (self.across, self.down);
        let mut all = vec![[0.0; 2]; w * h];
        // How many steps from the piece each corner was reached.
        let (mut known, mut step) = (vec![u16::MAX; w * h], 0);
        let mut now = [&self.masses[..], &self.fixed].concat();
        for &i in &now { (all[i], known[i]) = (of[i], 0); }
        while !now.is_empty() {
            step += 1;
            let mut next = Vec::new();
            for i in now {
                let (x, y) = (i % w, i / w);
                for n in [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)].into_iter().flatten() {
                    if known[n] == u16::MAX { known[n] = step; next.push(n); }
                }
            }
            // As the middle of those beside it that were there before.
            let made: Vec<V> = next.iter().map(|&i| {
                let (x, y) = (i % w, i / w);
                let (mut sum, mut n) = ([0.0; 2], 0.0);
                for i in [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)].into_iter().flatten() {
                    if known[i] < step { sum = [sum[0] + all[i][0], sum[1] + all[i][1]]; n += 1.0; }
                }
                sum.map(|v| v / f32::max(n, 1.0))
            }).collect();
            for (&i, v) in next.iter().zip(made) { all[i] = v; }
            now = next;
        }
        all
    }
    pub fn grid(&self) -> Grid { Grid { origin: self.origin, step: self.step, cols: self.across - 1, rows: self.down - 1 } }
    /// Go on from where another lattice is: the piece has changed under it.
    pub fn take_over(&mut self, old: &mut Self) {
        let by = self.step / old.step;
        let [off, speed, right, below, along] = [&old.off, &old.speed, &old.gave[0], &old.gave[1], &old.along].map(|of| old.beside(of));
        for &i in &self.masses {
            let p = self.place(i);
            (self.off[i], self.speed[i], self.along[i]) = (old.between(p, &off), old.between(p, &speed), old.between(p, &along));
            (self.gave[0][i], self.gave[1][i]) = (old.between(p, &right).map(|v| v * by), old.between(p, &below).map(|v| v * by));
        }
        for hand in std::mem::take(&mut old.hands) {
            self.hold(hand.owner, hand.holds);
            if let Some(new) = self.hands.last_mut() { (new.to, new.at, new.speed) = (hand.to, hand.at, hand.speed); }
        }
    }
    /// The place of the piece that is at `p` of the image now, found by going back a few times by how
    /// far it is off.
    pub fn from(&self, p: V) -> V {
        let mut from = p;
        for _ in 0..12 { let off = self.offset(from); from = core::array::from_fn(|k| (from[k] + p[k] - off[k]) / 2.0); }
        from
    }
    /// A hand takes hold of the piece at a place of the image, where the piece may have moved to.
    pub fn grab(&mut self, owner: u8, press: V) {
        let holds = self.from(press);
        self.hold(owner, holds);
        let (off, speed) = (self.offset(holds), self.between(holds, &self.speed));
        if let Some(hand) = self.hands.last_mut() { (hand.at, hand.speed) = (off, speed); }
    }
    fn hold(&mut self, owner: u8, holds: V) {
        // As much as a hand holds: firmly as far as a fingertip, and only a little round that.
        let (firm, wide) = ((self.grip * 0.8).max(self.step), (self.grip * 2.4).max(3.0 * self.step));
        let grip = self.masses.iter().filter_map(|&i| {
            let p = self.place(i);
            let far = long([p[0] - holds[0], p[1] - holds[1]]);
            let part = ((wide - far) / (wide - firm)).clamp(0.0, 1.0);
            (part > 0.0).then_some((i, if part == 1.0 { 1.0 } else { part * part * part * 0.05 }))
        }).collect();
        self.hands.push(Hand { owner, holds, to: [0.0; 2], at: [0.0; 2], speed: [0.0; 2], grip });
    }

    /// What holds the piece got another speed, all of it: the piece stays behind.
    pub fn shove(&mut self, by: V) { for &i in &self.masses { for k in 0..2 { self.speed[i][k] -= by[k]; } } }
    /// The walls went: `by` says how far at a place, and `speed` how fast that was. What lies there goes along, less the more it
    /// has come that way already, for which `most` is the limit.
    pub fn drag(&mut self, most: V, by: impl Fn(V) -> V, speed: impl Fn(V) -> V) {
        for n in 0..self.masses.len() {
            let i = self.masses[n];
            let (d, v) = (by(self.place(i)), speed(self.place(i)));
            for k in 0..2 {
                let left = (1.0 - self.off[i][k] * d[k].signum() / most[k]).clamp(0.0, 1.0);
                self.off[i][k] = (self.off[i][k] + d[k] * left).clamp(-FARTHEST, FARTHEST);
                self.speed[i][k] += (v[k] - self.speed[i][k]) * (d[k].abs() / (d[k].abs() + self.step)) * left * 0.7;
            }
            // Other masses may lie at the walls now, and those hold them where they are.
            self.along[i] = self.off[i];
        }
    }

    /// One step of time.
    pub fn advance(&mut self) {
        let stuff = self.stuff;
        // A free piece is held as a whole more loosely than each part of it: all of it comes along with a hand.
        let loose = if self.walls.is_empty() && self.fixed.is_empty() { LOOSE / self.masses.len().max(1) as f32 } else { 0.0 };
        let all = self.masses.iter().fold([0.0; 2], |all: V, &i| [all[0] + self.off[i][0] * loose, all[1] + self.off[i][1] * loose]);
        for &i in &self.masses { (self.force[i], self.bent[i]) = (core::array::from_fn(|k| (all[k] - self.off[i][k]) * stuff.home * stuff.home), [0.0; 2]); }
        let mend = 1.0 - STEP / if self.hands.is_empty() { stuff.mends } else { 6.0 * stuff.mends };
        for &(a, b, way) in &self.bands {
            let gave = &mut self.gave[way][a];
            let apart: V = core::array::from_fn(|k| self.off[b][k] - self.off[a][k]);
            let give = (STEP / stuff.gives * (1.0 + stuff.sooner * long(apart) / self.step)).min(0.2);
            for k in 0..2 {
                let pull = apart[k] - gave[k];
                gave[k] = (gave[k] + pull * give) * mend;
                let f = pull * stuff.band + (self.speed[b][k] - self.speed[a][k]) * stuff.thick;
                self.force[a][k] += f;
                self.force[b][k] -= f;
                self.bent[a][k] += apart[k];
                self.bent[b][k] -= apart[k];
            }
        }
        for &(a, b, _) in &self.bands {
            for k in 0..2 {
                let f = (self.bent[b][k] - self.bent[a][k]) * ROUND;
                self.force[a][k] -= f;
                self.force[b][k] += f;
            }
        }
        let size = self.step * self.step;
        for &(i, _) in &self.squares {
            let corners = [i, i + 1, i + self.across + 1, i + self.across];
            let [a, b, c, d] = corners.map(|i| self.off[i]);
            // From each corner's neighbor to the other one.
            let one = [self.step + c[0] - a[0], self.step + c[1] - a[1]];
            let two = [d[0] - b[0] - self.step, self.step + d[1] - b[1]];
            let area = (one[0] * two[1] - one[1] * two[0]) / 2.0 / size;
            // One that is pulled long already does not get stiffer by that.
            let push = -FIRM * (area - 1.0).clamp(SQUASHED, PULLED) / 2.0 / (long(one).max(long(two)) / self.step / 2.0).max(1.0);
            let by = [[-two[1], two[0]], [one[1], -one[0]]].map(|v| v.map(|v| v * push));
            for k in 0..2 {
                self.force[corners[0]][k] += by[0][k];
                self.force[corners[2]][k] -= by[0][k];
                self.force[corners[1]][k] += by[1][k];
                self.force[corners[3]][k] -= by[1][k];
            }
        }
        for &(i, way) in &self.walls {
            let along = &mut self.along[i];
            for v in along.iter_mut() { *v *= 1.0 - STEP / stuff.keeps; }
            let off: f32 = (0..2).map(|k| (self.off[i][k] - along[k]) * way[k]).sum();
            for k in 0..2 { self.force[i][k] -= off * way[k]; }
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
    /// Put it to rest just where it was drawn.
    pub fn lie_still(&mut self) {
        for i in 0..self.off.len() { (self.off[i], self.speed[i], self.along[i], self.gave[0][i], self.gave[1][i]) = Default::default(); }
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
    /// How far all of it is from its place in the mean, and how much it is pushed together, of its area.
    fn lean(&self) -> (f32, f32) {
        let all = self.masses.iter().fold([0.0; 2], |all: V, &i| [all[0] + self.off[i][0], all[1] + self.off[i][1]]);
        let size = 2.0 * self.step * self.step;
        let less: f32 = self.squares.iter().map(|&(i, _)| {
            let [a, b, c, d] = [i, i + 1, i + self.across + 1, i + self.across].map(|i| self.off[i]);
            let one = [self.step + c[0] - a[0], self.step + c[1] - a[1]];
            let two = [d[0] - b[0] - self.step, self.step + d[1] - b[1]];
            (1.0 - (one[0] * two[1] - one[1] * two[0]) / size).clamp(0.0, 1.0)
        }).sum();
        (long(all) / self.masses.len().max(1) as f32, less / self.squares.len().max(1) as f32)
    }
    /// How far the mass that is farthest off is from its place.
    #[cfg(test)]
    pub fn farthest(&self) -> f32 { self.masses.iter().map(|&i| long(self.off[i])).fold(0.0, f32::max) }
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
/// What there is to hear of a piece: how far what moves in it has come, and a bit more where it is pushed together, how
/// much it is that, and how hard it ran up against its sides since the last look, from 0 to 1 each time.
#[derive(Default)]
pub struct Stir { pub way: f32, pub wet: f32, pub slaps: Vec<f32>, lean: f32, rose: f32 }
/// How far all of a piece of size 1 goes before its turn is a slap to hear, and how far for the loudest.
const SLAP: (f32, f32) = (0.02, 0.18);
impl Stir {
    /// Take in where a lattice is after some time, of a piece of that size.
    pub fn go_on(&mut self, lattice: &Lattice, time: f32, size: f32) {
        let (lean, wet) = lattice.lean();
        self.wet += (wet - self.wet) * 0.4;
        self.way += lattice.stir().0 * time * (1.0 + 4.0 * self.wet.min(0.5));
        let lean = lean / size.max(1.0);
        // It is farthest out where it turns, and there it hits.
        if lean >= self.lean { self.rose += lean - self.lean; }
        else { if self.rose > SLAP.0 && self.slaps.len() < 4 { self.slaps.push((self.rose / SLAP.1).min(1.0)); } self.rose = 0.0; }
        self.lean = lean;
    }
}
/// How far a piece is from its place, as it is drawn: the masses' own ways, smooth from one to the next, on a finer grid.
#[derive(Default)]
pub struct Field { pub origin: V, pub step: f32, pub across: usize, pub down: usize, pub off: Vec<V>, pub squares: Vec<(usize, bool)> }
/// The step of the finer grid, at most, in pixels.
const FINE: f32 = 8.0;
impl Field {
    /// Those of a lattice: only where it has squares, or with `all` everywhere on its grid.
    pub fn take(&mut self, lattice: &Lattice, all: bool) {
        let by = (lattice.step / FINE).ceil().clamp(1.0, 4.0) as usize;
        let (w, h) = (lattice.across, lattice.down);
        // The places beside the piece go along with it.
        let near = lattice.beside(&lattice.off);
        (self.origin, self.step, self.across, self.down) = (lattice.origin, lattice.step / by as f32, (w - 1) * by + 1, (h - 1) * by + 1);
        self.squares.clear();
        self.off.clear();
        self.off.resize(self.across * self.down, [0.0; 2]);
        // How much of the four masses round a place each has in it.
        let shares: Vec<[f32; 4]> = (0..by).map(|n| { let t = n as f32 / by as f32; let (t2, t3) = (t * t, t * t * t); [(1.0 - 3.0 * t + 3.0 * t2 - t3) / 6.0, (4.0 - 6.0 * t2 + 3.0 * t3) / 6.0, (1.0 + 3.0 * t + 3.0 * t2 - 3.0 * t3) / 6.0, t3 / 6.0] }).collect();
        let every: Vec<(usize, bool)> = if all { (0..(w - 1) * (h - 1)).map(|i| (i / (w - 1) * w + i % (w - 1), false)).collect() } else { Vec::new() };
        for &(i, edge) in if all { &every } else { &lattice.squares } {
            let (x, y) = (i % w, i / w);
            let at = |m: usize, n: usize| {
                let (i, j) = ((x + m).saturating_sub(1).min(w - 1), (y + n).saturating_sub(1).min(h - 1));
                near[j * w + i]
            };
            let four: [[V; 4]; 4] = core::array::from_fn(|n| core::array::from_fn(|m| at(m, n)));
            for v in 0..=by { for u in 0..=by {
                // The last ones are the first of the next square, where there is one.
                let side = |n: usize| if n == by { [0.0, 1.0 / 6.0, 4.0 / 6.0, 1.0 / 6.0] } else { shares[n] };
                let (a, b) = (side(u), side(v));
                let mut all = [0.0; 2];
                for n in 0..4 { for m in 0..4 { for k in 0..2 { all[k] += four[n][m][k] * a[m] * b[n]; } } }
                self.off[(y * by + v) * self.across + x * by + u] = all;
            } }
            for v in 0..by { for u in 0..by { self.squares.push(((y * by + v) * self.across + x * by + u, edge)); } }
        }
    }
    pub fn place(&self, i: usize) -> V { [self.origin[0] + (i % self.across) as f32 * self.step, self.origin[1] + (i / self.across) as f32 * self.step] }
    pub fn farthest(&self) -> f32 { self.off.iter().map(|v| long(*v)).fold(0.0, f32::max) }
    /// How far what was drawn at `p` is from there, on one of all of a grid, and how much more that gets with each pixel to
    /// the right and down. Beyond the grid it is as at its edge.
    fn slope(&self, p: V) -> [V; 3] {
        let place = |k: usize, many: usize| ((p[k] - self.origin[k]) / self.step).clamp(0.0, (many - 1) as f32 - 0.001);
        let (x, y) = (place(0, self.across), place(1, self.down));
        let (i, fx, fy) = (y as usize * self.across + x as usize, x.fract(), y.fract());
        let (a, b, c, d) = (self.off[i], self.off[i + 1], self.off[i + self.across], self.off[i + self.across + 1]);
        let mix = |a: V, b: V, t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let less = |a: V, b: V| [(b[0] - a[0]) / self.step, (b[1] - a[1]) / self.step];
        [mix(mix(a, b, fx), mix(c, d, fx), fy), mix(less(a, b), less(c, d), fy), mix(less(a, c), less(b, d), fx)]
    }
    pub fn at(&self, p: V) -> V { self.slope(p)[0] }
    /// How it stands at a place where it was drawn.
    pub fn swell(&self, p: V) -> Swell {
        let thick = |p: V| { let [_, right, down] = self.slope(p); -(right[0] + down[1]) };
        let by = 1.6 * self.step.max(10.0);
        // As much higher as what lies `by` farther from the light, on both sides.
        Swell { thick: thick(p), rise: (thick([p[0] + by, p[1] + by]) - thick([p[0] - by, p[1] - by])) }
    }
    /// How far what is at `p` now has come, looked for from where something that came as far as `near` would be.
    pub fn came(&self, p: V, near: V) -> V {
        let mut from = [p[0] - near[0], p[1] - near[1]];
        for _ in 0..8 {
            let [off, right, down] = self.slope(from);
            let miss = [p[0] - from[0] - off[0], p[1] - from[1] - off[1]];
            if miss[0].abs() + miss[1].abs() < 0.3 { break; }
            let (a, b, c, d) = (1.0 + right[0], down[0], right[1], 1.0 + down[1]);
            let area = a * d - b * c;
            // Where it is folded, or nearly, there is no telling how far it goes on like that.
            let by = if area > 0.2 { [(d * miss[0] - b * miss[1]) / area, (a * miss[1] - c * miss[0]) / area] } else { miss.map(|v| v * 0.7) };
            let far = (4.0 * self.step / long(by).max(1e-6)).min(1.0);
            from = [from[0] + by[0] * far, from[1] + by[1] * far];
        }
        [p[0] - from[0], p[1] - from[1]]
    }
}
